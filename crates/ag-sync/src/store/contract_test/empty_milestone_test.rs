//! Milestones that lost their last open task without one closing: which of
//! them a project lists and why each is open, and the closing check that Sync
//! files once for one that misses it. Sync closes none of them.

use ag_sync_types::edit::Request as EditRequest;
use ag_sync_types::limit::CLOSING_CHECK_QUIET_MS;
use ag_sync_types::model::MilestoneStatus;
use ag_sync_types::review::{Lens, Schedule};
use futures_util::future::join_all;

use super::closing_check_test::{criteria, hold_answered};
use super::closure_test::{cancel, due, finish, milestone};
use super::review_schedule_test::schedule;
use super::support_test::{
    OWNER, TestResult, admin, at, claim, close_as, key, new_milestone, new_task, new_task_in,
    owned, project, seed_project,
};
use crate::clock::test_support::TEST_NOW_MS;
use crate::domain::closing_check::SESSION;
use crate::domain::empty_milestone::{EmptyMilestone, LatestClosed, NextCheck, Why};
use crate::domain::milestone::MilestoneEdit;
use crate::domain::project::ProjectAccess;
use crate::domain::refusal::Refusal;
use crate::domain::secret::SecretHash;
use crate::domain::task::Finish;
use crate::service::test_support::{PROJECT_KEY, octocat};
use crate::store::{NewMilestone, Seed, Store};

/// How long after [`TEST_NOW_MS`] the last open task of [`seed_emptied`]
/// moves out of its milestone.
const MOVED_MS: u64 = 10;

/// How long after [`TEST_NOW_MS`] Sync files the check of [`seed_emptied`].
const CHECK_MS: u64 = MOVED_MS + CLOSING_CHECK_QUIET_MS;

/// A time long after every check would be due.
const LATER_MS: u64 = 100 * CLOSING_CHECK_QUIET_MS;

/// The key of the second project the scenarios use, which sorts before the
/// key of [`key`].
const OTHER: &str = "abacus";

/// Creates a milestone titled `title` in the project `access` names, with
/// [`criteria`] when `checked`, and returns its number.
async fn create(
    store: &dyn Store,
    access: &ProjectAccess,
    title: &str,
    checked: bool,
) -> TestResult<u64> {
    let new = new_milestone(title)?;
    let criteria = if checked { criteria() } else { Vec::new() };
    let created = store
        .create_milestone(
            access,
            NewMilestone {
                draft: new.draft.clone().with_criteria(&criteria)?,
                ..new
            },
        )
        .await?;

    Ok(created.number)
}

/// Files two tasks under milestone `from` of the project `access` names,
/// finishes the first five milliseconds after [`TEST_NOW_MS`], and moves the
/// second to milestone `to` at `moved_ms`, which empties `from`.
async fn empty(
    store: &dyn Store,
    access: &ProjectAccess,
    (from, to): (u64, u64),
    moved_ms: u64,
) -> TestResult {
    let work = store
        .create_task(access, new_task_in("Work", from)?)
        .await?
        .value
        .task
        .number;
    let rest = store
        .create_task(access, new_task_in("Rest", from)?)
        .await?
        .value
        .task
        .number;
    store
        .claim_task(access, work, claim(octocat(), "clm_work", at(0), false)?)
        .await?;
    store
        .finish_task(
            access,
            work,
            SecretHash::of("clm_work"),
            &octocat(),
            Finish::new("Done", None)?,
            TEST_NOW_MS + 5,
        )
        .await?;
    store
        .set_task_milestone(access, rest, to, &admin(), TEST_NOW_MS + moved_ms)
        .await?;

    Ok(())
}

/// Creates the project [`key`] whose milestone 1 has criteria, a done task 1,
/// and no open task, since task 2 moved to milestone 2.
async fn seed_emptied(store: &dyn Store) -> TestResult {
    seed_project(store).await?;
    create(store, &key()?, "Ship", true).await?;
    create(store, &key()?, "Next", false).await?;
    empty(store, &key()?, (1, 2), MOVED_MS).await?;

    Ok(())
}

/// Returns the number of each milestone the project [`key`] lists as empty,
/// with why it is open.
async fn listed(store: &dyn Store) -> TestResult<Vec<(u64, Why)>> {
    Ok(store
        .empty_milestones(&key()?)
        .await?
        .iter()
        .map(|empty| (empty.number, empty.why()))
        .collect())
}

/// Files the check of milestone `number` of [`key`] when it is due
/// `offset_ms` after [`TEST_NOW_MS`], and returns its number.
async fn file(store: &dyn Store, number: u64, offset_ms: u64) -> TestResult<Option<u64>> {
    store
        .file_closing_check(&key()?, number, TEST_NOW_MS + offset_ms)
        .await
}

pub(crate) async fn a_milestone_whose_last_open_task_moved_out_gets_one_check_after_the_quiet_hours(
    store: &dyn Store,
) -> TestResult {
    // Arrange
    seed_emptied(store).await?;

    // Act
    let empty = store.empty_milestones(&key()?).await?;
    let next = store.next_closing_checks(10).await?;
    let early = file(store, 1, CHECK_MS - 1).await?;
    let filed = file(store, 1, CHECK_MS).await?;
    let again = file(store, 1, LATER_MS).await?;

    // Assert
    assert_eq!(
        empty,
        [EmptyMilestone {
            any_done: true,
            created_by: "octocat".to_owned(),
            has_criteria: true,
            latest_closed: Some(LatestClosed {
                at_ms: TEST_NOW_MS + 5,
                is_check: false,
                number: 1,
            }),
            number: 1,
            position: 1,
            quiet_since_ms: TEST_NOW_MS + MOVED_MS,
            reopened_at_ms: None,
            title: "Ship".to_owned(),
        }]
    );
    assert_eq!(
        next,
        [NextCheck {
            at_ms: TEST_NOW_MS + CHECK_MS,
            milestone: 1,
            project: key()?.project,
        }]
    );
    assert_eq!((early, filed, again), (None, Some(3), None));
    let check = store.task(&key()?, 3, None).await?;
    assert_eq!(check.entry.task.acceptance_criteria, criteria());
    assert_eq!(check.entry.task.milestone, 1);
    assert_eq!(check.entry.task.created_by, "octocat", "the owner");
    let sessions: Vec<_> = check
        .events
        .iter()
        .map(|event| event.session.as_deref())
        .collect();
    assert_eq!(sessions, [Some(SESSION)]);
    assert_eq!(milestone(store, 1).await?.status, MilestoneStatus::Open);
    assert_eq!(listed(store).await?, [], "the check is open");
    assert_eq!(store.next_closing_checks(10).await?, []);
    hold_answered(store, 3).await?;
    let checked = finish(store, 3, CHECK_MS + 1, Some(vec![1, 2])).await?;
    assert_eq!(
        checked.settled.map(|settled| settled.milestone.status),
        Some(MilestoneStatus::Done),
        "the filed check is a closing check"
    );

    Ok(())
}

pub(crate) async fn a_milestone_that_misses_no_check_is_listed_with_its_reason_and_gets_none(
    store: &dyn Store,
) -> TestResult {
    // Arrange: M1 takes the tasks that move out of the others.
    seed_project(store).await?;
    create(store, &key()?, "Rest", false).await?;
    store.create_task(&key()?, new_task("Open")?).await?;
    let without_task = create(store, &key()?, "Without a task", true).await?;
    let without_criteria = create(store, &key()?, "Without criteria", false).await?;
    empty(store, &key()?, (without_criteria, 1), MOVED_MS).await?;
    let canceled = create(store, &key()?, "Canceled", true).await?;
    let work = store
        .create_task(&key()?, new_task_in("Dropped", canceled)?)
        .await?;
    let rest = store
        .create_task(&key()?, new_task_in("Moved", canceled)?)
        .await?;
    cancel(store, work.value.task.number, 5).await?;
    store
        .set_task_milestone(
            &key()?,
            rest.value.task.number,
            1,
            &admin(),
            TEST_NOW_MS + 6,
        )
        .await?;
    let unchecked = create(store, &key()?, "Check canceled", true).await?;
    empty(store, &key()?, (unchecked, 1), MOVED_MS).await?;
    let check = file(store, unchecked, CHECK_MS).await?.expect("a check");
    cancel(store, check, CHECK_MS + 1).await?;
    let reopened = create(store, &key()?, "Reopened", true).await?;
    empty(store, &key()?, (reopened, 1), MOVED_MS).await?;
    close_as(store, reopened, MilestoneStatus::Canceled, TEST_NOW_MS + 11).await?;
    store
        .reopen_milestone(&key()?, reopened, &admin(), TEST_NOW_MS + 12)
        .await?;
    let all = [
        without_task,
        without_criteria,
        canceled,
        unchecked,
        reopened,
    ];

    // Act
    let reasons = listed(store).await?;
    let next = store.next_closing_checks(10).await?;
    let mut filed = Vec::new();
    for number in all {
        filed.push(file(store, number, LATER_MS).await?);
    }

    // Assert
    assert_eq!(
        reasons,
        [
            (without_task, Why::NoTask),
            (without_criteria, Why::NoCriteria),
            (canceled, Why::AllCanceled),
            (unchecked, Why::CheckEnded(check)),
            (reopened, Why::Reopened),
        ]
    );
    assert_eq!(next, []);
    assert_eq!(filed, [None; 5]);
    assert_eq!(file(store, 1, LATER_MS).await?, None, "it has open tasks");
    assert_eq!(file(store, 99, LATER_MS).await?, None, "it does not exist");
    for number in all {
        assert_eq!(
            milestone(store, number).await?.status,
            MilestoneStatus::Open,
            "M{number}"
        );
    }
    assert_eq!(due(store, TEST_NOW_MS + LATER_MS).await?, []);

    Ok(())
}

pub(crate) async fn the_home_of_an_enabled_schedule_is_listed_and_checked_only_once_it_is_disabled(
    store: &dyn Store,
) -> TestResult {
    // Arrange
    seed_emptied(store).await?;
    let home = schedule(Lens::Security, 1);
    store
        .set_review_schedule(&key()?, &home, &octocat(), TEST_NOW_MS + 20)
        .await?;

    // Act
    let kept = listed(store).await?;
    let kept_check = file(store, 1, LATER_MS).await?;
    let kept_next = store.next_closing_checks(10).await?;
    let off = Schedule {
        enabled: false,
        ..home
    };
    store
        .set_review_schedule(&key()?, &off, &octocat(), TEST_NOW_MS + 30)
        .await?;
    let due_ms = 30 + CLOSING_CHECK_QUIET_MS;
    let disabled = listed(store).await?;
    let early = file(store, 1, due_ms - 1).await?;
    let filed = file(store, 1, due_ms).await?;

    // Assert
    assert_eq!((kept, kept_check, kept_next), (vec![], None, vec![]));
    let why = Why::CheckMissing {
        due_at_ms: TEST_NOW_MS + due_ms,
    };
    assert_eq!(disabled, [(1, why)]);
    assert_eq!((early, filed), (None, Some(3)));

    Ok(())
}

pub(crate) async fn a_change_of_the_milestone_or_its_tasks_puts_the_check_off(
    store: &dyn Store,
) -> TestResult {
    // Arrange
    seed_emptied(store).await?;
    let goal = MilestoneEdit {
        acceptance_criteria: None,
        goal: Some("Ship it well".to_owned()),
        title: None,
    };

    // Act: the milestone changes, then its closed task, and then a task passes
    // through the milestone.
    store
        .edit_milestone(&key()?, 1, goal, &admin(), TEST_NOW_MS + 20)
        .await?;
    let edited = store.next_closing_checks(10).await?;
    store
        .edit_task(
            &key()?,
            1,
            EditRequest::new(Some("Better work"), None, None, None, None)
                .map_err(Refusal::Invalid)?,
            &admin(),
            None,
            TEST_NOW_MS + 30,
        )
        .await?;
    let corrected = store.next_closing_checks(10).await?;
    for (milestone, offset_ms) in [(1, 40), (2, 50)] {
        store
            .set_task_milestone(&key()?, 2, milestone, &admin(), TEST_NOW_MS + offset_ms)
            .await?;
    }
    let passed = store.next_closing_checks(10).await?;

    // Assert
    let times: Vec<Vec<u64>> = [edited, corrected, passed]
        .iter()
        .map(|checks| {
            checks
                .iter()
                .map(|check| check.at_ms - TEST_NOW_MS - CLOSING_CHECK_QUIET_MS)
                .collect()
        })
        .collect();
    assert_eq!(times, [[20], [30], [50]]);

    Ok(())
}

pub(crate) async fn a_home_that_a_schedule_leaves_keeps_the_quiet_hours_it_had(
    store: &dyn Store,
) -> TestResult {
    // Arrange
    seed_emptied(store).await?;
    for (home, offset_ms) in [(1, 20), (2, 30)] {
        store
            .set_review_schedule(
                &key()?,
                &schedule(Lens::Security, home),
                &octocat(),
                TEST_NOW_MS + offset_ms,
            )
            .await?;
    }

    // Act
    let reasons = listed(store).await?;

    // Assert: the event of the move names only the new home.
    let why = Why::CheckMissing {
        due_at_ms: TEST_NOW_MS + 20 + CLOSING_CHECK_QUIET_MS,
    };
    assert_eq!(reasons, [(1, why)]);

    Ok(())
}

pub(crate) async fn a_canceled_check_that_moves_away_no_longer_stands_for_its_milestone(
    store: &dyn Store,
) -> TestResult {
    // Arrange
    seed_emptied(store).await?;
    let check = file(store, 1, CHECK_MS).await?.expect("a check");
    cancel(store, check, CHECK_MS + 1).await?;
    let canceled = listed(store).await?;

    // Act
    store
        .set_task_milestone(&key()?, check, 2, &admin(), TEST_NOW_MS + CHECK_MS + 2)
        .await?;
    let moved = listed(store).await?;
    let due_ms = CHECK_MS + 2 + CLOSING_CHECK_QUIET_MS;
    let early = file(store, 1, due_ms - 1).await?;
    let filed = file(store, 1, due_ms).await?;

    // Assert
    assert_eq!(canceled, [(1, Why::CheckEnded(check))]);
    let why = Why::CheckMissing {
        due_at_ms: TEST_NOW_MS + due_ms,
    };
    assert_eq!(moved, [(1, why)]);
    assert_eq!((early, filed), (None, Some(check + 1)));

    Ok(())
}

pub(crate) async fn simultaneous_sweeps_file_one_check(store: &dyn Store) -> TestResult {
    sweeps_file_one_check([store; 2]).await
}

/// Asserts that sweeps which run at once through `stores`, two handles on the
/// same data, file one check.
pub(crate) async fn sweeps_file_one_check(stores: [&dyn Store; 2]) -> TestResult {
    // Arrange
    seed_emptied(stores[0]).await?;

    // Act
    let filed = join_all((0..8).map(|sweep| file(stores[sweep % 2], 1, CHECK_MS))).await;

    // Assert
    let filed: Vec<u64> = filed
        .into_iter()
        .filter_map(Result::transpose)
        .collect::<TestResult<_>>()?;
    assert_eq!(filed, [3]);

    Ok(())
}

pub(crate) async fn the_next_checks_are_listed_across_projects_earliest_first(
    store: &dyn Store,
) -> TestResult {
    // Arrange: two milestones of one project and one of another.
    seed_emptied(store).await?;
    let later = create(store, &key()?, "Later", true).await?;
    empty(store, &key()?, (later, 2), MOVED_MS + 1).await?;
    let other = owned(OTHER, OWNER)?;
    store
        .create_project(project(OTHER)?, Seed::default())
        .await?;
    create(store, &other, "Elsewhere", true).await?;
    create(store, &other, "Next", false).await?;
    empty(store, &other, (1, 2), MOVED_MS).await?;

    // Act
    let all = store.next_closing_checks(10).await?;
    let first = store.next_closing_checks(1).await?;

    // Assert
    let listed: Vec<(&str, u64, u64)> = all
        .iter()
        .map(|check| {
            (
                check.project.key.as_str(),
                check.milestone,
                check.at_ms - TEST_NOW_MS - CLOSING_CHECK_QUIET_MS,
            )
        })
        .collect();
    assert_eq!(
        listed,
        [
            (OTHER, 1, MOVED_MS),
            (PROJECT_KEY, 1, MOVED_MS),
            (PROJECT_KEY, later, MOVED_MS + 1),
        ]
    );
    assert_eq!(first, all[..1]);

    Ok(())
}
