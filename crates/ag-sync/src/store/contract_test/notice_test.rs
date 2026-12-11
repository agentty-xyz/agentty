//! Question notices: one per task and forecast time however often it is
//! inserted, listed by when they are due, and finished or rescheduled once.

use futures_util::future::join_all;

use super::invitation_test::admit;
use super::support_test::{
    Noticed, OWNER, STRANGER, TestResult, create_tasks, key, new_milestone, new_task, owned,
    project, seed,
};
use crate::domain::notice::{Notice, NoticeEnding, NoticeKey, NoticeStatus, ProjectHead};
use crate::domain::refusal::{Refusal, SyncError};
use crate::notice::NoticeOutcome;
use crate::service::test_support::PROJECT_KEY;
use crate::store::{Seed, Store};

/// The key of the second project the scenarios use, which sorts before
/// [`PROJECT_KEY`].
const OTHER: &str = "abacus";

/// Returns the notice of task `task` for the forecast set at `set_at_ms`.
fn notice(task: u64, set_at_ms: u64) -> NoticeKey {
    NoticeKey { task, set_at_ms }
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
async fn seed_other(store: &dyn Store) -> TestResult {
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

/// Returns the project, task, forecast time, and due time of each notice due
/// at `now_ms`, in the order the store lists them, at most `limit`.
async fn due(
    store: &dyn Store,
    now_ms: u64,
    limit: usize,
) -> TestResult<Vec<(String, u64, u64, u64)>> {
    Ok(store
        .due_notices(now_ms, limit)
        .await?
        .into_iter()
        .map(|due| {
            (
                due.project.key.as_str().to_owned(),
                due.notice.key.task,
                due.notice.key.set_at_ms,
                due.notice.due_at_ms,
            )
        })
        .collect())
}

/// Returns the stored notice `key` of the project [`key`].
async fn stored(store: &dyn Noticed, notice: NoticeKey) -> TestResult<Option<Notice>> {
    store.notice(&key()?.project, notice).await
}

pub(crate) async fn a_second_insert_for_one_task_and_forecast_time_changes_nothing(
    store: &dyn Noticed,
) -> TestResult {
    // Arrange
    seed_tasks(store).await?;
    let first = store
        .insert_notice(&key()?, notice(1, 40), 700, 100)
        .await?;
    store
        .finish_notice(
            &key()?,
            notice(1, 40),
            NoticeEnding::Answered(NoticeOutcome::Sent),
            800,
        )
        .await?;
    let ended = stored(store, notice(1, 40)).await?;

    // Act
    let again = store
        .insert_notice(&key()?, notice(1, 40), 9_000, 900)
        .await?;

    // Assert
    assert!(first, "the first insert inserts");
    assert!(!again, "the second insert of the key inserts nothing");
    assert_eq!(
        stored(store, notice(1, 40)).await?,
        ended,
        "an ended notice stays as it ended, so a question is mailed once"
    );
    assert_eq!(due(store, 10_000, 10).await?, []);

    Ok(())
}

pub(crate) async fn a_changed_forecast_or_another_task_is_a_new_notice(
    store: &dyn Noticed,
) -> TestResult {
    // Arrange
    seed_tasks(store).await?;
    store
        .insert_notice(&key()?, notice(1, 40), 700, 100)
        .await?;

    // Act
    let changed = store
        .insert_notice(&key()?, notice(1, 50), 750, 110)
        .await?;
    let other = store
        .insert_notice(&key()?, notice(2, 40), 720, 120)
        .await?;

    // Assert
    assert!(changed && other);
    assert_eq!(
        due(store, 1_000, 10).await?,
        [
            (PROJECT_KEY.to_owned(), 1, 40, 700),
            (PROJECT_KEY.to_owned(), 2, 40, 720),
            (PROJECT_KEY.to_owned(), 1, 50, 750),
        ]
    );
    assert_eq!(
        stored(store, notice(1, 50)).await?,
        Some(Notice::new(notice(1, 50), 750, 110))
    );

    Ok(())
}

pub(crate) async fn due_notices_list_the_pending_ones_that_are_due_by_time_across_projects(
    store: &dyn Noticed,
) -> TestResult {
    // Arrange: inserted out of order, two of them due together.
    seed_tasks(store).await?;
    seed_other(store).await?;
    let other = owned(OTHER, OWNER)?;
    store.insert_notice(&key()?, notice(2, 7), 500, 100).await?;
    store.insert_notice(&key()?, notice(1, 9), 300, 100).await?;
    store.insert_notice(&key()?, notice(1, 8), 300, 100).await?;
    store.insert_notice(&other, notice(1, 5), 500, 100).await?;
    store.insert_notice(&key()?, notice(1, 4), 900, 100).await?;
    store
        .finish_notice(&key()?, notice(1, 8), NoticeEnding::Obsolete, 200)
        .await?;

    // Act
    let at_500 = due(store, 500, 10).await?;
    let limited = due(store, 500, 2).await?;
    let early = due(store, 299, 10).await?;
    let listed = store.due_notices(500, 10).await?;

    // Assert
    assert_eq!(
        at_500,
        [
            (PROJECT_KEY.to_owned(), 1, 9, 300),
            (OTHER.to_owned(), 1, 5, 500),
            (PROJECT_KEY.to_owned(), 2, 7, 500),
        ],
        "earliest first, then by project key, and neither an ended nor a later notice"
    );
    assert_eq!(limited, at_500[..2]);
    assert_eq!(early, []);
    let owners: Vec<u64> = listed.iter().map(|due| due.project.owner).collect();
    assert_eq!(owners, [OWNER; 3], "each is listed with its project");

    Ok(())
}

pub(crate) async fn a_notice_is_rescheduled_and_finished_as_the_notifier_decides(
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
            .insert_notice(&key()?, notice(1, index as u64), 700, 100)
            .await?;
    }
    store.insert_notice(&key()?, notice(2, 1), 700, 100).await?;
    store.insert_notice(&key()?, notice(2, 2), 700, 100).await?;
    store.insert_notice(&key()?, notice(2, 3), 700, 100).await?;

    // Act: one failed attempt, and then each way to end.
    let rescheduled = store
        .reschedule_notice(&key()?, notice(1, 0), 1_000, 710)
        .await?;
    let mut ended = Vec::new();
    for (index, (outcome, _)) in outcomes.iter().enumerate() {
        ended.push(
            store
                .finish_notice(
                    &key()?,
                    notice(1, index as u64),
                    NoticeEnding::Answered(*outcome),
                    800,
                )
                .await?,
        );
    }
    store
        .reschedule_notice(&key()?, notice(2, 1), 2_000, 720)
        .await?;
    store
        .finish_notice(&key()?, notice(2, 1), NoticeEnding::Failed, 810)
        .await?;
    store
        .finish_notice(&key()?, notice(2, 2), NoticeEnding::Obsolete, 820)
        .await?;
    store
        .reschedule_notice(&key()?, notice(2, 3), 3_000, 830)
        .await?;

    // Assert
    assert!(rescheduled);
    assert_eq!(ended, [true; 5]);
    for (index, (outcome, status)) in outcomes.iter().enumerate() {
        let notice = stored(store, notice(1, index as u64)).await?;
        let attempts = u64::from(index == 0) + 1;
        assert_eq!(
            notice.map(|notice| (notice.status, notice.outcome, notice.attempts)),
            Some((*status, Some(*outcome), attempts)),
            "{outcome:?}"
        );
    }
    let failed = stored(store, notice(2, 1)).await?.expect("stored");
    assert_eq!(
        (
            failed.status,
            failed.outcome,
            failed.attempts,
            failed.updated_at_ms
        ),
        (NoticeStatus::Failed, None, 2, 810)
    );
    let obsolete = stored(store, notice(2, 2)).await?.expect("stored");
    assert_eq!(
        (obsolete.status, obsolete.attempts, obsolete.updated_at_ms),
        (NoticeStatus::Obsolete, 0, 820),
        "no call was made, so none is counted"
    );
    let waiting = stored(store, notice(2, 3)).await?.expect("stored");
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
        [(PROJECT_KEY.to_owned(), 2, 3, 3_000)]
    );

    Ok(())
}

pub(crate) async fn a_missing_or_ended_notice_is_not_changed_by_finishing_or_rescheduling(
    store: &dyn Noticed,
) -> TestResult {
    // Arrange
    seed_tasks(store).await?;
    store.insert_notice(&key()?, notice(1, 1), 700, 100).await?;
    store
        .finish_notice(&key()?, notice(1, 1), NoticeEnding::Obsolete, 200)
        .await?;
    let ended = stored(store, notice(1, 1)).await?;

    // Act
    let finished = store
        .finish_notice(&key()?, notice(1, 1), NoticeEnding::Failed, 300)
        .await?;
    let rescheduled = store
        .reschedule_notice(&key()?, notice(1, 1), 900, 300)
        .await?;
    let missing_finish = store
        .finish_notice(&key()?, notice(1, 2), NoticeEnding::Failed, 300)
        .await?;
    let missing_reschedule = store
        .reschedule_notice(&key()?, notice(2, 1), 900, 300)
        .await?;

    // Assert
    assert_eq!(
        [finished, rescheduled, missing_finish, missing_reschedule],
        [false; 4]
    );
    assert_eq!(stored(store, notice(1, 1)).await?, ended);
    assert_eq!(stored(store, notice(1, 2)).await?, None);
    assert_eq!(stored(store, notice(2, 1)).await?, None);

    Ok(())
}

pub(crate) async fn a_notice_needs_a_task_of_the_project_and_a_member_asking(
    store: &dyn Noticed,
) -> TestResult {
    // Arrange
    seed_tasks(store).await?;
    store.insert_notice(&key()?, notice(1, 1), 700, 100).await?;
    let stranger = owned(PROJECT_KEY, STRANGER)?;

    // Act
    let no_task = store.insert_notice(&key()?, notice(3, 1), 700, 100).await;
    let no_member_insert = store.insert_notice(&stranger, notice(1, 2), 700, 100).await;
    let no_member_finish = store
        .finish_notice(&stranger, notice(1, 1), NoticeEnding::Failed, 200)
        .await;
    let no_member_reschedule = store
        .reschedule_notice(&stranger, notice(1, 1), 900, 200)
        .await;

    // Assert
    assert!(refused(&no_task, &Refusal::TaskNotFound(3)), "{no_task:?}");
    for outcome in [no_member_insert, no_member_finish, no_member_reschedule] {
        assert!(refused(&outcome, &Refusal::ProjectNotFound), "{outcome:?}");
    }
    assert_eq!(stored(store, notice(3, 1)).await?, None);
    assert_eq!(stored(store, notice(1, 2)).await?, None);
    assert_eq!(
        stored(store, notice(1, 1)).await?,
        Some(Notice::new(notice(1, 1), 700, 100)),
        "a refused change changes nothing"
    );

    Ok(())
}

pub(crate) async fn simultaneous_inserts_of_one_notice_insert_it_once(
    store: &dyn Noticed,
) -> TestResult {
    // Arrange
    seed_tasks(store).await?;
    let access = key()?;

    // Act
    let outcomes = join_all(
        (0..8).map(|due_at_ms| store.insert_notice(&access, notice(1, 1), 700 + due_at_ms, 100)),
    )
    .await;

    // Assert
    let inserted: Vec<bool> = outcomes.into_iter().collect::<Result<_, _>>()?;
    assert_eq!(inserted.iter().filter(|inserted| **inserted).count(), 1);
    assert_eq!(due(store, 10_000, 10).await?.len(), 1);

    Ok(())
}

pub(crate) async fn project_heads_answer_each_projects_latest_event_by_key(
    store: &dyn Noticed,
) -> TestResult {
    // Arrange
    seed_tasks(store).await?;
    seed_other(store).await?;
    let latest = |access| async move {
        store
            .changes(access, 0, 1)
            .await
            .map(|changes| changes.latest_seq)
    };
    let (first, other) = (key()?, owned(OTHER, OWNER)?);
    let before = store.project_heads().await?;
    store.create_task(&first, new_task("Three")?).await?;

    // Act
    let after = store.project_heads().await?;

    // Assert
    let heads = |heads: &[ProjectHead]| {
        heads
            .iter()
            .map(|head| (head.project.key.as_str().to_owned(), head.latest_seq))
            .collect::<Vec<_>>()
    };
    assert_eq!(
        heads(&before),
        [
            (OTHER.to_owned(), latest(&other).await?),
            (PROJECT_KEY.to_owned(), latest(&first).await? - 1),
        ],
        "by key, each with the seq of its latest event"
    );
    assert_eq!(
        heads(&after),
        [
            (OTHER.to_owned(), latest(&other).await?),
            (PROJECT_KEY.to_owned(), latest(&first).await?),
        ]
    );
    assert!(after.iter().all(|head| head.project.owner == OWNER));

    Ok(())
}

pub(crate) async fn a_joining_member_changes_the_projects_head(store: &dyn Noticed) -> TestResult {
    // Arrange
    seed_tasks(store).await?;
    let members = |heads: Vec<ProjectHead>| {
        heads
            .into_iter()
            .find(|head| head.project.key.as_str() == PROJECT_KEY)
            .map(|head| head.members)
    };
    let before = members(store.project_heads().await?);

    // Act
    admit(store, &[STRANGER], 1).await?;

    // Assert
    assert_eq!(before, Some(1), "the owner alone");
    assert_eq!(members(store.project_heads().await?), Some(2));

    Ok(())
}
