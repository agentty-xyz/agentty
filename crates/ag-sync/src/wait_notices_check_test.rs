//! The wait worker filing the closing checks that milestones miss, over the
//! in-memory store and a clock the suites move.

use std::sync::Arc;
use std::time::Duration;

use ag_sync_types::limit::CLOSING_CHECK_QUIET_MS;
use ag_sync_types::model::MilestoneStatus;
use tokio::sync::Notify;

use super::{MAX_PAUSE, Round, Worker};
use crate::clock::Clock;
use crate::domain::claim::ClaimRequest;
use crate::domain::milestone::{MilestoneDraft, MilestoneEdit};
use crate::domain::refusal::SyncError;
use crate::domain::secret::SecretHash;
use crate::domain::task::{Finish, Staleness};
use crate::service::test_support::{Harness, STALE_AFTER_MS, octocat};
use crate::store::contract::support_test::create_tasks;
use crate::store::{NewMilestone, Store};

/// Result type of the suite.
type TestResult<Value = ()> = Result<Value, SyncError>;

/// Returns a harness whose milestone 1 has a criterion, the done task 1, and
/// no open task, since task 2 moved to milestone 2.
async fn emptied() -> TestResult<Harness> {
    let harness = Harness::new().await?;
    let (store, project) = (&harness.store, &harness.project);
    let now_ms = harness.clock.now_ms();
    let edit = MilestoneEdit {
        acceptance_criteria: Some(vec!["It ships".to_owned()]),
        goal: None,
        title: None,
    };
    store
        .edit_milestone(project, 1, edit, &octocat(), now_ms)
        .await?;
    let next = NewMilestone {
        at_ms: now_ms,
        creator: octocat(),
        depends_on: Vec::new(),
        draft: MilestoneDraft::new("Next", "What follows")?,
        placement: None,
    };
    store.create_milestone(project, next).await?;
    create_tasks(&**store, &["Ship it", "Follow it up"]).await?;
    let staleness = Staleness {
        now_ms,
        stale_after_ms: STALE_AFTER_MS,
    };
    let claim = ClaimRequest::new(octocat(), SecretHash::of("clm"), None, staleness, false)?;
    store.claim_task(project, 1, claim).await?;
    store
        .finish_task(
            project,
            1,
            SecretHash::of("clm"),
            &octocat(),
            Finish::new("Done", None)?,
            now_ms,
        )
        .await?;
    store
        .set_task_milestone(project, 2, 2, &octocat(), now_ms)
        .await?;

    Ok(harness)
}

/// Returns a worker over `harness`'s store, without a notifier, that wakes
/// the question notifier through `notice_wake`.
fn worker(harness: &Harness, notice_wake: Arc<Notify>) -> Worker {
    Worker::new(
        (
            Arc::clone(&harness.store) as Arc<dyn Store>,
            Arc::new(harness.clock.clone()),
        ),
        None,
        Arc::new(Notify::new()),
        Duration::from_secs(7),
    )
    .with_notice_wake(Some(notice_wake))
}

#[tokio::test]
async fn a_missed_check_is_filed_once_in_the_round_it_is_due_and_closes_nothing() -> TestResult {
    // Arrange
    let harness = emptied().await?;
    let notice_wake = Arc::new(Notify::new());
    let worker = worker(&harness, Arc::clone(&notice_wake));
    let due_at_ms = harness.clock.now_ms() + CLOSING_CHECK_QUIET_MS;
    let waiting = Round {
        next_at_ms: Some(due_at_ms),
        ..Round::default()
    };

    // Act
    let quiet = worker.round().await;
    let pause = worker.pause(&quiet);
    harness.clock.advance(CLOSING_CHECK_QUIET_MS - 1);
    let early = worker.round().await;
    harness.clock.advance(1);
    let filed = worker.round().await;
    let after = worker.round().await;

    // Assert
    assert_eq!((quiet, early), (waiting, waiting));
    assert_eq!(pause, MAX_PAUSE, "another process may write meanwhile");
    assert_eq!(
        filed,
        Round {
            checks: 1,
            ..Round::default()
        }
    );
    assert_eq!(after, Round::default());
    let woken = tokio::time::timeout(Duration::ZERO, notice_wake.notified()).await;
    assert!(woken.is_ok(), "the check may need an answer");
    let check = harness.store.task(&harness.project, 3, None).await?;
    assert_eq!(check.entry.task.acceptance_criteria, ["It ships"]);
    let milestones = harness.store.milestones(&harness.project).await?;
    assert!(
        milestones
            .iter()
            .all(|milestone| milestone.status == MilestoneStatus::Open),
        "the sweep closes nothing"
    );

    Ok(())
}
