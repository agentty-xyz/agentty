//! When a question, milestone-closed, or quiet-claims notice, or a digest of
//! decisions, changed: once the delivery answered, so that the notices of every
//! worker compare in time.

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use async_trait::async_trait;
use tokio::sync::Notify;

use super::digest::{DAY_MS, decided_task, digests_of};
use super::{
    DELAY_MS, QUIET_MS, TestResult, file, filed_at, finish_the_last_task, hold, required, stored,
    stored_closure, stored_stale,
};
use crate::clock::Clock;
use crate::clock::test_support::ManualClock;
use crate::notice::{
    DecisionDigestNotice, MilestoneClosedNotice, NoticeOutcome, QuestionNotice, QuietClaimsNotice,
};
use crate::notifier::{Notifier, NotifyFailure};
use crate::question_notices::Worker;
use crate::service::test_support::{Harness, STALE_AFTER_MS, octocat};
use crate::store::Store;

/// How long each call takes.
const CALL_MS: u64 = 5_000;

/// What the slow delivery answers: one that ends the notice, and one that
/// leaves it for another attempt.
const ANSWERS: [Result<NoticeOutcome, NotifyFailure>; 2] =
    [Ok(NoticeOutcome::Sent), Err(NotifyFailure::TimedOut)];

/// A notifier whose calls take [`CALL_MS`] each, and which remembers when it
/// answered last.
struct SlowNotifier {
    answer: Result<NoticeOutcome, NotifyFailure>,
    answered_at_ms: AtomicU64,
    clock: ManualClock,
}

impl SlowNotifier {
    /// Lets the call take its time, and returns the answer.
    fn answer(&self) -> Result<NoticeOutcome, NotifyFailure> {
        self.clock.advance(CALL_MS);
        self.answered_at_ms
            .store(self.clock.now_ms(), Ordering::SeqCst);

        self.answer
    }
}

#[async_trait]
impl Notifier for SlowNotifier {
    async fn send(&self, _notice: &QuestionNotice) -> Result<NoticeOutcome, NotifyFailure> {
        self.answer()
    }

    async fn send_milestone_closed(
        &self,
        _notice: &MilestoneClosedNotice,
    ) -> Result<NoticeOutcome, NotifyFailure> {
        self.answer()
    }

    async fn send_quiet_claims(
        &self,
        _notice: &QuietClaimsNotice,
    ) -> Result<NoticeOutcome, NotifyFailure> {
        self.answer()
    }

    async fn send_decision_digest(
        &self,
        _notice: &DecisionDigestNotice,
    ) -> Result<NoticeOutcome, NotifyFailure> {
        self.answer()
    }
}

/// Runs the rounds that record and send the notice that is pending in
/// `harness`, and returns when the delivery answered `answer` last.
async fn answered_at(harness: &Harness, answer: Result<NoticeOutcome, NotifyFailure>) -> u64 {
    let notifier = Arc::new(SlowNotifier {
        answer,
        answered_at_ms: AtomicU64::new(0),
        clock: harness.clock.clone(),
    });
    let worker = Worker::new(
        (
            Arc::clone(&harness.store) as Arc<dyn Store>,
            Arc::new(harness.clock.clone()),
            Arc::clone(&notifier) as Arc<dyn Notifier>,
        ),
        (DELAY_MS, STALE_AFTER_MS),
        Arc::new(Notify::new()),
        Duration::from_secs(60),
    );
    worker.round().await;
    harness.clock.advance(DELAY_MS);
    worker.round().await;

    notifier.answered_at_ms.load(Ordering::SeqCst)
}

#[tokio::test]
async fn a_question_notice_changes_when_the_delivery_answered() -> TestResult {
    for answer in ANSWERS {
        // Arrange
        let harness = Harness::new().await?;
        file(&harness, "Pick model", Some(required("Which model?"))).await?;
        let set_at_ms = filed_at(&harness);

        // Act
        let answered_at_ms = answered_at(&harness, answer).await;

        // Assert
        let notice = stored(&harness, 1, set_at_ms).await?;
        assert_eq!(
            notice.map(|notice| notice.updated_at_ms),
            Some(answered_at_ms),
            "{answer:?}"
        );
    }

    Ok(())
}

#[tokio::test]
async fn a_milestone_closed_notice_changes_when_the_delivery_answered() -> TestResult {
    for answer in ANSWERS {
        // Arrange
        let harness = Harness::new().await?;
        let closed_at_ms = finish_the_last_task(&harness, "Pick model").await?;

        // Act
        let answered_at_ms = answered_at(&harness, answer).await;

        // Assert
        let notice = stored_closure(&harness, closed_at_ms).await?;
        assert_eq!(
            notice.map(|notice| notice.updated_at_ms),
            Some(answered_at_ms),
            "{answer:?}"
        );
    }

    Ok(())
}

#[tokio::test]
async fn a_quiet_claims_notice_changes_when_the_delivery_answered() -> TestResult {
    for answer in ANSWERS {
        // Arrange
        let harness = Harness::new().await?;
        let (task, _) = hold(&harness, "Pick model", &octocat()).await?;
        let quiet_since_ms = harness.clock.now_ms();
        harness.clock.advance(QUIET_MS);

        // Act
        let answered_at_ms = answered_at(&harness, answer).await;

        // Assert
        let notice = stored_stale(&harness, task, quiet_since_ms, false).await?;
        assert_eq!(
            notice.map(|notice| notice.updated_at_ms),
            Some(answered_at_ms),
            "{answer:?}"
        );
    }

    Ok(())
}

#[tokio::test]
async fn a_decision_digest_changes_when_the_delivery_answered() -> TestResult {
    for answer in ANSWERS {
        // Arrange
        let harness = Harness::new().await?;
        decided_task(&harness, "Pick a store").await?;
        harness.clock.advance(DAY_MS - DELAY_MS);

        // Act
        let answered_at_ms = answered_at(&harness, answer).await;

        // Assert
        let digests = digests_of(&harness).await?;
        assert_eq!(digests.len(), 1);
        assert_eq!(digests[0].updated_at_ms, answered_at_ms, "{answer:?}");
    }

    Ok(())
}
