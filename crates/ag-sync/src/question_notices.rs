//! The notifier: one background task that tells a task's creator, through
//! the [`crate::notifier::Notifier`], that their unanswered question is
//! about to stop the work, and a project's owner that Sync closed a milestone
//! because its last open task closed. It reads each
//! project that changed since it last looked, records a notice for each gate
//! with a low runway, and, once a notice is due, checks the question again
//! before it calls the notifier. It runs at start and after each write that
//! wakes it, and sleeps until the next notice is due; it never runs on a
//! write's path.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use ag_sync_types::model::{HumanInput, MilestoneStatus};
use ag_sync_types::owner_queue;
use ag_sync_types::owner_queue::Gate;
use tokio::sync::Notify;

use crate::clock::Clock;
use crate::domain::member::Members;
use crate::domain::notice::{ClosureKey, DueNotice, NoticeEnding, NoticeKey, ProjectHead};
use crate::domain::project::{ProjectAccess, ProjectId};
use crate::domain::refusal::SyncError;
use crate::domain::task::Staleness;
use crate::notice::{
    MilestoneClosedNotice, NoticeMilestone, NoticeOutcome, NoticeProject, NoticeQuestion,
    NoticeTask, QuestionNotice,
};
use crate::notifier::Notifier;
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
    /// Notices that gave up after the last attempt failed.
    pub failed: u64,
    /// Notices recorded for gates that read as low.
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

/// Sends question notices.
pub struct Worker {
    clock: Arc<dyn Clock>,
    /// How long after a gate first reads as low its notice is due.
    delay_ms: u64,
    /// The `seq` of each project's latest event and its member count at the
    /// last read, by key.
    heads: Mutex<BTreeMap<String, (u64, u64)>>,
    notifier: Arc<dyn Notifier>,
    /// How long a round that the store interrupted waits for a wake before
    /// it runs again.
    retry_after: Duration,
    stale_after_ms: u64,
    store: Arc<dyn Store>,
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
            clock,
            delay_ms,
            heads: Mutex::new(BTreeMap::new()),
            notifier,
            retry_after,
            stale_after_ms,
            store,
            wake,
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
    /// a wake alone: no notice is pending. A pending notice is read as the
    /// earliest of all, which the store lists when asked for the notices due
    /// at the end of time, of both kinds.
    async fn pause(&self, round: &Round) -> Option<Duration> {
        if round.interrupted {
            return Some(self.retry_after);
        }

        let (Ok(questions), Ok(closures)) = (
            self.store.due_notices(u64::MAX, 1).await,
            self.store.due_closures(u64::MAX, 1).await,
        ) else {
            return Some(self.retry_after);
        };
        let next = questions
            .first()
            .map(|next| next.notice.due_at_ms)
            .into_iter()
            .chain(closures.first().map(|next| next.notice.due_at_ms))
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
            if self.read_at(&head) != Some((head.latest_seq, head.members)) {
                round.inserted += self.record(&head.project).await?;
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
                return Ok(());
            }
            for notice in due {
                self.deliver_closure(notice, round).await?;
            }
        }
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

    /// Returns the owner's access to `project`, which every project has a
    /// member for.
    fn access(project: &ProjectId) -> ProjectAccess {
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
        let now_ms = self.clock.now_ms();
        let staleness = Staleness {
            now_ms,
            stale_after_ms: self.stale_after_ms,
        };
        let overview = self.store.overview(&access, 0, 0, staleness).await?;
        let members = self.store.members(&access, now_ms).await?;

        Ok((overview, members))
    }

    /// Records a notice for each low gate of `project` and returns how many
    /// were new.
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
        let now_ms = self.clock.now_ms();
        let Some(asked) = still else {
            self.store
                .finish_notice(&access, due.notice.key, NoticeEnding::Obsolete, now_ms)
                .await?;
            round.obsolete += 1;

            return Ok(());
        };
        let Ok(outcome) = self.notifier.send(&asked.notice).await else {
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
        let now_ms = self.clock.now_ms();
        let staleness = Staleness {
            now_ms,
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
                .finish_closure(&access, due.notice.key, NoticeEnding::Obsolete, now_ms)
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
        let Ok(outcome) = self.notifier.send_milestone_closed(&notice).await else {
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
}

/// Returns when the failed attempt number `attempts` of a notice is tried
/// again, after `now_ms`, or `None` when it was the last attempt.
fn retry_at(attempts: u64, now_ms: u64) -> Option<u64> {
    (attempts < MAX_ATTEMPTS).then(|| now_ms + (BACKOFF_START_MS << (attempts - 1)))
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
