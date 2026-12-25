//! The wait worker releasing claims, over the in-memory store and a clock the
//! suites move.

use std::sync::Arc;
use std::time::Duration;

use ag_sync_types::block::Request;
use ag_sync_types::limit::{CLAIM_RELEASE_MS, CLAIM_WARNING_MS};
use ag_sync_types::model::Wait;
use tokio::sync::Notify;

use super::{MAX_PAUSE, PAGE, Round, Worker};
use crate::clock::Clock;
use crate::domain::claim::{ClaimRelease, ClaimRequest};
use crate::domain::refusal::SyncError;
use crate::domain::secret::SecretHash;
use crate::domain::task::Staleness;
use crate::service::test_support::{Harness, STALE_AFTER_MS, octocat};
use crate::store::Store;
use crate::store::contract::support_test::create_tasks;

/// Result type of the suite.
type TestResult<Value = ()> = Result<Value, SyncError>;

/// How long after it was taken a claim turns stale.
const STALE_MS: u64 = STALE_AFTER_MS + 1;

/// Returns a harness whose project has `count` tasks, each held by `octocat`.
async fn holding(count: usize) -> TestResult<Harness> {
    let harness = Harness::new().await?;
    let titles: Vec<String> = (1..=count).map(|number| format!("Task {number}")).collect();
    let titles: Vec<&str> = titles.iter().map(String::as_str).collect();
    create_tasks(&*harness.store, &titles).await?;
    for (number, title) in (1..).zip(titles) {
        let staleness = Staleness {
            now_ms: harness.clock.now_ms(),
            stale_after_ms: STALE_AFTER_MS,
        };
        let request = ClaimRequest::new(octocat(), SecretHash::of(title), None, staleness, false)?;
        harness
            .store
            .claim_task(&harness.project, number, request)
            .await?;
    }

    Ok(harness)
}

/// Returns the worker over `harness`'s store, without a notifier and with the
/// release of claims as it is by default.
fn worker(harness: &Harness) -> Worker {
    Worker::new(
        (
            Arc::clone(&harness.store) as Arc<dyn Store>,
            Arc::new(harness.clock.clone()),
        ),
        None,
        Arc::new(Notify::new()),
        Duration::from_secs(7),
    )
}

/// Returns the worker [`worker`] returns, releasing claims.
fn releasing(harness: &Harness) -> Worker {
    worker(harness).with_claim_release(ClaimRelease::On, STALE_AFTER_MS)
}

#[tokio::test]
async fn a_claim_is_warned_of_then_released_each_in_the_round_it_is_due() -> TestResult {
    // Arrange
    let harness = holding(1).await?;
    let worker = releasing(&harness);
    let claimed_at_ms = harness.clock.now_ms();
    let warned_at_ms = claimed_at_ms + STALE_MS + CLAIM_WARNING_MS;
    let released_at_ms = claimed_at_ms + CLAIM_RELEASE_MS;

    // Act
    let fresh = worker.round().await;
    harness.clock.advance(warned_at_ms - claimed_at_ms);
    let warned = worker.round().await;
    let pause = worker.pause(&warned);
    harness.clock.advance(released_at_ms - warned_at_ms - 1);
    let early = worker.round().await;
    harness.clock.advance(1);
    let released = worker.round().await;
    let after = worker.round().await;

    // Assert
    assert_eq!(
        fresh,
        Round {
            next_at_ms: Some(warned_at_ms),
            ..Round::default()
        }
    );
    assert_eq!(
        warned,
        Round {
            next_at_ms: Some(released_at_ms),
            warned: 1,
            ..Round::default()
        }
    );
    assert_eq!(pause, MAX_PAUSE, "another process may write meanwhile");
    assert_eq!(
        early,
        Round {
            next_at_ms: Some(released_at_ms),
            ..Round::default()
        }
    );
    assert_eq!(
        released,
        Round {
            released: 1,
            ..Round::default()
        }
    );
    assert_eq!(after, Round::default());
    let view = harness.store.task(&harness.project, 1, None).await?;
    assert_eq!(view.entry.hold, None);

    Ok(())
}

#[tokio::test]
async fn a_worker_that_was_not_told_to_release_claims_leaves_them_alone() -> TestResult {
    // Arrange
    let harness = holding(1).await?;
    let before = harness.store.task(&harness.project, 1, None).await?;
    let default = worker(&harness);
    let off = worker(&harness).with_claim_release(ClaimRelease::Off, STALE_AFTER_MS);

    // Act
    let mut rounds = Vec::new();
    for _ in 0..10 {
        harness.clock.advance(CLAIM_WARNING_MS);
        rounds.push(default.round().await);
        rounds.push(off.round().await);
    }

    // Assert
    assert!(
        rounds.iter().all(|round| *round == Round::default()),
        "{rounds:?}"
    );
    let after = harness.store.task(&harness.project, 1, None).await?;
    assert_eq!(after.entry, before.entry);
    assert_eq!(after.events, before.events);

    Ok(())
}

#[tokio::test]
async fn a_worker_that_was_away_warns_of_every_claim_before_it_releases_one() -> TestResult {
    // Arrange: more claims than a page takes, all long abandoned.
    let count = PAGE + 1;
    let harness = holding(count).await?;
    let worker = releasing(&harness);
    harness.clock.advance(30 * CLAIM_WARNING_MS);

    // Act
    let first = worker.round().await;
    harness.clock.advance(2 * CLAIM_WARNING_MS);
    let second = worker.round().await;

    // Assert
    let count = u64::try_from(count).unwrap_or_default();
    assert_eq!((first.warned, first.released), (count, 0));
    assert_eq!((second.warned, second.released), (0, count));

    Ok(())
}

#[tokio::test]
async fn a_block_that_ends_in_the_round_keeps_its_claim() -> TestResult {
    // Arrange: the claim is warned of, then its task waits for a date.
    let harness = holding(1).await?;
    let worker = releasing(&harness);
    harness.clock.advance(STALE_MS + CLAIM_WARNING_MS);
    let warned = worker.round().await;
    let request = Request::Block {
        check_at_ms: Some(harness.clock.now_ms() + CLAIM_RELEASE_MS),
        reason: "the embargo".to_owned(),
        wait: Wait::Date,
    };
    harness
        .store
        .set_task_blocked(
            &harness.project,
            1,
            request,
            &octocat(),
            None,
            harness.clock.now_ms(),
        )
        .await?;

    // Act
    harness.clock.advance(10 * CLAIM_WARNING_MS);
    let ended = worker.round().await;

    // Assert
    assert_eq!(warned.warned, 1);
    assert_eq!(
        ended,
        Round {
            next_at_ms: Some(harness.clock.now_ms() + STALE_MS + CLAIM_WARNING_MS),
            unblocked: 1,
            ..Round::default()
        }
    );

    Ok(())
}

#[tokio::test]
async fn a_released_claim_wakes_the_question_notifier_and_a_warning_does_not() -> TestResult {
    // Arrange
    let harness = holding(1).await?;
    let wake = Arc::new(Notify::new());
    let worker = releasing(&harness).with_notice_wake(Some(Arc::clone(&wake)));
    let woken = || tokio::time::timeout(Duration::from_millis(20), wake.notified());

    // Act
    harness.clock.advance(STALE_MS + CLAIM_WARNING_MS);
    worker.round().await;
    let after_a_warning = woken().await;
    harness
        .clock
        .advance(CLAIM_RELEASE_MS - STALE_MS - CLAIM_WARNING_MS);
    worker.round().await;
    let after_a_release = woken().await;

    // Assert
    assert!(after_a_warning.is_err());
    assert!(after_a_release.is_ok());

    Ok(())
}
