//! The wait worker over the in-memory store, a recording notifier, and a
//! clock the suites move.

use std::sync::Arc;
use std::time::Duration;

use ag_sync_types::block::Request;
use ag_sync_types::limit::{WAIT_NOTICE_MIN_GAP_MS, WAIT_NOTICES_PER_RECIPIENT_DAY};
use ag_sync_types::model::{EventKind, Wait};
use tokio::sync::Notify;

use super::{MAX_PAUSE, Round, Worker};
use crate::clock::Clock;
use crate::clock::test_support::ManualClock;
use crate::domain::notice::{Notice, NoticeStatus, WaitKey};
use crate::domain::refusal::SyncError;
use crate::domain::wait::{DATE_PASSED_BODY, SENT_WINDOW_MS};
use crate::notice::NoticeOutcome;
use crate::notifier::test_support::RecordingNotifier;
use crate::notifier::{Notifier, NotifyFailure};
use crate::question_notices::MAX_ATTEMPTS;
use crate::service::test_support::{Harness, STRANGER, hubot, octocat};
use crate::store::Store;
use crate::store::contract::support_test::{Joinable, Noticed, create_tasks};
use crate::store::test_support::FailingStore;

/// Result type of the suite.
type TestResult<Value = ()> = Result<Value, SyncError>;

/// One minute.
const MINUTE_MS: u64 = 60_000;

/// How long the blocks of the suites wait: an hour.
const HOUR_MS: u64 = 60 * MINUTE_MS;

/// Returns a harness whose project has `hubot` as a member and `count` tasks.
async fn harness(count: u64) -> TestResult<Harness> {
    let harness = Harness::new().await?;
    harness
        .store
        .join(&harness.project.project, STRANGER)
        .await?;
    let titles: Vec<String> = (1..=count).map(|number| format!("Task {number}")).collect();
    let titles: Vec<&str> = titles.iter().map(String::as_str).collect();
    create_tasks(&*harness.store, &titles).await?;

    Ok(harness)
}

/// Returns the worker over `harness`'s store, sending through `notifier`.
fn worker(harness: &Harness, notifier: &Arc<RecordingNotifier>) -> Worker {
    woken_by(harness, notifier, Arc::new(Notify::new()))
}

/// Returns the worker [`worker`] returns, woken by `wake`.
fn woken_by(harness: &Harness, notifier: &Arc<RecordingNotifier>, wake: Arc<Notify>) -> Worker {
    Worker::new(
        (
            Arc::clone(&harness.store) as Arc<dyn Store>,
            Arc::new(harness.clock.clone()),
        ),
        Some(Arc::clone(notifier) as Arc<dyn Notifier>),
        wake,
        Duration::from_secs(7),
    )
}

/// Returns the wait on `hubot`.
fn on_hubot() -> Wait {
    Wait::Person {
        github_id: STRANGER,
        github_login: hubot().github_login,
    }
}

/// Has `hubot`, whose waits on itself have no limit, block task `number` on
/// `waits_on` for [`HOUR_MS`] from now, and returns the date.
async fn block(harness: &Harness, number: u64, waits_on: Wait) -> TestResult<u64> {
    let check_at_ms = harness.clock.now_ms() + HOUR_MS;
    let request = Request::Block {
        check_at_ms: Some(check_at_ms),
        reason: "the review".to_owned(),
        wait: waits_on,
    };
    change(harness, number, request).await?;

    Ok(check_at_ms)
}

/// Has `hubot` change the block of task `number` as `request` asks.
async fn change(harness: &Harness, number: u64, request: Request) -> TestResult {
    harness
        .store
        .set_task_blocked(
            &harness.project,
            number,
            request,
            &hubot(),
            None,
            harness.clock.now_ms(),
        )
        .await?;

    Ok(())
}

/// Returns the notice that told `hubot` of task `task`'s date `check_at_ms`,
/// as the store keeps it.
async fn stored(
    harness: &Harness,
    task: u64,
    check_at_ms: u64,
) -> TestResult<Option<Notice<WaitKey>>> {
    let key = WaitKey {
        task,
        check_at_ms,
        recipient_github_id: STRANGER,
    };

    harness
        .store
        .wait_notice(&harness.project.project, key)
        .await
}

/// Returns the bodies of the `task_unblocked` events of task `number`.
async fn unblockings(harness: &Harness, number: u64) -> TestResult<Vec<Option<String>>> {
    let view = harness.store.task(&harness.project, number, None).await?;

    Ok(view
        .events
        .into_iter()
        .filter(|event| event.kind == EventKind::TaskUnblocked)
        .map(|event| event.body)
        .collect())
}

#[tokio::test]
async fn a_date_wait_ends_by_itself_once_at_its_date() -> TestResult {
    // Arrange
    let harness = harness(1).await?;
    let notifier = Arc::new(RecordingNotifier::default());
    let worker = worker(&harness, &notifier);
    let date = block(&harness, 1, Wait::Date).await?;

    // Act
    harness.clock.advance(HOUR_MS - 1);
    let early = worker.round().await;
    harness.clock.advance(1);
    let due = worker.round().await;
    let after = worker.round().await;

    // Assert
    assert_eq!(
        early,
        Round {
            next_at_ms: Some(date),
            ..Round::default()
        }
    );
    assert_eq!(
        due,
        Round {
            unblocked: 1,
            ..Round::default()
        }
    );
    assert_eq!(after, Round::default());
    let task = harness.store.task(&harness.project, 1, None).await?;
    assert_eq!(task.entry.task.blocked, None);
    assert_eq!(
        unblockings(&harness, 1).await?,
        [Some(DATE_PASSED_BODY.to_owned())]
    );
    assert_eq!(notifier.waits(), []);

    Ok(())
}

#[tokio::test]
async fn a_block_cleared_or_changed_before_its_date_is_left_alone() -> TestResult {
    // Arrange: one cleared, one moved half an hour on, one now outside.
    let harness = harness(3).await?;
    let notifier = Arc::new(RecordingNotifier::default());
    let worker = worker(&harness, &notifier);
    for number in 1..=3 {
        block(&harness, number, Wait::Date).await?;
    }
    harness.clock.advance(HOUR_MS / 2);
    change(&harness, 1, Request::Unblock(None)).await?;
    let moved = block(&harness, 2, Wait::Date).await?;
    block(&harness, 3, Wait::Outside).await?;

    // Act
    harness.clock.advance(HOUR_MS / 2);
    let at_the_first_date = worker.round().await;
    harness.clock.advance(HOUR_MS / 2);
    let at_the_moved_date = worker.round().await;

    // Assert
    assert_eq!(
        at_the_first_date,
        Round {
            next_at_ms: Some(moved),
            ..Round::default()
        }
    );
    assert_eq!(at_the_moved_date.unblocked, 1);
    assert_eq!(unblockings(&harness, 1).await?, [None]);
    assert_eq!(unblockings(&harness, 2).await?.len(), 1);
    assert_eq!(unblockings(&harness, 3).await?.len(), 0);

    Ok(())
}

#[tokio::test]
async fn a_person_wait_tells_the_member_once_after_its_date() -> TestResult {
    // Arrange
    let harness = harness(1).await?;
    let notifier = Arc::new(RecordingNotifier::default());
    let worker = worker(&harness, &notifier);
    let date = block(&harness, 1, on_hubot()).await?;

    // Act
    let early = worker.round().await;
    harness.clock.advance(HOUR_MS);
    let due = worker.round().await;
    harness.clock.advance(2 * SENT_WINDOW_MS);
    let after = worker.round().await;

    // Assert
    assert_eq!(early.next_at_ms, Some(date));
    assert_eq!(
        due,
        Round {
            inserted: 1,
            sent: 1,
            ..Round::default()
        }
    );
    assert_eq!(after, Round::default(), "a date is told of at most once");
    let waits = notifier.waits();
    assert_eq!(waits.len(), 1);
    let notice = &waits[0];
    assert_eq!(notice.recipient_github_id, STRANGER);
    assert_eq!(
        (notice.project.key.as_str(), notice.project.name.as_str()),
        ("acme", "Acme")
    );
    assert_eq!(
        (notice.task.number, notice.task.title.as_str()),
        (1, "Task 1")
    );
    assert_eq!(notice.reason, "the review");
    assert_eq!(notice.check_at_ms, date);
    assert_eq!(notice.notice_id.len(), 64);
    let kept = stored(&harness, 1, date).await?;
    assert_eq!(
        kept.map(|notice| (notice.status, notice.outcome, notice.attempts)),
        Some((NoticeStatus::Sent, Some(NoticeOutcome::Sent), 1))
    );
    let task = harness.store.task(&harness.project, 1, None).await?;
    assert!(task.entry.task.blocked.is_some(), "the member must act");

    Ok(())
}

#[tokio::test]
async fn a_date_that_moves_is_told_of_only_after_the_minimum_gap() -> TestResult {
    // Arrange
    let harness = harness(1).await?;
    let notifier = Arc::new(RecordingNotifier::default());
    let worker = worker(&harness, &notifier);
    block(&harness, 1, on_hubot()).await?;
    harness.clock.advance(HOUR_MS);
    worker.round().await;
    let sent_at_ms = harness.clock.now_ms();
    let moved = block(&harness, 1, on_hubot()).await?;

    // Act
    harness.clock.advance(HOUR_MS);
    let within = worker.round().await;
    harness.clock.advance(WAIT_NOTICE_MIN_GAP_MS - HOUR_MS - 1);
    let still_within = worker.round().await;
    let sent_within = notifier.waits().len();
    harness.clock.advance(1);
    let past = worker.round().await;

    // Assert
    let next_at_ms = Some(sent_at_ms + WAIT_NOTICE_MIN_GAP_MS);
    assert_eq!(
        within,
        Round {
            deferred: 1,
            inserted: 1,
            next_at_ms,
            ..Round::default()
        }
    );
    assert_eq!(
        still_within,
        Round {
            next_at_ms,
            ..Round::default()
        }
    );
    assert_eq!(sent_within, 1, "none within the gap");
    assert_eq!(past.sent, 1);
    assert_eq!(notifier.waits()[1].check_at_ms, moved);
    assert_eq!(
        stored(&harness, 1, moved)
            .await?
            .map(|notice| (notice.status, notice.attempts)),
        Some((NoticeStatus::Sent, 1)),
        "putting it off counted no attempt"
    );

    Ok(())
}

#[tokio::test]
async fn a_member_gets_no_more_than_the_daily_number_of_notices() -> TestResult {
    // Arrange: one more wait on the member than a day allows.
    let harness = harness(WAIT_NOTICES_PER_RECIPIENT_DAY + 1).await?;
    let notifier = Arc::new(RecordingNotifier::default());
    let worker = worker(&harness, &notifier);
    for number in 1..=WAIT_NOTICES_PER_RECIPIENT_DAY + 1 {
        block(&harness, number, on_hubot()).await?;
    }

    // Act
    harness.clock.advance(HOUR_MS);
    let capped = worker.round().await;
    harness.clock.advance(SENT_WINDOW_MS - 1);
    let same_day = worker.round().await;
    harness.clock.advance(1);
    let next_day = worker.round().await;

    // Assert
    assert_eq!(
        (capped.sent, capped.deferred),
        (WAIT_NOTICES_PER_RECIPIENT_DAY, 1)
    );
    assert_eq!((same_day.sent, same_day.deferred), (0, 0));
    assert_eq!(next_day.sent, 1);
    assert_eq!(
        notifier.waits().last().map(|notice| notice.task.number),
        Some(11)
    );

    Ok(())
}

#[tokio::test]
async fn a_notice_ends_obsolete_when_its_wait_no_longer_applies() -> TestResult {
    // Arrange: each first call fails, so each notice waits for its retry.
    let harness = harness(6).await?;
    let notifier = Arc::new(RecordingNotifier::answering(
        std::iter::repeat_n(Err(NotifyFailure::TimedOut), 6).collect(),
    ));
    let worker = worker(&harness, &notifier);
    let mut date = 0;
    for number in 1..=6 {
        date = block(&harness, number, on_hubot()).await?;
    }
    harness.clock.advance(HOUR_MS);
    let failing = worker.round().await;
    let on_octocat = Wait::Person {
        github_id: octocat().github_id,
        github_login: octocat().github_login,
    };

    // Act: cleared, closed, moved, waiting on a date or on another member;
    // and the last one's member left.
    change(&harness, 1, Request::Unblock(None)).await?;
    harness
        .service
        .cancel_open_task(&harness.project, &octocat(), 2, ("Not needed", None))
        .await?;
    block(&harness, 3, on_hubot()).await?;
    block(&harness, 4, Wait::Date).await?;
    let request = Request::Block {
        check_at_ms: Some(date),
        reason: "the review".to_owned(),
        wait: on_octocat,
    };
    change(&harness, 5, request).await?;
    harness
        .store
        .leave(&harness.project.project, STRANGER)
        .await?;
    harness.clock.advance(MINUTE_MS);
    let retried = worker.round().await;

    // Assert
    assert_eq!(failing.retried, 6);
    assert_eq!((retried.obsolete, retried.sent), (6, 0));
    assert_eq!(notifier.waits().len(), 6, "no call follows the first");
    for number in 1..=6 {
        assert_eq!(
            stored(&harness, number, date)
                .await?
                .map(|notice| (notice.status, notice.attempts)),
            Some((NoticeStatus::Obsolete, 1)),
            "#{number}"
        );
    }

    Ok(())
}

#[tokio::test]
async fn a_failed_call_is_tried_again_after_a_doubling_backoff_and_then_given_up() -> TestResult {
    // Arrange
    let harness = harness(1).await?;
    let notifier = Arc::new(RecordingNotifier::answering(
        std::iter::repeat_n(Err(NotifyFailure::Unreachable), 5).collect(),
    ));
    let worker = worker(&harness, &notifier);
    let date = block(&harness, 1, on_hubot()).await?;
    harness.clock.advance(HOUR_MS);

    // Act: the first attempt, then the others each after its backoff.
    let mut rounds = Vec::new();
    for backoff_ms in [0, MINUTE_MS, 2 * MINUTE_MS, 4 * MINUTE_MS, 8 * MINUTE_MS] {
        harness.clock.advance(backoff_ms);
        rounds.push(worker.round().await);
        let early = worker.round().await;
        assert_eq!((early.retried, early.failed), (0, 0), "no early attempt");
    }

    // Assert
    let retried: Vec<u64> = rounds.iter().map(|round| round.retried).collect();
    let failed: Vec<u64> = rounds.iter().map(|round| round.failed).collect();
    assert_eq!(retried, [1, 1, 1, 1, 0]);
    assert_eq!(failed, [0, 0, 0, 0, 1]);
    assert_eq!(notifier.waits().len(), 5);
    assert_eq!(
        stored(&harness, 1, date)
            .await?
            .map(|notice| (notice.status, notice.attempts)),
        Some((NoticeStatus::Failed, MAX_ATTEMPTS))
    );

    Ok(())
}

#[tokio::test]
async fn a_call_that_succeeds_after_a_failure_ends_the_notice() -> TestResult {
    // Arrange
    let harness = harness(1).await?;
    let notifier = Arc::new(RecordingNotifier::answering(vec![Err(
        NotifyFailure::Status(503),
    )]));
    let worker = worker(&harness, &notifier);
    let date = block(&harness, 1, on_hubot()).await?;
    harness.clock.advance(HOUR_MS);
    let failed = worker.round().await;
    harness.clock.advance(MINUTE_MS);

    // Act
    let sent = worker.round().await;

    // Assert
    assert_eq!(failed.next_at_ms, Some(harness.clock.now_ms()));
    assert_eq!((failed.retried, sent.sent), (1, 1));
    let waits = notifier.waits();
    assert_eq!(waits[0], waits[1], "the retry sends under one identifier");
    assert_eq!(
        stored(&harness, 1, date)
            .await?
            .map(|notice| (notice.status, notice.attempts)),
        Some((NoticeStatus::Sent, 2))
    );

    Ok(())
}

#[tokio::test]
async fn a_program_without_a_notifier_ends_dates_and_leaves_members_untold() -> TestResult {
    // Arrange
    let harness = harness(2).await?;
    let worker = Worker::new(
        (
            Arc::clone(&harness.store) as Arc<dyn Store>,
            Arc::new(harness.clock.clone()),
        ),
        None,
        Arc::new(Notify::new()),
        Duration::from_secs(7),
    );
    block(&harness, 1, Wait::Date).await?;
    let date = block(&harness, 2, on_hubot()).await?;
    harness.clock.advance(HOUR_MS);

    // Act
    let round = worker.round().await;

    // Assert
    assert_eq!(
        round,
        Round {
            inserted: 1,
            skipped: 1,
            unblocked: 1,
            ..Round::default()
        }
    );
    assert_eq!(
        stored(&harness, 2, date)
            .await?
            .map(|notice| (notice.status, notice.outcome)),
        Some((NoticeStatus::Skipped, Some(NoticeOutcome::Unconfigured)))
    );

    Ok(())
}

#[tokio::test]
async fn the_worker_sleeps_until_the_next_date_or_notice_and_never_past_the_longest_pause()
-> TestResult {
    // Arrange: a retry a minute from now, before the date of the other task.
    let harness = harness(2).await?;
    let notifier = Arc::new(RecordingNotifier::answering(vec![Err(
        NotifyFailure::TimedOut,
    )]));
    let worker = worker(&harness, &notifier);

    // Act
    let round = worker.round().await;
    let idle = worker.pause(&round);
    block(&harness, 1, on_hubot()).await?;
    let round = worker.round().await;
    let until_the_date = worker.pause(&round);
    harness.clock.advance(HOUR_MS);
    block(&harness, 2, Wait::Date).await?;
    let round = worker.round().await;
    let until_the_retry = worker.pause(&round);
    harness.clock.advance(HOUR_MS);
    let overdue = worker.pause(&round);

    // Assert
    assert_eq!(idle, MAX_PAUSE, "another process may set a date");
    assert_eq!(until_the_date, MAX_PAUSE, "or an earlier one");
    assert_eq!(until_the_retry, Duration::from_millis(MINUTE_MS));
    assert_eq!(overdue, Duration::from_secs(1));

    Ok(())
}

#[tokio::test(start_paused = true)]
async fn a_date_that_another_process_sets_is_acted_on_without_a_wake() -> TestResult {
    // Arrange: a running worker that found nothing to wait for.
    let harness = harness(1).await?;
    let notifier = Arc::new(RecordingNotifier::default());
    let running = tokio::spawn(worker(&harness, &notifier).run());
    tokio::time::sleep(Duration::from_secs(1)).await;

    // Act: a block whose date passes, and no wake.
    block(&harness, 1, Wait::Date).await?;
    harness.clock.advance(HOUR_MS);
    tokio::time::sleep(MAX_PAUSE).await;
    let ended = unblockings(&harness, 1).await?;
    running.abort();

    // Assert
    assert_eq!(ended, [Some(DATE_PASSED_BODY.to_owned())]);

    Ok(())
}

#[tokio::test]
async fn a_round_that_ends_a_block_wakes_the_question_notifier_and_no_other_does() -> TestResult {
    // Arrange
    let harness = harness(2).await?;
    let notifier = Arc::new(RecordingNotifier::default());
    let wake = Arc::new(Notify::new());
    let worker = worker(&harness, &notifier).with_notice_wake(Some(Arc::clone(&wake)));
    let woken = || tokio::time::timeout(Duration::from_millis(20), wake.notified());
    block(&harness, 1, on_hubot()).await?;
    harness.clock.advance(HOUR_MS);
    block(&harness, 2, Wait::Date).await?;

    // Act
    let told = worker.round().await;
    let after_a_notice = woken().await;
    harness.clock.advance(HOUR_MS);
    let ended = worker.round().await;
    let after_an_end = woken().await;

    // Assert
    assert_eq!((told.sent, told.unblocked), (1, 0));
    assert!(after_a_notice.is_err());
    assert_eq!(ended.unblocked, 1);
    assert!(after_an_end.is_ok());

    Ok(())
}

#[tokio::test]
async fn a_store_that_fails_interrupts_the_round_and_the_worker_pauses_before_the_next() {
    // Arrange
    let worker = Worker::new(
        (
            Arc::new(FailingStore::default()),
            Arc::new(ManualClock::new()),
        ),
        None,
        Arc::new(Notify::new()),
        Duration::from_secs(7),
    );

    // Act
    let round = worker.round().await;

    // Assert
    assert!(round.interrupted);
    assert_eq!(worker.pause(&round), Duration::from_secs(7));
}

#[tokio::test]
async fn the_worker_runs_at_start_after_a_wake_and_when_a_date_comes() -> TestResult {
    // Arrange: the first task's date passed before the worker starts.
    let harness = harness(3).await?;
    let notifier = Arc::new(RecordingNotifier::default());
    let wake = Arc::new(Notify::new());
    block(&harness, 1, on_hubot()).await?;
    harness.clock.advance(HOUR_MS);
    let running = tokio::spawn(woken_by(&harness, &notifier, Arc::clone(&wake)).run());

    // Act
    let at_start = told(&notifier, 1).await;
    let request = Request::Block {
        check_at_ms: Some(harness.clock.now_ms() + 100),
        reason: "the review".to_owned(),
        wait: on_hubot(),
    };
    change(&harness, 2, request.clone()).await?;
    wake.notify_one();
    tokio::time::sleep(Duration::from_millis(100)).await;
    harness.clock.advance(100);
    let when_it_came = told(&notifier, 2).await;
    change(&harness, 3, request).await?;
    wake.notify_one();
    let after_a_wake = told(&notifier, 3).await;
    running.abort();

    // Assert
    assert!(at_start, "a round runs at start");
    assert!(when_it_came, "the worker sleeps until the date");
    assert!(after_a_wake, "a wake runs a round at once");

    Ok(())
}

/// Waits until `notifier` was given `count` wait notices, and returns whether
/// it was within five seconds.
async fn told(notifier: &RecordingNotifier, count: usize) -> bool {
    for _ in 0..200 {
        if notifier.waits().len() == count {
            return true;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }

    false
}

#[path = "wait_notices_failure_test.rs"]
mod failure;
