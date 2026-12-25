//! The notices that tell an account which claims it left alone, a part of the
//! question notifier ([`crate::question_notices::Worker`]). Each quiet of a
//! claim is recorded in its project once it is due, and all the due ones of one
//! account go out as one notice, over every project. The claims are read once
//! more before each call, so one that ended or had activity meanwhile is not
//! told of.

use std::collections::BTreeMap;
use std::sync::Arc;

use ag_sync_types::limit::QUIET_CLAIM_NOTICE_INTERVAL_MS;

use crate::clock::Clock;
use crate::coming_due::ComingDue;
use crate::domain::claim::{ClaimRelease, QuietClaim, Told};
use crate::domain::member::Members;
use crate::domain::notice::{DueNotice, NoticeChange, NoticeEnding, StaleKey};
use crate::domain::project::{ProjectId, ProjectKey};
use crate::domain::refusal::SyncError;
use crate::domain::task::{Hold, Staleness, TaskEntry};
use crate::domain::{pull_request, quiet_notice};
use crate::notice::{NoticeClaim, NoticeProject, NoticeTask, QuietClaimsNotice};
use crate::notifier::Notifier;
use crate::question_notices::{BACKOFF_START_MS, Round, Worker, log_failure};
use crate::store::{Overview, Store};

/// The recorded quiet of a claim, waiting to be told of.
type Pending = DueNotice<StaleKey>;

/// A project as the notices of its claims read it.
struct Board {
    members: Members,
    overview: Overview,
    /// What Sync said of each claim so far; empty when it releases none.
    told: BTreeMap<u64, Told>,
}

/// The claims one account is to be told of.
struct Account {
    /// The login of the account.
    login: String,
    /// Its claims that are due, whether their next attempt is or not.
    pending: Vec<Pending>,
}

/// Records the claims that stay quiet and tells their holders.
pub(crate) struct QuietClaims {
    /// Whether Sync releases claims, whose dates a notice then names.
    claim_release: ClaimRelease,
    clock: Arc<dyn Clock>,
    /// When the next claim of each project comes due.
    coming: ComingDue,
    notifier: Arc<dyn Notifier>,
    /// How long a claim may be silent before it is stale.
    stale_after_ms: u64,
    store: Arc<dyn Store>,
}

impl QuietClaims {
    /// Returns what records the quiet claims of `store`, stale after
    /// `stale_after_ms`, and tells their holders through `notifier`.
    pub(crate) fn new(
        store: Arc<dyn Store>,
        clock: Arc<dyn Clock>,
        notifier: Arc<dyn Notifier>,
        stale_after_ms: u64,
    ) -> Self {
        Self {
            claim_release: ClaimRelease::Off,
            clock,
            coming: ComingDue::default(),
            notifier,
            stale_after_ms,
            store,
        }
    }

    /// Returns it naming in each notice the dates before which the claims are
    /// not released, when `claim_release` is on.
    pub(crate) fn with_claim_release(self, claim_release: ClaimRelease) -> Self {
        Self {
            claim_release,
            ..self
        }
    }

    /// Returns whether a claim of `project` came due since the project was last
    /// read.
    pub(crate) fn is_coming_due(&self, project: &ProjectId) -> bool {
        self.coming.is_due(project, self.clock.now_ms())
    }

    /// Returns when the next claim of any project comes due or is to be told
    /// of, if one is.
    ///
    /// # Errors
    ///
    /// Returns the store's failure.
    pub(crate) async fn next_at_ms(&self) -> Result<Option<u64>, SyncError> {
        let pending = self.store.due_stale_notices(u64::MAX, 1).await?;

        Ok(pending
            .first()
            .map(|next| next.notice.due_at_ms)
            .into_iter()
            .chain(self.coming.earliest_ms())
            .min())
    }

    /// Records each claim of `project`, read as `overview` and `members`, that
    /// is due and held by a member, and returns how many were new. It also
    /// notes when the next claim comes due.
    ///
    /// # Errors
    ///
    /// Returns the store's failure.
    pub(crate) async fn record(
        &self,
        project: &ProjectId,
        overview: &Overview,
        members: &Members,
    ) -> Result<u64, SyncError> {
        let access = Worker::access(project);
        let now_ms = self.clock.now_ms();
        let mut inserted = 0;
        let mut coming: Option<u64> = None;
        for (entry, hold) in overview
            .open
            .iter()
            .filter_map(|entry| Some((entry, entry.hold.as_ref()?)))
        {
            let due_at_ms = quiet_notice::due_at_ms(hold, self.stale_after_ms);
            if due_at_ms > now_ms {
                coming = Some(coming.map_or(due_at_ms, |earliest| earliest.min(due_at_ms)));
            } else if holds_as_member(members, hold) {
                let key = StaleKey {
                    quiet_since_ms: hold.quiet_since_ms(),
                    reminder: false,
                    task: entry.task.number,
                };
                let new = self
                    .store
                    .insert_stale_notice(&access, key, now_ms, now_ms)
                    .await?;
                inserted += u64::from(new);
            }
        }
        self.coming.note(project, coming);

        Ok(inserted)
    }

    /// Tells each account of its due claims once the next attempt is due, and
    /// counts in `round` what became of them.
    ///
    /// # Errors
    ///
    /// Returns the store's failure.
    pub(crate) async fn send_due(&self, round: &mut Round) -> Result<(), SyncError> {
        let now_ms = self.clock.now_ms();
        if self.store.due_stale_notices(now_ms, 1).await?.is_empty() {
            return Ok(());
        }
        let mut boards: BTreeMap<ProjectKey, Board> = BTreeMap::new();
        let mut accounts: BTreeMap<u64, Account> = BTreeMap::new();
        let mut over = Vec::new();
        for pending in self.store.due_stale_notices(u64::MAX, usize::MAX).await? {
            let project = &pending.project;
            if !boards.contains_key(&project.key) {
                boards.insert(project.key.clone(), self.board(project).await?);
            }
            let hold = boards
                .get(&project.key)
                .and_then(|board| quiet_hold(board, pending.notice.key));
            let Some(hold) = hold else {
                over.push(pending);
                continue;
            };
            let due_at_ms = quiet_notice::due_at_ms(hold, self.stale_after_ms);
            if due_at_ms > now_ms {
                self.put_off(&[pending], due_at_ms, round).await?;
                continue;
            }
            accounts
                .entry(hold.account.github_id)
                .or_insert_with(|| Account {
                    login: hold.account.github_login.clone(),
                    pending: Vec::new(),
                })
                .pending
                .push(pending);
        }
        self.end(&over, round).await?;
        for (github_id, account) in accounts {
            self.tell(github_id, account, &boards, round).await?;
        }

        Ok(())
    }

    /// Tells the account `github_id` of its claims in one notice, or puts them
    /// off while an attempt is still ahead or the account was told less than a
    /// day ago. The attempt is recorded before the call, so that no claim joins
    /// it later when its end is never recorded, and another process that read
    /// the same claims makes no call.
    ///
    /// # Errors
    ///
    /// Returns the store's failure.
    async fn tell(
        &self,
        github_id: u64,
        account: Account,
        boards: &BTreeMap<ProjectKey, Board>,
        round: &mut Round,
    ) -> Result<(), SyncError> {
        let now_ms = self.clock.now_ms();
        let (batch, waiting) = quiet_notice::batch(account.pending);
        let attempt_at_ms = batch.iter().map(|next| next.notice.due_at_ms).max();
        let sent_at_ms = self
            .store
            .stale_notice_sent_ms(
                &account.login,
                now_ms.saturating_sub(QUIET_CLAIM_NOTICE_INTERVAL_MS),
            )
            .await?;
        let allowed_at_ms = attempt_at_ms
            .max(sent_at_ms.map(quiet_notice::allowed_at_ms))
            .unwrap_or(now_ms);
        if allowed_at_ms > now_ms {
            self.put_off(&batch, allowed_at_ms, round).await?;

            return self.put_off(&waiting, allowed_at_ms, round).await;
        }

        let mut claims = Vec::new();
        let mut listed = Vec::new();
        let mut over = Vec::new();
        for pending in batch {
            match self.claim(&pending, boards).await? {
                Some(claim) => {
                    claims.push(claim);
                    listed.push(pending);
                }
                None => over.push(pending),
            }
        }
        self.end(&over, round).await?;
        let Some(first) = listed.first() else {
            return Ok(());
        };
        let notice = QuietClaimsNotice {
            claims,
            holder_github_id: github_id,
            notice_id: quiet_notice::id(github_id, &first.project, first.notice.key),
        };
        let attempts = listed.iter().map(|pending| pending.notice.attempts).max();
        let attempt = attempts.unwrap_or_default() + 1;
        let start_ms = self.clock.now_ms();
        let started = self
            .store
            .start_stale_notices(&listed, start_ms + BACKOFF_START_MS, start_ms)
            .await?;
        if !started {
            return Ok(());
        }
        let answer = self.notifier.send_quiet_claims(&notice).await;
        log_failure("quiet_claims", &notice.notice_id, attempt, answer);
        let change = round.settle(answer, attempt, self.clock.now_ms());
        self.change(&listed, change.of_started()).await?;

        Ok(())
    }

    /// Reads the claim of `pending` again and returns it as the notice lists
    /// it, or `None` when that quiet is over.
    ///
    /// # Errors
    ///
    /// Returns the store's failure.
    async fn claim(
        &self,
        pending: &Pending,
        boards: &BTreeMap<ProjectKey, Board>,
    ) -> Result<Option<NoticeClaim>, SyncError> {
        let key = pending.notice.key;
        let access = Worker::access(&pending.project);
        let view = self.store.task(&access, key.task, None).await?;
        let found = boards
            .get(&pending.project.key)
            .and_then(|board| Some((board, still_quiet(&view.entry, &board.members, key)?)));
        let Some((board, hold)) = found else {
            return Ok(None);
        };
        let release_not_before_ms = match self.claim_release {
            ClaimRelease::Off => None,
            ClaimRelease::On => {
                let told = board.told.get(&key.task).copied().unwrap_or_default();

                QuietClaim::of(&view.entry, told, self.stale_after_ms)
                    .map(|quiet| quiet.noticed_not_before_ms(self.clock.now_ms()))
            }
        };

        Ok(Some(NoticeClaim {
            claimed_at_ms: hold.claimed_at_ms,
            merged_pull_request: pull_request::noted_merged(&view.links, &view.events)
                .map(str::to_owned),
            project: NoticeProject {
                key: pending.project.key.as_str().to_owned(),
                name: board.overview.project.name.clone(),
            },
            quiet_since_ms: key.quiet_since_ms,
            release_not_before_ms,
            task: NoticeTask {
                number: view.entry.task.number,
                title: view.entry.task.title.clone(),
            },
        }))
    }

    /// Reads `project` as the notices of its claims need it.
    ///
    /// # Errors
    ///
    /// Returns the store's failure.
    async fn board(&self, project: &ProjectId) -> Result<Board, SyncError> {
        let access = Worker::access(project);
        let staleness = Staleness {
            now_ms: self.clock.now_ms(),
            stale_after_ms: self.stale_after_ms,
        };

        Ok(Board {
            members: self.store.members(&access, staleness.now_ms).await?,
            overview: self.store.overview(&access, 0, 0, staleness).await?,
            told: match self.claim_release {
                ClaimRelease::Off => BTreeMap::new(),
                ClaimRelease::On => self.store.told_claims(&access).await?,
            },
        })
    }

    /// Ends `pending`, whose quiet is over, without a call.
    ///
    /// # Errors
    ///
    /// Returns the store's failure.
    async fn end(&self, pending: &[Pending], round: &mut Round) -> Result<(), SyncError> {
        round.obsolete += self
            .change(pending, NoticeChange::End(NoticeEnding::Obsolete))
            .await?;

        Ok(())
    }

    /// Puts those of `pending` that are due before `due_at_ms` off until then.
    ///
    /// # Errors
    ///
    /// Returns the store's failure.
    async fn put_off(
        &self,
        pending: &[Pending],
        due_at_ms: u64,
        round: &mut Round,
    ) -> Result<(), SyncError> {
        let earlier: Vec<Pending> = pending
            .iter()
            .filter(|pending| pending.notice.due_at_ms < due_at_ms)
            .cloned()
            .collect();
        round.deferred += self
            .change(&earlier, NoticeChange::Defer { due_at_ms })
            .await?;

        Ok(())
    }

    /// Changes `pending` as `change` says, all in one step, and returns how
    /// many it changed.
    ///
    /// # Errors
    ///
    /// Returns the store's failure.
    async fn change(&self, pending: &[Pending], change: NoticeChange) -> Result<u64, SyncError> {
        if pending.is_empty() {
            return Ok(0);
        }
        let keys: Vec<(ProjectId, StaleKey)> = pending
            .iter()
            .map(|pending| (pending.project.clone(), pending.notice.key))
            .collect();

        self.store
            .change_stale_notices(&keys, change, self.clock.now_ms())
            .await
    }
}

/// Returns whether the account that holds `hold` is a member of the project
/// `members` belong to, which a notice can be sent to.
fn holds_as_member(members: &Members, hold: &Hold) -> bool {
    members
        .members
        .iter()
        .any(|member| member.github_id == hold.account.github_id)
}

/// Returns the claim of the open task `key` names on `board`, while it is in
/// the quiet `key` names.
fn quiet_hold(board: &Board, key: StaleKey) -> Option<&Hold> {
    let entry = board
        .overview
        .open
        .iter()
        .find(|entry| entry.task.number == key.task)?;

    still_quiet(entry, &board.members, key)
}

/// Returns the live claim of `entry` while the quiet `key` names goes on and a
/// member holds it. A claim ends when its task closes, activity starts another
/// quiet, and a reminder names none.
fn still_quiet<'entry>(
    entry: &'entry TaskEntry,
    members: &Members,
    key: StaleKey,
) -> Option<&'entry Hold> {
    entry.hold.as_ref().filter(|hold| {
        !key.reminder
            && hold.quiet_since_ms() == key.quiet_since_ms
            && holds_as_member(members, hold)
    })
}
