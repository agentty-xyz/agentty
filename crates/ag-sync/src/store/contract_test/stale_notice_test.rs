//! Stale-claim notices: one per task, quiet, and kind however often
//! it is inserted, listed by when they are due, and finished or rescheduled
//! once.

use futures_util::future::join_all;

use super::support_test::{
    Noticed, OWNER, STRANGER, TestResult, create_tasks, key, new_milestone, new_task, owned,
    project, seed,
};
use crate::domain::notice::{Notice, NoticeEnding, NoticeStatus, StaleKey};
use crate::domain::refusal::{Refusal, SyncError};
use crate::notice::NoticeOutcome;
use crate::service::test_support::PROJECT_KEY;
use crate::store::{Seed, Store};

/// The key of the second project the scenarios use, which sorts before
/// [`PROJECT_KEY`].
pub(super) const OTHER: &str = "abacus";

/// Returns the first notice of task `task`'s claim, quiet since
/// `quiet_since_ms`.
fn first(task: u64, quiet_since_ms: u64) -> StaleKey {
    StaleKey {
        task,
        quiet_since_ms,
        reminder: false,
    }
}

/// Returns the reminder of task `task`'s claim, quiet since
/// `quiet_since_ms`.
fn reminder(task: u64, quiet_since_ms: u64) -> StaleKey {
    StaleKey {
        reminder: true,
        ..first(task, quiet_since_ms)
    }
}

/// Returns whether `outcome` is the refusal `refusal`.
fn refused<Value>(outcome: &Result<Value, SyncError>, refusal: &Refusal) -> bool {
    matches!(outcome, Err(SyncError::Refused(found)) if found == refusal)
}

/// Creates the project [`key`] with tasks 1 and 2.
async fn seed_tasks(store: &dyn Store) -> TestResult {
    seed(store).await?;
    create_tasks(store, &["One", "Two"]).await
}

/// Creates the project [`OTHER`] with its task 1.
pub(super) async fn seed_other(store: &dyn Store) -> TestResult {
    let other = owned(OTHER, OWNER)?;
    store
        .create_project(project(OTHER)?, Seed::default())
        .await?;
    store
        .create_milestone(&other, new_milestone("Ship")?)
        .await?;
    store.create_task(&other, new_task("Elsewhere")?).await?;

    Ok(())
}

/// Returns the project, task, start of the quiet, whether it is the reminder,
/// and due time of each notice due at `now_ms`, in the order the store lists
/// them, at most `limit`.
async fn due(
    store: &dyn Store,
    now_ms: u64,
    limit: usize,
) -> TestResult<Vec<(String, u64, u64, bool, u64)>> {
    Ok(store
        .due_stale_notices(now_ms, limit)
        .await?
        .into_iter()
        .map(|due| {
            (
                due.project.key.as_str().to_owned(),
                due.notice.key.task,
                due.notice.key.quiet_since_ms,
                due.notice.key.reminder,
                due.notice.due_at_ms,
            )
        })
        .collect())
}

/// Returns the stored notice `notice` of the project [`key`].
async fn stored(store: &dyn Noticed, notice: StaleKey) -> TestResult<Option<Notice<StaleKey>>> {
    store.stale_notice(&key()?.project, notice).await
}

pub(crate) async fn a_second_insert_for_one_claim_activity_and_kind_changes_nothing(
    store: &dyn Noticed,
) -> TestResult {
    // Arrange
    seed_tasks(store).await?;
    let inserted = store
        .insert_stale_notice(&key()?, first(1, 40), 700, 100)
        .await?;
    store
        .finish_stale_notice(
            &key()?,
            first(1, 40),
            NoticeEnding::Answered(NoticeOutcome::Sent),
            800,
        )
        .await?;
    let ended = stored(store, first(1, 40)).await?;

    // Act
    let again = store
        .insert_stale_notice(&key()?, first(1, 40), 9_000, 900)
        .await?;

    // Assert
    assert!(inserted, "the first insert inserts");
    assert!(!again, "the second insert of the key inserts nothing");
    assert_eq!(
        stored(store, first(1, 40)).await?,
        ended,
        "an ended notice stays as it ended, so a claim is told of once"
    );
    assert_eq!(due(store, 10_000, 10).await?, []);

    Ok(())
}

pub(crate) async fn the_reminder_new_activity_and_another_task_are_new_notices(
    store: &dyn Noticed,
) -> TestResult {
    // Arrange
    seed_tasks(store).await?;
    store
        .insert_stale_notice(&key()?, first(1, 40), 700, 100)
        .await?;

    // Act
    let reminded = store
        .insert_stale_notice(&key()?, reminder(1, 40), 900, 100)
        .await?;
    let active = store
        .insert_stale_notice(&key()?, first(1, 50), 750, 110)
        .await?;
    let other = store
        .insert_stale_notice(&key()?, first(2, 40), 720, 120)
        .await?;

    // Assert
    assert!(reminded && active && other);
    assert_eq!(
        due(store, 1_000, 10).await?,
        [
            (PROJECT_KEY.to_owned(), 1, 40, false, 700),
            (PROJECT_KEY.to_owned(), 2, 40, false, 720),
            (PROJECT_KEY.to_owned(), 1, 50, false, 750),
            (PROJECT_KEY.to_owned(), 1, 40, true, 900),
        ]
    );
    assert_eq!(
        stored(store, reminder(1, 40)).await?,
        Some(Notice::new(reminder(1, 40), 900, 100))
    );

    Ok(())
}

pub(crate) async fn due_stale_notices_list_the_pending_ones_that_are_due_by_time_across_projects(
    store: &dyn Noticed,
) -> TestResult {
    // Arrange: inserted out of order, two of them due together.
    seed_tasks(store).await?;
    seed_other(store).await?;
    let other = owned(OTHER, OWNER)?;
    store
        .insert_stale_notice(&key()?, first(2, 7), 500, 100)
        .await?;
    store
        .insert_stale_notice(&key()?, reminder(1, 9), 300, 100)
        .await?;
    store
        .insert_stale_notice(&key()?, first(1, 9), 300, 100)
        .await?;
    store
        .insert_stale_notice(&other, first(1, 5), 500, 100)
        .await?;
    store
        .insert_stale_notice(&key()?, first(1, 4), 900, 100)
        .await?;
    store
        .insert_stale_notice(&key()?, first(1, 8), 300, 100)
        .await?;
    store
        .finish_stale_notice(&key()?, first(1, 8), NoticeEnding::Obsolete, 200)
        .await?;

    // Act
    let at_500 = due(store, 500, 10).await?;
    let limited = due(store, 500, 2).await?;
    let early = due(store, 299, 10).await?;
    let listed = store.due_stale_notices(500, 10).await?;

    // Assert
    assert_eq!(
        at_500,
        [
            (PROJECT_KEY.to_owned(), 1, 9, false, 300),
            (PROJECT_KEY.to_owned(), 1, 9, true, 300),
            (OTHER.to_owned(), 1, 5, false, 500),
            (PROJECT_KEY.to_owned(), 2, 7, false, 500),
        ],
        "earliest first, then by project key, and neither an ended nor a later notice"
    );
    assert_eq!(limited, at_500[..2]);
    assert_eq!(early, []);
    let owners: Vec<u64> = listed.iter().map(|due| due.project.owner).collect();
    assert_eq!(owners, [OWNER; 4], "each is listed with its project");

    Ok(())
}

pub(crate) async fn a_stale_notice_is_rescheduled_and_finished_as_the_notifier_decides(
    store: &dyn Noticed,
) -> TestResult {
    // Arrange
    seed_tasks(store).await?;
    let outcomes = [
        (NoticeOutcome::Sent, NoticeStatus::Sent),
        (NoticeOutcome::NoAddress, NoticeStatus::Skipped),
        (NoticeOutcome::OptedOut, NoticeStatus::Skipped),
        (NoticeOutcome::NotEligible, NoticeStatus::Skipped),
        (NoticeOutcome::Unconfigured, NoticeStatus::Skipped),
    ];
    for (index, _) in outcomes.iter().enumerate() {
        store
            .insert_stale_notice(&key()?, first(1, index as u64), 700, 100)
            .await?;
    }
    for activity in 1..=3 {
        store
            .insert_stale_notice(&key()?, reminder(2, activity), 700, 100)
            .await?;
    }

    // Act: one failed attempt, and then each way to end.
    let rescheduled = store
        .reschedule_stale_notice(&key()?, first(1, 0), 1_000, 710)
        .await?;
    let mut ended = Vec::new();
    for (index, (outcome, _)) in outcomes.iter().enumerate() {
        ended.push(
            store
                .finish_stale_notice(
                    &key()?,
                    first(1, index as u64),
                    NoticeEnding::Answered(*outcome),
                    800,
                )
                .await?,
        );
    }
    store
        .reschedule_stale_notice(&key()?, reminder(2, 1), 2_000, 720)
        .await?;
    store
        .finish_stale_notice(&key()?, reminder(2, 1), NoticeEnding::Failed, 810)
        .await?;
    store
        .finish_stale_notice(&key()?, reminder(2, 2), NoticeEnding::Obsolete, 820)
        .await?;
    store
        .reschedule_stale_notice(&key()?, reminder(2, 3), 3_000, 830)
        .await?;

    // Assert
    assert!(rescheduled);
    assert_eq!(ended, [true; 5]);
    for (index, (outcome, status)) in outcomes.iter().enumerate() {
        let notice = stored(store, first(1, index as u64)).await?;
        let attempts = u64::from(index == 0) + 1;
        assert_eq!(
            notice.map(|notice| (notice.status, notice.outcome, notice.attempts)),
            Some((*status, Some(*outcome), attempts)),
            "{outcome:?}"
        );
    }
    let failed = stored(store, reminder(2, 1)).await?.expect("stored");
    assert_eq!(
        (
            failed.status,
            failed.outcome,
            failed.attempts,
            failed.updated_at_ms
        ),
        (NoticeStatus::Failed, None, 2, 810)
    );
    let obsolete = stored(store, reminder(2, 2)).await?.expect("stored");
    assert_eq!(
        (obsolete.status, obsolete.attempts, obsolete.updated_at_ms),
        (NoticeStatus::Obsolete, 0, 820),
        "no call was made, so none is counted"
    );
    let waiting = stored(store, reminder(2, 3)).await?.expect("stored");
    assert_eq!(
        (
            waiting.status,
            waiting.attempts,
            waiting.due_at_ms,
            waiting.created_at_ms
        ),
        (NoticeStatus::Pending, 1, 3_000, 100)
    );
    assert_eq!(
        due(store, 2_999, 10).await?,
        [],
        "a rescheduled notice is not due before its new time"
    );
    assert_eq!(
        due(store, 3_000, 10).await?,
        [(PROJECT_KEY.to_owned(), 2, 3, true, 3_000)]
    );

    Ok(())
}

pub(crate) async fn a_missing_or_ended_stale_notice_is_not_changed_by_finishing_or_rescheduling(
    store: &dyn Noticed,
) -> TestResult {
    // Arrange
    seed_tasks(store).await?;
    store
        .insert_stale_notice(&key()?, first(1, 1), 700, 100)
        .await?;
    store
        .finish_stale_notice(&key()?, first(1, 1), NoticeEnding::Obsolete, 200)
        .await?;
    let ended = stored(store, first(1, 1)).await?;

    // Act
    let finished = store
        .finish_stale_notice(&key()?, first(1, 1), NoticeEnding::Failed, 300)
        .await?;
    let rescheduled = store
        .reschedule_stale_notice(&key()?, first(1, 1), 900, 300)
        .await?;
    let missing_finish = store
        .finish_stale_notice(&key()?, first(1, 2), NoticeEnding::Failed, 300)
        .await?;
    let missing_reminder = store
        .reschedule_stale_notice(&key()?, reminder(1, 1), 900, 300)
        .await?;
    let missing_task = store
        .reschedule_stale_notice(&key()?, first(2, 1), 900, 300)
        .await?;

    // Assert
    assert_eq!(
        [
            finished,
            rescheduled,
            missing_finish,
            missing_reminder,
            missing_task
        ],
        [false; 5]
    );
    assert_eq!(stored(store, first(1, 1)).await?, ended);
    assert_eq!(stored(store, first(1, 2)).await?, None);
    assert_eq!(stored(store, reminder(1, 1)).await?, None);
    assert_eq!(stored(store, first(2, 1)).await?, None);

    Ok(())
}

pub(crate) async fn a_stale_notice_needs_a_task_of_the_project_and_a_member_asking(
    store: &dyn Noticed,
) -> TestResult {
    // Arrange
    seed_tasks(store).await?;
    store
        .insert_stale_notice(&key()?, first(1, 1), 700, 100)
        .await?;
    let stranger = owned(PROJECT_KEY, STRANGER)?;

    // Act
    let no_task = store
        .insert_stale_notice(&key()?, first(3, 1), 700, 100)
        .await;
    let no_member_insert = store
        .insert_stale_notice(&stranger, first(1, 2), 700, 100)
        .await;
    let no_member_finish = store
        .finish_stale_notice(&stranger, first(1, 1), NoticeEnding::Failed, 200)
        .await;
    let no_member_reschedule = store
        .reschedule_stale_notice(&stranger, first(1, 1), 900, 200)
        .await;

    // Assert
    assert!(refused(&no_task, &Refusal::TaskNotFound(3)), "{no_task:?}");
    for outcome in [no_member_insert, no_member_finish, no_member_reschedule] {
        assert!(refused(&outcome, &Refusal::ProjectNotFound), "{outcome:?}");
    }
    assert_eq!(stored(store, first(3, 1)).await?, None);
    assert_eq!(stored(store, first(1, 2)).await?, None);
    assert_eq!(
        stored(store, first(1, 1)).await?,
        Some(Notice::new(first(1, 1), 700, 100)),
        "a refused change changes nothing"
    );

    Ok(())
}

pub(crate) async fn simultaneous_inserts_of_one_stale_notice_insert_it_once(
    store: &dyn Noticed,
) -> TestResult {
    // Arrange
    seed_tasks(store).await?;
    let access = key()?;

    // Act
    let outcomes =
        join_all((0..8).map(|due_at_ms| {
            store.insert_stale_notice(&access, first(1, 1), 700 + due_at_ms, 100)
        }))
        .await;

    // Assert
    let inserted: Vec<bool> = outcomes.into_iter().collect::<Result<_, _>>()?;
    assert_eq!(inserted.iter().filter(|inserted| **inserted).count(), 1);
    assert_eq!(due(store, 10_000, 10).await?.len(), 1);

    Ok(())
}
