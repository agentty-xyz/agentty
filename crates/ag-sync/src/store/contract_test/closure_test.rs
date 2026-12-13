//! A milestone that closes by itself: finishing or canceling its last open
//! task closes it in the same step, as done when any of its tasks is done and
//! as canceled when all were, appends the automatic event, and queues one
//! notice for the owner. A milestone with no task, or with an open one, never
//! closes by itself, and a manual close still works.

use ag_sync_types::model::{EventKind, MilestoneStatus};

use super::support_test::{
    Noticed, TestResult, admin, at, cancellation, claim, key, new_milestone, new_task, new_task_in,
    seed, seed_project,
};
use crate::clock::test_support::TEST_NOW_MS;
use crate::domain::milestone::{AUTOMATIC_CLOSE_BODY, Milestone};
use crate::domain::notice::{ClosureKey, Notice, NoticeEnding, NoticeStatus};
use crate::domain::refusal::{Refusal, SyncError};
use crate::domain::secret::SecretHash;
use crate::domain::task::Finish;
use crate::notice::NoticeOutcome;
use crate::service::test_support::{PROJECT_KEY, octocat};
use crate::store::{ClosedTask, NewMilestone, NewTask, Store};

/// Returns the notice key of milestone `milestone` closed `offset_ms` after
/// [`TEST_NOW_MS`].
fn closed(milestone: u64, offset_ms: u64) -> ClosureKey {
    ClosureKey {
        milestone,
        closed_at_ms: TEST_NOW_MS + offset_ms,
    }
}

/// Has `octocat` claim task `number` with the claim `clm_<number>`.
async fn hold(store: &dyn Store, number: u64) -> TestResult {
    store
        .claim_task(
            &key()?,
            number,
            claim(octocat(), &format!("clm_{number}"), at(0), false)?,
        )
        .await?;

    Ok(())
}

/// Finishes task `number`, held through [`hold`], `offset_ms` after
/// [`TEST_NOW_MS`], naming `criteria_met`.
async fn finish(
    store: &dyn Store,
    number: u64,
    offset_ms: u64,
    criteria_met: Option<Vec<u64>>,
) -> TestResult<ClosedTask> {
    let finish = Finish {
        criteria_met,
        ..Finish::new("Done", None)?
    };

    store
        .finish_task(
            &key()?,
            number,
            SecretHash::of(&format!("clm_{number}")),
            &octocat(),
            finish,
            TEST_NOW_MS + offset_ms,
        )
        .await
}

/// Cancels task `number` `offset_ms` after [`TEST_NOW_MS`].
async fn cancel(store: &dyn Store, number: u64, offset_ms: u64) -> TestResult<ClosedTask> {
    store
        .cancel_task(
            &key()?,
            number,
            &cancellation(),
            &admin(),
            TEST_NOW_MS + offset_ms,
        )
        .await
}

/// Returns the kind, task, milestone, and body of every event the project
/// has from the one `after` on.
async fn events_after(
    store: &dyn Store,
    after: u64,
) -> TestResult<Vec<(EventKind, Option<u64>, Option<u64>, Option<String>)>> {
    Ok(store
        .changes(&key()?, after, 100)
        .await?
        .events
        .into_iter()
        .map(|event| (event.kind, event.task, event.milestone, event.body))
        .collect())
}

/// Returns the `seq` of the project's latest event.
async fn latest_seq(store: &dyn Store) -> TestResult<u64> {
    Ok(store.changes(&key()?, 0, 1).await?.latest_seq)
}

/// Returns the project's milestone `number`.
async fn milestone(store: &dyn Store, number: u64) -> TestResult<Milestone> {
    store
        .milestones(&key()?)
        .await?
        .into_iter()
        .find(|found| found.number == number)
        .ok_or_else(|| Refusal::MilestoneNotFound(number).into())
}

/// Returns the stored milestone-closed notice `key` of the project [`key`].
async fn stored(store: &dyn Noticed, notice: ClosureKey) -> TestResult<Option<Notice<ClosureKey>>> {
    store.closure(&key()?.project, notice).await
}

/// Returns the milestone and close time of each notice due at `now_ms`, in
/// the order the store lists them.
async fn due(store: &dyn Store, now_ms: u64) -> TestResult<Vec<(String, u64, u64)>> {
    Ok(store
        .due_closures(now_ms, 10)
        .await?
        .into_iter()
        .map(|due| {
            (
                due.project.key.as_str().to_owned(),
                due.notice.key.milestone,
                due.notice.key.closed_at_ms - TEST_NOW_MS,
            )
        })
        .collect())
}

/// Returns `octocat`'s new milestone titled `title` with `criteria`.
fn milestone_with(title: &str, criteria: &[&str]) -> TestResult<NewMilestone> {
    let milestone = new_milestone(title)?;
    let criteria: Vec<String> = criteria.iter().map(|text| (*text).to_owned()).collect();

    Ok(NewMilestone {
        draft: milestone.draft.clone().with_criteria(&criteria)?,
        ..milestone
    })
}

/// Returns `octocat`'s new task titled `title` with the criterion `It works`,
/// filed under milestone `milestone`.
fn task_with_criterion(title: &str, milestone: u64) -> TestResult<NewTask> {
    let task = new_task_in(title, milestone)?;

    Ok(NewTask {
        draft: task.draft.clone().with_criteria(&["It works".to_owned()])?,
        ..task
    })
}

pub(crate) async fn the_last_open_task_to_finish_closes_its_milestone_as_done_in_the_same_step(
    store: &dyn Noticed,
) -> TestResult {
    // Arrange
    seed(store).await?;
    store.create_task(&key()?, new_task("One")?).await?;
    store.create_task(&key()?, new_task("Two")?).await?;
    hold(store, 1).await?;
    hold(store, 2).await?;
    let before = latest_seq(store).await?;

    // Act
    let first = finish(store, 1, 5, None).await?;
    let second = finish(store, 2, 7, None).await?;
    let refused = store.create_task(&key()?, new_task("Three")?).await;

    // Assert
    assert_eq!(first.milestone, None, "a task is still open");
    assert_eq!(
        milestone(store, 1).await?.status,
        MilestoneStatus::Done,
        "the second finish closed it"
    );
    let closed_milestone = second.milestone.expect("the last finish closes it");
    assert_eq!(closed_milestone.number, 1);
    assert_eq!(closed_milestone.status, MilestoneStatus::Done);
    assert_eq!(closed_milestone.closed_at_ms, Some(TEST_NOW_MS + 7));
    assert!(!closed_milestone.criteria_confirmed);
    assert_eq!(second.entry.task.number, 2);
    assert_eq!(
        events_after(store, before).await?,
        [
            (
                EventKind::TaskFinished,
                Some(1),
                None,
                Some("Done".to_owned())
            ),
            (
                EventKind::TaskFinished,
                Some(2),
                None,
                Some("Done".to_owned())
            ),
            (
                EventKind::MilestoneDone,
                None,
                Some(1),
                Some(AUTOMATIC_CLOSE_BODY.to_owned())
            ),
        ],
        "one event for the close, marked automatic"
    );
    assert_eq!(
        stored(store, closed(1, 7)).await?,
        Some(Notice::new(closed(1, 7), TEST_NOW_MS + 7, TEST_NOW_MS + 7)),
        "the owner's notice is pending and due at once"
    );
    assert_eq!(
        due(store, TEST_NOW_MS + 7).await?,
        [(PROJECT_KEY.to_owned(), 1, 7)]
    );
    assert!(
        matches!(refused, Err(SyncError::Refused(Refusal::Invalid(_)))),
        "a task filed into the closed milestone is refused: {refused:?}"
    );

    Ok(())
}

pub(crate) async fn the_last_open_task_to_be_canceled_closes_its_milestone_as_canceled_unless_one_is_done(
    store: &dyn Noticed,
) -> TestResult {
    // Arrange: M1 has two tasks that are canceled; M2 has one that is done and
    // one that is canceled last.
    seed(store).await?;
    store
        .create_milestone(&key()?, new_milestone("Next")?)
        .await?;
    store.create_task(&key()?, new_task("One")?).await?;
    store.create_task(&key()?, new_task("Two")?).await?;
    store.create_task(&key()?, new_task_in("Three", 2)?).await?;
    store.create_task(&key()?, new_task_in("Four", 2)?).await?;
    hold(store, 3).await?;
    let before = latest_seq(store).await?;

    // Act
    let first = cancel(store, 1, 5).await?;
    let second = cancel(store, 2, 6).await?;
    let done = finish(store, 3, 7, None).await?;
    let last = cancel(store, 4, 8).await?;

    // Assert
    assert_eq!(first.milestone, None);
    assert_eq!(
        second
            .milestone
            .map(|closed| (closed.number, closed.status)),
        Some((1, MilestoneStatus::Canceled)),
        "every task of M1 was canceled"
    );
    assert_eq!(done.milestone, None);
    assert_eq!(
        last.milestone
            .map(|closed| (closed.number, closed.status, closed.criteria_confirmed)),
        Some((2, MilestoneStatus::Done, false)),
        "M2 has a done task"
    );
    let closes: Vec<_> = events_after(store, before)
        .await?
        .into_iter()
        .filter(|event| {
            matches!(
                event.0,
                EventKind::MilestoneDone | EventKind::MilestoneCanceled
            )
        })
        .collect();
    assert_eq!(
        closes,
        [
            (
                EventKind::MilestoneCanceled,
                None,
                Some(1),
                Some(AUTOMATIC_CLOSE_BODY.to_owned())
            ),
            (
                EventKind::MilestoneDone,
                None,
                Some(2),
                Some(AUTOMATIC_CLOSE_BODY.to_owned())
            ),
        ]
    );
    assert_eq!(
        due(store, TEST_NOW_MS + 100).await?,
        [
            (PROJECT_KEY.to_owned(), 1, 6),
            (PROJECT_KEY.to_owned(), 2, 8)
        ]
    );

    Ok(())
}

pub(crate) async fn a_milestone_with_an_open_task_or_none_never_closes_by_itself_and_a_manual_close_works(
    store: &dyn Noticed,
) -> TestResult {
    // Arrange: M1 has tasks 1 and 2, M2 has none, and M3 has task 3.
    seed(store).await?;
    for title in ["Empty", "Third"] {
        store
            .create_milestone(&key()?, new_milestone(title)?)
            .await?;
    }
    store.create_task(&key()?, new_task("One")?).await?;
    store.create_task(&key()?, new_task("Two")?).await?;
    store.create_task(&key()?, new_task_in("Three", 3)?).await?;
    hold(store, 1).await?;
    hold(store, 2).await?;
    hold(store, 3).await?;

    // Act
    let one_of_two = finish(store, 1, 5, None).await?;
    let manual = store
        .close_milestone(
            &key()?,
            1,
            (MilestoneStatus::Canceled, None),
            &admin(),
            TEST_NOW_MS + 6,
        )
        .await?;
    let after_manual = finish(store, 2, 7, None).await?;
    let other = finish(store, 3, 8, None).await?;
    let empty = milestone(store, 2).await?;
    let manual_empty = store
        .close_milestone(
            &key()?,
            2,
            (MilestoneStatus::Done, Some(&[])),
            &admin(),
            TEST_NOW_MS + 9,
        )
        .await?;

    // Assert
    assert_eq!(one_of_two.milestone, None, "task 2 is open");
    assert_eq!(manual.status, MilestoneStatus::Canceled);
    assert_eq!(
        after_manual.milestone, None,
        "a milestone that is closed already is not closed again"
    );
    assert_eq!(
        other.milestone.map(|closed| closed.number),
        Some(3),
        "M3 closed, and only M3"
    );
    assert_eq!(empty.status, MilestoneStatus::Open, "no task closes none");
    assert_eq!(manual_empty.status, MilestoneStatus::Done);
    assert_eq!(
        manual_empty.closed_at_ms,
        Some(TEST_NOW_MS + 9),
        "a manual close records no notice"
    );
    assert_eq!(
        due(store, TEST_NOW_MS + 100).await?,
        [(PROJECT_KEY.to_owned(), 3, 8)]
    );

    Ok(())
}

pub(crate) async fn a_done_milestone_reads_its_criteria_confirmed_when_its_tasks_confirmed_theirs(
    store: &dyn Noticed,
) -> TestResult {
    // Arrange: M1 and M2 each have a criterion and one task with a criterion;
    // the session confirms the task of M1 only.
    seed_project(store).await?;
    for title in ["Confirmed", "Unconfirmed"] {
        store
            .create_milestone(&key()?, milestone_with(title, &["It ships"])?)
            .await?;
    }
    store
        .create_task(&key()?, task_with_criterion("One", 1)?)
        .await?;
    store
        .create_task(&key()?, task_with_criterion("Two", 2)?)
        .await?;
    hold(store, 1).await?;
    hold(store, 2).await?;

    // Act
    let confirmed = finish(store, 1, 5, Some(vec![1])).await?;
    let unconfirmed = finish(store, 2, 6, None).await?;

    // Assert
    assert_eq!(
        confirmed.milestone.map(|closed| closed.criteria_confirmed),
        Some(true)
    );
    assert_eq!(
        unconfirmed
            .milestone
            .map(|closed| closed.criteria_confirmed),
        Some(false)
    );
    assert!(milestone(store, 1).await?.criteria_confirmed);
    assert!(!milestone(store, 2).await?.criteria_confirmed);

    Ok(())
}

pub(crate) async fn each_close_of_a_reopened_milestone_queues_a_notice_that_ends_once(
    store: &dyn Noticed,
) -> TestResult {
    // Arrange: M1 closes at 5, is reopened, and closes again at 9.
    seed(store).await?;
    store.create_task(&key()?, new_task("One")?).await?;
    hold(store, 1).await?;
    finish(store, 1, 5, None).await?;
    store
        .reopen_milestone(&key()?, 1, &admin(), TEST_NOW_MS + 6)
        .await?;
    store.create_task(&key()?, new_task("Two")?).await?;
    hold(store, 2).await?;
    finish(store, 2, 9, None).await?;

    // Act
    let listed = due(store, TEST_NOW_MS + 100).await?;
    let sent = store
        .finish_closure(
            &key()?,
            closed(1, 5),
            NoticeEnding::Answered(NoticeOutcome::Sent),
            TEST_NOW_MS + 20,
        )
        .await?;
    let again = store
        .finish_closure(
            &key()?,
            closed(1, 5),
            NoticeEnding::Failed,
            TEST_NOW_MS + 21,
        )
        .await?;
    let rescheduled = store
        .reschedule_closure(&key()?, closed(1, 9), TEST_NOW_MS + 500, TEST_NOW_MS + 30)
        .await?;
    let missing = store
        .reschedule_closure(&key()?, closed(1, 77), TEST_NOW_MS + 500, TEST_NOW_MS + 30)
        .await?;
    let missing_end = store
        .finish_closure(
            &key()?,
            closed(1, 77),
            NoticeEnding::Obsolete,
            TEST_NOW_MS + 30,
        )
        .await?;

    // Assert
    assert_eq!(
        listed,
        [
            (PROJECT_KEY.to_owned(), 1, 5),
            (PROJECT_KEY.to_owned(), 1, 9)
        ],
        "each close has a notice of its own"
    );
    assert!(sent && rescheduled);
    assert!(!again && !missing && !missing_end);
    let ended = stored(store, closed(1, 5)).await?.expect("stored");
    assert_eq!(
        (
            ended.status,
            ended.outcome,
            ended.attempts,
            ended.updated_at_ms
        ),
        (
            NoticeStatus::Sent,
            Some(NoticeOutcome::Sent),
            1,
            TEST_NOW_MS + 20
        ),
        "an ended notice stays as it ended"
    );
    let waiting = stored(store, closed(1, 9)).await?.expect("stored");
    assert_eq!(
        (waiting.status, waiting.attempts, waiting.due_at_ms),
        (NoticeStatus::Pending, 1, TEST_NOW_MS + 500)
    );
    assert_eq!(due(store, TEST_NOW_MS + 499).await?, []);
    assert_eq!(
        due(store, TEST_NOW_MS + 500).await?,
        [(PROJECT_KEY.to_owned(), 1, 9)]
    );

    Ok(())
}
