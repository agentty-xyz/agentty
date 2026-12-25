//! The notice of the claims an account left alone: when it goes out, what it
//! lists, and what became of the rows an earlier version wrote.

use std::sync::Arc;
use std::time::Duration;

use ag_sync_types::human_input::Topic;
use ag_sync_types::limit::{QUIET_CLAIM_NOTICE_INTERVAL_MS, QUIET_CLAIM_NOTICE_MS};
use ag_sync_types::model::TaskLink;
use async_trait::async_trait;
use tokio::sync::Notify;

use super::{
    DELAY_MS, MINUTE_MS, QUIET_MS, TestResult, admit_hubot, file, hold, stored_stale, worker,
};
use crate::clock::Clock;
use crate::domain::claim::{HeldChange, Note};
use crate::domain::link::LinkChange;
use crate::domain::notice::{NoticeChange, NoticeEnding, NoticeStatus, StaleKey};
use crate::domain::project::ProjectAccess;
use crate::domain::pull_request::{AppliedCounts, ClosedPullRequest};
use crate::domain::secret::SecretHash;
use crate::notice::{MilestoneClosedNotice, NoticeOutcome, QuestionNotice, QuietClaimsNotice};
use crate::notifier::test_support::RecordingNotifier;
use crate::notifier::{Notifier, NotifyFailure};
use crate::question_notices::{Round, Worker};
use crate::service::test_support::{
    Harness, PROJECT_KEY, STALE_AFTER_MS, STRANGER, access, hubot, octocat,
};
use crate::store::Store;
use crate::store::contract::stale_notice_test::{OTHER, seed_other};
use crate::store::contract::support_test::Joinable;

/// One hour, in milliseconds.
const HOUR_MS: u64 = 60 * MINUTE_MS;

/// One day, the least time between two notices to an account.
const DAY_MS: u64 = QUIET_CLAIM_NOTICE_INTERVAL_MS;

/// Returns the project, task, and holder of every claim of each notice sent
/// through `notifier`, in order.
fn listed(notifier: &RecordingNotifier) -> Vec<(u64, Vec<(String, u64)>)> {
    notifier
        .quiet_claims()
        .into_iter()
        .map(|notice| {
            let claims = notice
                .claims
                .into_iter()
                .map(|claim| (claim.project.key, claim.task.number))
                .collect();

            (notice.holder_github_id, claims)
        })
        .collect()
}

/// Returns `task` of the project [`PROJECT_KEY`] as [`listed`] names it.
fn own(task: u64) -> (String, u64) {
    (PROJECT_KEY.to_owned(), task)
}

/// Claims task 1 of a second project of octocat's, which it creates, as
/// octocat, and returns the project.
async fn hold_elsewhere(harness: &Harness) -> TestResult<ProjectAccess> {
    seed_other(&*harness.store).await?;
    let other = access(octocat().github_id, harness.project.project.owner, OTHER)?;
    harness
        .service
        .claim_task(&other, &octocat(), 1, None, false, None)
        .await?;

    Ok(other)
}

/// Records the notice of the quiet of `task` that began at `quiet_since_ms`,
/// due at `due_at_ms`, as a version of Sync that told of each claim apart did.
async fn earlier_row(
    harness: &Harness,
    (task, quiet_since_ms, reminder): (u64, u64, bool),
    due_at_ms: u64,
) -> TestResult {
    let key = StaleKey {
        task,
        quiet_since_ms,
        reminder,
    };
    harness
        .store
        .insert_stale_notice(&harness.project, key, due_at_ms, quiet_since_ms)
        .await?;

    Ok(())
}

/// Adds a note to `task` of octocat's under `claim_id`.
async fn note(harness: &Harness, task: u64, claim_id: &str) -> TestResult {
    harness
        .service
        .add_note(
            &harness.project,
            &octocat(),
            task,
            claim_id,
            ("Still going", None),
        )
        .await?;

    Ok(())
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

#[tokio::test]
async fn a_claim_is_told_of_once_after_three_quiet_days_and_no_reminder_follows() -> TestResult {
    // Arrange
    let harness = Harness::new().await?;
    let notifier = Arc::new(RecordingNotifier::default());
    let worker = worker(&harness, &notifier);
    let claimed_at_ms = harness.clock.now_ms();
    let (task, _) = hold(&harness, "Pick model", &octocat()).await?;

    // Act
    let fresh = worker.round().await;
    harness.clock.advance(STALE_AFTER_MS + 1);
    let stale = worker.round().await;
    let pause = worker.pause(&stale).await;
    harness.clock.advance(QUIET_MS - STALE_AFTER_MS - 2);
    let just_before = worker.round().await;
    harness.clock.advance(1);
    let due = worker.round().await;
    let after = worker.pause(&due).await;
    let mut later = Vec::new();
    for _ in 0..20 {
        harness.clock.advance(DAY_MS);
        later.push(worker.round().await == Round::default());
    }

    // Assert
    assert_eq!(fresh, Round::default());
    assert_eq!(stale, Round::default(), "stale is not told of yet");
    assert_eq!(
        pause,
        Some(Duration::from_millis(QUIET_MS - STALE_AFTER_MS - 1))
    );
    assert_eq!(just_before, Round::default());
    assert_eq!(
        due,
        Round {
            inserted: 1,
            sent: 1,
            ..Round::default()
        }
    );
    assert_eq!(after, None, "only a wake brings another round");
    assert_eq!(later, [true; 20], "no reminder follows");
    let notices = notifier.quiet_claims();
    assert_eq!(notices.len(), 1);
    assert_eq!(notices[0].holder_github_id, octocat().github_id);
    assert_eq!(notices[0].notice_id.len(), 64);
    assert_eq!(notices[0].claims.len(), 1);
    let claim = &notices[0].claims[0];
    assert_eq!(claim.claimed_at_ms, claimed_at_ms);
    assert_eq!(claim.quiet_since_ms, claimed_at_ms);
    assert_eq!(claim.project.key, PROJECT_KEY);
    assert_eq!(
        (claim.task.number, claim.task.title.as_str()),
        (task, "Pick model")
    );
    assert_eq!(claim.merged_pull_request, None);
    assert_eq!(notifier.sent().len() + notifier.closures().len(), 0);
    assert_eq!(
        stored_stale(&harness, task, claimed_at_ms, false)
            .await?
            .map(|notice| (notice.status, notice.outcome, notice.attempts)),
        Some((NoticeStatus::Sent, Some(NoticeOutcome::Sent), 1))
    );

    Ok(())
}

#[tokio::test]
async fn a_short_or_a_long_threshold_never_tells_of_a_claim_before_three_days() -> TestResult {
    for (stale_after_ms, due_ms) in [(100, QUIET_CLAIM_NOTICE_MS), (4 * DAY_MS, 4 * DAY_MS + 1)] {
        // Arrange
        let harness = Harness::new().await?;
        let notifier = Arc::new(RecordingNotifier::default());
        let worker = Worker::new(
            (
                Arc::clone(&harness.store) as Arc<dyn Store>,
                Arc::new(harness.clock.clone()),
                Arc::clone(&notifier) as Arc<dyn Notifier>,
            ),
            (DELAY_MS, stale_after_ms),
            Arc::new(Notify::new()),
            Duration::from_secs(60),
        );
        hold(&harness, "Pick model", &octocat()).await?;

        // Act
        harness.clock.advance(due_ms - 1);
        let early = worker.round().await;
        harness.clock.advance(1);
        let due = worker.round().await;

        // Assert
        assert_eq!(early, Round::default(), "{stale_after_ms}");
        assert_eq!(due.sent, 1, "{stale_after_ms}");
    }

    Ok(())
}

#[tokio::test]
async fn the_due_claims_of_an_account_in_every_project_go_out_as_one_notice() -> TestResult {
    // Arrange: three claims of octocat's, the first in another project, and
    // one of hubot's in between.
    let harness = Harness::new().await?;
    admit_hubot(&harness).await?;
    let notifier = Arc::new(RecordingNotifier::default());
    let worker = worker(&harness, &notifier);
    hold_elsewhere(&harness).await?;
    harness.clock.advance(MINUTE_MS);
    let (first, _) = hold(&harness, "Pick model", &octocat()).await?;
    harness.clock.advance(MINUTE_MS);
    let (hubots, _) = hold(&harness, "Build oven", &hubot()).await?;
    let (second, _) = hold(&harness, "Paint door", &octocat()).await?;

    // Act
    harness.clock.advance(QUIET_MS);
    let round = worker.round().await;

    // Assert
    assert_eq!(
        round,
        Round {
            inserted: 4,
            sent: 2,
            ..Round::default()
        }
    );
    let mut told = listed(&notifier);
    told.sort();
    let mut expected = vec![
        (
            octocat().github_id,
            vec![(OTHER.to_owned(), 1), own(first), own(second)],
        ),
        (STRANGER, vec![own(hubots)]),
    ];
    expected.sort();
    assert_eq!(told, expected, "the longest quiet first, and each its own");

    Ok(())
}

#[tokio::test]
async fn claims_that_come_due_within_a_day_of_a_notice_wait_for_the_next_one() -> TestResult {
    // Arrange: one claim is due, another an hour later in another project, and
    // a third eleven hours after that.
    let harness = Harness::new().await?;
    let notifier = Arc::new(RecordingNotifier::default());
    let worker = worker(&harness, &notifier);
    let (first, _) = hold(&harness, "Pick model", &octocat()).await?;
    harness.clock.advance(HOUR_MS);
    hold_elsewhere(&harness).await?;
    harness.clock.advance(11 * HOUR_MS);
    let (third, _) = hold(&harness, "Paint door", &octocat()).await?;

    // Act
    harness.clock.advance(QUIET_MS - 12 * HOUR_MS);
    let told = worker.round().await;
    harness.clock.advance(HOUR_MS);
    let second_due = worker.round().await;
    let pause = worker.pause(&second_due).await;
    harness.clock.advance(11 * HOUR_MS);
    let third_due = worker.round().await;
    harness.clock.advance(12 * HOUR_MS - 1);
    let just_before = worker.round().await;
    harness.clock.advance(1);
    let next_day = worker.round().await;

    // Assert
    assert_eq!(told.sent, 1);
    let waits = Round {
        deferred: 1,
        inserted: 1,
        ..Round::default()
    };
    assert_eq!(second_due, waits);
    assert_eq!(
        pause,
        Some(Duration::from_millis(11 * HOUR_MS)),
        "until the next claim comes due"
    );
    assert_eq!(third_due, waits);
    assert_eq!(just_before, Round::default());
    assert_eq!(
        next_day,
        Round {
            sent: 1,
            ..Round::default()
        }
    );
    assert_eq!(
        listed(&notifier),
        [
            (octocat().github_id, vec![own(first)]),
            (octocat().github_id, vec![(OTHER.to_owned(), 1), own(third)]),
        ]
    );

    Ok(())
}

#[tokio::test]
async fn a_failed_notice_is_tried_again_with_its_own_claims_and_the_others_wait() -> TestResult {
    // Arrange: two claims, a third that comes due before the second attempt,
    // and activity on one of the two after the first.
    let harness = Harness::new().await?;
    let notifier = Arc::new(RecordingNotifier::answering(vec![
        Err(NotifyFailure::TimedOut),
        Err(NotifyFailure::TimedOut),
    ]));
    let worker = worker(&harness, &notifier);
    let (first, _) = hold(&harness, "Pick model", &octocat()).await?;
    let (second, claim_id) = hold(&harness, "Build oven", &octocat()).await?;
    harness.clock.advance(MINUTE_MS / 2);
    let (third, _) = hold(&harness, "Paint door", &octocat()).await?;

    // Act
    harness.clock.advance(QUIET_MS - MINUTE_MS / 2);
    let failed = worker.round().await;
    harness.clock.advance(MINUTE_MS / 2);
    let joined = worker.round().await;
    harness.clock.advance(MINUTE_MS / 2);
    let failed_again = worker.round().await;
    note(&harness, second, &claim_id).await?;
    harness.clock.advance(2 * MINUTE_MS);
    let sent = worker.round().await;
    let put_off = worker.round().await;
    harness.clock.advance(DAY_MS);
    let next_day = worker.round().await;

    // Assert
    assert_eq!((failed.inserted, failed.retried), (2, 1));
    assert_eq!((joined.inserted, joined.deferred), (1, 1));
    assert_eq!(failed_again.retried, 1);
    assert_eq!(
        sent,
        Round {
            obsolete: 1,
            sent: 1,
            ..Round::default()
        }
    );
    assert_eq!(
        put_off,
        Round {
            deferred: 1,
            ..Round::default()
        }
    );
    assert_eq!(next_day.sent, 1);
    let octocat = octocat().github_id;
    assert_eq!(
        listed(&notifier),
        [
            (octocat, vec![own(first), own(second)]),
            (octocat, vec![own(first), own(second)]),
            (octocat, vec![own(first)]),
            (octocat, vec![own(third)]),
        ]
    );
    let ids: Vec<String> = notifier
        .quiet_claims()
        .into_iter()
        .map(|notice| notice.notice_id)
        .collect();
    assert_eq!((&ids[0], &ids[0]), (&ids[1], &ids[2]), "a retry keeps it");
    assert_ne!(ids[2], ids[3]);

    Ok(())
}

#[tokio::test]
async fn a_notice_that_never_arrives_is_given_up_for_every_claim() -> TestResult {
    // Arrange
    let harness = Harness::new().await?;
    let notifier = Arc::new(RecordingNotifier::answering(
        std::iter::repeat_n(Err(NotifyFailure::Unreachable), 5).collect(),
    ));
    let retrying = worker(&harness, &notifier);
    let quiet_since_ms = harness.clock.now_ms();
    let (first, _) = hold(&harness, "Pick model", &octocat()).await?;
    let (second, _) = hold(&harness, "Build oven", &octocat()).await?;
    harness.clock.advance(QUIET_MS);

    // Act
    let mut rounds = Vec::new();
    for backoff_ms in [0, MINUTE_MS, 2 * MINUTE_MS, 4 * MINUTE_MS, 8 * MINUTE_MS] {
        harness.clock.advance(backoff_ms);
        rounds.push(retrying.round().await);
        assert_eq!(retrying.round().await, Round::default(), "no early attempt");
    }

    // Assert
    let retried: Vec<u64> = rounds.iter().map(|round| round.retried).collect();
    let failed: Vec<u64> = rounds.iter().map(|round| round.failed).collect();
    assert_eq!(retried, [1, 1, 1, 1, 0]);
    assert_eq!(failed, [0, 0, 0, 0, 1]);
    assert_eq!(notifier.quiet_claims().len(), 5);
    for task in [first, second] {
        assert_eq!(
            stored_stale(&harness, task, quiet_since_ms, false)
                .await?
                .map(|notice| (notice.status, notice.attempts)),
            Some((NoticeStatus::Failed, 5))
        );
    }

    Ok(())
}

#[tokio::test]
async fn a_skip_ends_a_notice_and_puts_the_next_one_off_by_nothing() -> TestResult {
    // Arrange
    let harness = Harness::new().await?;
    let notifier = Arc::new(RecordingNotifier::answering(vec![Ok(
        NoticeOutcome::OptedOut,
    )]));
    let worker = worker(&harness, &notifier);
    let quiet_since_ms = harness.clock.now_ms();
    let (first, _) = hold(&harness, "Paint door", &octocat()).await?;
    harness.clock.advance(MINUTE_MS);
    let (second, _) = hold(&harness, "Oil hinge", &octocat()).await?;

    // Act
    harness.clock.advance(QUIET_MS - MINUTE_MS);
    let skipped = worker.round().await;
    harness.clock.advance(MINUTE_MS);
    let after_a_skip = worker.round().await;

    // Assert
    assert_eq!((skipped.inserted, skipped.skipped), (1, 1));
    assert_eq!(
        stored_stale(&harness, first, quiet_since_ms, false)
            .await?
            .map(|notice| (notice.status, notice.outcome)),
        Some((NoticeStatus::Skipped, Some(NoticeOutcome::OptedOut)))
    );
    assert_eq!(after_a_skip.sent, 1, "a skip puts nothing off");
    assert_eq!(
        listed(&notifier),
        [
            (octocat().github_id, vec![own(first)]),
            (octocat().github_id, vec![own(second)]),
        ]
    );

    Ok(())
}

#[tokio::test]
async fn activity_starts_the_three_days_again_and_the_new_quiet_is_told_of_once() -> TestResult {
    // Arrange
    let harness = Harness::new().await?;
    let notifier = Arc::new(RecordingNotifier::default());
    let worker = worker(&harness, &notifier);
    let (task, claim_id) = hold(&harness, "Pick model", &octocat()).await?;
    harness.clock.advance(QUIET_MS - 1);
    note(&harness, task, &claim_id).await?;

    // Act
    harness.clock.advance(1);
    let postponed = worker.round().await;
    harness.clock.advance(QUIET_MS - 1);
    let told = worker.round().await;
    note(&harness, task, &claim_id).await?;
    harness.clock.advance(QUIET_MS);
    let told_again = worker.round().await;

    // Assert
    assert_eq!(postponed, Round::default());
    assert_eq!(told.sent, 1);
    assert_eq!(told_again.sent, 1, "another quiet of the claim");
    let notices = notifier.quiet_claims();
    assert_ne!(notices[0].notice_id, notices[1].notice_id);
    assert_eq!(
        notices[1].claims[0].quiet_since_ms - notices[0].claims[0].quiet_since_ms,
        QUIET_MS
    );

    Ok(())
}

#[tokio::test]
async fn a_claim_held_until_a_date_is_told_of_three_days_after_it() -> TestResult {
    // Arrange: a claim that is due, and marked held before the notice goes out.
    let harness = Harness::new().await?;
    let notifier = Arc::new(RecordingNotifier::default());
    let worker = worker(&harness, &notifier);
    let (task, claim_id) = hold(&harness, "Waits for review", &octocat()).await?;
    earlier_row(
        &harness,
        (task, harness.clock.now_ms(), false),
        harness.clock.now_ms() + QUIET_MS,
    )
    .await?;
    harness.clock.advance(QUIET_MS);
    let until_ms = harness.clock.now_ms() + DAY_MS;
    mark_held(&harness, task, &claim_id, until_ms).await?;

    // Act
    let held = worker.round().await;
    harness.clock.advance(DAY_MS + QUIET_MS - 1);
    let just_before = worker.round().await;
    harness.clock.advance(1);
    let due = worker.round().await;

    // Assert
    assert_eq!(
        held,
        Round {
            obsolete: 1,
            ..Round::default()
        },
        "a notice with no claim left ends without a call"
    );
    assert_eq!(just_before, Round::default());
    assert_eq!(due.sent, 1);
    assert_eq!(notifier.quiet_claims().len(), 1);
    assert_eq!(
        notifier.quiet_claims()[0].claims[0].quiet_since_ms,
        until_ms
    );

    Ok(())
}

#[tokio::test]
async fn a_claim_that_was_taken_over_is_told_of_to_its_new_holder_alone() -> TestResult {
    // Arrange: the owner allows takeovers, and hubot's notice failed once.
    let harness = Harness::new().await?;
    admit_hubot(&harness).await?;
    let notifier = Arc::new(RecordingNotifier::answering(vec![Err(
        NotifyFailure::Unreachable,
    )]));
    let worker = worker(&harness, &notifier);
    let (task, _) = hold(&harness, "Build oven", &hubot()).await?;
    harness.clock.advance(QUIET_MS);
    worker.round().await;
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

    // Act
    harness.clock.advance(MINUTE_MS);
    let taken = worker.round().await;
    harness.clock.advance(QUIET_MS - MINUTE_MS);
    let due = worker.round().await;

    // Assert
    assert_eq!(
        taken,
        Round {
            obsolete: 1,
            ..Round::default()
        }
    );
    assert_eq!(due.sent, 1);
    assert_eq!(
        listed(&notifier),
        [
            (STRANGER, vec![own(task)]),
            (octocat().github_id, vec![own(task)]),
        ]
    );

    Ok(())
}

#[tokio::test]
async fn a_holder_who_is_no_member_is_not_told() -> TestResult {
    // Arrange: hubot leaves between two attempts, and never held a due claim
    // as a member of the second harness.
    let failing = || {
        Arc::new(RecordingNotifier::answering(vec![Err(
            NotifyFailure::Unreachable,
        )]))
    };
    let harness = Harness::new().await?;
    admit_hubot(&harness).await?;
    let notifier = failing();
    let retrying = worker(&harness, &notifier);
    hold(&harness, "Build oven", &hubot()).await?;
    harness.clock.advance(QUIET_MS);
    let failed = retrying.round().await;
    let before = Harness::new().await?;
    admit_hubot(&before).await?;
    let silent = failing();
    let recording = worker(&before, &silent);
    hold(&before, "Build oven", &hubot()).await?;
    before.clock.advance(QUIET_MS);
    for left in [&harness, &before] {
        left.store.leave(&left.project.project, STRANGER).await?;
    }

    // Act
    harness.clock.advance(MINUTE_MS);
    let after_leaving = retrying.round().await;
    let never = recording.round().await;

    // Assert
    assert_eq!(failed.retried, 1);
    assert_eq!(
        after_leaving,
        Round {
            obsolete: 1,
            ..Round::default()
        }
    );
    assert_eq!(never, Round::default());
    assert_eq!(notifier.quiet_claims().len(), 1);
    assert_eq!(silent.quiet_claims(), []);

    Ok(())
}

#[tokio::test]
async fn a_listed_task_names_the_pull_request_whose_merge_was_noted() -> TestResult {
    for (merged, expected) in [(true, Some(PULL.to_owned())), (false, None)] {
        // Arrange
        let harness = Harness::new().await?;
        let notifier = Arc::new(RecordingNotifier::default());
        let worker = worker(&harness, &notifier);
        hold_linking(&harness, "Pick model").await?;
        let applied = close_pull(&harness, merged).await?;

        // Act
        harness.clock.advance(QUIET_MS);
        worker.round().await;

        // Assert
        assert_eq!(applied.noted, 1);
        let notices = notifier.quiet_claims();
        assert_eq!(notices.len(), 1);
        assert_eq!(notices[0].claims[0].merged_pull_request, expected);
    }

    Ok(())
}

#[tokio::test]
async fn a_task_its_merge_finished_between_two_attempts_is_left_out() -> TestResult {
    // Arrange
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

    // Act
    harness.clock.advance(MINUTE_MS);
    let ended = worker.round().await;

    // Assert
    assert_eq!(failed.retried, 1);
    assert_eq!(applied.finished, 1);
    assert_eq!(
        ended,
        Round {
            obsolete: 1,
            ..Round::default()
        }
    );
    assert_eq!(notifier.quiet_claims().len(), 1);

    Ok(())
}

#[tokio::test]
async fn what_an_earlier_version_recorded_sends_no_notice_of_its_own() -> TestResult {
    // Arrange: a claim whose first notice is pending from when it turned
    // stale, one that was told of then, and the reminder of each.
    let harness = Harness::new().await?;
    let notifier = Arc::new(RecordingNotifier::default());
    let worker = worker(&harness, &notifier);
    let quiet_since_ms = harness.clock.now_ms();
    let stale_ms = STALE_AFTER_MS + 1;
    let (pending, _) = hold(&harness, "Pick model", &octocat()).await?;
    let (told, _) = hold(&harness, "Build oven", &octocat()).await?;
    for task in [pending, told] {
        let stale_at_ms = quiet_since_ms + stale_ms;
        earlier_row(&harness, (task, quiet_since_ms, false), stale_at_ms).await?;
        earlier_row(&harness, (task, quiet_since_ms, true), stale_at_ms + DAY_MS).await?;
    }
    harness.clock.advance(stale_ms);
    let sent = StaleKey {
        quiet_since_ms,
        reminder: false,
        task: told,
    };
    harness
        .store
        .change_stale_notices(
            &[(harness.project.project.clone(), sent)],
            NoticeChange::End(NoticeEnding::Answered(NoticeOutcome::Sent)),
            harness.clock.now_ms(),
        )
        .await?;

    // Act
    let after_the_update = worker.round().await;
    harness.clock.advance(DAY_MS);
    let reminders_due = worker.round().await;
    harness.clock.advance(QUIET_MS - DAY_MS - stale_ms);
    let three_days = worker.round().await;

    // Assert
    assert_eq!(
        after_the_update,
        Round {
            deferred: 1,
            obsolete: 2,
            ..Round::default()
        }
    );
    assert_eq!(reminders_due, Round::default());
    assert_eq!(
        three_days,
        Round {
            sent: 1,
            ..Round::default()
        }
    );
    assert_eq!(
        listed(&notifier),
        [(octocat().github_id, vec![own(pending)])],
        "a quiet that was told of is not listed again"
    );

    Ok(())
}

/// A notifier that touches a claim while the round that reads it goes on: its
/// answer to the notice of another account comes after a note.
struct NotingNotifier {
    claim_id: String,
    harness: Arc<Harness>,
    listed: RecordingNotifier,
    task: u64,
}

#[async_trait]
impl Notifier for NotingNotifier {
    async fn send(&self, notice: &QuestionNotice) -> Result<NoticeOutcome, NotifyFailure> {
        self.listed.send(notice).await
    }

    async fn send_milestone_closed(
        &self,
        notice: &MilestoneClosedNotice,
    ) -> Result<NoticeOutcome, NotifyFailure> {
        self.listed.send_milestone_closed(notice).await
    }

    async fn send_quiet_claims(
        &self,
        notice: &QuietClaimsNotice,
    ) -> Result<NoticeOutcome, NotifyFailure> {
        note(&self.harness, self.task, &self.claim_id)
            .await
            .map_err(|_| NotifyFailure::Unreachable)?;

        self.listed.send_quiet_claims(notice).await
    }
}

#[tokio::test]
async fn a_claim_that_has_activity_while_the_round_runs_is_left_out() -> TestResult {
    // Arrange: hubot, with the lower identifier, is told first.
    let harness = Arc::new(Harness::new().await?);
    admit_hubot(&harness).await?;
    let (hubots, _) = hold(&harness, "Build oven", &hubot()).await?;
    let (task, claim_id) = hold(&harness, "Pick model", &octocat()).await?;
    let notifier = Arc::new(NotingNotifier {
        claim_id,
        harness: Arc::clone(&harness),
        listed: RecordingNotifier::default(),
        task,
    });
    let worker = Worker::new(
        (
            Arc::clone(&harness.store) as Arc<dyn Store>,
            Arc::new(harness.clock.clone()),
            Arc::clone(&notifier) as Arc<dyn Notifier>,
        ),
        (DELAY_MS, STALE_AFTER_MS),
        Arc::new(Notify::new()),
        Duration::from_secs(60),
    );

    // Act
    harness.clock.advance(QUIET_MS);
    let round = worker.round().await;

    // Assert
    assert!(STRANGER < octocat().github_id);
    assert_eq!(
        round,
        Round {
            inserted: 2,
            obsolete: 1,
            sent: 1,
            ..Round::default()
        }
    );
    assert_eq!(listed(&notifier.listed), [(STRANGER, vec![own(hubots)])]);

    Ok(())
}

#[tokio::test]
async fn the_task_tells_of_a_claim_that_comes_due_without_any_write() -> TestResult {
    // Arrange
    let harness = Harness::new().await?;
    let notifier = Arc::new(RecordingNotifier::default());
    let worker = worker(&harness, &notifier);
    hold(&harness, "Pick model", &octocat()).await?;
    harness.clock.advance(QUIET_MS - 100);
    let running = tokio::spawn(worker.run());

    // Act
    tokio::time::sleep(Duration::from_millis(100)).await;
    let at_start = notifier.quiet_claims().len();
    harness.clock.advance(100);
    tokio::time::sleep(Duration::from_millis(1_300)).await;
    let when_due = notifier.quiet_claims().len();
    running.abort();

    // Assert
    assert_eq!((at_start, when_due), (0, 1));

    Ok(())
}
