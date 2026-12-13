//! The planning worker over the in-memory store, a scripted planner, and a
//! clock the suites move.

use std::sync::Arc;
use std::time::Duration;

use ag_sync_types::idea::{Idea, IdeaState};
use ag_sync_types::model::EventKind;
use ag_sync_types::proposal::{Proposal, ProposedMilestone};
use async_trait::async_trait;
use tokio::sync::Notify;

use super::{MAX_ATTEMPTS, Round, Timing, Worker};
use crate::clock::Clock;
use crate::clock::test_support::ManualClock;
use crate::domain::idea::{IdeaId, PLANNER_SESSION};
use crate::domain::project::ProjectId;
use crate::domain::refusal::SyncError;
use crate::logging::{capture_logs, logged};
use crate::planner::test_support::{
    FakePlanner, HangingPlanner, failure, final_failure, valid_proposal,
};
use crate::planner::{PlanFailure, Planner, PlanningInput};
use crate::service::test_support::{Harness, octocat};
use crate::store::Store;
use crate::store::memory::MemoryStore;
use crate::store::test_support::FailingStore;

/// Result type of the suite.
type TestResult<Value = ()> = Result<Value, SyncError>;

/// The waits the suites run with: a millisecond of backoff, so a retry is
/// quick, and a time limit that a planner that never answers reaches.
const TIMING: Timing = Timing {
    backoff: Duration::from_millis(1),
    retry_after: Duration::from_millis(10),
    time_limit: Duration::from_millis(50),
};

/// Returns the worker over `harness`'s store, planning through `planner`.
fn worker_with(harness: &Harness, planner: Arc<dyn Planner>, wake: Arc<Notify>) -> Worker {
    Worker::new(
        (
            Arc::clone(&harness.store) as Arc<dyn Store>,
            Arc::new(harness.clock.clone()) as Arc<dyn Clock>,
            planner,
        ),
        TIMING,
        wake,
    )
}

/// Returns the worker over `harness`'s store that plans through `planner`.
fn worker(harness: &Harness, planner: &Arc<FakePlanner>) -> Worker {
    worker_with(
        harness,
        Arc::clone(planner) as Arc<dyn Planner>,
        Arc::new(Notify::new()),
    )
}

/// Submits `text` as `octocat` and returns the idea.
async fn submit(harness: &Harness, text: &str) -> TestResult<Idea> {
    harness
        .service
        .submit_idea(&harness.project, text, &octocat())
        .await
}

/// Returns the idea `submitted`, as the project reads it now.
async fn read(harness: &Harness, submitted: &Idea) -> TestResult<Idea> {
    harness
        .store
        .idea(&harness.project, &IdeaId::of(submitted))
        .await
}

/// Returns the kinds, bodies, and sessions of the project's events.
async fn events(harness: &Harness) -> TestResult<Vec<(EventKind, Option<String>, Option<String>)>> {
    Ok(harness
        .store
        .changes(&harness.project, 0, 100)
        .await?
        .events
        .into_iter()
        .map(|event| (event.kind, event.body, event.session))
        .collect())
}

#[tokio::test]
async fn a_valid_proposal_is_stored_for_the_owner_and_applies_nothing() -> TestResult {
    // Arrange
    let harness = Harness::new().await?;
    let submitted = submit(&harness, "Add search").await?;
    let planner = Arc::new(FakePlanner::answering(vec![Ok(valid_proposal())]));
    let before = harness.store.changes(&harness.project, 0, 100).await?;

    // Act
    let round = worker(&harness, &planner).round().await;
    let idea = read(&harness, &submitted).await?;
    let after = events(&harness).await?;

    // Assert
    assert_eq!(
        round,
        Round {
            proposed: 1,
            ..Round::default()
        }
    );
    assert_eq!(idea.state, IdeaState::Proposed);
    assert_eq!(idea.proposal, Some(valid_proposal()));
    assert_eq!(idea.failure, None);
    let seen = planner.seen();
    assert_eq!(seen.len(), 1);
    assert_eq!(seen[0].access, harness.project);
    assert_eq!(seen[0].idea.text, "Add search");
    assert_eq!(seen[0].idea.state, IdeaState::Planning);
    assert_eq!(
        after[before.events.len()..],
        [(
            EventKind::IdeaProposed,
            Some(submitted.id.clone()),
            Some(PLANNER_SESSION.to_owned())
        )],
        "a proposal appends one event and applies no task or milestone"
    );

    Ok(())
}

#[tokio::test]
async fn a_failed_run_is_tried_again_and_the_next_attempt_may_propose() -> TestResult {
    // Arrange
    let harness = Harness::new().await?;
    let submitted = submit(&harness, "Add search").await?;
    let planner = Arc::new(FakePlanner::answering(vec![
        Err(failure("Rate limited")),
        Ok(valid_proposal()),
    ]));

    // Act
    let round = worker(&harness, &planner).round().await;
    let idea = read(&harness, &submitted).await?;

    // Assert
    assert_eq!(
        round,
        Round {
            proposed: 1,
            retried: 1,
            ..Round::default()
        }
    );
    assert_eq!(idea.state, IdeaState::Proposed);
    assert_eq!(planner.seen().len(), 2);

    Ok(())
}

#[tokio::test]
async fn an_idea_whose_attempts_all_fail_is_failed_with_the_last_reason() -> TestResult {
    // Arrange
    let harness = Harness::new().await?;
    let submitted = submit(&harness, "Add search").await?;
    let planner = Arc::new(FakePlanner::answering(vec![
        Err(failure("First")),
        Err(failure("Second")),
        Err(failure("Last")),
        Ok(valid_proposal()),
    ]));

    // Act
    let round = worker(&harness, &planner).round().await;
    let idea = read(&harness, &submitted).await?;
    let again = worker(&harness, &planner).round().await;

    // Assert
    assert_eq!(MAX_ATTEMPTS, 3);
    assert_eq!(
        round,
        Round {
            failed: 1,
            retried: 2,
            ..Round::default()
        }
    );
    assert_eq!(idea.state, IdeaState::Failed);
    assert_eq!(idea.failure.as_deref(), Some("Last"));
    assert_eq!(idea.proposal, None);
    assert_eq!(planner.seen().len(), 3, "no fourth attempt");
    assert_eq!(again, Round::default(), "a failed idea is not taken again");
    assert_eq!(
        events(&harness).await?.last(),
        Some(&(
            EventKind::IdeaFailed,
            Some(submitted.id),
            Some(PLANNER_SESSION.to_owned())
        ))
    );

    Ok(())
}

#[tokio::test]
async fn a_final_failure_fails_the_idea_at_once_without_another_attempt() -> TestResult {
    // Arrange
    let harness = Harness::new().await?;
    let submitted = submit(&harness, "Add search").await?;
    let planner = Arc::new(FakePlanner::answering(vec![
        Err(final_failure("The planner reached its cost limit")),
        Ok(valid_proposal()),
    ]));

    // Act
    let round = worker(&harness, &planner).round().await;
    let idea = read(&harness, &submitted).await?;

    // Assert
    assert_eq!(
        round,
        Round {
            failed: 1,
            ..Round::default()
        }
    );
    assert_eq!(idea.state, IdeaState::Failed);
    assert_eq!(
        idea.failure.as_deref(),
        Some("The planner reached its cost limit")
    );
    assert_eq!(
        planner.seen().len(),
        1,
        "a run past its cap is not repeated"
    );

    Ok(())
}

#[tokio::test]
async fn an_invalid_proposal_is_stored_as_a_failure_at_once_and_never_applied() -> TestResult {
    // Arrange
    let harness = Harness::new().await?;
    let submitted = submit(&harness, "Add search").await?;
    let mut invalid = valid_proposal();
    invalid.milestone = ProposedMilestone::Existing(9);
    let planner = Arc::new(FakePlanner::answering(vec![
        Ok(invalid),
        Ok(valid_proposal()),
    ]));

    // Act
    let round = worker(&harness, &planner).round().await;
    let idea = read(&harness, &submitted).await?;

    // Assert
    assert_eq!(
        round,
        Round {
            invalid: 1,
            ..Round::default()
        }
    );
    assert_eq!(idea.state, IdeaState::Failed);
    assert_eq!(idea.proposal, None);
    let reason = idea.failure.unwrap_or_default();
    assert!(
        reason.starts_with("The proposal could not be applied: milestone must be"),
        "{reason}"
    );
    assert_eq!(
        planner.seen().len(),
        1,
        "an invalid proposal is not retried"
    );

    Ok(())
}

#[tokio::test]
async fn a_run_that_does_not_answer_in_time_is_a_failed_attempt() -> TestResult {
    // Arrange
    let harness = Harness::new().await?;
    let submitted = submit(&harness, "Add search").await?;
    let worker = worker_with(&harness, Arc::new(HangingPlanner), Arc::new(Notify::new()));

    // Act
    let round = worker.round().await;
    let idea = read(&harness, &submitted).await?;

    // Assert
    assert_eq!(
        round,
        Round {
            failed: 1,
            retried: 2,
            ..Round::default()
        }
    );
    assert_eq!(idea.state, IdeaState::Failed);
    assert_eq!(
        idea.failure.as_deref(),
        Some("The planner did not answer in time")
    );

    Ok(())
}

#[tokio::test]
async fn the_oldest_idea_is_planned_first_and_each_is_planned_once() -> TestResult {
    // Arrange
    let harness = Harness::new().await?;
    let first = submit(&harness, "First idea").await?;
    harness.clock.advance(1_000);
    submit(&harness, "Second idea").await?;
    let planner = Arc::new(FakePlanner::answering(vec![
        Ok(valid_proposal()),
        Ok(valid_proposal()),
    ]));

    // Act
    let round = worker(&harness, &planner).round().await;
    let idle = worker(&harness, &planner).round().await;

    // Assert
    assert_eq!(
        round,
        Round {
            proposed: 2,
            ..Round::default()
        }
    );
    assert_eq!(idle, Round::default());
    let texts: Vec<String> = planner
        .seen()
        .into_iter()
        .map(|input| input.idea.text)
        .collect();
    assert_eq!(texts, ["First idea", "Second idea"]);
    assert_eq!(read(&harness, &first).await?.state, IdeaState::Proposed);

    Ok(())
}

/// Takes the one waiting idea as a run that Sync's stop then interrupts.
async fn take_and_stop(harness: &Harness) -> TestResult {
    harness.store.take_idea(harness.clock.now_ms()).await?;

    Ok(())
}

#[tokio::test]
async fn an_idea_a_stopped_run_left_planning_is_planned_again_after_its_lease() -> TestResult {
    // Arrange
    let harness = Harness::new().await?;
    let submitted = submit(&harness, "Add search").await?;
    take_and_stop(&harness).await?;
    let planner = Arc::new(FakePlanner::answering(vec![Ok(valid_proposal())]));
    let lease_ms = u64::try_from(TIMING.lease().as_millis()).unwrap_or_default();
    harness.clock.advance(lease_ms);

    // Act
    let round = worker(&harness, &planner).round().await;
    let idea = read(&harness, &submitted).await?;

    // Assert
    assert_eq!(
        lease_ms, 203,
        "three time limits and a fourth, and 3 backoffs"
    );
    assert_eq!(
        round,
        Round {
            proposed: 1,
            requeued: 1,
            ..Round::default()
        }
    );
    assert_eq!(idea.state, IdeaState::Proposed);
    assert_eq!(planner.seen().len(), 1);

    Ok(())
}

#[tokio::test]
async fn an_idea_whose_runs_are_spent_is_failed_and_the_planner_is_not_called() -> TestResult {
    // Arrange
    let harness = Harness::new().await?;
    let submitted = submit(&harness, "Add search").await?;
    let planner = Arc::new(FakePlanner::answering(vec![Ok(valid_proposal())]));
    let lease_ms = u64::try_from(TIMING.lease().as_millis()).unwrap_or_default();
    for _ in 0..2 {
        take_and_stop(&harness).await?;
        harness.clock.advance(lease_ms);
        harness
            .store
            .recover_ideas(harness.clock.now_ms(), lease_ms)
            .await?;
    }
    take_and_stop(&harness).await?;
    harness.clock.advance(lease_ms);

    // Act
    let round = worker(&harness, &planner).round().await;
    let idea = read(&harness, &submitted).await?;
    let again = worker(&harness, &planner).round().await;

    // Assert
    assert_eq!(
        round,
        Round {
            exhausted: 1,
            ..Round::default()
        }
    );
    assert_eq!(idea.state, IdeaState::Failed);
    assert!(planner.seen().is_empty(), "no run is started for it");
    assert_eq!(again, Round::default());
    assert_eq!(
        events(&harness).await?.last(),
        Some(&(
            EventKind::IdeaFailed,
            Some(submitted.id),
            Some(PLANNER_SESSION.to_owned())
        ))
    );

    Ok(())
}

#[tokio::test]
async fn an_idea_a_run_still_holds_is_left_alone_and_its_lease_end_is_answered() -> TestResult {
    // Arrange
    let harness = Harness::new().await?;
    let submitted = submit(&harness, "Add search").await?;
    take_and_stop(&harness).await?;
    let taken_at = harness.clock.now_ms();
    let lease_ms = u64::try_from(TIMING.lease().as_millis()).unwrap_or_default();
    harness.clock.advance(lease_ms - 1);
    let planner = Arc::new(FakePlanner::answering(vec![Ok(valid_proposal())]));

    // Act
    let round = worker(&harness, &planner).round().await;
    let idea = read(&harness, &submitted).await?;

    // Assert
    assert_eq!(
        round,
        Round {
            next_ms: Some(taken_at + lease_ms),
            ..Round::default()
        }
    );
    assert_eq!(idea.state, IdeaState::Planning);
    assert_eq!(planner.seen().len(), 0);

    Ok(())
}

#[tokio::test]
async fn the_task_runs_again_when_the_lease_of_a_held_idea_ends_and_not_before() -> TestResult {
    // Arrange
    let harness = Harness::new().await?;
    let submitted = submit(&harness, "Add search").await?;
    take_and_stop(&harness).await?;
    let planner = Arc::new(FakePlanner::answering(vec![Ok(valid_proposal())]));
    let running = tokio::spawn(
        worker_with(
            &harness,
            Arc::clone(&planner) as Arc<dyn Planner>,
            Arc::new(Notify::new()),
        )
        .run(),
    );

    // Act
    tokio::time::sleep(Duration::from_millis(50)).await;
    let held = read(&harness, &submitted).await?.state;
    harness.clock.advance(1_000);
    tokio::time::sleep(Duration::from_millis(500)).await;
    let recovered = read(&harness, &submitted).await?.state;
    running.abort();

    // Assert
    assert_eq!(
        held,
        IdeaState::Planning,
        "a run holds it until its lease ends"
    );
    assert_eq!(recovered, IdeaState::Proposed);

    Ok(())
}

#[tokio::test]
async fn a_store_that_fails_interrupts_the_round() {
    // Arrange
    let worker = Worker::new(
        (
            Arc::new(FailingStore::default()),
            Arc::new(crate::clock::test_support::ManualClock::new()),
            Arc::new(FakePlanner::default()),
        ),
        TIMING,
        Arc::new(Notify::new()),
    );

    // Act
    let round = worker.round().await;

    // Assert
    assert!(round.interrupted);
}

#[tokio::test]
async fn the_task_runs_at_start_and_after_a_wake_and_never_on_a_timer() -> TestResult {
    // Arrange
    let harness = Harness::new().await?;
    let before = submit(&harness, "Waiting at start").await?;
    let planner = Arc::new(FakePlanner::answering(vec![
        Ok(valid_proposal()),
        Ok(valid_proposal()),
    ]));
    let wake = Arc::new(Notify::new());
    let running = tokio::spawn(
        worker_with(
            &harness,
            Arc::clone(&planner) as Arc<dyn Planner>,
            Arc::clone(&wake),
        )
        .run(),
    );

    // Act
    tokio::time::sleep(Duration::from_millis(100)).await;
    let at_start = read(&harness, &before).await?.state;
    let after = submit(&harness, "Submitted later").await?;
    tokio::time::sleep(Duration::from_millis(300)).await;
    let unwoken = read(&harness, &after).await?.state;
    wake.notify_one();
    tokio::time::sleep(Duration::from_millis(100)).await;
    let woken = read(&harness, &after).await?.state;
    running.abort();

    // Assert
    assert_eq!(at_start, IdeaState::Proposed, "it runs at start");
    assert_eq!(
        unwoken,
        IdeaState::Submitted,
        "it never wakes itself: no timer runs it"
    );
    assert_eq!(woken, IdeaState::Proposed, "a wake runs a round");

    Ok(())
}

#[tokio::test]
async fn a_round_the_store_interrupted_runs_again_after_its_wait_or_a_wake() {
    // Arrange
    let wake = Arc::new(Notify::new());
    let worker = Worker::new(
        (
            Arc::new(FailingStore::default()),
            Arc::new(crate::clock::test_support::ManualClock::new()),
            Arc::new(FakePlanner::default()),
        ),
        TIMING,
        Arc::clone(&wake),
    );
    let running = tokio::spawn(worker.run());

    // Act
    tokio::time::sleep(Duration::from_millis(50)).await;
    wake.notify_one();
    tokio::time::sleep(Duration::from_millis(30)).await;
    let alive = !running.is_finished();
    running.abort();

    // Assert
    assert!(alive, "the task goes on until it is aborted");
}

/// A planner whose run outlives its lease: before it answers, a recovery
/// returns the idea to `submitted` and another run takes it.
struct ReplacedPlanner {
    answer: Result<Proposal, PlanFailure>,
    clock: ManualClock,
    store: Arc<MemoryStore>,
}

#[async_trait]
impl Planner for ReplacedPlanner {
    async fn plan(&self, _input: PlanningInput) -> Result<Proposal, PlanFailure> {
        let lease_ms = u64::try_from(TIMING.lease().as_millis()).unwrap_or_default();
        self.clock.advance(lease_ms);
        let now_ms = self.clock.now_ms();
        let replaced = self.store.recover_ideas(now_ms, lease_ms).await.is_ok()
            && matches!(self.store.take_idea(now_ms).await, Ok(Some(_)));
        assert!(replaced, "another run took the idea");

        self.answer.clone()
    }
}

/// Runs a round whose planner answers `answer` after another run took its
/// idea, and returns the round, the idea's state, and the log lines naming it.
async fn round_after_replacement(
    answer: Result<Proposal, PlanFailure>,
) -> TestResult<(Round, IdeaState, Vec<String>)> {
    capture_logs();
    let harness = Harness::new().await?;
    let submitted = submit(&harness, "Pangolin idea text").await?;
    let planner = Arc::new(ReplacedPlanner {
        answer,
        clock: harness.clock.clone(),
        store: Arc::clone(&harness.store),
    });

    let round = worker_with(&harness, planner, Arc::new(Notify::new()))
        .round()
        .await;
    let state = read(&harness, &submitted).await?.state;
    let lines = logged()
        .into_iter()
        .filter(|line| line.contains(&submitted.id))
        .collect();

    Ok((round, state, lines))
}

#[tokio::test]
async fn a_proposal_the_store_refuses_is_logged_as_a_lost_idea_and_not_counted() -> TestResult {
    // Arrange
    let answer = Ok(valid_proposal());

    // Act
    let (round, state, lines) = round_after_replacement(answer).await?;

    // Assert
    assert_eq!(
        round,
        Round::default(),
        "the refused proposal is not counted"
    );
    assert_eq!(state, IdeaState::Planning, "the other run holds the idea");
    assert!(
        lines
            .iter()
            .any(|line| line.starts_with("planner run lost its idea")),
        "{lines:?}"
    );
    assert!(
        lines.iter().all(|line| !line.starts_with("idea planned")),
        "{lines:?}"
    );
    assert!(lines.iter().all(|line| !line.contains("Pangolin")));

    Ok(())
}

#[tokio::test]
async fn a_failure_the_store_refuses_is_logged_as_a_lost_idea_and_not_counted() -> TestResult {
    // Arrange
    let answer = Err(final_failure("Pangolin reason"));

    // Act
    let (round, state, lines) = round_after_replacement(answer).await?;

    // Assert
    assert_eq!(
        round,
        Round::default(),
        "the refused failure is not counted"
    );
    assert_eq!(state, IdeaState::Planning, "the other run holds the idea");
    assert!(
        lines
            .iter()
            .any(|line| line.starts_with("planner run lost its idea")),
        "{lines:?}"
    );
    assert!(
        lines.iter().all(|line| !line.starts_with("idea planned")),
        "{lines:?}"
    );
    assert!(lines.iter().all(|line| !line.contains("Pangolin")));

    Ok(())
}

#[tokio::test]
async fn logs_name_an_idea_and_an_outcome_and_never_its_text_or_reason() -> TestResult {
    // Arrange
    capture_logs();
    let harness = Harness::new().await?;
    let proposed = submit(&harness, "Zebra idea text").await?;
    let failed = submit(&harness, "Quokka idea text").await?;
    let invalid = submit(&harness, "Wombat idea text").await?;
    let mut bad = valid_proposal();
    bad.milestone = ProposedMilestone::Existing(9);
    let planner = Arc::new(FakePlanner::answering(vec![
        Ok(valid_proposal()),
        Err(failure("Narwhal reason")),
        Err(failure("Narwhal reason")),
        Err(failure("Narwhal reason")),
        Ok(bad),
    ]));

    // Act
    worker(&harness, &planner).round().await;
    let lines: Vec<String> = logged()
        .into_iter()
        .filter(|line| line.starts_with("idea plan") || line.starts_with("planner run"))
        .collect();

    // Assert
    for text in [
        "Zebra",
        "Quokka",
        "Wombat",
        "Narwhal",
        "Add search",
        "Which repository",
    ] {
        assert!(
            lines.iter().all(|line| !line.contains(text)),
            "a text of an idea, a reason, or a proposal reached a log line"
        );
    }
    for idea in [&proposed, &failed, &invalid] {
        assert!(
            lines.iter().any(|line| line.contains(&idea.id)),
            "{} is named by a log line",
            idea.id
        );
    }
    assert!(lines.iter().any(|line| line.contains("proposed")));
    assert!(lines.iter().any(|line| line.contains("failed")));
    assert!(lines.iter().any(|line| line.contains("invalid")));

    Ok(())
}

#[tokio::test]
async fn an_idea_of_a_project_the_scope_leaves_out_fails_at_once_and_reaches_no_model() -> TestResult
{
    // Arrange
    let harness = Harness::new().await?;
    let submitted = submit(&harness, "Add search").await?;
    let planner = Arc::new(FakePlanner::answering(vec![Ok(valid_proposal())]));
    let worker = worker(&harness, &planner).with_scope(Arc::new(|_: &ProjectId| false));

    // Act
    let round = worker.round().await;
    let idea = read(&harness, &submitted).await?;
    let again = worker.round().await;

    // Assert
    assert_eq!(
        round,
        Round {
            unplanned: 1,
            ..Round::default()
        }
    );
    assert_eq!(idea.state, IdeaState::Failed);
    assert_eq!(
        idea.failure.as_deref(),
        Some("This project does not plan ideas")
    );
    assert!(planner.seen().is_empty(), "no model sees the idea");
    assert_eq!(again, Round::default());

    Ok(())
}

#[tokio::test]
async fn a_scope_that_allows_the_project_plans_its_ideas() -> TestResult {
    // Arrange
    let harness = Harness::new().await?;
    submit(&harness, "Add search").await?;
    let planner = Arc::new(FakePlanner::answering(vec![Ok(valid_proposal())]));
    let worker = worker(&harness, &planner).with_scope(Arc::new(|_: &ProjectId| true));

    // Act
    let round = worker.round().await;

    // Assert
    assert_eq!(
        round,
        Round {
            proposed: 1,
            ..Round::default()
        }
    );
    assert_eq!(planner.seen().len(), 1);

    Ok(())
}

#[tokio::test]
async fn an_unplanned_idea_the_store_refuses_to_fail_is_logged_as_lost_and_not_counted()
-> TestResult {
    // Arrange
    let harness = Harness::new().await?;
    submit(&harness, "Add search").await?;
    let planner = Arc::new(FakePlanner::answering(Vec::new()));
    let worker = worker(&harness, &planner).with_scope(Arc::new(|_: &ProjectId| false));
    let lease_ms = u64::try_from(TIMING.lease().as_millis()).unwrap_or_default();
    let store = Arc::clone(&harness.store);
    let clock = harness.clock.clone();
    let taken = store.take_idea(clock.now_ms()).await?;
    clock.advance(lease_ms);
    store.recover_ideas(clock.now_ms(), lease_ms).await?;
    let mut round = Round::default();

    // Act
    let outcome = match taken {
        Some(taken) => worker.plan(taken, 0, &mut round).await,
        None => Ok(()),
    };

    // Assert
    assert!(outcome.is_ok());
    assert_eq!(
        round,
        Round::default(),
        "the refused failure is not counted"
    );
    assert!(planner.seen().is_empty(), "no model sees the idea");

    Ok(())
}
