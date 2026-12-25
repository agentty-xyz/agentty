//! What the log says of each failed attempt to send a question,
//! milestone-closed, or quiet-claims notice.

use std::sync::Arc;

use super::{
    DELAY_MS, MINUTE_MS, QUIET_MS, TestResult, file, filed_at, finish_the_last_task, hold,
    required, worker,
};
use crate::clock::Clock;
use crate::domain::notice::{ClosureKey, NoticeKey, StaleKey};
use crate::domain::quiet_notice;
use crate::notifier::NotifyFailure;
use crate::notifier::test_support::{RecordingNotifier, Warnings, failure_lines};
use crate::question_notices::MAX_ATTEMPTS;
use crate::service::test_support::{Harness, octocat};

/// Runs a round of a worker whose calls all fail with `failure`, then one
/// after each backoff, and returns the warnings they logged.
async fn warnings_of(harness: &Harness, failure: NotifyFailure) -> Vec<String> {
    let notifier = Arc::new(RecordingNotifier::answering(
        (0..MAX_ATTEMPTS).map(|_| Err(failure)).collect(),
    ));
    let worker = worker(harness, &notifier);
    let warnings = Warnings::capture();
    worker.round().await;
    harness.clock.advance(DELAY_MS);
    for backoff_ms in [0, MINUTE_MS, 2 * MINUTE_MS, 4 * MINUTE_MS, 8 * MINUTE_MS] {
        harness.clock.advance(backoff_ms);
        worker.round().await;
    }

    warnings.lines()
}

#[tokio::test]
async fn each_failed_attempt_of_a_question_notice_is_logged() -> TestResult {
    // Arrange
    let harness = Harness::new().await?;
    file(&harness, "Pick model", Some(required("Which model?"))).await?;
    let key = NoticeKey {
        set_at_ms: filed_at(&harness),
        task: 1,
    };

    // Act
    let warnings = warnings_of(&harness, NotifyFailure::Status(503)).await;

    // Assert: the whole lines, so they hold no title, question, or account.
    let notice_id = key.id(&harness.project.project.key);
    assert_eq!(
        warnings,
        failure_lines("question", &notice_id, "the delivery answered 503")
    );

    Ok(())
}

#[tokio::test]
async fn each_failed_attempt_of_a_milestone_closed_notice_is_logged() -> TestResult {
    // Arrange
    let harness = Harness::new().await?;
    let key = ClosureKey {
        closed_at_ms: finish_the_last_task(&harness, "Pick model").await?,
        milestone: 1,
    };

    // Act
    let warnings = warnings_of(&harness, NotifyFailure::BadAnswer).await;

    // Assert
    let notice_id = key.id(&harness.project.project.key);
    assert_eq!(
        warnings,
        failure_lines(
            "milestone_closed",
            &notice_id,
            "the delivery's answer is not an outcome"
        )
    );

    Ok(())
}

#[tokio::test]
async fn each_failed_attempt_of_a_quiet_claims_notice_is_logged() -> TestResult {
    // Arrange
    let harness = Harness::new().await?;
    let (task, _) = hold(&harness, "Pick model", &octocat()).await?;
    let key = StaleKey {
        quiet_since_ms: harness.clock.now_ms(),
        reminder: false,
        task,
    };
    harness.clock.advance(QUIET_MS);

    // Act
    let warnings = warnings_of(&harness, NotifyFailure::TimedOut).await;

    // Assert
    let notice_id = quiet_notice::id(octocat().github_id, &harness.project.project, key);
    assert_eq!(
        warnings,
        failure_lines(
            "quiet_claims",
            &notice_id,
            "the delivery did not answer in time"
        )
    );

    Ok(())
}
