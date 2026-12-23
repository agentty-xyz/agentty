//! The date before which a stale claim is not released, in its notices.

use std::sync::Arc;

use ag_sync_types::limit::{CLAIM_RELEASE_MS, CLAIM_WARNING_MS, STALE_CLAIM_REMINDER_MS};

use super::{QUIET_MS, TestResult, hold, worker};
use crate::clock::Clock;
use crate::domain::claim::{ClaimRelease, ReleaseStep};
use crate::domain::task::Staleness;
use crate::notifier::test_support::RecordingNotifier;
use crate::service::test_support::{Harness, STALE_AFTER_MS, octocat};
use crate::store::Store;

/// Sends the notice and the reminder of a claim taken now, through a worker
/// that releases claims as `claim_release` says, with a warning an hour late
/// between the two, and returns the date each names.
async fn dates(harness: &Harness, claim_release: ClaimRelease) -> TestResult<Vec<Option<u64>>> {
    let notifier = Arc::new(RecordingNotifier::default());
    let worker = worker(harness, &notifier).with_claim_release(claim_release);
    let (task, _) = hold(harness, "Pick model", &octocat()).await?;
    harness.clock.advance(QUIET_MS);
    worker.round().await;
    harness.clock.advance(STALE_CLAIM_REMINDER_MS + HOUR_MS);
    let staleness = Staleness {
        now_ms: harness.clock.now_ms(),
        stale_after_ms: STALE_AFTER_MS,
    };
    let step = harness
        .store
        .advance_claim_release(&harness.project, task, staleness)
        .await?;
    assert_eq!(step, Some(ReleaseStep::Warn));
    harness.clock.advance(HOUR_MS);
    worker.round().await;

    Ok(notifier
        .stale_claims()
        .into_iter()
        .map(|notice| notice.release_not_before_ms)
        .collect())
}

/// One hour, in milliseconds.
const HOUR_MS: u64 = 60 * 60 * 1_000;

#[tokio::test]
async fn both_notices_name_the_date_before_which_the_claim_is_not_released() -> TestResult {
    // Arrange
    let harness = Harness::new().await?;
    let stale_at_ms = harness.clock.now_ms() + QUIET_MS;

    // Act
    let dates = dates(&harness, ClaimRelease::On).await?;

    // Assert
    let on_time_ms = stale_at_ms + CLAIM_RELEASE_MS;
    assert_eq!(dates, [Some(on_time_ms), Some(on_time_ms + HOUR_MS)]);
    assert_eq!(CLAIM_WARNING_MS, STALE_CLAIM_REMINDER_MS);

    Ok(())
}

#[tokio::test]
async fn a_notice_names_no_date_when_no_claim_is_released() -> TestResult {
    // Arrange
    let harness = Harness::new().await?;

    // Act
    let dates = dates(&harness, ClaimRelease::Off).await?;

    // Assert
    assert_eq!(dates, [None, None]);

    Ok(())
}
