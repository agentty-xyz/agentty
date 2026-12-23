//! What the log says of each failed attempt to send a wait notice.

use std::sync::Arc;

use super::{HOUR_MS, MINUTE_MS, TestResult, block, harness, on_hubot, worker};
use crate::domain::notice::WaitKey;
use crate::notifier::NotifyFailure;
use crate::notifier::test_support::{RecordingNotifier, Warnings, failure_lines};
use crate::question_notices::MAX_ATTEMPTS;
use crate::service::test_support::STRANGER;

#[tokio::test]
async fn each_failed_attempt_of_a_wait_notice_is_logged() -> TestResult {
    // Arrange
    let harness = harness(1).await?;
    let notifier = Arc::new(RecordingNotifier::answering(
        (0..MAX_ATTEMPTS)
            .map(|_| Err(NotifyFailure::Unreachable))
            .collect(),
    ));
    let worker = worker(&harness, &notifier);
    let key = WaitKey {
        check_at_ms: block(&harness, 1, on_hubot()).await?,
        recipient_github_id: STRANGER,
        task: 1,
    };
    let warnings = Warnings::capture();

    // Act
    for wait_ms in [
        HOUR_MS,
        MINUTE_MS,
        2 * MINUTE_MS,
        4 * MINUTE_MS,
        8 * MINUTE_MS,
    ] {
        harness.clock.advance(wait_ms);
        worker.round().await;
    }

    // Assert: the whole lines, so they hold no title, reason, or account.
    let notice_id = key.id(&harness.project.project.key);
    assert_eq!(
        warnings.lines(),
        failure_lines("wait", &notice_id, "the delivery could not be reached")
    );

    Ok(())
}
