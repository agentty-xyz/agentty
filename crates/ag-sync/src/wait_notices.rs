//! The wait worker: one background task that acts when the `check_at` of a
//! block passes. It unblocks a task that waited on a date, and tells the
//! member a block waits on, through the [`crate::notifier::Notifier`], that
//! its date came. A notice is recorded once per task and date, checked again
//! before the call, and put off while the member was told too recently or too
//! often. Where the program turned [`ClaimRelease`] on, it also warns on the
//! task of a claim that stays stale, and then releases the claim. It also files
//! the closing check of a milestone that lost its last open task without one
//! closing, once the milestone was quiet long enough, and never closes one. The
//! task runs at start and after each write that wakes it, and sleeps until the
//! next date, step of a release, check, or notice, though never long, since a
//! write by another process does not wake it; it never runs on a write's path.
//! It runs in a program without a notifier too, whose blocks and abandoned
//! claims end by themselves all the same.

use std::sync::Arc;
use std::time::Duration;

use tokio::sync::Notify;

use crate::clock::Clock;
use crate::domain::claim::{ClaimRelease, ReleaseStep};
use crate::domain::member::Members;
use crate::domain::notice::{DueNotice, NoticeChange, NoticeEnding, WaitKey};
use crate::domain::project::{ProjectAccess, ProjectId};
use crate::domain::refusal::SyncError;
use crate::domain::task::Staleness;
use crate::domain::wait::{self, NextWait, SENT_WINDOW_MS};
use crate::notice::{NoticeOutcome, NoticeProject, NoticeTask, WaitNotice};
use crate::notifier::{Notifier, NotifyFailure};
use crate::question_notices::{log_failure, retry_at};
use crate::store::{Overview, Store};

/// How many waits or notices one read takes.
const PAGE: usize = 32;

/// The shortest sleep before a date that already passed, so a wait that stays
/// due cannot spin the task.
const MIN_PAUSE: Duration = Duration::from_secs(1);

/// The longest sleep: a block that another process on the same database sets
/// cannot wake this task, so it looks again after this.
const MAX_PAUSE: Duration = Duration::from_secs(600);

/// What one round did, which it logs: counts only, never a title, a reason,
/// or an address.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct Round {
    /// Closing checks filed for milestones that missed theirs.
    pub checks: u64,
    /// Notices put off because the member was told too recently or too often.
    pub deferred: u64,
    /// Notices that gave up after the last attempt failed.
    pub failed: u64,
    /// Notices recorded for waits whose date passed.
    pub inserted: u64,
    /// Whether the store failed, which ends the round.
    pub interrupted: bool,
    /// When the next date, step of a claim's release, closing check, or notice
    /// comes, in Unix epoch milliseconds, if one does.
    pub next_at_ms: Option<u64>,
    /// Notices that no longer applied when they came due.
    pub obsolete: u64,
    /// Claims released because they stayed stale.
    pub released: u64,
    /// Failed attempts that will be tried again.
    pub retried: u64,
    /// Notices the notifier sent.
    pub sent: u64,
    /// Notices that ended without being sent.
    pub skipped: u64,
    /// Tasks whose block ended because its date passed.
    pub unblocked: u64,
    /// Notes left on tasks whose claim will be released.
    pub warned: u64,
}

/// Ends the blocks whose date passed, releases abandoned claims, files the
/// closing checks that milestones miss, and sends wait notices.
pub struct Worker {
    /// Whether it releases claims; off until [`Self::with_claim_release`].
    claim_release: ClaimRelease,
    clock: Arc<dyn Clock>,
    /// Wakes the question notifier after a round that ended a block or a
    /// claim or filed a check; none until [`Self::with_notice_wake`].
    notice_wake: Option<Arc<Notify>>,
    /// Sends the notices; without one, each ends as unconfigured.
    notifier: Option<Arc<dyn Notifier>>,
    /// How long a round that the store interrupted waits for a wake before
    /// it runs again.
    retry_after: Duration,
    /// How long a claim may be silent before it is stale, which only the
    /// release of claims reads.
    stale_after_ms: u64,
    store: Arc<dyn Store>,
    wake: Arc<Notify>,
}

impl Worker {
    /// Returns a worker that ends the blocks of `store` whose date passed and
    /// sends the notices of those that wait on a member through `notifier`,
    /// whenever `wake` is notified, when a date or a notice comes, and
    /// `retry_after` after a round the store interrupted. `wake` is the
    /// worker's own, given to
    /// [`crate::service::SyncService::with_wait_wake`].
    pub fn new(
        (store, clock): (Arc<dyn Store>, Arc<dyn Clock>),
        notifier: Option<Arc<dyn Notifier>>,
        wake: Arc<Notify>,
        retry_after: Duration,
    ) -> Self {
        Self {
            claim_release: ClaimRelease::Off,
            clock,
            notice_wake: None,
            notifier,
            retry_after,
            stale_after_ms: 0,
            store,
            wake,
        }
    }

    /// Returns the worker releasing claims as `claim_release` says, by the
    /// stale threshold `stale_after_ms`. Give both the values of the service
    /// ([`crate::service::SyncService::with_claim_release`]).
    #[must_use]
    pub fn with_claim_release(self, claim_release: ClaimRelease, stale_after_ms: u64) -> Self {
        Self {
            claim_release,
            stale_after_ms,
            ..self
        }
    }

    /// Returns the worker waking the question notifier
    /// ([`crate::question_notices::Worker`]) through `notice_wake`, when there
    /// is one, after each round that ended a block or a claim or filed a
    /// closing check: the task that is free now may be the next to need an
    /// answer.
    #[must_use]
    pub fn with_notice_wake(self, notice_wake: Option<Arc<Notify>>) -> Self {
        Self {
            notice_wake,
            ..self
        }
    }

    /// Runs a round at once, then one after each wake, when the next date,
    /// step of a claim's release, check, or notice comes, after [`MAX_PAUSE`]
    /// at the latest, or `retry_after` after an interrupted round, until the
    /// task is aborted.
    pub async fn run(self) {
        loop {
            let round = self.round().await;
            tokio::select! {
                () = self.wake.notified() => {}
                () = tokio::time::sleep(self.pause(&round)) => {}
            }
        }
    }

    /// Returns how long to sleep after `round`: until what the round found
    /// next comes, at least [`MIN_PAUSE`] and at most [`MAX_PAUSE`].
    fn pause(&self, round: &Round) -> Duration {
        if round.interrupted {
            return self.retry_after;
        }
        let Some(next_at_ms) = round.next_at_ms else {
            return MAX_PAUSE;
        };

        Duration::from_millis(next_at_ms.saturating_sub(self.clock.now_ms()))
            .clamp(MIN_PAUSE, MAX_PAUSE)
    }

    /// Acts on every date that passed, then on every claim whose warning or
    /// release is due, on every notice that is due, then on every closing check
    /// that is due, wakes the question notifier when a task became free, and
    /// logs the counts when it did anything.
    pub async fn round(&self) -> Round {
        let mut round = Round::default();
        match self.work(&mut round).await {
            Ok(next_at_ms) => round.next_at_ms = next_at_ms,
            Err(_) => round.interrupted = true,
        }
        let freed = round.unblocked + round.released + round.checks > 0;
        if let Some(wake) = self.notice_wake.as_ref().filter(|_| freed) {
            wake.notify_one();
        }
        let idle = Round {
            next_at_ms: round.next_at_ms,
            ..Round::default()
        };
        if round != idle {
            tracing::info!(?round, "wait round ended");
        }

        round
    }

    /// Runs the round's steps and returns when the next date, step of a
    /// claim's release, check, or notice comes, if one does. The dates come
    /// first: a block that ends is activity of its task's claim.
    ///
    /// # Errors
    ///
    /// Returns the store's failure, which ends the round.
    async fn work(&self, round: &mut Round) -> Result<Option<u64>, SyncError> {
        let next_wait = self.pass_dates(round).await?;
        let next_release = match self.claim_release {
            ClaimRelease::Off => None,
            ClaimRelease::On => self.release_claims(round).await?,
        };
        let next_notice = self.send_due(round).await?;
        let next_check = self.file_checks(round).await?;

        Ok(next_wait
            .into_iter()
            .chain(next_release)
            .chain(next_notice)
            .chain(next_check)
            .min())
    }

    /// Warns of the release of each claim that is due for it and releases each
    /// one that was warned of long enough ago, a page at a time, and returns
    /// when the first step still ahead comes. A claim that was acted on is due
    /// later or gone.
    ///
    /// # Errors
    ///
    /// Returns the store's failure.
    async fn release_claims(&self, round: &mut Round) -> Result<Option<u64>, SyncError> {
        loop {
            let staleness = Staleness {
                now_ms: self.clock.now_ms(),
                stale_after_ms: self.stale_after_ms,
            };
            let releases = self
                .store
                .next_claim_releases(self.stale_after_ms, PAGE)
                .await?;
            let next_at_ms = releases.first().map(|release| release.at_ms);
            if next_at_ms.is_none_or(|at_ms| at_ms > staleness.now_ms) {
                return Ok(next_at_ms);
            }
            for release in releases
                .iter()
                .take_while(|release| release.at_ms <= staleness.now_ms)
            {
                let step = self
                    .store
                    .advance_claim_release(&access(&release.project), release.task, staleness)
                    .await?;
                round.warned += u64::from(step == Some(ReleaseStep::Warn));
                round.released += u64::from(step == Some(ReleaseStep::Release));
            }
        }
    }

    /// Files the closing check of each milestone that misses one and was quiet
    /// long enough, a page at a time, and returns when the first check still
    /// ahead is due. A milestone that got its check has an open task, so it is
    /// not listed again.
    ///
    /// # Errors
    ///
    /// Returns the store's failure.
    async fn file_checks(&self, round: &mut Round) -> Result<Option<u64>, SyncError> {
        loop {
            let now_ms = self.clock.now_ms();
            let checks = self.store.next_closing_checks(PAGE).await?;
            let next_at_ms = checks.first().map(|check| check.at_ms);
            if next_at_ms.is_none_or(|at_ms| at_ms > now_ms) {
                return Ok(next_at_ms);
            }
            for check in checks.iter().take_while(|check| check.at_ms <= now_ms) {
                let filed = self
                    .store
                    .file_closing_check(&access(&check.project), check.milestone, now_ms)
                    .await?;
                round.checks += u64::from(filed.is_some());
            }
        }
    }

    /// Acts on each block whose date passed, a page at a time, and returns
    /// the first date still ahead. A block that was acted on is not listed
    /// again.
    ///
    /// # Errors
    ///
    /// Returns the store's failure.
    async fn pass_dates(&self, round: &mut Round) -> Result<Option<u64>, SyncError> {
        loop {
            let now_ms = self.clock.now_ms();
            let waits = self.store.next_waits(PAGE).await?;
            let next_at_ms = waits.first().map(|wait| wait.check_at_ms);
            if next_at_ms.is_none_or(|at_ms| at_ms > now_ms) {
                return Ok(next_at_ms);
            }
            for wait in waits.iter().take_while(|wait| wait.check_at_ms <= now_ms) {
                self.pass_date(wait, round, now_ms).await?;
            }
        }
    }

    /// Unblocks the task of `wait` when it waited on a date, and records the
    /// notice of the member it waits on otherwise.
    ///
    /// # Errors
    ///
    /// Returns the store's failure.
    async fn pass_date(
        &self,
        wait: &NextWait,
        round: &mut Round,
        now_ms: u64,
    ) -> Result<(), SyncError> {
        let access = access(&wait.project);
        let Some(recipient_github_id) = wait.recipient_github_id else {
            let unblocked = self.store.end_date_wait(&access, wait.task, now_ms).await?;
            round.unblocked += u64::from(unblocked);

            return Ok(());
        };
        let key = WaitKey {
            task: wait.task,
            check_at_ms: wait.check_at_ms,
            recipient_github_id,
        };
        let inserted = self.store.insert_wait_notice(&access, key, now_ms).await?;
        round.inserted += u64::from(inserted);

        Ok(())
    }

    /// Delivers each notice that is due, a page at a time, and returns when
    /// the first one still ahead is due. A notice that was handled ended or
    /// is due later.
    ///
    /// # Errors
    ///
    /// Returns the store's failure.
    async fn send_due(&self, round: &mut Round) -> Result<Option<u64>, SyncError> {
        loop {
            let now_ms = self.clock.now_ms();
            let notices = self.store.next_wait_notices(PAGE).await?;
            let next_at_ms = notices.first().map(|next| next.notice.due_at_ms);
            if next_at_ms.is_none_or(|at_ms| at_ms > now_ms) {
                return Ok(next_at_ms);
            }
            for due in notices
                .iter()
                .take_while(|next| next.notice.due_at_ms <= now_ms)
            {
                let change = self.deliver(due, round).await?;
                self.store
                    .change_wait_notice(
                        &access(&due.project),
                        due.notice.key,
                        change,
                        self.clock.now_ms(),
                    )
                    .await?;
            }
        }
    }

    /// Checks the block of the due notice again and returns what becomes of
    /// the notice: it is obsolete when it no longer applies, is put off when
    /// the member may not be told yet, and otherwise ends with the notifier's
    /// answer or is tried again later.
    ///
    /// # Errors
    ///
    /// Returns the store's failure.
    async fn deliver(
        &self,
        due: &DueNotice<WaitKey>,
        round: &mut Round,
    ) -> Result<NoticeChange, SyncError> {
        let access = access(&due.project);
        let key = due.notice.key;
        let now_ms = self.clock.now_ms();
        // No claim is read, so any threshold does.
        let staleness = Staleness {
            now_ms,
            stale_after_ms: 0,
        };
        let overview = self.store.overview(&access, 0, 0, staleness).await?;
        let members = self.store.members(&access, now_ms).await?;
        let Some(notice) = awaited(&overview, &members, key) else {
            round.obsolete += 1;

            return Ok(NoticeChange::End(NoticeEnding::Obsolete));
        };
        let sent = self
            .store
            .sent_wait_notices(
                key.recipient_github_id,
                now_ms.saturating_sub(SENT_WINDOW_MS),
            )
            .await?;
        let allowed_at_ms = wait::allowed_at(&sent, &due.project.key, key.task, now_ms);
        if allowed_at_ms > now_ms {
            round.deferred += 1;

            return Ok(NoticeChange::Defer {
                due_at_ms: allowed_at_ms,
            });
        }

        let answer = self.send(&notice).await;
        log_failure("wait", &notice.notice_id, due.notice.attempts + 1, answer);

        Ok(match answer {
            Ok(outcome) => {
                if outcome == NoticeOutcome::Sent {
                    round.sent += 1;
                } else {
                    round.skipped += 1;
                }

                NoticeChange::End(NoticeEnding::Answered(outcome))
            }
            Err(_) => {
                if let Some(due_at_ms) = retry_at(due.notice.attempts + 1, self.clock.now_ms()) {
                    round.retried += 1;

                    NoticeChange::Retry { due_at_ms }
                } else {
                    round.failed += 1;

                    NoticeChange::End(NoticeEnding::Failed)
                }
            }
        })
    }

    /// Returns what the notifier did with `notice`, which is unconfigured
    /// when the program has none.
    ///
    /// # Errors
    ///
    /// Returns the notifier's failure.
    async fn send(&self, notice: &WaitNotice) -> Result<NoticeOutcome, NotifyFailure> {
        match &self.notifier {
            Some(notifier) => notifier.send_wait(notice).await,
            None => Ok(NoticeOutcome::Unconfigured),
        }
    }
}

/// Returns the owner's access to `project`, which every project has a member
/// for.
fn access(project: &ProjectId) -> ProjectAccess {
    ProjectAccess {
        member: project.owner,
        project: project.clone(),
    }
}

/// Returns the notice `key` names, when it still applies: the task is open,
/// its block still waits on that member until that date, and the member is
/// still one of the project's.
fn awaited(overview: &Overview, members: &Members, key: WaitKey) -> Option<WaitNotice> {
    let task = &overview
        .open
        .iter()
        .find(|entry| entry.task.number == key.task)?
        .task;
    let blocked = wait::awaited_block(task, key)?;
    members
        .members
        .iter()
        .find(|member| member.github_id == key.recipient_github_id)?;

    Some(WaitNotice {
        check_at_ms: key.check_at_ms,
        notice_id: key.id(&overview.project.id.key),
        project: NoticeProject {
            key: overview.project.id.key.as_str().to_owned(),
            name: overview.project.name.clone(),
        },
        reason: blocked.reason.clone(),
        recipient_github_id: key.recipient_github_id,
        task: NoticeTask {
            number: task.number,
            title: task.title.clone(),
        },
    })
}

#[cfg(test)]
#[path = "wait_notices_check_test.rs"]
mod check_tests;
#[cfg(test)]
#[path = "wait_notices_release_test.rs"]
mod release_tests;
#[cfg(test)]
#[path = "wait_notices_test.rs"]
mod tests;
