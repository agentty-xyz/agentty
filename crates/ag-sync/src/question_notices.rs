//! The notifier: one background task that tells a task's creator, through
//! the [`crate::notifier::Notifier`], that their unanswered question is
//! about to stop the work, a project's owner that Sync closed a milestone
//! because its last open task closed, the account that holds a claim that
//! the claim went stale, and a project's owner, once a day, what agents
//! decided. It reads each
//! project that changed since it last looked, whose next claim turns stale, or
//! whose next digest comes due, records a notice for each gate with a low
//! runway and for each stale claim, and the digest that is due, and, once a
//! notice is due, checks the question, the claim, or the decisions again
//! before it calls the notifier. It runs at start and after each write that
//! wakes it, and sleeps until the next notice is due or the next claim turns
//! stale; it never runs on a write's path.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use ag_sync_types::limit::STALE_CLAIM_REMINDER_MS;
use ag_sync_types::model::{HumanInput, MilestoneStatus};
use ag_sync_types::owner_queue;
use ag_sync_types::owner_queue::Gate;
use tokio::sync::Notify;

use crate::clock::Clock;
use crate::decision_digests::Digests;
use crate::domain::claim::{ClaimRelease, QuietClaim};
use crate::domain::member::Members;
use crate::domain::notice::{
    ClosureKey, DueNotice, NoticeEnding, NoticeKey, ProjectHead, StaleKey,
};
use crate::domain::project::{Project, ProjectAccess, ProjectId};
use crate::domain::pull_request;
use crate::domain::refusal::SyncError;
use crate::domain::task::{Hold, Staleness, TaskEntry};
use crate::notice::{
    MilestoneClosedNotice, NoticeMilestone, NoticeOutcome, NoticeProject, NoticeQuestion,
    NoticeTask, QuestionNotice, StaleClaimNotice,
};
use crate::notifier::{Notifier, NotifyFailure};
use crate::service::runway_of;
use crate::store::{Overview, Store};

/// How many attempts a notice gets in all, counting the first.
pub const MAX_ATTEMPTS: u64 = 5;

/// The wait after the first failed attempt, which doubles after each.
const BACKOFF_START_MS: u64 = 60_000;

/// How many due notices one read takes.
const PAGE: usize = 32;

/// The shortest sleep before a notice that is already due, so a notice that
/// stays due cannot spin the task.
const MIN_PAUSE: Duration = Duration::from_secs(1);

/// What one round did, which it logs: counts only, never a title, a
/// question, or an address.
#[derive(Debug, Default, Eq, PartialEq)]
pub struct Round {
    /// Digests put off because the owner was told less than a day ago, or an
    /// earlier digest is still pending.
    pub deferred: u64,
    /// Notices that gave up after the last attempt failed.
    pub failed: u64,
    /// Notices recorded for gates that read as low, for stale claims, two for
    /// each claim: its first notice and its reminder, and for what agents
    /// decided.
    pub inserted: u64,
    /// Notices that no longer applied when they came due.
    pub obsolete: u64,
    /// Whether the store failed, which ends the round.
    pub interrupted: bool,
    /// Failed attempts that will be tried again.
    pub retried: u64,
    /// Notices the notifier sent.
    pub sent: u64,
    /// Notices the notifier answered without sending.
    pub skipped: u64,
}

/// A question that still stops work, as the notice for it reads.
struct Asked {
    key: NoticeKey,
    notice: QuestionNotice,
}

/// Sends question, milestone-closed, and stale-claim notices, and the digests
/// of agents' decisions.
pub struct Worker {
    /// Whether Sync releases claims, whose date a stale-claim notice then
    /// names; off until [`Self::with_claim_release`].
    claim_release: ClaimRelease,
    clock: Arc<dyn Clock>,
    /// How long after a gate first reads as low its notice is due.
    delay_ms: u64,
    /// Records and sends the digests of agents' decisions.
    digests: Digests,
    /// The `seq` of each project's latest event and its member count at the
    /// last read, by key.
    heads: Mutex<BTreeMap<String, (u64, u64)>>,
    notifier: Arc<dyn Notifier>,
    /// How long a round that the store interrupted waits for a wake before
    /// it runs again.
    retry_after: Duration,
    stale_after_ms: u64,
    store: Arc<dyn Store>,
    /// When the first claim of each project that is held and not stale yet
    /// turns stale, by key, for the projects that have one: no write marks
    /// that moment, so the worker reads the project again then.
    turning_stale: Mutex<BTreeMap<String, u64>>,
    wake: Arc<Notify>,
}

impl Worker {
    /// Returns a worker that records a notice due `delay_ms` after it reads a
    /// low gate and sends it through `notifier`, whenever `wake` is notified,
    /// when a notice is due, and `retry_after` after a round the store
    /// interrupted.
    pub fn new(
        (store, clock, notifier): (Arc<dyn Store>, Arc<dyn Clock>, Arc<dyn Notifier>),
        (delay_ms, stale_after_ms): (u64, u64),
        wake: Arc<Notify>,
        retry_after: Duration,
    ) -> Self {
        Self {
            claim_release: ClaimRelease::Off,
            clock: Arc::clone(&clock),
            delay_ms,
            digests: Digests::new(Arc::clone(&store), clock, Arc::clone(&notifier)),
            heads: Mutex::new(BTreeMap::new()),
            notifier,
            retry_after,
            stale_after_ms,
            store,
            turning_stale: Mutex::new(BTreeMap::new()),
            wake,
        }
    }

    /// Returns the worker naming in each stale-claim notice the date before
    /// which the claim is not released, when `claim_release` is on. Give it the
    /// value of the wait worker, which releases the claims
    /// ([`crate::wait_notices::Worker::with_claim_release`]).
    #[must_use]
    pub fn with_claim_release(self, claim_release: ClaimRelease) -> Self {
        Self {
            claim_release,
            ..self
        }
    }

    /// Runs a round at once, then one after each wake, when the next notice
    /// is due, or `retry_after` after an interrupted round, until the task is
    /// aborted.
    pub async fn run(self) {
        loop {
            let round = self.round().await;
            match self.pause(&round).await {
                Some(pause) => tokio::select! {
                    () = self.wake.notified() => {}
                    () = tokio::time::sleep(pause) => {}
                },
                None => self.wake.notified().await,
            }
        }
    }

    /// Returns how long to sleep before the next round, or `None` to wait for
    /// a wake alone: no notice is pending, no claim is about to turn stale,
    /// and no digest comes due. A pending notice is read as the earliest of
    /// all, which the store lists when asked for the notices due at the end of
    /// time, of every kind.
    async fn pause(&self, round: &Round) -> Option<Duration> {
        if round.interrupted {
            return Some(self.retry_after);
        }

        let (Ok(questions), Ok(closures), Ok(stale), Ok(digest)) = (
            self.store.due_notices(u64::MAX, 1).await,
            self.store.due_closures(u64::MAX, 1).await,
            self.store.due_stale_notices(u64::MAX, 1).await,
            self.digests.next_at_ms().await,
        ) else {
            return Some(self.retry_after);
        };
        let turning = self
            .turning_stale
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .values()
            .min()
            .copied();
        let next = questions
            .first()
            .map(|next| next.notice.due_at_ms)
            .into_iter()
            .chain(closures.first().map(|next| next.notice.due_at_ms))
            .chain(stale.first().map(|next| next.notice.due_at_ms))
            .chain(digest)
            .chain(turning)
            .min()?;

        Some(Duration::from_millis(next.saturating_sub(self.clock.now_ms())).max(MIN_PAUSE))
    }

    /// Records the notices of every project that changed, then sends the
    /// notices that are due, and logs the counts when it did anything.
    pub async fn round(&self) -> Round {
        let mut round = Round::default();
        round.interrupted = self.work(&mut round).await.is_err();
        if round != Round::default() {
            tracing::info!(?round, "question notice round ended");
        }

        round
    }

    /// Runs the round's two steps.
    ///
    /// # Errors
    ///
    /// Returns the store's failure, which ends the round.
    async fn work(&self, round: &mut Round) -> Result<(), SyncError> {
        for head in self.store.project_heads().await? {
            if self.read_at(&head) != Some((head.latest_seq, head.members))
                || self.is_turning_stale(&head.project)
                || self.digests.is_coming_due(&head.project)
            {
                round.inserted += self.record(&head.project).await?;
                round.inserted += self.digests.record(&head.project).await?;
                self.heads
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .insert(
                        head.project.key.as_str().to_owned(),
                        (head.latest_seq, head.members),
                    );
            }
        }
        loop {
            let due = self.store.due_notices(self.clock.now_ms(), PAGE).await?;
            if due.is_empty() {
                break;
            }
            for notice in due {
                self.deliver(notice, round).await?;
            }
        }
        loop {
            let due = self.store.due_closures(self.clock.now_ms(), PAGE).await?;
            if due.is_empty() {
                break;
            }
            for notice in due {
                self.deliver_closure(notice, round).await?;
            }
        }
        loop {
            let due = self
                .store
                .due_stale_notices(self.clock.now_ms(), PAGE)
                .await?;
            if due.is_empty() {
                break;
            }
            for notice in due {
                self.deliver_stale(notice, round).await?;
            }
        }

        self.digests.send_due(round).await
    }

    /// Returns the `seq` of the latest event and the member count of `head`'s
    /// project when the worker last read it.
    fn read_at(&self, head: &ProjectHead) -> Option<(u64, u64)> {
        self.heads
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(head.project.key.as_str())
            .copied()
    }

    /// Returns whether the first claim of `project` that was not stale at the
    /// last read has turned stale since.
    fn is_turning_stale(&self, project: &ProjectId) -> bool {
        self.turning_stale
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(project.key.as_str())
            .is_some_and(|at_ms| *at_ms <= self.clock.now_ms())
    }

    /// Returns when a claim is stale, as the worker decides it.
    fn staleness(&self) -> Staleness {
        Staleness {
            now_ms: self.clock.now_ms(),
            stale_after_ms: self.stale_after_ms,
        }
    }

    /// Returns the owner's access to `project`, which every project has a
    /// member for.
    pub(crate) fn access(project: &ProjectId) -> ProjectAccess {
        ProjectAccess {
            member: project.owner,
            project: project.clone(),
        }
    }

    /// Reads `project` as the worker decides on it: its open tasks and its
    /// members.
    ///
    /// # Errors
    ///
    /// Returns the store's failure.
    async fn read(&self, project: &ProjectId) -> Result<(Overview, Members), SyncError> {
        let access = Self::access(project);
        let staleness = self.staleness();
        let overview = self.store.overview(&access, 0, 0, staleness).await?;
        let members = self.store.members(&access, staleness.now_ms).await?;

        Ok((overview, members))
    }

    /// Records a notice for each low gate of `project` and each claim of it
    /// that is stale, and returns how many were new.
    ///
    /// # Errors
    ///
    /// Returns the store's failure.
    async fn record(&self, project: &ProjectId) -> Result<u64, SyncError> {
        let (overview, members) = self.read(project).await?;
        let access = Self::access(project);
        let now_ms = self.clock.now_ms();
        let mut inserted = 0;
        for gate in owner_queue::low_runway(&runway_of(&overview)) {
            let Some(asked) = asked(&overview, &members, &gate) else {
                continue;
            };
            let new = self
                .store
                .insert_notice(&access, asked.key, now_ms + self.delay_ms, now_ms)
                .await?;
            inserted += u64::from(new);
        }

        Ok(inserted + self.record_stale(project, &overview, &members).await?)
    }

    /// Records the first notice and the reminder of each claim of `project`
    /// that is stale and held by a member, and returns how many were new. A
    /// claim of someone else's, whom the project has no member for, is left
    /// out. It also notes when the next claim that is not stale yet turns
    /// stale.
    ///
    /// # Errors
    ///
    /// Returns the store's failure.
    async fn record_stale(
        &self,
        project: &ProjectId,
        overview: &Overview,
        members: &Members,
    ) -> Result<u64, SyncError> {
        let access = Self::access(project);
        let staleness = self.staleness();
        let mut inserted = 0;
        let mut turning: Option<u64> = None;
        for entry in &overview.open {
            let Some(hold) = &entry.hold else {
                continue;
            };
            if !staleness.is_stale(hold) {
                let at_ms = staleness.stale_at_ms(hold);
                turning = Some(turning.map_or(at_ms, |earliest| earliest.min(at_ms)));
                continue;
            }
            if !holds_as_member(members, hold) {
                continue;
            }
            for reminder in [false, true] {
                let key = StaleKey {
                    task: entry.task.number,
                    quiet_since_ms: hold.quiet_since_ms(),
                    reminder,
                };
                let due_at_ms =
                    staleness.now_ms + if reminder { STALE_CLAIM_REMINDER_MS } else { 0 };
                let new = self
                    .store
                    .insert_stale_notice(&access, key, due_at_ms, staleness.now_ms)
                    .await?;
                inserted += u64::from(new);
            }
        }
        let mut waiting = self
            .turning_stale
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        match turning {
            Some(at_ms) => waiting.insert(project.key.as_str().to_owned(), at_ms),
            None => waiting.remove(project.key.as_str()),
        };

        Ok(inserted)
    }

    /// Checks the question of the due notice again, and ends the notice as
    /// obsolete when it no longer applies; otherwise calls the notifier and
    /// ends the notice with its outcome, or tries again later.
    ///
    /// # Errors
    ///
    /// Returns the store's failure.
    async fn deliver(&self, due: DueNotice, round: &mut Round) -> Result<(), SyncError> {
        let access = Self::access(&due.project);
        let (overview, members) = self.read(&due.project).await?;
        let still = owner_queue::low_runway(&runway_of(&overview))
            .into_iter()
            .filter_map(|gate| asked(&overview, &members, &gate))
            .find(|asked| asked.key == due.notice.key);
        let Some(asked) = still else {
            self.store
                .finish_notice(
                    &access,
                    due.notice.key,
                    NoticeEnding::Obsolete,
                    self.clock.now_ms(),
                )
                .await?;
            round.obsolete += 1;

            return Ok(());
        };
        let answer = self.notifier.send(&asked.notice).await;
        let now_ms = self.clock.now_ms();
        log_failure(
            "question",
            &asked.notice.notice_id,
            due.notice.attempts + 1,
            answer,
        );
        let Ok(outcome) = answer else {
            if let Some(due_at_ms) = retry_at(due.notice.attempts + 1, now_ms) {
                self.store
                    .reschedule_notice(&access, due.notice.key, due_at_ms, now_ms)
                    .await?;
                round.retried += 1;
            } else {
                self.store
                    .finish_notice(&access, due.notice.key, NoticeEnding::Failed, now_ms)
                    .await?;
                round.failed += 1;
            }

            return Ok(());
        };
        self.store
            .finish_notice(
                &access,
                due.notice.key,
                NoticeEnding::Answered(outcome),
                now_ms,
            )
            .await?;
        if outcome == NoticeOutcome::Sent {
            round.sent += 1;
        } else {
            round.skipped += 1;
        }

        Ok(())
    }

    /// Checks the close of the due notice again, and ends the notice as
    /// obsolete when the milestone is open again or closed another time;
    /// otherwise calls the notifier and ends the notice with its outcome, or
    /// tries again later.
    ///
    /// # Errors
    ///
    /// Returns the store's failure.
    async fn deliver_closure(
        &self,
        due: DueNotice<ClosureKey>,
        round: &mut Round,
    ) -> Result<(), SyncError> {
        let access = Self::access(&due.project);
        let staleness = Staleness {
            now_ms: self.clock.now_ms(),
            stale_after_ms: self.stale_after_ms,
        };
        let overview = self.store.overview(&access, 0, 0, staleness).await?;
        let still = overview
            .milestones
            .iter()
            .find(|entry| entry.milestone.number == due.notice.key.milestone)
            .filter(|entry| {
                entry.milestone.status != MilestoneStatus::Open
                    && entry.milestone.closed_at_ms == Some(due.notice.key.closed_at_ms)
            });
        let Some(entry) = still else {
            self.store
                .finish_closure(
                    &access,
                    due.notice.key,
                    NoticeEnding::Obsolete,
                    self.clock.now_ms(),
                )
                .await?;
            round.obsolete += 1;

            return Ok(());
        };
        let notice = MilestoneClosedNotice {
            milestone: NoticeMilestone {
                canceled: entry.counts.canceled,
                closed_at_ms: due.notice.key.closed_at_ms,
                criteria_confirmed: entry.milestone.criteria_confirmed,
                done: entry.counts.done,
                number: entry.milestone.number,
                status: entry.milestone.status,
                title: entry.milestone.title.clone(),
            },
            notice_id: due.notice.key.id(&overview.project.id.key),
            owner_github_id: due.project.owner,
            project: NoticeProject {
                key: overview.project.id.key.as_str().to_owned(),
                name: overview.project.name.clone(),
            },
        };
        let answer = self.notifier.send_milestone_closed(&notice).await;
        let now_ms = self.clock.now_ms();
        log_failure(
            "milestone_closed",
            &notice.notice_id,
            due.notice.attempts + 1,
            answer,
        );
        let Ok(outcome) = answer else {
            if let Some(due_at_ms) = retry_at(due.notice.attempts + 1, now_ms) {
                self.store
                    .reschedule_closure(&access, due.notice.key, due_at_ms, now_ms)
                    .await?;
                round.retried += 1;
            } else {
                self.store
                    .finish_closure(&access, due.notice.key, NoticeEnding::Failed, now_ms)
                    .await?;
                round.failed += 1;
            }

            return Ok(());
        };
        self.store
            .finish_closure(
                &access,
                due.notice.key,
                NoticeEnding::Answered(outcome),
                now_ms,
            )
            .await?;
        if outcome == NoticeOutcome::Sent {
            round.sent += 1;
        } else {
            round.skipped += 1;
        }

        Ok(())
    }

    /// Checks the claim of the due stale-claim notice again, and ends the
    /// notice as obsolete when it no longer applies: the task closed, its
    /// claim ended, changed hands, had activity, or is not stale. Otherwise
    /// it adds the linked pull request that Sync noted as merged and the date
    /// of the claim's release, calls the notifier, and ends the notice with its
    /// outcome, or tries again later.
    ///
    /// # Errors
    ///
    /// Returns the store's failure.
    async fn deliver_stale(
        &self,
        due: DueNotice<StaleKey>,
        round: &mut Round,
    ) -> Result<(), SyncError> {
        let access = Self::access(&due.project);
        let (overview, members) = self.read(&due.project).await?;
        let view = self.store.task(&access, due.notice.key.task, None).await?;
        let Some(notice) = stale_claim(
            &view.entry,
            (&overview.project, &members),
            self.staleness(),
            due.notice.key,
        ) else {
            self.store
                .finish_stale_notice(
                    &access,
                    due.notice.key,
                    NoticeEnding::Obsolete,
                    self.clock.now_ms(),
                )
                .await?;
            round.obsolete += 1;

            return Ok(());
        };
        let notice = StaleClaimNotice {
            merged_pull_request: pull_request::noted_merged(&view.links, &view.events)
                .map(str::to_owned),
            release_not_before_ms: self.release_not_before_ms(&access, &view.entry).await?,
            ..notice
        };
        let answer = self.notifier.send_stale_claim(&notice).await;
        let now_ms = self.clock.now_ms();
        log_failure(
            "stale_claim",
            &notice.notice_id,
            due.notice.attempts + 1,
            answer,
        );
        let Ok(outcome) = answer else {
            if let Some(due_at_ms) = retry_at(due.notice.attempts + 1, now_ms) {
                self.store
                    .reschedule_stale_notice(&access, due.notice.key, due_at_ms, now_ms)
                    .await?;
                round.retried += 1;
            } else {
                self.store
                    .finish_stale_notice(&access, due.notice.key, NoticeEnding::Failed, now_ms)
                    .await?;
                round.failed += 1;
            }

            return Ok(());
        };
        self.store
            .finish_stale_notice(
                &access,
                due.notice.key,
                NoticeEnding::Answered(outcome),
                now_ms,
            )
            .await?;
        if outcome == NoticeOutcome::Sent {
            round.sent += 1;
        } else {
            round.skipped += 1;
        }

        Ok(())
    }

    /// Returns the moment before which Sync does not release the live claim of
    /// `entry`, or `None` when it releases none.
    ///
    /// # Errors
    ///
    /// Returns the store's failure.
    async fn release_not_before_ms(
        &self,
        access: &ProjectAccess,
        entry: &TaskEntry,
    ) -> Result<Option<u64>, SyncError> {
        if self.claim_release == ClaimRelease::Off {
            return Ok(None);
        }
        let warnings = self.store.claim_warnings(access).await?;
        let warned_at_ms = warnings.get(&entry.task.number).copied();

        Ok(QuietClaim::of(entry, warned_at_ms, self.stale_after_ms)
            .map(|quiet| quiet.not_before_ms(self.clock.now_ms())))
    }
}

/// Warns when `answer`, which attempt number `attempt` of the notice
/// `notice_id` got, is a failure. Call it before the store keeps what becomes
/// of the notice, so a store that fails then does not lose the reason. `kind`
/// names the kind of notice, and `outcome` in the line says `retried` for a
/// notice that is to be tried again and `failed` for one that this attempt is
/// to end: when the store then fails, the notice stays due and the same attempt
/// is made and logged again. The identifier is a hash, and a failure holds no
/// text of the delivery, so the line names no title, address, or account.
pub(crate) fn log_failure(
    kind: &str,
    notice_id: &str,
    attempt: u64,
    answer: Result<NoticeOutcome, NotifyFailure>,
) {
    let Err(failure) = answer else {
        return;
    };
    let outcome = if is_tried_again(attempt) {
        "retried"
    } else {
        "failed"
    };
    tracing::warn!(kind, notice_id, attempt, %failure, outcome, "notice not sent");
}

/// Returns when the failed attempt number `attempts` of a notice is tried
/// again, after `now_ms`, or `None` when it was the last attempt.
pub(crate) fn retry_at(attempts: u64, now_ms: u64) -> Option<u64> {
    is_tried_again(attempts).then(|| now_ms + (BACKOFF_START_MS << (attempts - 1)))
}

/// Returns whether a notice whose attempt number `attempts` failed gets
/// another.
fn is_tried_again(attempts: u64) -> bool {
    attempts < MAX_ATTEMPTS
}

/// Returns the notice for `gate`, when its question is still one a creator
/// who is a member of the project can be told of: the task is open with an
/// unanswered `required` forecast, and its creator's identifier is known.
fn asked(overview: &Overview, members: &Members, gate: &Gate) -> Option<Asked> {
    let task = &overview
        .open
        .iter()
        .find(|entry| entry.task.number == gate.question)?
        .task;
    let creator = task.created_by_github_id?;
    members
        .members
        .iter()
        .find(|member| member.github_id == creator)?;
    let input = task.human_input.as_ref()?;
    let key = NoticeKey {
        set_at_ms: input.set_at_ms,
        task: task.number,
    };

    Some(Asked {
        key,
        notice: QuestionNotice {
            blocks: gate.blocks,
            creator_github_id: creator,
            first_blocked: gate.first.1,
            notice_id: key.id(&overview.project.id.key),
            project: NoticeProject {
                key: overview.project.id.key.as_str().to_owned(),
                name: overview.project.name.clone(),
            },
            question: question_of(input)?,
            runway: gate.runway,
            task: NoticeTask {
                number: task.number,
                title: task.title.clone(),
            },
        },
    })
}

/// Returns whether the account that holds `hold` is a member of the project
/// `members` belong to, which a notice can be sent to.
fn holds_as_member(members: &Members, hold: &Hold) -> bool {
    members
        .members
        .iter()
        .any(|member| member.github_id == hold.account.github_id)
}

/// Returns the notice for the stale claim `key` names on the task of `entry`,
/// when it still is one: the task has a live claim, which ends when the task
/// closes, and that claim has been quiet since the time in the key, reads as
/// stale at `staleness`, and is held by a member of the project. An entry holds
/// no events, so the notice names no merged pull request and no release.
fn stale_claim(
    entry: &TaskEntry,
    (project, members): (&Project, &Members),
    staleness: Staleness,
    key: StaleKey,
) -> Option<StaleClaimNotice> {
    let hold = entry.hold.as_ref()?;
    if hold.quiet_since_ms() != key.quiet_since_ms
        || !staleness.is_stale(hold)
        || !holds_as_member(members, hold)
    {
        return None;
    }

    Some(StaleClaimNotice {
        claimed_at_ms: hold.claimed_at_ms,
        holder_github_id: hold.account.github_id,
        last_activity_at_ms: hold.last_activity_at_ms,
        merged_pull_request: None,
        notice_id: key.id(&project.id.key),
        project: NoticeProject {
            key: project.id.key.as_str().to_owned(),
            name: project.name.clone(),
        },
        release_not_before_ms: None,
        reminder: key.reminder,
        stale_after_ms: staleness.stale_after_ms,
        task: NoticeTask {
            number: entry.task.number,
            title: entry.task.title.clone(),
        },
    })
}

/// Returns the question a forecast asks, when it names its kind, what, and
/// when, as every forecast above `none` does.
fn question_of(input: &HumanInput) -> Option<NoticeQuestion> {
    Some(NoticeQuestion {
        kind: input.kind?,
        level: input.level,
        what: input.what.clone()?,
        when: input.when?,
    })
}

#[cfg(test)]
#[path = "question_notices_test.rs"]
mod tests;
