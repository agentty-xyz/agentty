//! The question notifier over the in-memory store, a recording notifier,
//! and a clock the suites move.

use std::sync::Arc;
use std::time::Duration;

use ag_sync_types::decision_change::PersonAnswer;
use ag_sync_types::human_input::{Forecast, Kind, Level, Topic, When};
use ag_sync_types::limit::STALE_CLAIM_REMINDER_MS;
use ag_sync_types::model::{MilestoneStatus, TaskKind, TaskLink};
use tokio::sync::Notify;

use super::{MAX_ATTEMPTS, Round, Worker};
use crate::clock::Clock;
use crate::domain::account::Account;
use crate::domain::claim::{HeldChange, Note};
use crate::domain::link::LinkChange;
use crate::domain::notice::{ClosureKey, Notice, NoticeKey, NoticeStatus, StaleKey};
use crate::domain::pull_request::{AppliedCounts, ClosedPullRequest};
use crate::domain::refusal::SyncError;
use crate::domain::secret::SecretHash;
use crate::notice::NoticeOutcome;
use crate::notifier::NotifyFailure;
use crate::notifier::test_support::RecordingNotifier;
use crate::service::TaskRequest;
use crate::service::test_support::{
    Harness, PROJECT_KEY, STALE_AFTER_MS, STRANGER, access, hubot, octocat,
};
use crate::store::Store;
use crate::store::contract::support_test::{Joinable, Noticed};
use crate::store::test_support::FailingStore;

/// Result type of the suite.
type TestResult<Value = ()> = Result<Value, SyncError>;

/// The grace the suites run with: ten minutes.
const DELAY_MS: u64 = 600_000;

/// One minute.
const MINUTE_MS: u64 = 60_000;

/// Returns the forecast of a decision `what`, required before start.
fn required(what: &str) -> Forecast {
    Forecast {
        topic: None,
        kind: Some(Kind::Decision),
        level: Level::Required,
        what: Some(what.to_owned()),
        when: Some(When::BeforeStart),
    }
}

/// Returns `title` as `octocat`, the owner, files it with `forecast`.
async fn file(harness: &Harness, title: &str, forecast: Option<Forecast>) -> TestResult {
    harness
        .service
        .create_task(
            &harness.project,
            &octocat(),
            &TaskRequest {
                spike: ag_sync_types::spike::Draft::default(),
                acceptance_criteria: vec!["It works".to_owned()],
                brief: format!("Goal of {title}\nDone when it works"),
                claim: false,
                depends_on: Vec::new(),
                follows_up: None,
                found_in: None,
                human_input: Some(forecast.unwrap_or_else(Forecast::none)),
                kind: TaskKind::Task,
                links: Vec::new(),
                milestone: 1,
                not_duplicates: Vec::new(),
                repository: None,
                session: None,
                title: title.to_owned(),
                worker: None,
            },
        )
        .await?;

    Ok(())
}

/// Returns the worker over `harness`'s store, sending through `notifier`
/// after `delay_ms`.
fn worker_with(harness: &Harness, notifier: &Arc<RecordingNotifier>, delay_ms: u64) -> Worker {
    Worker::new(
        (
            Arc::clone(&harness.store) as Arc<dyn Store>,
            Arc::new(harness.clock.clone()),
            Arc::clone(notifier) as Arc<dyn crate::notifier::Notifier>,
        ),
        (delay_ms, STALE_AFTER_MS),
        Arc::new(Notify::new()),
        Duration::from_secs(60),
    )
}

/// Returns the worker with the ten-minute grace.
fn worker(harness: &Harness, notifier: &Arc<RecordingNotifier>) -> Worker {
    worker_with(harness, notifier, DELAY_MS)
}

/// Returns the notice of task `task` for the forecast set at `set_at_ms`, as
/// the store keeps it.
async fn stored(harness: &Harness, task: u64, set_at_ms: u64) -> TestResult<Option<Notice>> {
    harness
        .store
        .notice(&harness.project.project, NoticeKey { task, set_at_ms })
        .await
}

/// Returns the forecast time of the notices filed at the start of a suite.
fn filed_at(harness: &Harness) -> u64 {
    harness.clock.now_ms()
}

#[tokio::test]
async fn a_low_gate_is_recorded_and_sent_once_after_the_grace() -> TestResult {
    // Arrange
    let harness = Harness::new().await?;
    let notifier = Arc::new(RecordingNotifier::default());
    let worker = worker(&harness, &notifier);
    file(&harness, "Pick model", Some(required("Which model?"))).await?;
    let set_at_ms = filed_at(&harness);

    // Act
    let recorded = worker.round().await;
    harness.clock.advance(DELAY_MS - 1);
    let early = worker.round().await;
    harness.clock.advance(1);
    let due = worker.round().await;
    harness.clock.advance(DELAY_MS);
    let after = worker.round().await;

    // Assert
    assert_eq!(
        recorded,
        Round {
            inserted: 1,
            ..Round::default()
        }
    );
    assert_eq!(early, Round::default(), "nothing is due in the grace");
    assert_eq!(
        due,
        Round {
            sent: 1,
            ..Round::default()
        }
    );
    assert_eq!(after, Round::default(), "a notice is sent at most once");
    let sent = notifier.sent();
    assert_eq!(sent.len(), 1);
    let notice = &sent[0];
    assert_eq!(notice.project.key, "acme");
    assert_eq!(notice.task.number, 1);
    assert_eq!(notice.task.title, "Pick model");
    assert_eq!(notice.creator_github_id, octocat().github_id);
    assert_eq!(notice.question.what, "Which model?");
    assert_eq!(
        (notice.runway, notice.blocks, notice.first_blocked),
        (0, 1, 1)
    );
    assert_eq!(notice.notice_id.len(), 64);
    let kept = stored(&harness, 1, set_at_ms).await?;
    assert_eq!(
        kept.map(|notice| (notice.status, notice.outcome, notice.attempts)),
        Some((NoticeStatus::Sent, Some(NoticeOutcome::Sent), 1))
    );

    Ok(())
}

#[tokio::test]
async fn an_answer_in_the_grace_ends_the_notice_without_a_call() -> TestResult {
    // Arrange
    let harness = Harness::new().await?;
    let notifier = Arc::new(RecordingNotifier::default());
    let worker = worker(&harness, &notifier);
    file(&harness, "Pick model", Some(required("Which model?"))).await?;
    let set_at_ms = filed_at(&harness);
    worker.round().await;
    harness
        .service
        .record_input(
            &harness.project,
            1,
            &PersonAnswer {
                decision: None,
                session: None,
                text: "The small one".to_owned(),
            },
            &octocat(),
        )
        .await?;

    // Act
    let answered = worker.round().await;
    harness.clock.advance(DELAY_MS);
    let due = worker.round().await;

    // Assert
    assert_eq!(answered, Round::default());
    assert_eq!(
        due,
        Round {
            obsolete: 1,
            ..Round::default()
        }
    );
    assert_eq!(notifier.sent().len(), 0);
    assert_eq!(
        stored(&harness, 1, set_at_ms)
            .await?
            .map(|notice| (notice.status, notice.attempts)),
        Some((NoticeStatus::Obsolete, 0))
    );

    Ok(())
}

#[tokio::test]
async fn a_task_closed_in_the_grace_ends_its_notice_without_a_call() -> TestResult {
    // Arrange
    let harness = Harness::new().await?;
    let notifier = Arc::new(RecordingNotifier::default());
    let worker = worker(&harness, &notifier);
    file(&harness, "Pick model", Some(required("Which model?"))).await?;
    worker.round().await;
    harness
        .service
        .cancel_open_task(&harness.project, &octocat(), 1, ("Not needed", None))
        .await?;
    harness.clock.advance(DELAY_MS);

    // Act
    let due = worker.round().await;

    // Assert
    assert_eq!(due.obsolete, 1);
    assert_eq!(notifier.sent().len(), 0);

    Ok(())
}

#[tokio::test]
async fn a_changed_forecast_is_a_new_question_and_an_edit_of_the_title_is_not() -> TestResult {
    // Arrange: a forecast that is only likely gates nothing.
    let harness = Harness::new().await?;
    let notifier = Arc::new(RecordingNotifier::default());
    let worker = worker(&harness, &notifier);
    let likely = Forecast {
        level: Level::Likely,
        ..required("Which model?")
    };
    file(&harness, "Pick model", Some(likely)).await?;
    let before = worker.round().await;
    harness.clock.advance(MINUTE_MS);

    // Act
    harness
        .service
        .edit_task(
            &harness.project,
            &octocat(),
            1,
            (Some("Choose a model"), None, None),
            (None, None),
            None,
        )
        .await?;
    let title_edit = worker.round().await;
    harness
        .service
        .edit_task(
            &harness.project,
            &octocat(),
            1,
            (None, None, None),
            (Some(required("Which size?")), None),
            None,
        )
        .await?;
    let second = filed_at(&harness);
    let forecast_edit = worker.round().await;
    harness.clock.advance(MINUTE_MS);
    harness
        .service
        .edit_task(
            &harness.project,
            &octocat(),
            1,
            (None, Some("A new brief\nDone when it works"), None),
            (None, None),
            None,
        )
        .await?;
    let brief_edit = worker.round().await;
    harness.clock.advance(DELAY_MS);
    let due = worker.round().await;

    // Assert
    assert_eq!(before, Round::default());
    assert_eq!(
        title_edit,
        Round::default(),
        "a new title is not a question"
    );
    assert_eq!(
        forecast_edit,
        Round {
            inserted: 1,
            ..Round::default()
        }
    );
    assert_eq!(
        brief_edit,
        Round::default(),
        "a new brief is not a question"
    );
    assert_eq!(due.sent, 1);
    assert_eq!(notifier.sent().len(), 1);
    assert_eq!(notifier.sent()[0].question.what, "Which size?");
    assert_eq!(notifier.sent()[0].task.title, "Choose a model");
    assert_eq!(
        stored(&harness, 1, second)
            .await?
            .map(|notice| notice.status),
        Some(NoticeStatus::Sent)
    );

    Ok(())
}

#[tokio::test]
async fn each_answer_of_the_platform_ends_its_notice_as_sent_or_skipped() -> TestResult {
    // Arrange
    let outcomes = [
        (NoticeOutcome::Sent, NoticeStatus::Sent),
        (NoticeOutcome::NoAddress, NoticeStatus::Skipped),
        (NoticeOutcome::OptedOut, NoticeStatus::Skipped),
        (NoticeOutcome::NotEligible, NoticeStatus::Skipped),
        (NoticeOutcome::Unconfigured, NoticeStatus::Skipped),
    ];

    for (outcome, status) in outcomes {
        let harness = Harness::new().await?;
        let notifier = Arc::new(RecordingNotifier::answering(vec![Ok(outcome)]));
        let worker = worker(&harness, &notifier);
        file(&harness, "Pick model", Some(required("Which model?"))).await?;
        let set_at_ms = filed_at(&harness);
        worker.round().await;
        harness.clock.advance(DELAY_MS);

        // Act
        let due = worker.round().await;

        // Assert
        let sent = u64::from(outcome == NoticeOutcome::Sent);
        assert_eq!((due.sent, due.skipped), (sent, 1 - sent), "{outcome:?}");
        assert_eq!(
            stored(&harness, 1, set_at_ms)
                .await?
                .map(|notice| (notice.status, notice.outcome)),
            Some((status, Some(outcome)))
        );
    }

    Ok(())
}

#[tokio::test]
async fn a_failed_call_is_tried_again_after_a_doubling_backoff_and_then_given_up() -> TestResult {
    // Arrange
    let harness = Harness::new().await?;
    let notifier = Arc::new(RecordingNotifier::answering(
        std::iter::repeat_n(Err(NotifyFailure::TimedOut), 5).collect(),
    ));
    let worker = worker(&harness, &notifier);
    file(&harness, "Pick model", Some(required("Which model?"))).await?;
    let set_at_ms = filed_at(&harness);
    worker.round().await;
    harness.clock.advance(DELAY_MS);

    // Act: the first attempt, then the others each after its backoff.
    let mut rounds = Vec::new();
    for backoff_ms in [0, MINUTE_MS, 2 * MINUTE_MS, 4 * MINUTE_MS, 8 * MINUTE_MS] {
        harness.clock.advance(backoff_ms);
        rounds.push(worker.round().await);
        let early = worker.round().await;
        assert_eq!(early, Round::default(), "no attempt before its backoff");
    }

    // Assert
    let retried: Vec<u64> = rounds.iter().map(|round| round.retried).collect();
    let failed: Vec<u64> = rounds.iter().map(|round| round.failed).collect();
    assert_eq!(MAX_ATTEMPTS, 5, "the script above answers each attempt");
    assert_eq!(retried, [1, 1, 1, 1, 0]);
    assert_eq!(failed, [0, 0, 0, 0, 1]);
    assert_eq!(notifier.sent().len(), 5);
    assert_eq!(
        stored(&harness, 1, set_at_ms)
            .await?
            .map(|notice| (notice.status, notice.attempts)),
        Some((NoticeStatus::Failed, 5))
    );

    Ok(())
}

#[tokio::test]
async fn a_call_that_succeeds_after_a_failure_ends_the_notice() -> TestResult {
    // Arrange
    let harness = Harness::new().await?;
    let notifier = Arc::new(RecordingNotifier::answering(vec![
        Err(NotifyFailure::Status(503)),
        Ok(NoticeOutcome::Sent),
    ]));
    let worker = worker(&harness, &notifier);
    file(&harness, "Pick model", Some(required("Which model?"))).await?;
    let set_at_ms = filed_at(&harness);
    worker.round().await;
    harness.clock.advance(DELAY_MS);
    let failed = worker.round().await;
    harness.clock.advance(MINUTE_MS);

    // Act
    let sent = worker.round().await;

    // Assert
    assert_eq!(failed.retried, 1);
    assert_eq!(sent.sent, 1);
    assert_eq!(
        stored(&harness, 1, set_at_ms)
            .await?
            .map(|notice| (notice.status, notice.attempts)),
        Some((NoticeStatus::Sent, 2))
    );

    Ok(())
}

#[tokio::test]
async fn a_creator_who_is_no_member_and_a_runway_that_is_not_low_get_no_notice() -> TestResult {
    // Arrange
    let harness = Harness::new().await?;
    let notifier = Arc::new(RecordingNotifier::default());
    let worker = worker(&harness, &notifier);
    for title in ["Alpha", "Bravo", "Charlie"] {
        file(&harness, title, None).await?;
    }
    file(&harness, "Pick model", Some(required("Which model?"))).await?;

    // Act
    let plenty = worker.round().await;
    harness
        .service
        .create_task_as_administrator(
            &harness.project,
            &crate::body::CreateTask {
                spike: None,
                acceptance_criteria: Vec::new(),
                actor: crate::service::test_support::actor(),
                brief: "Goal of the audit".to_owned(),
                depends_on: Vec::new(),
                follows_up: None,
                found_in: None,
                human_input: Some(required("Which audit?")),
                kind: TaskKind::Task,
                links: Vec::new(),
                milestone: 1,
                repository: None,
                session: None,
                title: "Audit".to_owned(),
            },
        )
        .await?;
    let stranger = worker.round().await;
    harness.clock.advance(DELAY_MS);
    let due = worker.round().await;

    // Assert
    assert_eq!(plenty, Round::default(), "three tasks can still start");
    assert_eq!(stranger, Round::default(), "the creator is not a member");
    assert_eq!(due, Round::default());
    assert_eq!(notifier.sent().len(), 0);

    Ok(())
}

#[tokio::test]
async fn a_store_that_fails_interrupts_the_round_and_the_task_pauses_before_the_next() {
    // Arrange
    let worker = Worker::new(
        (
            Arc::new(FailingStore::default()),
            Arc::new(crate::clock::test_support::ManualClock::new()),
            Arc::new(RecordingNotifier::default()),
        ),
        (DELAY_MS, STALE_AFTER_MS),
        Arc::new(Notify::new()),
        Duration::from_secs(7),
    );

    // Act
    let round = worker.round().await;
    let pause = worker.pause(&round).await;

    // Assert
    assert!(round.interrupted);
    assert_eq!(pause, Some(Duration::from_secs(7)));
}

#[tokio::test]
async fn the_task_sleeps_until_the_next_notice_is_due_and_waits_for_a_write_when_none_is()
-> TestResult {
    // Arrange
    let harness = Harness::new().await?;
    let notifier = Arc::new(RecordingNotifier::default());
    let worker = worker(&harness, &notifier);

    // Act
    let idle = worker.pause(&Round::default()).await;
    file(&harness, "Pick model", Some(required("Which model?"))).await?;
    let round = worker.round().await;
    let waiting = worker.pause(&round).await;
    harness.clock.advance(DELAY_MS + 5);
    let overdue = worker.pause(&round).await;

    // Assert
    assert_eq!(idle, None);
    assert_eq!(waiting, Some(Duration::from_millis(DELAY_MS)));
    assert_eq!(overdue, Some(Duration::from_secs(1)));

    Ok(())
}

#[tokio::test]
async fn the_task_runs_at_start_after_a_wake_and_when_a_notice_comes_due() -> TestResult {
    // Arrange
    let harness = Harness::new().await?;
    let notifier = Arc::new(RecordingNotifier::default());
    let wake = Arc::new(Notify::new());
    let worker = Worker::new(
        (
            Arc::clone(&harness.store) as Arc<dyn Store>,
            Arc::new(harness.clock.clone()),
            Arc::clone(&notifier) as Arc<dyn crate::notifier::Notifier>,
        ),
        (100, STALE_AFTER_MS),
        Arc::clone(&wake),
        Duration::from_secs(60),
    );
    file(&harness, "Pick model", Some(required("Which model?"))).await?;
    let running = tokio::spawn(worker.run());

    // Act
    tokio::time::sleep(Duration::from_millis(100)).await;
    let at_start = notifier.sent().len();
    harness.clock.advance(100);
    tokio::time::sleep(Duration::from_millis(1_300)).await;
    let when_due = notifier.sent().len();
    file(&harness, "Build oven", Some(required("Which oven?"))).await?;
    wake.notify_one();
    tokio::time::sleep(Duration::from_millis(100)).await;
    harness.clock.advance(100);
    wake.notify_one();
    tokio::time::sleep(Duration::from_millis(100)).await;
    let after_a_wake = notifier.sent().len();
    running.abort();

    // Assert
    assert_eq!(at_start, 0, "the notice waits out its grace");
    assert_eq!(when_due, 1, "the task sleeps until it is due");
    assert_eq!(after_a_wake, 2, "a wake runs a round at once");

    Ok(())
}

#[tokio::test]
async fn a_low_gate_whose_creator_is_no_member_records_no_notice() -> TestResult {
    // Arrange
    let harness = Harness::new().await?;
    let notifier = Arc::new(RecordingNotifier::default());
    let worker = worker(&harness, &notifier);
    harness
        .service
        .create_task_as_administrator(
            &harness.project,
            &crate::body::CreateTask {
                spike: None,
                acceptance_criteria: Vec::new(),
                actor: crate::service::test_support::actor(),
                brief: "Goal of the audit".to_owned(),
                depends_on: Vec::new(),
                follows_up: None,
                found_in: None,
                human_input: Some(required("Which audit?")),
                kind: TaskKind::Task,
                links: Vec::new(),
                milestone: 1,
                repository: None,
                session: None,
                title: "Audit".to_owned(),
            },
        )
        .await?;

    // Act
    let round = worker.round().await;
    harness.clock.advance(DELAY_MS);
    let due = worker.round().await;

    // Assert
    assert_eq!(round, Round::default());
    assert_eq!(due, Round::default());
    assert_eq!(notifier.sent().len(), 0);

    Ok(())
}

#[tokio::test]
async fn a_creator_who_joins_later_gets_the_notice_without_another_write() -> TestResult {
    // Arrange
    let harness = Harness::new().await?;
    let notifier = Arc::new(RecordingNotifier::default());
    let worker = worker(&harness, &notifier);
    harness
        .service
        .create_task_as_administrator(
            &harness.project,
            &crate::body::CreateTask {
                spike: None,
                acceptance_criteria: Vec::new(),
                actor: crate::service::test_support::actor(),
                brief: "Goal of the audit".to_owned(),
                depends_on: Vec::new(),
                follows_up: None,
                found_in: None,
                human_input: Some(required("Which audit?")),
                kind: TaskKind::Task,
                links: Vec::new(),
                milestone: 1,
                repository: None,
                session: None,
                title: "Audit".to_owned(),
            },
        )
        .await?;
    let before = worker.round().await;
    let invitation = harness
        .service
        .invite(
            &harness.project,
            &crate::body::InviteMember {
                github_id: crate::service::test_support::actor().github_id,
            },
        )
        .await?;
    harness
        .service
        .accept_invitation(invitation.github_id, &invitation.id)
        .await?;

    // Act
    let joined = worker.round().await;
    harness.clock.advance(DELAY_MS);
    let due = worker.round().await;

    // Assert
    assert_eq!(before, Round::default(), "the creator is no member yet");
    assert_eq!(
        joined,
        Round {
            inserted: 1,
            ..Round::default()
        }
    );
    assert_eq!(due.sent, 1);
    assert_eq!(notifier.sent().len(), 1);

    Ok(())
}

/// Files `title` under M1 held by `octocat` and finishes it, which closes M1
/// when it was the last open task, and returns when it closed.
async fn finish_the_last_task(harness: &Harness, title: &str) -> TestResult<u64> {
    let created = harness
        .service
        .create_task(
            &harness.project,
            &octocat(),
            &TaskRequest {
                spike: ag_sync_types::spike::Draft::default(),
                acceptance_criteria: vec!["It works".to_owned()],
                brief: format!("Goal of {title}\nDone when it works"),
                claim: true,
                depends_on: Vec::new(),
                follows_up: None,
                found_in: None,
                human_input: Some(Forecast::none()),
                kind: TaskKind::Task,
                links: Vec::new(),
                milestone: 1,
                not_duplicates: Vec::new(),
                repository: None,
                session: None,
                title: title.to_owned(),
                worker: None,
            },
        )
        .await?;
    let closed_at_ms = harness.clock.now_ms();
    harness
        .service
        .finish_task(
            &harness.project,
            &octocat(),
            created.task.number,
            &created.claim_id.unwrap_or_default(),
            ("Done", None, false, None),
            None,
        )
        .await?;

    Ok(closed_at_ms)
}

/// Returns the milestone-closed notice of M1 closed at `closed_at_ms`, as the
/// store keeps it.
async fn stored_closure(
    harness: &Harness,
    closed_at_ms: u64,
) -> TestResult<Option<Notice<ClosureKey>>> {
    harness
        .store
        .closure(
            &harness.project.project,
            ClosureKey {
                milestone: 1,
                closed_at_ms,
            },
        )
        .await
}

#[tokio::test]
async fn a_milestone_that_closed_by_itself_is_told_to_its_owner_once() -> TestResult {
    // Arrange
    let harness = Harness::new().await?;
    let notifier = Arc::new(RecordingNotifier::default());
    let worker = worker(&harness, &notifier);
    let closed_at_ms = finish_the_last_task(&harness, "Pick model").await?;

    // Act
    let sent = worker.round().await;
    harness.clock.advance(DELAY_MS);
    let after = worker.round().await;

    // Assert
    assert_eq!(
        sent,
        Round {
            sent: 1,
            ..Round::default()
        }
    );
    assert_eq!(after, Round::default(), "a close is told at most once");
    assert_eq!(notifier.sent(), []);
    let closures = notifier.closures();
    assert_eq!(closures.len(), 1);
    let notice = &closures[0];
    assert_eq!(notice.owner_github_id, harness.project.project.owner);
    assert_eq!(notice.project.key, "acme");
    assert_eq!(notice.milestone.number, 1);
    assert_eq!(notice.milestone.status, MilestoneStatus::Done);
    assert_eq!(notice.milestone.closed_at_ms, closed_at_ms);
    assert_eq!((notice.milestone.done, notice.milestone.canceled), (1, 0));
    assert!(!notice.milestone.criteria_confirmed);
    assert_eq!(notice.notice_id.len(), 64);
    assert_eq!(
        stored_closure(&harness, closed_at_ms).await?.map(|notice| (
            notice.status,
            notice.outcome,
            notice.attempts
        )),
        Some((NoticeStatus::Sent, Some(NoticeOutcome::Sent), 1))
    );

    Ok(())
}

#[tokio::test]
async fn a_milestone_reopened_before_its_notice_goes_out_ends_it_and_its_next_close_is_told()
-> TestResult {
    // Arrange
    let harness = Harness::new().await?;
    let notifier = Arc::new(RecordingNotifier::default());
    let worker = worker(&harness, &notifier);
    let first = finish_the_last_task(&harness, "Pick model").await?;
    harness
        .service
        .reopen_milestone(&harness.project, &octocat(), 1)
        .await?;
    harness.clock.advance(1);
    let second = finish_the_last_task(&harness, "Build oven").await?;

    // Act
    let round = worker.round().await;

    // Assert
    assert_eq!(
        round,
        Round {
            obsolete: 1,
            sent: 1,
            ..Round::default()
        }
    );
    assert_eq!(notifier.closures().len(), 1);
    assert_eq!(notifier.closures()[0].milestone.closed_at_ms, second);
    assert_eq!(notifier.closures()[0].milestone.done, 2);
    assert_eq!(
        stored_closure(&harness, first)
            .await?
            .map(|notice| (notice.status, notice.attempts)),
        Some((NoticeStatus::Obsolete, 0))
    );

    Ok(())
}

#[tokio::test]
async fn a_closure_notice_is_retried_after_a_doubling_backoff_then_given_up_and_a_skip_ends_it()
-> TestResult {
    // Arrange
    let harness = Harness::new().await?;
    let notifier = Arc::new(RecordingNotifier::answering(
        std::iter::repeat_n(Err(NotifyFailure::Unreachable), 5).collect(),
    ));
    let retrying = worker(&harness, &notifier);
    let failing = finish_the_last_task(&harness, "Pick model").await?;

    // Act: the first attempt, then the others each after its backoff.
    let mut rounds = Vec::new();
    for backoff_ms in [0, MINUTE_MS, 2 * MINUTE_MS, 4 * MINUTE_MS, 8 * MINUTE_MS] {
        harness.clock.advance(backoff_ms);
        rounds.push(retrying.round().await);
        assert_eq!(retrying.round().await, Round::default(), "no early attempt");
    }
    let skipping = Arc::new(RecordingNotifier::answering(vec![Ok(
        NoticeOutcome::OptedOut,
    )]));
    let skipper = worker(&harness, &skipping);
    harness
        .service
        .reopen_milestone(&harness.project, &octocat(), 1)
        .await?;
    harness.clock.advance(1);
    let opt_out_close = finish_the_last_task(&harness, "Build oven").await?;
    let opt_out = skipper.round().await;

    // Assert
    let retried: Vec<u64> = rounds.iter().map(|round| round.retried).collect();
    let failed: Vec<u64> = rounds.iter().map(|round| round.failed).collect();
    assert_eq!(retried, [1, 1, 1, 1, 0]);
    assert_eq!(failed, [0, 0, 0, 0, 1]);
    assert_eq!(notifier.closures().len(), 5);
    assert_eq!(
        stored_closure(&harness, failing)
            .await?
            .map(|notice| (notice.status, notice.attempts)),
        Some((NoticeStatus::Failed, 5))
    );
    assert_eq!(
        opt_out,
        Round {
            skipped: 1,
            ..Round::default()
        }
    );
    assert_eq!(
        stored_closure(&harness, opt_out_close)
            .await?
            .map(|notice| (notice.status, notice.outcome)),
        Some((NoticeStatus::Skipped, Some(NoticeOutcome::OptedOut)))
    );

    Ok(())
}

#[tokio::test]
async fn the_task_sleeps_until_the_earliest_notice_of_either_kind_is_due() -> TestResult {
    // Arrange
    let harness = Harness::new().await?;
    let notifier = Arc::new(RecordingNotifier::default());
    let worker = worker(&harness, &notifier);
    file(&harness, "Pick model", Some(required("Which model?"))).await?;
    let questions = worker.round().await;
    let question_only = worker.pause(&questions).await;
    harness
        .service
        .cancel_open_task(&harness.project, &octocat(), 1, ("Not needed", None))
        .await?;

    // Act
    let closure_first = worker.pause(&Round::default()).await;

    // Assert
    assert_eq!(question_only, Some(Duration::from_millis(DELAY_MS)));
    assert_eq!(closure_first, Some(Duration::from_secs(1)));

    Ok(())
}

#[tokio::test]
async fn a_store_that_fails_after_the_round_pauses_for_the_retry_time() {
    // Arrange
    let worker = Worker::new(
        (
            Arc::new(FailingStore::default()),
            Arc::new(crate::clock::test_support::ManualClock::new()),
            Arc::new(RecordingNotifier::default()),
        ),
        (DELAY_MS, STALE_AFTER_MS),
        Arc::new(Notify::new()),
        Duration::from_secs(9),
    );

    // Act
    let pause = worker.pause(&Round::default()).await;

    // Assert
    assert_eq!(pause, Some(Duration::from_secs(9)));
}

/// How long a claim is quiet before it is stale: one millisecond more than
/// the threshold.
const QUIET_MS: u64 = STALE_AFTER_MS + 1;

/// Makes `hubot` a member of the project.
async fn admit_hubot(harness: &Harness) -> TestResult {
    harness.store.join(&harness.project.project, STRANGER).await
}

/// Files `title` and claims it as `holder`, a member, and returns its number
/// and the claim's id.
async fn hold(harness: &Harness, title: &str, holder: &Account) -> TestResult<(u64, String)> {
    let created = harness
        .service
        .create_task(
            &access(holder.github_id, harness.project.project.owner, PROJECT_KEY)?,
            holder,
            &TaskRequest {
                spike: ag_sync_types::spike::Draft::default(),
                acceptance_criteria: vec!["It works".to_owned()],
                brief: format!("Goal of {title}\nDone when it works"),
                claim: true,
                depends_on: Vec::new(),
                follows_up: None,
                found_in: None,
                human_input: Some(Forecast::none()),
                kind: TaskKind::Task,
                links: Vec::new(),
                milestone: 1,
                not_duplicates: Vec::new(),
                repository: None,
                session: None,
                title: title.to_owned(),
                worker: None,
            },
        )
        .await?;

    Ok((created.task.number, created.claim_id.unwrap_or_default()))
}

/// The repository of the pull requests that tasks link.
const REPOSITORY: &str = "acme/app";

/// The address of pull request 12 of [`REPOSITORY`].
const PULL: &str = "https://github.com/acme/app/pull/12";

/// Files and claims `title` as octocat, linking [`PULL`], then makes the
/// project list [`REPOSITORY`]. The task was filed before the list had one, so
/// it names none, which keeps a merge from finishing it. Returns its number.
async fn hold_linking(harness: &Harness, title: &str) -> TestResult<u64> {
    let (task, _) = hold(harness, title, &octocat()).await?;
    harness
        .service
        .change_repositories(
            &harness.project,
            &octocat(),
            (&[REPOSITORY.to_owned()], &[]),
            None,
        )
        .await?;
    harness
        .store
        .change_task_links(
            &harness.project,
            task,
            LinkChange {
                add: vec![TaskLink {
                    label: None,
                    target: PULL.to_owned(),
                }],
                remove: Vec::new(),
            },
            &octocat(),
            None,
            harness.clock.now_ms(),
        )
        .await?;

    Ok(task)
}

/// Makes task `task` name [`REPOSITORY`], so that a merge finishes it.
async fn name_repository(harness: &Harness, task: u64) -> TestResult {
    harness
        .service
        .set_task_repository(&harness.project, &octocat(), task, (REPOSITORY, None))
        .await?;

    Ok(())
}

/// Tells the service that [`PULL`] closed, `merged` or not.
async fn close_pull(harness: &Harness, merged: bool) -> TestResult<AppliedCounts> {
    let closed = ClosedPullRequest {
        closed_at_ms: harness.clock.now_ms(),
        into_default_branch: true,
        merged,
        number: 12,
        repository: REPOSITORY.to_owned(),
    };

    harness
        .service
        .pull_request_closed(&closed, &[octocat().github_id])
        .await
}

/// Returns the merged pull request of each stale-claim notice sent through
/// `notifier`, in order.
fn merged_named(notifier: &RecordingNotifier) -> Vec<Option<String>> {
    notifier
        .stale_claims()
        .into_iter()
        .map(|notice| notice.merged_pull_request)
        .collect()
}

/// Marks octocat's live claim `claim_id` on task `task` held on purpose until
/// `until_ms`, with the note that carries the mark.
async fn mark_held(harness: &Harness, task: u64, claim_id: &str, until_ms: u64) -> TestResult {
    harness
        .store
        .add_note(
            &harness.project,
            task,
            SecretHash::of(claim_id),
            &octocat(),
            Note {
                held: HeldChange::Until(until_ms),
                text: "Waits for review".to_owned(),
            },
            harness.clock.now_ms(),
        )
        .await?;

    Ok(())
}

/// Returns the stale-claim notice of task `task` for the claim quiet since
/// `quiet_since_ms`, as the store keeps it.
async fn stored_stale(
    harness: &Harness,
    task: u64,
    quiet_since_ms: u64,
    reminder: bool,
) -> TestResult<Option<Notice<StaleKey>>> {
    harness
        .store
        .stale_notice(
            &harness.project.project,
            StaleKey {
                task,
                quiet_since_ms,
                reminder,
            },
        )
        .await
}

#[tokio::test]
async fn a_claim_that_turns_stale_is_told_to_its_holder_once_and_reminded_once_after_a_longer_interval()
-> TestResult {
    // Arrange
    let harness = Harness::new().await?;
    let notifier = Arc::new(RecordingNotifier::default());
    let worker = worker(&harness, &notifier);
    let claimed_at_ms = harness.clock.now_ms();
    let (task, _) = hold(&harness, "Pick model", &octocat()).await?;

    // Act
    let fresh = worker.round().await;
    harness.clock.advance(STALE_AFTER_MS);
    let at_the_threshold = worker.round().await;
    harness.clock.advance(1);
    let turned = worker.round().await;
    let repeated = worker.round().await;
    harness.clock.advance(STALE_CLAIM_REMINDER_MS - 1);
    let early = worker.round().await;
    harness.clock.advance(1);
    let reminded = worker.round().await;
    harness.clock.advance(10 * STALE_CLAIM_REMINDER_MS);
    let later = worker.round().await;

    // Assert
    assert_eq!(fresh, Round::default());
    assert_eq!(
        at_the_threshold,
        Round::default(),
        "a claim quiet for exactly the threshold is not stale"
    );
    assert_eq!(
        turned,
        Round {
            inserted: 2,
            sent: 1,
            ..Round::default()
        }
    );
    assert_eq!(repeated, Round::default(), "the first notice is sent once");
    assert_eq!(early, Round::default(), "the reminder waits its interval");
    assert_eq!(
        reminded,
        Round {
            sent: 1,
            ..Round::default()
        }
    );
    assert_eq!(later, Round::default(), "no third notice follows");
    let stale = notifier.stale_claims();
    assert_eq!(
        stale
            .iter()
            .map(|notice| notice.reminder)
            .collect::<Vec<_>>(),
        [false, true]
    );
    for notice in &stale {
        assert_eq!(notice.holder_github_id, octocat().github_id);
        assert_eq!(notice.project.key, PROJECT_KEY);
        assert_eq!(notice.task.number, task);
        assert_eq!(notice.task.title, "Pick model");
        assert_eq!(notice.claimed_at_ms, claimed_at_ms);
        assert_eq!(notice.last_activity_at_ms, claimed_at_ms);
        assert_eq!(notice.stale_after_ms, STALE_AFTER_MS);
        assert_eq!(notice.notice_id.len(), 64);
    }
    assert_ne!(stale[0].notice_id, stale[1].notice_id);
    assert_eq!(notifier.sent().len() + notifier.closures().len(), 0);
    for reminder in [false, true] {
        assert_eq!(
            stored_stale(&harness, task, claimed_at_ms, reminder)
                .await?
                .map(|notice| (notice.status, notice.outcome, notice.attempts)),
            Some((NoticeStatus::Sent, Some(NoticeOutcome::Sent), 1))
        );
    }

    Ok(())
}

#[tokio::test]
async fn a_stale_claim_notice_goes_to_its_holder_alone() -> TestResult {
    // Arrange
    let harness = Harness::new().await?;
    admit_hubot(&harness).await?;
    let notifier = Arc::new(RecordingNotifier::default());
    let worker = worker(&harness, &notifier);
    let (other, _) = hold(&harness, "Build oven", &hubot()).await?;
    harness.clock.advance(1_000);
    let (own, _) = hold(&harness, "Pick model", &octocat()).await?;

    // Act: the first claim turns stale while the second is still quiet.
    harness.clock.advance(STALE_AFTER_MS);
    let first = worker.round().await;
    let told_first: Vec<(u64, u64)> = notifier
        .stale_claims()
        .iter()
        .map(|notice| (notice.task.number, notice.holder_github_id))
        .collect();
    harness.clock.advance(1_000);
    let second = worker.round().await;
    harness.clock.advance(STALE_CLAIM_REMINDER_MS);
    let reminders = worker.round().await;

    // Assert
    assert_eq!(first.sent, 1);
    assert_eq!(told_first, [(other, STRANGER)]);
    assert_eq!(second.sent, 1);
    assert_eq!(reminders.sent, 2);
    let mut told: Vec<(u64, u64, bool)> = notifier
        .stale_claims()
        .iter()
        .map(|notice| (notice.task.number, notice.holder_github_id, notice.reminder))
        .collect();
    told.sort_unstable();
    assert_eq!(
        told,
        [
            (other, STRANGER, false),
            (other, STRANGER, true),
            (own, octocat().github_id, false),
            (own, octocat().github_id, true),
        ],
        "each claim's notices go to the account that holds it, never to the owner for another's"
    );

    Ok(())
}

#[tokio::test]
async fn activity_before_a_claim_is_stale_postpones_its_notice_and_before_the_reminder_ends_it()
-> TestResult {
    // Arrange
    let harness = Harness::new().await?;
    let notifier = Arc::new(RecordingNotifier::default());
    let worker = worker(&harness, &notifier);
    let (task, claim_id) = hold(&harness, "Pick model", &octocat()).await?;
    let claimed_at_ms = harness.clock.now_ms();

    // Act: a note just before the claim turns stale, then quiet.
    harness.clock.advance(STALE_AFTER_MS);
    harness
        .service
        .add_note(
            &harness.project,
            &octocat(),
            task,
            &claim_id,
            ("Still going", None),
        )
        .await?;
    let noted_at_ms = harness.clock.now_ms();
    let recorded = worker.round().await;
    harness.clock.advance(1);
    let postponed = worker.round().await;
    harness.clock.advance(STALE_AFTER_MS);
    let turned = worker.round().await;
    // A note after the first notice, just before its reminder is due, ends
    // the reminder without a call.
    harness.clock.advance(STALE_CLAIM_REMINDER_MS - 1_000);
    harness
        .service
        .add_note(
            &harness.project,
            &octocat(),
            task,
            &claim_id,
            ("Back", None),
        )
        .await?;
    let second_noted_at_ms = harness.clock.now_ms();
    let after_note = worker.round().await;
    harness.clock.advance(1_000);
    let ended = worker.round().await;
    harness.clock.advance(STALE_AFTER_MS);
    let again = worker.round().await;

    // Assert
    assert_eq!(recorded, Round::default());
    assert_eq!(postponed, Round::default(), "the note moved the moment");
    assert_eq!(
        turned,
        Round {
            inserted: 2,
            sent: 1,
            ..Round::default()
        }
    );
    assert_eq!(
        after_note,
        Round::default(),
        "the claim is not stale after the note"
    );
    assert_eq!(
        ended,
        Round {
            obsolete: 1,
            ..Round::default()
        },
        "the reminder of the old quiet ends, and the claim is stale again only after the threshold"
    );
    assert_eq!(
        again,
        Round {
            inserted: 2,
            sent: 1,
            ..Round::default()
        },
        "a claim that goes stale again is told of afresh"
    );
    assert_eq!(
        stored_stale(&harness, task, noted_at_ms, true)
            .await?
            .map(|notice| (notice.status, notice.attempts)),
        Some((NoticeStatus::Obsolete, 0))
    );
    assert!(
        stored_stale(&harness, task, claimed_at_ms, false)
            .await?
            .is_none(),
        "the claim was never stale before the note"
    );
    assert_eq!(
        stored_stale(&harness, task, second_noted_at_ms, false)
            .await?
            .map(|notice| notice.status),
        Some(NoticeStatus::Sent)
    );
    assert_eq!(notifier.stale_claims().len(), 2);

    Ok(())
}

#[tokio::test]
async fn a_claim_that_ends_before_its_reminder_is_due_sends_no_reminder() -> TestResult {
    // Arrange
    let harness = Harness::new().await?;
    let notifier = Arc::new(RecordingNotifier::default());
    let worker = worker(&harness, &notifier);
    let (released, release_id) = hold(&harness, "Pick model", &octocat()).await?;
    let (finished, finish_id) = hold(&harness, "Build oven", &octocat()).await?;
    let (canceled, _) = hold(&harness, "Paint door", &octocat()).await?;
    harness.clock.advance(QUIET_MS);
    let turned = worker.round().await;
    harness
        .service
        .release_task(&harness.project, &octocat(), released, &release_id, None)
        .await?;
    harness
        .service
        .finish_task(
            &harness.project,
            &octocat(),
            finished,
            &finish_id,
            ("Done", None, false, None),
            None,
        )
        .await?;
    harness
        .service
        .cancel_open_task(&harness.project, &octocat(), canceled, ("Not needed", None))
        .await?;

    // Act
    harness.clock.advance(STALE_CLAIM_REMINDER_MS);
    let ended = worker.round().await;

    // Assert
    assert_eq!(turned.sent, 3);
    assert_eq!(
        ended,
        Round {
            obsolete: 3,
            ..Round::default()
        }
    );
    assert_eq!(notifier.stale_claims().len(), 3, "no reminder was sent");

    Ok(())
}

#[tokio::test]
async fn both_notices_name_the_pull_request_whose_merge_was_noted_before_the_claim_went_stale()
-> TestResult {
    // Arrange
    let harness = Harness::new().await?;
    let notifier = Arc::new(RecordingNotifier::default());
    let worker = worker(&harness, &notifier);
    hold_linking(&harness, "Pick model").await?;
    let applied = close_pull(&harness, true).await?;

    // Act
    harness.clock.advance(QUIET_MS);
    worker.round().await;
    harness.clock.advance(STALE_CLAIM_REMINDER_MS);
    worker.round().await;

    // Assert
    assert_eq!(applied.noted, 1);
    assert_eq!(
        merged_named(&notifier),
        [Some(PULL.to_owned()), Some(PULL.to_owned())]
    );

    Ok(())
}

#[tokio::test]
async fn a_merge_noted_after_the_first_notice_sends_nothing_extra_and_the_reminder_names_it()
-> TestResult {
    // Arrange
    let harness = Harness::new().await?;
    let notifier = Arc::new(RecordingNotifier::default());
    let worker = worker(&harness, &notifier);
    hold_linking(&harness, "Pick model").await?;
    harness.clock.advance(QUIET_MS);
    worker.round().await;

    // Act
    let applied = close_pull(&harness, true).await?;
    let noted = worker.round().await;
    harness.clock.advance(STALE_CLAIM_REMINDER_MS);
    worker.round().await;

    // Assert
    assert_eq!(applied.noted, 1);
    assert_eq!(noted, Round::default(), "the note sends nothing by itself");
    assert_eq!(merged_named(&notifier), [None, Some(PULL.to_owned())]);

    Ok(())
}

#[tokio::test]
async fn a_pull_request_that_closed_without_merging_is_not_named() -> TestResult {
    // Arrange
    let harness = Harness::new().await?;
    let notifier = Arc::new(RecordingNotifier::default());
    let worker = worker(&harness, &notifier);
    hold_linking(&harness, "Pick model").await?;
    let applied = close_pull(&harness, false).await?;

    // Act
    harness.clock.advance(QUIET_MS);
    worker.round().await;

    // Assert
    assert_eq!(applied.noted, 1);
    assert_eq!(merged_named(&notifier), [None]);

    Ok(())
}

#[tokio::test]
async fn a_task_its_merge_finished_before_a_notice_is_due_sends_none() -> TestResult {
    // Arrange: a first notice that waits for its second attempt.
    let harness = Harness::new().await?;
    let notifier = Arc::new(RecordingNotifier::answering(vec![Err(
        NotifyFailure::Unreachable,
    )]));
    let worker = worker(&harness, &notifier);
    // Another open task, which keeps the finish from closing the milestone.
    file(&harness, "Build oven", None).await?;
    let task = hold_linking(&harness, "Pick model").await?;
    name_repository(&harness, task).await?;
    harness.clock.advance(QUIET_MS);
    let failed = worker.round().await;
    let applied = close_pull(&harness, true).await?;

    // Act: the second attempt and the reminder both come due.
    harness.clock.advance(STALE_CLAIM_REMINDER_MS);
    let ended = worker.round().await;

    // Assert
    assert_eq!(failed.retried, 1);
    assert_eq!(applied.finished, 1);
    assert_eq!(
        ended,
        Round {
            obsolete: 2,
            ..Round::default()
        }
    );
    assert_eq!(
        notifier.stale_claims().len(),
        1,
        "only the failed attempt reached the notifier"
    );

    Ok(())
}

#[tokio::test]
async fn a_task_its_merge_finished_before_its_claim_went_stale_records_no_notice() -> TestResult {
    // Arrange
    let harness = Harness::new().await?;
    let notifier = Arc::new(RecordingNotifier::default());
    let worker = worker(&harness, &notifier);
    // Another open task, which keeps the finish from closing the milestone.
    file(&harness, "Build oven", None).await?;
    let task = hold_linking(&harness, "Pick model").await?;
    name_repository(&harness, task).await?;
    let applied = close_pull(&harness, true).await?;

    // Act
    harness.clock.advance(QUIET_MS);
    let quiet = worker.round().await;

    // Assert
    assert_eq!(applied.finished, 1);
    assert_eq!((quiet.inserted, quiet.sent), (0, 0));
    assert_eq!(merged_named(&notifier), Vec::<Option<String>>::new());

    Ok(())
}

#[tokio::test]
async fn the_holder_of_a_stale_claim_who_is_no_member_is_not_told() -> TestResult {
    // Arrange
    let harness = Harness::new().await?;
    admit_hubot(&harness).await?;
    let notifier = Arc::new(RecordingNotifier::default());
    let worker = worker(&harness, &notifier);
    hold(&harness, "Build oven", &hubot()).await?;
    harness.clock.advance(QUIET_MS);
    let told = worker.round().await;
    harness
        .store
        .leave(&harness.project.project, STRANGER)
        .await?;
    harness.clock.advance(QUIET_MS);
    let left = worker.round().await;
    harness.clock.advance(STALE_CLAIM_REMINDER_MS);
    let reminder = worker.round().await;

    // Assert
    assert_eq!(told.sent, 1);
    assert_eq!(left, Round::default());
    assert_eq!(
        reminder,
        Round {
            obsolete: 1,
            ..Round::default()
        },
        "the reminder of a holder who left ends without a call"
    );
    assert_eq!(notifier.stale_claims().len(), 1);

    Ok(())
}

#[tokio::test]
async fn a_claim_that_is_stale_while_its_holder_is_no_member_records_no_notice() -> TestResult {
    // Arrange
    let harness = Harness::new().await?;
    admit_hubot(&harness).await?;
    let notifier = Arc::new(RecordingNotifier::default());
    let worker = worker(&harness, &notifier);
    hold(&harness, "Build oven", &hubot()).await?;
    harness
        .store
        .leave(&harness.project.project, STRANGER)
        .await?;
    harness.clock.advance(QUIET_MS);

    // Act
    let round = worker.round().await;

    // Assert
    assert_eq!(round, Round::default());
    assert_eq!(notifier.stale_claims().len(), 0);

    Ok(())
}

#[tokio::test]
async fn a_claim_held_on_purpose_is_told_of_only_once_its_date_passes() -> TestResult {
    // Arrange
    let harness = Harness::new().await?;
    let notifier = Arc::new(RecordingNotifier::default());
    let worker = worker(&harness, &notifier);
    let (task, claim_id) = hold(&harness, "Waits for review", &octocat()).await?;
    let until_ms = harness.clock.now_ms() + 3 * STALE_AFTER_MS;
    mark_held(&harness, task, &claim_id, until_ms).await?;

    // Act
    harness.clock.advance(QUIET_MS);
    let quiet = worker.round().await;
    let waiting = worker.pause(&quiet).await;
    harness.clock.advance(until_ms - harness.clock.now_ms() - 1);
    let just_before = worker.round().await;
    harness.clock.advance(1);
    let passed = worker.round().await;

    // Assert
    assert_eq!(quiet, Round::default(), "a held claim is not stale");
    assert_eq!(
        waiting,
        Some(Duration::from_millis(2 * STALE_AFTER_MS - 1)),
        "the task sleeps until the date passes"
    );
    assert_eq!(just_before, Round::default());
    assert_eq!(
        passed,
        Round {
            inserted: 2,
            sent: 1,
            ..Round::default()
        }
    );

    Ok(())
}

#[tokio::test]
async fn a_claim_marked_held_after_its_notice_is_told_of_again_once_the_date_passes() -> TestResult
{
    // Arrange: a claim that was told of as stale is marked held on purpose.
    let harness = Harness::new().await?;
    let notifier = Arc::new(RecordingNotifier::default());
    let worker = worker(&harness, &notifier);
    let (task, claim_id) = hold(&harness, "Waits for review", &octocat()).await?;
    let claimed_at_ms = harness.clock.now_ms();
    harness.clock.advance(QUIET_MS);
    let turned = worker.round().await;
    let marked_at_ms = harness.clock.now_ms();
    let until_ms = harness.clock.now_ms() + 2 * STALE_CLAIM_REMINDER_MS;
    mark_held(&harness, task, &claim_id, until_ms).await?;

    // Act
    harness.clock.advance(STALE_CLAIM_REMINDER_MS);
    let held = worker.round().await;
    harness.clock.advance(STALE_CLAIM_REMINDER_MS);
    let passed = worker.round().await;
    let repeated = worker.round().await;

    // Assert
    assert_eq!(turned.sent, 1);
    assert_eq!(
        held,
        Round {
            obsolete: 1,
            ..Round::default()
        },
        "the reminder of the first quiet ends"
    );
    assert_eq!(
        passed,
        Round {
            inserted: 2,
            sent: 1,
            ..Round::default()
        },
        "the claim goes stale afresh when the date passes"
    );
    assert_eq!(repeated, Round::default());
    assert!(
        stored_stale(&harness, task, until_ms, false)
            .await?
            .is_some()
    );
    assert_eq!(
        notifier
            .stale_claims()
            .iter()
            .map(|notice| notice.last_activity_at_ms)
            .collect::<Vec<_>>(),
        [claimed_at_ms, marked_at_ms],
        "the note that marks the claim is its last activity"
    );

    Ok(())
}

#[tokio::test]
async fn a_claim_taken_over_before_its_reminder_tells_the_new_holder_alone() -> TestResult {
    // Arrange: the owner allows takeovers, and `hubot` is told of a claim.
    let harness = Harness::new().await?;
    admit_hubot(&harness).await?;
    let notifier = Arc::new(RecordingNotifier::default());
    let worker = worker(&harness, &notifier);
    let (task, _) = hold(&harness, "Build oven", &hubot()).await?;
    harness.clock.advance(QUIET_MS);
    let turned = worker.round().await;
    harness
        .store
        .set_decision(
            &harness.project,
            (Topic::Takeover, "Take stale claims over"),
            &octocat(),
            harness.clock.now_ms(),
        )
        .await?;
    harness
        .service
        .claim_task(&harness.project, &octocat(), task, None, true, None)
        .await?;

    // Act: the new claim turns stale, then the old and the new reminder
    // come due.
    let taken = worker.round().await;
    harness.clock.advance(QUIET_MS);
    let turned_again = worker.round().await;
    harness.clock.advance(STALE_CLAIM_REMINDER_MS - QUIET_MS);
    let old_reminder = worker.round().await;
    harness.clock.advance(QUIET_MS);
    let new_reminder = worker.round().await;

    // Assert
    assert_eq!(turned.sent, 1);
    assert_eq!(taken, Round::default());
    assert_eq!(turned_again.sent, 1);
    assert_eq!(
        old_reminder,
        Round {
            obsolete: 1,
            ..Round::default()
        },
        "the reminder of the claim that was taken over ends without a call"
    );
    assert_eq!(new_reminder.sent, 1);
    let told: Vec<(u64, bool)> = notifier
        .stale_claims()
        .iter()
        .map(|notice| (notice.holder_github_id, notice.reminder))
        .collect();
    assert_eq!(
        told,
        [
            (STRANGER, false),
            (octocat().github_id, false),
            (octocat().github_id, true),
        ]
    );

    Ok(())
}

#[tokio::test]
async fn a_stale_claim_notice_is_retried_after_a_doubling_backoff_then_given_up_and_a_skip_ends_it()
-> TestResult {
    // Arrange
    let harness = Harness::new().await?;
    let notifier = Arc::new(RecordingNotifier::answering(
        std::iter::repeat_n(Err(NotifyFailure::Unreachable), 5).collect(),
    ));
    let retrying = worker(&harness, &notifier);
    let (failing, _) = hold(&harness, "Pick model", &octocat()).await?;
    let failing_activity_ms = harness.clock.now_ms();
    harness.clock.advance(QUIET_MS);

    // Act: the first attempt, then the others each after its backoff.
    let mut rounds = Vec::new();
    for backoff_ms in [0, MINUTE_MS, 2 * MINUTE_MS, 4 * MINUTE_MS, 8 * MINUTE_MS] {
        harness.clock.advance(backoff_ms);
        rounds.push(retrying.round().await);
        assert_eq!(
            retrying.round().await,
            Round {
                inserted: 0,
                ..Round::default()
            },
            "no early attempt"
        );
    }
    let skipping = Arc::new(RecordingNotifier::answering(vec![Ok(
        NoticeOutcome::OptedOut,
    )]));
    let skipper = worker(&harness, &skipping);
    let (opted_out, _) = hold(&harness, "Build oven", &octocat()).await?;
    let opted_out_activity_ms = harness.clock.now_ms();
    harness.clock.advance(QUIET_MS);
    let opt_out = skipper.round().await;

    // Assert
    let retried: Vec<u64> = rounds.iter().map(|round| round.retried).collect();
    let failed: Vec<u64> = rounds.iter().map(|round| round.failed).collect();
    assert_eq!(retried, [1, 1, 1, 1, 0]);
    assert_eq!(failed, [0, 0, 0, 0, 1]);
    assert_eq!(notifier.stale_claims().len(), 5);
    assert_eq!(
        stored_stale(&harness, failing, failing_activity_ms, false)
            .await?
            .map(|notice| (notice.status, notice.attempts)),
        Some((NoticeStatus::Failed, 5))
    );
    assert_eq!(
        opt_out,
        Round {
            inserted: 2,
            skipped: 1,
            ..Round::default()
        }
    );
    assert_eq!(
        stored_stale(&harness, opted_out, opted_out_activity_ms, false)
            .await?
            .map(|notice| (notice.status, notice.outcome)),
        Some((NoticeStatus::Skipped, Some(NoticeOutcome::OptedOut)))
    );

    Ok(())
}

#[tokio::test]
async fn the_task_sleeps_until_the_next_claim_turns_stale_then_until_its_reminder() -> TestResult {
    // Arrange
    let harness = Harness::new().await?;
    let notifier = Arc::new(RecordingNotifier::default());
    let worker = worker(&harness, &notifier);
    hold(&harness, "Pick model", &octocat()).await?;

    // Act
    let held = worker.round().await;
    let before_stale = worker.pause(&held).await;
    harness.clock.advance(QUIET_MS);
    let turned = worker.round().await;
    let before_reminder = worker.pause(&turned).await;

    // Assert
    assert_eq!(before_stale, Some(Duration::from_millis(QUIET_MS)));
    assert_eq!(
        before_reminder,
        Some(Duration::from_millis(STALE_CLAIM_REMINDER_MS))
    );

    Ok(())
}

#[tokio::test]
async fn the_task_sleeps_until_the_earliest_of_a_projects_claims_turns_stale() -> TestResult {
    // Arrange
    let harness = Harness::new().await?;
    let notifier = Arc::new(RecordingNotifier::default());
    let worker = worker(&harness, &notifier);
    hold(&harness, "Pick model", &octocat()).await?;
    harness.clock.advance(MINUTE_MS);
    hold(&harness, "Build oven", &octocat()).await?;

    // Act
    let held = worker.round().await;
    let pause = worker.pause(&held).await;

    // Assert
    assert_eq!(held, Round::default());
    assert_eq!(pause, Some(Duration::from_millis(QUIET_MS - MINUTE_MS)));

    Ok(())
}

#[tokio::test]
async fn the_task_tells_a_claim_that_turns_stale_without_any_write() -> TestResult {
    // Arrange
    let harness = Harness::new().await?;
    let notifier = Arc::new(RecordingNotifier::default());
    let worker = Worker::new(
        (
            Arc::clone(&harness.store) as Arc<dyn Store>,
            Arc::new(harness.clock.clone()),
            Arc::clone(&notifier) as Arc<dyn crate::notifier::Notifier>,
        ),
        (DELAY_MS, 100),
        Arc::new(Notify::new()),
        Duration::from_secs(60),
    );
    hold(&harness, "Pick model", &octocat()).await?;
    let running = tokio::spawn(worker.run());

    // Act
    tokio::time::sleep(Duration::from_millis(100)).await;
    let at_start = notifier.stale_claims().len();
    harness.clock.advance(101);
    tokio::time::sleep(Duration::from_millis(1_300)).await;
    let when_stale = notifier.stale_claims().len();
    running.abort();

    // Assert
    assert_eq!(at_start, 0, "the claim is not stale at start");
    assert_eq!(when_stale, 1, "the task sleeps until the claim turns stale");

    Ok(())
}

#[path = "question_notices_digest_test.rs"]
mod digest;
#[path = "question_notices_failure_test.rs"]
mod failure;
#[path = "question_notices_release_test.rs"]
mod release;
#[path = "question_notices_time_test.rs"]
mod time;
