//! The review scheduler: one background task that files a review when a
//! lens's schedule is due. It reads the schedules that came due, builds the
//! brief of each from what the project did since the lens's last review, and
//! files the task in one atomic store call, which also moves the schedule's
//! next review on. It runs at start and whenever the next review is due, and
//! sleeps until then; it never runs on a write's path, and a restart after a
//! long stop files one review, never a backlog. A member's request for an
//! early review reads the same delta through [`brief`].

use std::sync::Arc;
use std::time::Duration;

use ag_sync_types::review::Lens;

use crate::clock::Clock;
use crate::domain::project::ProjectAccess;
use crate::domain::refusal::SyncError;
use crate::domain::review::{Due, Outcome, Request, Requester};
use crate::domain::review_brief::{self, CLOSED_READ, EVENTS_READ, Input};
use crate::domain::task::Staleness;
use crate::service::SyncService;
use crate::store::Store;

/// How many due schedules one read takes.
const PAGE: usize = 32;

/// The shortest sleep before a review that is already due, so a schedule that
/// stays due cannot spin the task.
const MIN_PAUSE: Duration = Duration::from_secs(1);

/// The longest sleep: a schedule that another process sets, such as an
/// operator's command, cannot wake this task, so it looks again after this.
const MAX_PAUSE: Duration = Duration::from_secs(600);

/// What one round did, which it logs: counts only, never a title, a brief,
/// or a project's name.
#[derive(Debug, Default, Eq, PartialEq)]
pub struct Round {
    /// Schedules of the board lens, which Sync computes without a task.
    pub computed: u64,
    /// Review tasks it filed.
    pub filed: u64,
    /// Schedules whose home milestone is closed, so no task was filed.
    pub home_closed: u64,
    /// Whether the store failed, which ends the round.
    pub interrupted: bool,
    /// Schedules that filed nothing because their lens had a review open, or
    /// because another change left them not due by the time they were handled.
    pub open: u64,
}

/// Files the reviews that are due.
pub struct Worker {
    clock: Arc<dyn Clock>,
    /// How long a round that the store interrupted waits before it runs
    /// again.
    retry_after: Duration,
    /// Reads how the board reads, which the board lens records.
    service: Arc<SyncService>,
    store: Arc<dyn Store>,
}

impl Worker {
    /// Returns a worker that files the due reviews of `store`, reading time
    /// from `clock` and the board's health from `service`, and runs again
    /// `retry_after` after a round the store interrupted.
    pub fn new(
        (store, clock, service): (Arc<dyn Store>, Arc<dyn Clock>, Arc<SyncService>),
        retry_after: Duration,
    ) -> Self {
        Self {
            clock,
            retry_after,
            service,
            store,
        }
    }

    /// Runs a round at once, then one whenever the next review is due, or
    /// `retry_after` after an interrupted round, until the task is aborted.
    pub async fn run(self) {
        loop {
            let round = self.round().await;
            tokio::time::sleep(self.pause(&round).await).await;
        }
    }

    /// Returns how long to sleep before the next round: until the next
    /// schedule is due, at least [`MIN_PAUSE`] and at most [`MAX_PAUSE`].
    async fn pause(&self, round: &Round) -> Duration {
        if round.interrupted {
            return self.retry_after;
        }
        let Ok(next) = self.store.due_reviews(u64::MAX, 1).await else {
            return self.retry_after;
        };
        let Some(due_at_ms) = next
            .first()
            .map(|next| next.schedule.next_due_at_ms.unwrap_or_default())
        else {
            return MAX_PAUSE;
        };

        Duration::from_millis(due_at_ms.saturating_sub(self.clock.now_ms()))
            .clamp(MIN_PAUSE, MAX_PAUSE)
    }

    /// Files every review that is due at the time the round starts, and logs
    /// the counts when it did anything.
    pub async fn round(&self) -> Round {
        let mut round = Round::default();
        round.interrupted = self.work(&mut round).await.is_err();
        if round != Round::default() {
            tracing::info!(?round, "review schedule round ended");
        }

        round
    }

    /// Files each due schedule, a page at a time: each filing moves its
    /// schedule's next review on, so a page of schedules that were filed
    /// never comes again.
    ///
    /// # Errors
    ///
    /// Returns the store's failure, which ends the round.
    async fn work(&self, round: &mut Round) -> Result<(), SyncError> {
        let now_ms = self.clock.now_ms();
        loop {
            let due = self.store.due_reviews(now_ms, PAGE).await?;
            if due.is_empty() {
                return Ok(());
            }
            for review in due {
                let access = ProjectAccess {
                    member: review.project.owner,
                    project: review.project.clone(),
                };
                let request = self.request(&access, &review).await?;
                let outcome = self
                    .store
                    .file_due_review(&access, review.schedule.lens, &request, now_ms)
                    .await?;
                match outcome {
                    Outcome::Computed => round.computed += 1,
                    Outcome::Filed(_) => round.filed += 1,
                    Outcome::HomeClosed => round.home_closed += 1,
                    Outcome::NotDue | Outcome::OpenReview => round.open += 1,
                }
            }
        }
    }

    /// Returns what the filing of `due` carries: the delta since the lens's
    /// last review, read from the project, and the point it counts from. The
    /// board lens files no task: it carries how the board reads now, which
    /// the store records.
    ///
    /// # Errors
    ///
    /// Returns the store's failure.
    async fn request(&self, access: &ProjectAccess, due: &Due) -> Result<Request, SyncError> {
        if due.schedule.lens == Lens::Board {
            return Ok(Request {
                board: Some(self.service.board_health(access).await?),
                brief: String::new(),
                since_ms: 0,
                since_seq: 0,
            });
        }
        brief(&*self.store, self.clock.now_ms(), access, (due, None)).await
    }
}

/// Returns what filing a review of `due`'s lens carries: the delta since the
/// lens's last review, read from the project `access` names at `now_ms`, and
/// the point it counts from. `asked` names the member who asked for the
/// review before its time, if one did.
///
/// # Errors
///
/// Returns the store's failure.
pub(crate) async fn brief(
    store: &dyn Store,
    now_ms: u64,
    access: &ProjectAccess,
    (due, asked): (&Due, Option<&Requester>),
) -> Result<Request, SyncError> {
    let since_seq = due.last.map_or(0, |last| last.seq);
    let since_ms = due.last.map_or(0, |last| last.at_ms);
    let staleness = Staleness {
        now_ms,
        stale_after_ms: 0,
    };
    let changes = store.changes(access, since_seq, EVENTS_READ).await?;
    let overview = store.overview(access, CLOSED_READ, 0, staleness).await?;
    let milestones: Vec<(u64, String)> = overview
        .milestones
        .iter()
        .map(|entry| (entry.milestone.number, entry.milestone.title.clone()))
        .collect();
    let commits = store
        .review_records(access, due.schedule.lens, 1)
        .await?
        .pop()
        .map_or_else(Vec::new, |latest| latest.commits);
    let earlier = store
        .review_standing(access)
        .await?
        .into_iter()
        .find(|standing| standing.lens == due.schedule.lens)
        .map_or_else(Vec::new, |standing| standing.open);
    let brief = review_brief::brief(&Input {
        asked,
        closed: &overview.closed,
        commits: &commits,
        earlier: &earlier,
        events: &changes.events,
        last: due.last,
        lens: due.schedule.lens,
        milestones: &milestones,
        on_dependency_change: due.schedule.on_dependency_change,
        open: &overview.open,
        scope: &due.schedule.scope,
    });

    Ok(Request {
        board: None,
        brief,
        since_seq,
        since_ms,
    })
}

#[cfg(test)]
#[path = "review_schedule_test.rs"]
mod tests;
