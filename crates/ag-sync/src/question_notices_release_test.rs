//! The date before which each quiet claim is not released, in the notice that
//! lists it.

use std::sync::Arc;

use ag_sync_types::limit::{CLAIM_RELEASE_MS, CLAIM_WARNING_MS, CLAIM_WARNING_NOTICE_MS};

use super::{QUIET_MS, TestResult, hold, worker};
use crate::clock::Clock;
use crate::domain::claim::{ClaimRelease, ReleaseStep};
use crate::domain::task::Staleness;
use crate::notifier::test_support::RecordingNotifier;
use crate::service::test_support::{Harness, STALE_AFTER_MS, octocat};
use crate::store::Store;

/// One hour, in milliseconds.
const HOUR_MS: u64 = 60 * 60 * 1_000;

/// Has a claim told of three days after it was taken, or as late after that as
/// `late_ms` says, through a worker that releases claims as `claim_release`
/// says, and returns its task and the date the notice names.
async fn date(
    harness: &Harness,
    claim_release: ClaimRelease,
    late_ms: u64,
) -> TestResult<(u64, Option<u64>)> {
    let notifier = Arc::new(RecordingNotifier::default());
    let worker = worker(harness, &notifier).with_claim_release(claim_release);
    let (task, _) = hold(harness, "Pick model", &octocat()).await?;
    harness.clock.advance(QUIET_MS + late_ms);
    if claim_release == ClaimRelease::On {
        assert_eq!(advance(harness, task).await?, Some(ReleaseStep::Warn));
    }
    worker.round().await;
    let notices = notifier.quiet_claims();
    assert_eq!(notices.len(), 1);

    Ok((task, notices[0].claims[0].release_not_before_ms))
}

/// Takes the next step to the release of the claim of `task` that is due now.
async fn advance(harness: &Harness, task: u64) -> TestResult<Option<ReleaseStep>> {
    let staleness = Staleness {
        now_ms: harness.clock.now_ms(),
        stale_after_ms: STALE_AFTER_MS,
    };

    harness
        .store
        .advance_claim_release(&harness.project, task, staleness)
        .await
}

#[tokio::test]
async fn a_notice_names_the_date_its_claim_is_released_and_never_a_later_one() -> TestResult {
    for late_ms in [0, 3 * CLAIM_WARNING_MS + HOUR_MS] {
        // Arrange
        let harness = Harness::new().await?;
        let claimed_at_ms = harness.clock.now_ms();

        // Act
        let (task, named) = date(&harness, ClaimRelease::On, late_ms).await?;
        let told_at_ms = harness.clock.now_ms();
        let date_ms = named.expect("a date");
        harness.clock.advance(date_ms - told_at_ms - 1);
        let early = advance(&harness, task).await?;
        harness.clock.advance(1);
        let released = advance(&harness, task).await?;

        // Assert
        assert_eq!(
            date_ms,
            (claimed_at_ms + CLAIM_RELEASE_MS).max(told_at_ms + CLAIM_WARNING_NOTICE_MS)
        );
        assert_eq!(early, None);
        assert_eq!(released, Some(ReleaseStep::Release));
    }

    Ok(())
}

#[tokio::test]
async fn a_notice_names_no_date_when_no_claim_is_released() -> TestResult {
    // Arrange
    let harness = Harness::new().await?;

    // Act
    let (_, named) = date(&harness, ClaimRelease::Off, 0).await?;

    // Assert
    assert_eq!(named, None);

    Ok(())
}
