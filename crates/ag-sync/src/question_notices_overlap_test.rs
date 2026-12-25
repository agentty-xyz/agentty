//! The notice of quiet claims when a process stops during its call, and when
//! two processes on one database read the same claims.

use std::future::pending;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use ag_sync_types::limit::QUIET_CLAIM_NOTICE_INTERVAL_MS;
use async_trait::async_trait;
use tokio::sync::Notify;

use super::{DELAY_MS, MINUTE_MS, QUIET_MS, TestResult, admit_hubot, hold, stored_stale, worker};
use crate::clock::Clock;
use crate::domain::notice::NoticeStatus;
use crate::notice::{MilestoneClosedNotice, NoticeOutcome, QuestionNotice, QuietClaimsNotice};
use crate::notifier::test_support::RecordingNotifier;
use crate::notifier::{Notifier, NotifyFailure};
use crate::question_notices::{Round, Worker};
use crate::service::test_support::{Harness, STALE_AFTER_MS, STRANGER, hubot, octocat};
use crate::store::Store;

/// Returns the holder and the tasks of each notice sent through `notifier`.
fn told(notifier: &RecordingNotifier) -> Vec<(u64, Vec<u64>)> {
    notifier
        .quiet_claims()
        .into_iter()
        .map(|notice| {
            let tasks = notice.claims.iter().map(|claim| claim.task.number);

            (notice.holder_github_id, tasks.collect())
        })
        .collect()
}

/// A notifier that, during its first call about quiet claims, runs a round of
/// another process, or, without one, never answers.
struct InterruptedNotifier {
    listed: RecordingNotifier,
    other: Mutex<Option<Worker>>,
    reached: Notify,
}

impl InterruptedNotifier {
    /// Returns a notifier that `other` interrupts.
    fn new(other: Option<Worker>) -> Arc<Self> {
        Arc::new(Self {
            listed: RecordingNotifier::default(),
            other: Mutex::new(other),
            reached: Notify::new(),
        })
    }

    /// Returns a worker of `harness` that sends through this notifier.
    fn worker(self: &Arc<Self>, harness: &Harness) -> Worker {
        Worker::new(
            (
                Arc::clone(&harness.store) as Arc<dyn Store>,
                Arc::new(harness.clock.clone()),
                Arc::clone(self) as Arc<dyn Notifier>,
            ),
            (DELAY_MS, STALE_AFTER_MS),
            Arc::new(Notify::new()),
            Duration::from_secs(60),
        )
    }
}

#[async_trait]
impl Notifier for InterruptedNotifier {
    async fn send(&self, notice: &QuestionNotice) -> Result<NoticeOutcome, NotifyFailure> {
        self.listed.send(notice).await
    }

    async fn send_milestone_closed(
        &self,
        notice: &MilestoneClosedNotice,
    ) -> Result<NoticeOutcome, NotifyFailure> {
        self.listed.send_milestone_closed(notice).await
    }

    async fn send_quiet_claims(
        &self,
        notice: &QuietClaimsNotice,
    ) -> Result<NoticeOutcome, NotifyFailure> {
        let answer = self.listed.send_quiet_claims(notice).await;
        self.reached.notify_one();
        let other = self
            .other
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take();
        match other {
            Some(other) => {
                other.round().await;
            }
            None => pending().await,
        }

        answer
    }
}

#[tokio::test]
async fn a_claim_that_comes_due_after_a_crash_does_not_join_the_notice_that_went_out() -> TestResult
{
    // Arrange: the process stops after the delivery took the notice and before
    // its answer is recorded.
    let harness = Harness::new().await?;
    let quiet_since_ms = harness.clock.now_ms();
    let (first, _) = hold(&harness, "Pick model", &octocat()).await?;
    harness.clock.advance(MINUTE_MS / 2);
    let (second, _) = hold(&harness, "Build oven", &octocat()).await?;
    harness.clock.advance(QUIET_MS - MINUTE_MS / 2);
    let stopped = InterruptedNotifier::new(None);
    let crashing = stopped.worker(&harness);
    let running = tokio::spawn(async move { crashing.round().await });
    stopped.reached.notified().await;
    running.abort();
    let cancelled = running.await.is_err();
    let notifier = Arc::new(RecordingNotifier::default());
    let restarted = worker(&harness, &notifier);

    // Act
    harness.clock.advance(MINUTE_MS / 2);
    let second_due = restarted.round().await;
    harness.clock.advance(MINUTE_MS / 2);
    let tried_again = restarted.round().await;
    harness.clock.advance(QUIET_CLAIM_NOTICE_INTERVAL_MS);
    let next_day = restarted.round().await;

    // Assert
    assert!(cancelled);
    assert_eq!((second_due.sent, second_due.deferred), (0, 1));
    assert_eq!((tried_again.sent, next_day.sent), (1, 1));
    let octocat = octocat().github_id;
    assert_eq!(told(&stopped.listed), [(octocat, vec![first])]);
    assert_eq!(
        told(&notifier),
        [(octocat, vec![first]), (octocat, vec![second])]
    );
    assert_eq!(
        stopped.listed.quiet_claims()[0].notice_id,
        notifier.quiet_claims()[0].notice_id,
        "the delivery sends nothing twice"
    );
    assert_eq!(
        stored_stale(&harness, first, quiet_since_ms, false)
            .await?
            .map(|notice| (notice.status, notice.attempts)),
        Some((NoticeStatus::Sent, 2))
    );

    Ok(())
}

#[tokio::test]
async fn of_two_processes_that_read_the_same_claims_one_makes_the_call() -> TestResult {
    // Arrange: while the first process tells hubot, who has the lower
    // identifier, the second one reads the claims of both accounts, and its
    // call about octocat's fails.
    let harness = Harness::new().await?;
    admit_hubot(&harness).await?;
    let (hubots, _) = hold(&harness, "Build oven", &hubot()).await?;
    let (own, _) = hold(&harness, "Pick model", &octocat()).await?;
    let failing = Arc::new(RecordingNotifier::answering(vec![Err(
        NotifyFailure::TimedOut,
    )]));
    let notifier = InterruptedNotifier::new(Some(worker(&harness, &failing)));
    let first = notifier.worker(&harness);
    harness.clock.advance(QUIET_MS);

    // Act
    let round = first.round().await;

    // Assert
    assert_eq!(
        round,
        Round {
            inserted: 2,
            sent: 1,
            ..Round::default()
        }
    );
    assert_eq!(told(&notifier.listed), [(STRANGER, vec![hubots])]);
    assert_eq!(
        told(&failing),
        [(octocat().github_id, vec![own])],
        "each account is told by one of them"
    );

    Ok(())
}
