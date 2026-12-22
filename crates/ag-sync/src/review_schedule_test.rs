//! The review scheduler over the in-memory store and a clock the suites
//! move.

use std::sync::Arc;
use std::time::Duration;

use ag_sync_types::model::{MilestoneStatus, TaskKind};
use ag_sync_types::review::{
    Commit, Finding, Lens, Outcome, Report, ReviewRecord, Schedule, Severity,
};

use super::{MAX_PAUSE, Round, Worker};
use crate::clock::Clock;
use crate::domain::refusal::SyncError;
use crate::domain::secret::SecretHash;
use crate::domain::task::{Finish, KindChange};
use crate::service::test_support::{Harness, hubot, octocat};
use crate::store::contract::support_test::{
    at, claim, create_tasks, key, new_milestone, new_task, new_task_in,
};
use crate::store::test_support::FailingStore;
use crate::store::{NewTask, Store, TaskView};

/// Result type of the suite.
type TestResult<Value = ()> = Result<Value, SyncError>;

/// One day, in milliseconds.
const DAY_MS: u64 = 24 * 60 * 60 * 1_000;

/// Returns the enabled schedule of `lens` that files in milestone
/// `milestone` every 14 days with a four-hour box.
fn schedule(lens: Lens, milestone: u64) -> Schedule {
    Schedule {
        enabled: true,
        every_days: 14,
        lens,
        milestone,
        next_due_at_ms: None,
        on_dependency_change: false,
        scope: "Advisories and secrets.".to_owned(),
        time_box_hours: 4,
    }
}

/// Returns the worker over `harness`'s store and clock.
fn worker(harness: &Harness) -> Worker {
    Worker::new(
        (
            Arc::clone(&harness.store) as Arc<dyn Store>,
            Arc::new(harness.clock.clone()),
            Arc::clone(&harness.service),
        ),
        Duration::from_secs(7),
    )
}

/// Has the owner keep the schedule of `lens` in milestone 1.
async fn keep(harness: &Harness, lens: Lens) -> TestResult {
    harness
        .store
        .set_review_schedule(
            &harness.project,
            &schedule(lens, 1),
            &octocat(),
            harness.clock.now_ms(),
        )
        .await?;

    Ok(())
}

/// Has `hubot` hold task `number` and finish it with `result_url`, and
/// returns the `seq` of its finish.
async fn finish(harness: &Harness, number: u64, result_url: Option<&str>) -> TestResult<u64> {
    let proof = format!("clm_{number}");
    let review =
        (read(harness, number).await?.entry.task.kind == TaskKind::Review).then(|| Report {
            commits: vec![Commit {
                commit: "0a1b2c3".to_owned(),
                repository: "octocat/app".to_owned(),
            }],
            ..Report::default()
        });
    harness
        .store
        .claim_task(&key()?, number, claim(hubot(), &proof, at(0), false)?)
        .await?;
    harness
        .store
        .finish_task(
            &key()?,
            number,
            SecretHash::of(&proof),
            &hubot(),
            Finish::new("Done", result_url)?.with_review(review),
            harness.clock.now_ms(),
        )
        .await?;

    Ok(harness.store.changes(&key()?, 0, 1).await?.latest_seq)
}

/// Returns task `number`, as its owner reads it.
async fn read(harness: &Harness, number: u64) -> TestResult<TaskView> {
    harness.store.task(&key()?, number, None).await
}

#[tokio::test]
async fn a_due_lens_is_filed_once_with_the_facts_since_its_last_review_and_never_twice_while_open()
-> TestResult {
    // Arrange: a task done with its pull request, a bug still open, and the
    // security lens scheduled and never reviewed.
    let harness = Harness::new().await?;
    create_tasks(harness.store.as_ref(), &["Rotate the key"]).await?;
    harness
        .store
        .create_task(
            &key()?,
            NewTask {
                kind: KindChange {
                    kind: TaskKind::Bug,
                    ..KindChange::default()
                },
                ..new_task("Crash on login")?
            },
        )
        .await?;
    finish(&harness, 1, Some("https://example.test/pull/1")).await?;
    keep(&harness, Lens::Security).await?;
    let worker = worker(&harness);

    // Act
    let first = worker.round().await;
    let review = read(&harness, 3).await?;
    let quiet = worker.round().await;
    harness.clock.advance(14 * DAY_MS);
    let open = worker.round().await;
    let tasks = harness.store.overview(&key()?, 0, 0, at(0)).await?.open;

    // Assert
    assert_eq!(
        first,
        Round {
            filed: 1,
            ..Round::default()
        }
    );
    let task = &review.entry.task;
    assert_eq!(task.kind, TaskKind::Review);
    assert_eq!(task.title, "Security review");
    assert_eq!(task.created_by, "octocat");
    for line in [
        "Review the project through the security lens. Advisories and secrets.",
        "`since_seq=0`",
        "Tasks done since: 1.",
        "- #1 Rotate the key (https://example.test/pull/1)",
        "Bugs opened since and still open: 1 of 1 open.",
        "- #2 Crash on login",
    ] {
        assert!(task.brief.contains(line), "{line}: {}", task.brief);
    }
    assert_eq!(
        task.review
            .map(|review| (review.since_seq, review.since_ms)),
        Some((0, 0))
    );
    assert_eq!(quiet, Round::default(), "nothing is due until its time");
    assert_eq!(
        open,
        Round {
            open: 1,
            ..Round::default()
        }
    );
    assert_eq!(
        tasks
            .iter()
            .map(|entry| entry.task.number)
            .collect::<Vec<_>>(),
        [2, 3],
        "no second review while one is open"
    );

    Ok(())
}

#[tokio::test]
async fn the_next_review_counts_from_the_last_one_that_finished() -> TestResult {
    // Arrange: a review filed and finished, and a task done after it.
    let harness = Harness::new().await?;
    keep(&harness, Lens::Docs).await?;
    let worker = worker(&harness);
    worker.round().await;
    let finished_at = harness.clock.now_ms();
    let seq = finish(&harness, 1, None).await?;
    harness.clock.advance(3 * DAY_MS);
    create_tasks(harness.store.as_ref(), &["Fix the guide"]).await?;
    finish(&harness, 2, None).await?;
    harness.clock.advance(11 * DAY_MS);

    // Act
    let round = worker.round().await;
    let second = read(&harness, 3).await?;

    // Assert
    assert_eq!(
        round,
        Round {
            filed: 1,
            ..Round::default()
        }
    );
    assert_eq!(
        second
            .entry
            .task
            .review
            .map(|review| (review.since_seq, review.since_ms)),
        Some((seq, finished_at))
    );
    assert!(
        second.entry.task.brief.contains(&format!(
            "Since the last review of this lens, #1: `since_seq={seq}`"
        )),
        "{}",
        second.entry.task.brief
    );
    assert!(
        second
            .entry
            .task
            .brief
            .contains("\n- octocat/app at 0a1b2c3\n"),
        "{}",
        second.entry.task.brief
    );
    assert!(
        second
            .entry
            .task
            .brief
            .contains("Tasks done since: 1.\n- #2 Fix the guide"),
        "{}",
        second.entry.task.brief
    );

    Ok(())
}

#[tokio::test]
async fn the_brief_lists_the_earlier_findings_of_the_lens_that_are_still_open() -> TestResult {
    // Arrange: a review that filed eleven findings, one of them done since.
    let harness = Harness::new().await?;
    keep(&harness, Lens::Security).await?;
    let worker = worker(&harness);
    worker.round().await;
    let first = read(&harness, 1).await?;
    harness
        .store
        .claim_task(&key()?, 1, claim(hubot(), "clm_1", at(0), false)?)
        .await?;
    let mut findings = Vec::new();
    for position in 0..11 {
        let created = harness
            .store
            .create_task(
                &key()?,
                NewTask {
                    creator: hubot(),
                    follows_up: Some(1),
                    ..new_task_in(&format!("Patch parser {position}"), 1)?
                },
            )
            .await?;
        findings.push(Finding {
            outcome: Outcome::Filed(created.value.task.number),
            severity: Severity::High,
            title: format!("Parser {position}"),
        });
    }
    harness
        .store
        .finish_task(
            &key()?,
            1,
            SecretHash::of("clm_1"),
            &hubot(),
            Finish::new("Reviewed", None)?.with_review(Some(Report {
                findings,
                ..Report::default()
            })),
            harness.clock.now_ms(),
        )
        .await?;
    harness
        .store
        .claim_task(&key()?, 2, claim(hubot(), "clm_2", at(0), false)?)
        .await?;
    harness
        .store
        .finish_task(
            &key()?,
            2,
            SecretHash::of("clm_2"),
            &hubot(),
            Finish::new("Patched", None)?,
            harness.clock.now_ms(),
        )
        .await?;
    harness.clock.advance(15 * DAY_MS);

    // Act
    worker.round().await;
    let second = read(&harness, 13).await?;

    // Assert
    assert!(
        first
            .entry
            .task
            .brief
            .contains("Earlier findings of this lens still open: none.\n"),
        "{}",
        first.entry.task.brief
    );
    let brief = &second.entry.task.brief;
    assert!(
        brief.contains(
            "Earlier findings of this lens still open: 10.\n- #3 Patch parser 1\n- #4 Patch \
             parser 2\n"
        ),
        "{brief}"
    );
    assert!(
        brief.contains(
            "- #10 Patch parser 8\n- and 2 more: `project_context` and `search_tasks` list \
             them.\nA finding of yours that one of these already holds is not filed again: report \
             it in `review.findings` as `still_open` with its number, and file only what is new.\n"
        ),
        "{brief}"
    );
    assert!(!brief.contains("#2 Patch"), "a done task is not still open");

    Ok(())
}

#[tokio::test]
async fn a_restart_after_a_long_stop_files_no_second_review_of_a_lens_that_has_one_open()
-> TestResult {
    // Arrange: two lenses scheduled and a worker that stopped for a year.
    let harness = Harness::new().await?;
    keep(&harness, Lens::Security).await?;
    keep(&harness, Lens::Structure).await?;
    let before = worker(&harness);
    before.round().await;
    harness.clock.advance(400 * DAY_MS);
    let restarted = worker(&harness);

    // Act
    let round = restarted.round().await;
    let again = restarted.round().await;
    let count = harness
        .store
        .overview(&key()?, 0, 0, at(0))
        .await?
        .open
        .len();

    // Assert
    assert_eq!(
        round,
        Round {
            open: 2,
            ..Round::default()
        },
        "the reviews of the first run are open, so the long stop files none"
    );
    assert_eq!(again, Round::default());
    assert_eq!(count, 2);

    Ok(())
}

#[tokio::test]
async fn a_year_without_a_worker_files_one_review_and_not_a_backlog() -> TestResult {
    // Arrange: a lens scheduled long ago and never reviewed.
    let harness = Harness::new().await?;
    keep(&harness, Lens::Delivery).await?;
    harness.clock.advance(400 * DAY_MS);
    let worker = worker(&harness);

    // Act
    let round = worker.round().await;
    let again = worker.round().await;
    let count = harness
        .store
        .overview(&key()?, 0, 0, at(0))
        .await?
        .open
        .len();

    // Assert
    assert_eq!(
        round,
        Round {
            filed: 1,
            ..Round::default()
        }
    );
    assert_eq!(again, Round::default());
    assert_eq!(count, 1);

    Ok(())
}

#[tokio::test]
async fn the_board_lens_and_a_closed_home_file_no_task() -> TestResult {
    // Arrange: the board lens, and a docs lens whose home milestone closed.
    let harness = Harness::new().await?;
    harness
        .store
        .create_milestone(&key()?, new_milestone("Reviews")?)
        .await?;
    keep(&harness, Lens::Board).await?;
    harness
        .store
        .set_review_schedule(
            &harness.project,
            &schedule(Lens::Docs, 2),
            &octocat(),
            harness.clock.now_ms(),
        )
        .await?;
    harness
        .store
        .close_milestone(
            &key()?,
            2,
            (MilestoneStatus::Canceled, None),
            &octocat(),
            harness.clock.now_ms(),
        )
        .await?;
    let worker = worker(&harness);

    // Act
    let round = worker.round().await;
    let tasks = harness.store.overview(&key()?, 0, 0, at(0)).await?.open;
    let board = harness
        .store
        .review_records(&key()?, Lens::Board, 5)
        .await?;
    let expected = harness.service.board_health(&harness.project).await?;

    // Assert
    assert_eq!(
        round,
        Round {
            computed: 1,
            home_closed: 1,
            ..Round::default()
        }
    );
    assert_eq!(tasks, Vec::new());
    assert_eq!(
        board,
        [ReviewRecord::of_board(expected, harness.clock.now_ms())],
        "the board lens keeps how the board reads, once"
    );

    Ok(())
}

#[tokio::test]
async fn a_store_that_fails_interrupts_the_round_and_the_task_pauses_for_the_retry_time() {
    // Arrange
    let worker = Worker::new(
        (
            Arc::new(FailingStore::default()),
            Arc::new(crate::clock::test_support::ManualClock::new()),
            crate::service::test_support::failing_service(None),
        ),
        Duration::from_secs(7),
    );

    // Act
    let round = worker.round().await;
    let interrupted = worker.pause(&round).await;
    let failing_read = worker.pause(&Round::default()).await;

    // Assert
    assert!(round.interrupted);
    assert_eq!(interrupted, Duration::from_secs(7));
    assert_eq!(failing_read, Duration::from_secs(7));
}

#[tokio::test]
async fn the_task_sleeps_until_the_next_review_is_due_within_its_limits() -> TestResult {
    // Arrange
    let harness = Harness::new().await?;
    let worker = worker(&harness);
    let idle = worker.pause(&Round::default()).await;
    keep(&harness, Lens::Security).await?;
    worker.round().await;

    // Act
    let far = worker.pause(&Round::default()).await;
    harness.clock.advance(14 * DAY_MS - 30_000);
    let soon = worker.pause(&Round::default()).await;
    harness.clock.advance(30_000);
    let overdue = worker.pause(&Round::default()).await;

    // Assert
    assert_eq!(idle, MAX_PAUSE);
    assert_eq!(far, MAX_PAUSE);
    assert_eq!(soon, Duration::from_secs(30));
    assert_eq!(overdue, Duration::from_secs(1));

    Ok(())
}

#[tokio::test]
async fn the_task_runs_a_round_at_start() -> TestResult {
    // Arrange
    let harness = Harness::new().await?;
    keep(&harness, Lens::Security).await?;
    let running = tokio::spawn(worker(&harness).run());

    // Act
    tokio::time::sleep(Duration::from_millis(200)).await;
    running.abort();
    let tasks = harness.store.overview(&key()?, 0, 0, at(0)).await?.open;

    // Assert
    assert_eq!(tasks.len(), 1);
    assert_eq!(tasks[0].task.kind, TaskKind::Review);

    Ok(())
}
