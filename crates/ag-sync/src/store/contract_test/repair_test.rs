//! Repairs: the tasks that open bugs follow up, and the guard that keeps one
//! failure of finished work from being filed twice.

use std::collections::BTreeMap;

use ag_sync_types::model::{TaskKind, TaskLink, TaskSummary};
use futures_util::future::join_all;

use super::support_test::{
    TestResult, admin, at, cancellation, claim, create_tasks, key, new_task, seed,
};
use crate::clock::test_support::TEST_NOW_MS;
use crate::domain::refusal::{Refusal, SyncError};
use crate::domain::repair::Followed;
use crate::domain::secret::SecretHash;
use crate::domain::task::{Finish, KindChange, TaskStatus};
use crate::service::test_support::octocat;
use crate::store::{NewTask, PlannedTask, Store};

/// Titles that share no word, one for each session of the race.
const TITLES: [&str; 6] = [
    "Relay drops clients",
    "Deploy never starts",
    "Memory grows unbounded",
    "Clock runs backwards",
    "Login page blank",
    "Search answers nothing",
];

/// The kind of a bug found in a failed run.
fn bug_kind() -> KindChange {
    KindChange {
        found_in: Some(TaskLink {
            label: Some("run".to_owned()),
            target: "https://github.com/o/r/actions/runs/7".to_owned(),
        }),
        kind: TaskKind::Bug,
        ..KindChange::default()
    }
}

/// Returns a new bug titled `title` that follows up task `follows_up`, behind
/// the duplicate guard, naming `not_duplicates`.
fn bug(title: &str, follows_up: u64, not_duplicates: &[u64]) -> TestResult<NewTask> {
    Ok(NewTask {
        follows_up: Some(follows_up),
        guard: Some(not_duplicates.to_vec()),
        kind: bug_kind(),
        ..new_task(title)?
    })
}

/// Returns a new checkpoint that `octocat` holds.
fn held_checkpoint() -> TestResult<NewTask> {
    Ok(NewTask {
        claim: Some(claim(octocat(), "clm_plan", at(0), false)?),
        kind: KindChange {
            kind: TaskKind::Checkpoint,
            ..KindChange::default()
        },
        ..new_task("Plan the rest")?
    })
}

/// Returns `task` as a task of a `create_tasks` call.
fn planned(task: NewTask) -> PlannedTask {
    PlannedTask {
        depends_on_new: Vec::new(),
        task,
    }
}

/// Finishes the open task `number` as `octocat`.
async fn finish(store: &dyn Store, number: u64) -> TestResult {
    let id = format!("clm_{number}");
    store
        .claim_task(&key()?, number, claim(octocat(), &id, at(0), false)?)
        .await?;
    store
        .finish_task(
            &key()?,
            number,
            SecretHash::of(&id),
            &octocat(),
            Finish::new("Landed", None)?,
            TEST_NOW_MS,
        )
        .await?;

    Ok(())
}

/// Seeds the project with #1, done, and #2, open.
async fn land_first_task(store: &dyn Store) -> TestResult {
    seed(store).await?;
    create_tasks(store, &["Reconnect the relay", "Draw the board"]).await?;

    finish(store, 1).await
}

/// Returns the numbers of the tasks a refused creation names, those it holds
/// first, then those the request named.
fn held<Created>(outcome: Result<Created, SyncError>) -> Option<(Vec<u64>, Vec<u64>)> {
    let numbers = |tasks: Vec<TaskSummary>| tasks.iter().map(|task| task.number).collect();

    match outcome {
        Err(SyncError::Refused(Refusal::PossibleDuplicates { blocking, named })) => {
            Some((numbers(blocking), numbers(named)))
        }
        Err(SyncError::Refused(Refusal::PossibleDuplicatesInCall(mut blocked))) => blocked
            .pop()
            .map(|task| (numbers(task.blocking), numbers(task.named))),
        _ => None,
    }
}

pub(crate) async fn the_tasks_that_open_bugs_follow_up_are_answered_as_they_stand(
    store: &dyn Store,
) -> TestResult {
    // Arrange: #3 follows up #1 as a bug, #4 as ordinary work; #5 follows up
    // the canceled #2, and #7 the held checkpoint #6.
    land_first_task(store).await?;
    let project = key()?;
    let nothing_yet = store.followed_tasks(&project).await?;
    store.create_task(&project, bug(TITLES[0], 1, &[])?).await?;
    let work = NewTask {
        kind: KindChange::default(),
        ..bug("Document it", 1, &[])?
    };
    store.create_task(&project, work).await?;
    store
        .cancel_task(&project, 2, &cancellation(), &admin(), TEST_NOW_MS)
        .await?;
    store.create_task(&project, bug(TITLES[1], 2, &[])?).await?;
    store.create_task(&project, held_checkpoint()?).await?;
    store.create_task(&project, bug(TITLES[2], 6, &[])?).await?;

    // Act
    let followed = store.followed_tasks(&project).await?;
    store
        .cancel_task(&project, 3, &cancellation(), &admin(), TEST_NOW_MS)
        .await?;
    store
        .change_task_kind(
            &project,
            5,
            KindChange::default(),
            &octocat(),
            None,
            TEST_NOW_MS,
        )
        .await?;
    let left = store.followed_tasks(&project).await?;

    // Assert
    let task = |kind, status| Followed { kind, status };
    assert_eq!(nothing_yet, BTreeMap::new());
    assert_eq!(
        followed,
        BTreeMap::from([
            (1, task(TaskKind::Task, TaskStatus::Done)),
            (2, task(TaskKind::Task, TaskStatus::Canceled)),
            (6, task(TaskKind::Checkpoint, TaskStatus::Open)),
        ])
    );
    assert_eq!(
        left,
        BTreeMap::from([(6, task(TaskKind::Checkpoint, TaskStatus::Open))]),
        "a canceled bug and one that changed its kind follow up nothing here"
    );

    Ok(())
}

pub(crate) async fn a_second_open_bug_on_a_finished_task_is_refused_unless_it_names_the_first(
    store: &dyn Store,
) -> TestResult {
    // Arrange
    land_first_task(store).await?;
    let project = key()?;
    store.create_task(&project, bug(TITLES[0], 1, &[])?).await?;

    // Act
    let second = store.create_task(&project, bug(TITLES[1], 1, &[])?).await;
    let in_call = store
        .create_tasks(&project, vec![planned(bug(TITLES[1], 1, &[])?)])
        .await;
    let separate = store
        .create_task(&project, bug(TITLES[1], 1, &[3])?)
        .await?;
    let third = store.create_task(&project, bug(TITLES[2], 1, &[4])?).await;
    for number in [3, 4] {
        finish(store, number).await?;
    }
    let again = store.create_task(&project, bug(TITLES[2], 1, &[])?).await?;
    let recurrence = store.create_task(&project, bug(TITLES[3], 3, &[])?).await?;

    // Assert
    assert_eq!(held(second), Some((vec![3], Vec::new())));
    assert_eq!(held(in_call), Some((vec![3], Vec::new())));
    assert_eq!(separate.value.task.number, 4);
    assert_eq!(held(third), Some((vec![3], vec![4])));
    assert_eq!(
        (again.value.task.number, recurrence.value.task.number),
        (5, 6),
        "a finished repair holds nothing back"
    );

    Ok(())
}

pub(crate) async fn bugs_that_follow_up_no_finished_work_are_compared_by_title_alone(
    store: &dyn Store,
) -> TestResult {
    // Arrange: #2 is canceled, and the checkpoint #3 is held by its planner.
    seed(store).await?;
    create_tasks(store, &["Reconnect the relay", "Draw the board"]).await?;
    let project = key()?;
    store
        .cancel_task(&project, 2, &cancellation(), &admin(), TEST_NOW_MS)
        .await?;
    store.create_task(&project, held_checkpoint()?).await?;

    // Act
    let mut filed = Vec::new();
    for (title, follows_up) in TITLES.into_iter().zip([2, 2, 3]) {
        let created = store
            .create_task(&project, bug(title, follows_up, &[])?)
            .await?;
        filed.push(created.value.task.number);
    }
    let in_call = store
        .create_tasks(
            &project,
            vec![
                planned(bug(TITLES[3], 3, &[])?),
                planned(bug(TITLES[4], 3, &[])?),
            ],
        )
        .await?;

    // Assert
    assert_eq!(filed, [4, 5, 6]);
    assert_eq!(in_call.value.len(), 2);

    Ok(())
}

pub(crate) async fn a_call_with_two_bugs_on_one_finished_task_files_nothing(
    store: &dyn Store,
) -> TestResult {
    // Arrange
    land_first_task(store).await?;
    let project = key()?;
    let before = store.overview(&project, 0, 0, at(0)).await?;

    // Act
    let refused = store
        .create_tasks(
            &project,
            vec![
                planned(bug(TITLES[0], 1, &[])?),
                planned(new_task("Write the changelog")?),
                planned(bug(TITLES[1], 1, &[])?),
            ],
        )
        .await;
    let after = store.overview(&project, 0, 0, at(0)).await?;

    // Assert
    assert!(
        matches!(
            &refused,
            Err(SyncError::Refused(Refusal::Invalid(message)))
                if message.starts_with("tasks @1 and @3 are bugs that both follow up #1:")
        ),
        "{refused:?}"
    );
    assert_eq!(after.latest_seq, before.latest_seq);

    Ok(())
}

pub(crate) async fn simultaneous_reports_of_one_failure_make_one_repair(
    store: &dyn Store,
) -> TestResult {
    // Arrange: every session words the failure in its own way, and each second
    // one files it with a call of its own.
    land_first_task(store).await?;
    let project = key()?;
    let mut reports = Vec::new();
    for (racer, title) in TITLES.into_iter().enumerate() {
        reports.push((racer % 2 == 0, bug(title, 1, &[])?));
    }

    // Act
    let outcomes = join_all(reports.into_iter().map(|(alone, task)| {
        let project = &project;

        async move {
            if alone {
                store.create_task(project, task).await.map(|_| ())
            } else {
                store
                    .create_tasks(project, vec![planned(task)])
                    .await
                    .map(|_| ())
            }
        }
    }))
    .await;
    let overview = store.overview(&project, 0, 0, at(0)).await?;

    // Assert
    let filed = outcomes.iter().filter(|outcome| outcome.is_ok()).count();
    let refused: Vec<_> = outcomes.into_iter().filter_map(held).collect();
    assert_eq!(filed, 1);
    assert_eq!(refused, vec![(vec![3], Vec::new()); TITLES.len() - 1]);
    assert_eq!(overview.open.len(), 2);

    Ok(())
}
