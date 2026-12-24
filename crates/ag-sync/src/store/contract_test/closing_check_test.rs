//! The closing check: the task Sync files under a milestone with criteria
//! when its last open task closes. Finishing it with every criterion closes
//! the milestone, any other end leaves the milestone open for its owner, and
//! work that closes later gets a new one.

use ag_sync_types::edit::Request as EditRequest;
use ag_sync_types::human_input::{Kind, Level, When};
use ag_sync_types::model::{EventKind, MilestoneStatus, TaskKind};

use super::closure_test::{cancel, due, events_after, finish, hold, latest_seq, milestone};
use super::pull_request_test::{PULL, apply, linking, merge, seed_listing};
use super::support_test::{
    LISTED, TestResult, admin, close_as, key, new_milestone, new_task, seed_project,
};
use crate::clock::test_support::TEST_NOW_MS;
use crate::domain::closing_check::SESSION;
use crate::domain::dependency::DependencyChange;
use crate::domain::milestone::{AUTOMATIC_CLOSE_BODY, Milestone, MilestoneEdit};
use crate::domain::pull_request::Applied;
use crate::domain::refusal::{Refusal, SyncError};
use crate::domain::task::{Task, TaskStatus};
use crate::service::test_support::{PROJECT_KEY, hubot, octocat};
use crate::store::{ClosedTask, NewMilestone, NewTask, Store};

/// The criteria of the milestone the scenarios close.
const CRITERIA: [&str; 2] = ["It ships", "The owner confirms the design"];

/// Returns [`CRITERIA`] as a store keeps them.
pub(super) fn criteria() -> Vec<String> {
    CRITERIA.map(str::to_owned).to_vec()
}

/// Creates the project [`key`] with milestone 1, which has [`CRITERIA`], and
/// its task 1.
async fn seed_with_criteria(store: &dyn Store) -> TestResult {
    seed_project(store).await?;
    let ship = new_milestone("Ship")?;
    store
        .create_milestone(
            &key()?,
            NewMilestone {
                draft: ship.draft.clone().with_criteria(&criteria())?,
                ..ship
            },
        )
        .await?;
    store.create_task(&key()?, new_task("One")?).await?;

    Ok(())
}

/// Seeds the project as [`seed_with_criteria`] does and finishes task 1, which
/// files the closing check, task 2.
async fn seed_with_check(store: &dyn Store) -> TestResult<ClosedTask> {
    seed_with_criteria(store).await?;
    hold(store, 1).await?;

    finish(store, 1, 5, None).await
}

/// Has `octocat` claim the check `number`, whose question the owner answered.
pub(super) async fn hold_answered(store: &dyn Store, number: u64) -> TestResult {
    store
        .record_human_input(&key()?, number, "Confirmed", &octocat(), TEST_NOW_MS)
        .await?;

    hold(store, number).await
}

/// Returns the check, the number, and the status of the milestone that
/// `closed` settled.
fn settled(closed: &ClosedTask) -> Option<(Option<u64>, u64, MilestoneStatus)> {
    closed.settled.as_ref().map(|settled| {
        (
            settled.check,
            settled.milestone.number,
            settled.milestone.status,
        )
    })
}

/// Returns every task of the project by number.
async fn tasks(store: &dyn Store) -> TestResult<Vec<Task>> {
    let latest = store
        .changes(&key()?, 0, 100)
        .await?
        .events
        .into_iter()
        .filter(|event| event.kind == EventKind::TaskCreated)
        .filter_map(|event| event.task)
        .max()
        .unwrap_or(0);
    let mut tasks = Vec::new();
    for number in 1..=latest {
        tasks.push(store.task(&key()?, number, None).await?.entry.task);
    }

    Ok(tasks)
}

pub(crate) async fn the_last_task_of_a_milestone_with_criteria_files_one_closing_check(
    store: &dyn Store,
) -> TestResult {
    // Arrange
    seed_with_criteria(store).await?;
    hold(store, 1).await?;

    // Act
    let last = finish(store, 1, 5, None).await?;
    let kept = milestone(store, 1).await?;
    let check = store.task(&key()?, 2, None).await?;

    // Assert
    assert_eq!(settled(&last), Some((Some(2), 1, MilestoneStatus::Open)));
    assert_eq!(
        (kept.status, kept.closed_at_ms),
        (MilestoneStatus::Open, None)
    );
    let task = &check.entry.task;
    assert_eq!(task.acceptance_criteria, criteria());
    assert_eq!(
        (task.kind, task.milestone, task.status),
        (TaskKind::Task, 1, TaskStatus::Open)
    );
    assert_eq!(task.repository, None);
    assert_eq!(task.created_by, "octocat", "the project's owner");
    assert_eq!(check.entry.hold, None);
    let forecast = task.human_input.as_ref().expect("a forecast");
    assert_eq!(
        (forecast.level, forecast.kind, forecast.when),
        (Level::Required, Some(Kind::Approval), Some(When::AtLanding)),
        "a criterion names the owner's confirmation"
    );
    let events: Vec<_> = check
        .events
        .iter()
        .map(|event| (event.kind, event.milestone, event.session.as_deref()))
        .collect();
    assert_eq!(events, [(EventKind::TaskCreated, Some(1), Some(SESSION))]);
    assert_eq!(tasks(store).await?.len(), 2, "one check");
    assert_eq!(due(store, TEST_NOW_MS + 100).await?, [], "nothing closed");

    Ok(())
}

pub(crate) async fn a_check_finished_with_every_criterion_closes_its_milestone_as_confirmed(
    store: &dyn Store,
) -> TestResult {
    // Arrange
    seed_with_check(store).await?;
    hold(store, 2).await?;

    // Act
    let unasked = finish(store, 2, 8, Some(vec![1, 2])).await;
    store
        .record_human_input(&key()?, 2, "Confirmed", &octocat(), TEST_NOW_MS + 8)
        .await?;
    let before = latest_seq(store).await?;
    let checked = finish(store, 2, 9, Some(vec![1, 2])).await?;

    // Assert
    assert!(
        matches!(
            unasked,
            Err(SyncError::Refused(Refusal::HumanInputRequired(_)))
        ),
        "the owner did not confirm the design yet: {unasked:?}"
    );
    assert_eq!(settled(&checked), Some((None, 1, MilestoneStatus::Done)));
    let closed = milestone(store, 1).await?;
    assert!(closed.criteria_confirmed);
    assert_eq!(closed.closed_at_ms, Some(TEST_NOW_MS + 9));
    assert_eq!(
        events_after(store, before).await?,
        [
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
        ]
    );
    assert_eq!(
        due(store, TEST_NOW_MS + 9).await?,
        [(PROJECT_KEY.to_owned(), 1, 9)]
    );

    Ok(())
}

/// How a check ends without confirming the milestone's criteria.
#[derive(Clone, Copy, Debug)]
enum Ending {
    Canceled,
    CriteriaEdited,
    MilestoneCriteriaEdited,
    Unconfirmed,
}

/// Files a milestone with [`CRITERIA`], finishes its one task, ends its check
/// as `ending`, and returns what that end settled with the milestone.
async fn end_check(store: &dyn Store, ending: Ending) -> TestResult<(ClosedTask, Milestone)> {
    let ship = new_milestone("Ship")?;
    let number = store
        .create_milestone(
            &key()?,
            NewMilestone {
                draft: ship.draft.clone().with_criteria(&criteria())?,
                ..ship
            },
        )
        .await?
        .number;
    let mut work = new_task("Work")?;
    work.draft.milestone = number;
    let work = store.create_task(&key()?, work).await?.value.task.number;
    hold(store, work).await?;
    finish(store, work, 5, None).await?;
    let check = work + 1;
    hold_answered(store, check).await?;
    let ended = match ending {
        Ending::Canceled => cancel(store, check, 6).await?,
        Ending::CriteriaEdited => {
            let request = EditRequest::new(None, None, Some(&["It ships".to_owned()]), None, None)
                .map_err(Refusal::Invalid)?;
            store
                .edit_task(&key()?, check, request, &admin(), None, TEST_NOW_MS + 6)
                .await?;

            finish(store, check, 7, Some(vec![1])).await?
        }
        Ending::MilestoneCriteriaEdited => {
            store
                .edit_milestone(
                    &key()?,
                    number,
                    MilestoneEdit {
                        acceptance_criteria: Some(vec!["It ships twice".to_owned()]),
                        goal: None,
                        title: None,
                    },
                    &admin(),
                    TEST_NOW_MS + 6,
                )
                .await?;

            finish(store, check, 7, Some(vec![1, 2])).await?
        }
        Ending::Unconfirmed => finish(store, check, 7, None).await?,
    };

    Ok((ended, milestone(store, number).await?))
}

pub(crate) async fn a_check_that_confirms_nothing_leaves_the_milestone_open_and_files_no_other(
    store: &dyn Store,
) -> TestResult {
    // Arrange
    seed_project(store).await?;
    let endings = [
        Ending::Canceled,
        Ending::CriteriaEdited,
        Ending::MilestoneCriteriaEdited,
        Ending::Unconfirmed,
    ];

    for (ending, number) in endings.into_iter().zip(1..) {
        // Act
        let (ended, kept) = end_check(store, ending).await?;

        // Assert
        assert_eq!(
            settled(&ended),
            Some((None, number, MilestoneStatus::Open)),
            "{ending:?}"
        );
        assert_eq!(kept.status, MilestoneStatus::Open, "{ending:?}");
    }
    assert_eq!(tasks(store).await?.len(), 8, "each milestone got one check");
    assert_eq!(due(store, TEST_NOW_MS + 100).await?, []);
    let decided = close_as(store, 1, MilestoneStatus::Done, TEST_NOW_MS + 20).await?;
    assert_eq!(decided.status, MilestoneStatus::Done, "the owner decides");

    Ok(())
}

pub(crate) async fn a_check_waits_for_the_work_it_found_missing_and_no_other_is_filed(
    store: &dyn Store,
) -> TestResult {
    // Arrange
    seed_with_check(store).await?;
    hold_answered(store, 2).await?;

    // Act: the check finds a gap, waits on task 3, and is finished after it.
    let refused = finish(store, 2, 6, Some(vec![1])).await;
    store.create_task(&key()?, new_task("Missing")?).await?;
    store
        .change_task_dependencies(
            &key()?,
            2,
            DependencyChange {
                add: vec![3],
                remove: Vec::new(),
            },
            &admin(),
            None,
            TEST_NOW_MS + 7,
        )
        .await?;
    hold(store, 3).await?;
    let missing = finish(store, 3, 8, None).await?;
    let waited = store.task(&key()?, 2, None).await?;
    let checked = finish(store, 2, 9, Some(vec![1, 2])).await?;

    // Assert
    let refused = format!("{:?}", refused.expect_err("a criterion is not met"));
    assert!(
        refused.contains("make this task depend on them with edit_task_dependencies"),
        "{refused}"
    );
    assert_eq!(settled(&missing), None, "the check is open");
    assert_eq!(waited.entry.task.status, TaskStatus::Open);
    assert!(
        waited
            .dependencies
            .iter()
            .all(|entry| entry.task.status == TaskStatus::Done),
        "nothing keeps the check waiting"
    );
    assert_eq!(settled(&checked), Some((None, 1, MilestoneStatus::Done)));
    assert_eq!(tasks(store).await?.len(), 3, "no second check");

    Ok(())
}

pub(crate) async fn work_finished_after_a_reopen_gets_a_new_check(store: &dyn Store) -> TestResult {
    // Arrange
    seed_with_check(store).await?;
    hold_answered(store, 2).await?;
    finish(store, 2, 6, Some(vec![1, 2])).await?;
    store
        .reopen_milestone(&key()?, 1, &admin(), TEST_NOW_MS + 7)
        .await?;
    store.create_task(&key()?, new_task("More")?).await?;
    hold(store, 3).await?;

    // Act
    let more = finish(store, 3, 8, None).await?;
    hold_answered(store, 4).await?;
    let checked = finish(store, 4, 9, Some(vec![1, 2])).await?;

    // Assert
    assert_eq!(settled(&more), Some((Some(4), 1, MilestoneStatus::Open)));
    assert_eq!(settled(&checked), Some((None, 1, MilestoneStatus::Done)));

    Ok(())
}

pub(crate) async fn a_check_moved_to_another_milestone_is_an_ordinary_task_there(
    store: &dyn Store,
) -> TestResult {
    // Arrange: the check of M1, task 2, is the only task of M2.
    seed_with_check(store).await?;
    let next = new_milestone("Next")?;
    store
        .create_milestone(
            &key()?,
            NewMilestone {
                draft: next.draft.clone().with_criteria(&["It runs".to_owned()])?,
                ..next
            },
        )
        .await?;
    store
        .set_task_milestone(&key()?, 2, 2, &admin(), TEST_NOW_MS + 6)
        .await?;
    hold_answered(store, 2).await?;

    // Act
    let refused = finish(store, 2, 7, Some(vec![1])).await;
    let moved = finish(store, 2, 8, Some(vec![1, 2])).await?;

    // Assert
    let refused = format!("{:?}", refused.expect_err("a criterion is not met"));
    assert!(
        !refused.contains("edit_task_dependencies"),
        "an ordinary task's way out: {refused}"
    );
    assert_eq!(settled(&moved), Some((Some(3), 2, MilestoneStatus::Open)));
    assert_eq!(
        store
            .task(&key()?, 3, None)
            .await?
            .entry
            .task
            .acceptance_criteria,
        ["It runs"]
    );

    Ok(())
}

pub(crate) async fn a_milestone_with_criteria_whose_tasks_were_all_canceled_closes_without_a_check(
    store: &dyn Store,
) -> TestResult {
    // Arrange
    seed_with_criteria(store).await?;
    store.create_task(&key()?, new_task("Two")?).await?;

    // Act
    cancel(store, 1, 5).await?;
    let last = cancel(store, 2, 6).await?;

    // Assert
    assert_eq!(settled(&last), Some((None, 1, MilestoneStatus::Canceled)));
    assert!(!milestone(store, 1).await?.criteria_confirmed);
    assert_eq!(tasks(store).await?.len(), 2);

    Ok(())
}

pub(crate) async fn a_merge_that_finishes_the_last_task_files_the_check_as_the_owner(
    store: &dyn Store,
) -> TestResult {
    // Arrange: hubot created the task last, and the owner task 1 before it.
    seed_listing(store, &key()?, &[LISTED]).await?;
    store
        .edit_milestone(
            &key()?,
            1,
            MilestoneEdit {
                acceptance_criteria: Some(vec!["It ships".to_owned()]),
                goal: None,
                title: None,
            },
            &admin(),
            TEST_NOW_MS,
        )
        .await?;
    store.create_task(&key()?, linking("One", PULL)?).await?;
    store
        .create_task(
            &key()?,
            NewTask {
                creator: hubot(),
                ..linking("Two", PULL)?
            },
        )
        .await?;

    // Act
    apply(store, 1, &merge()).await?;
    let applied = apply(store, 2, &merge()).await?;

    // Assert
    assert_eq!(applied, Applied::Finished);
    let check = store.task(&key()?, 3, None).await?.entry.task;
    assert_eq!(check.created_by, "octocat");
    assert_eq!(check.repository, None, "it names none of the listed ones");
    assert_eq!(
        check.human_input.map(|forecast| forecast.level),
        Some(Level::None),
        "no criterion names a person"
    );
    assert_eq!(milestone(store, 1).await?.status, MilestoneStatus::Open);
    assert!(
        matches!(
            store.task(&key()?, 4, None).await,
            Err(SyncError::Refused(Refusal::TaskNotFound(4)))
        ),
        "one check"
    );

    Ok(())
}
