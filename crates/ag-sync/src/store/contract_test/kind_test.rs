//! A task's kind: a bug names where it was found, its kind is corrected
//! while it is open, and a project counts its open bugs.

use ag_sync_types::model::{EventKind, TaskKind, TaskLink};

use super::support_test::{
    OWNER, TestResult, admin, at, cancellation, create_tasks, key, new_task, seed,
};
use crate::clock::test_support::TEST_NOW_MS;
use crate::domain::refusal::{Refusal, SyncError};
use crate::domain::search::{Scope, SearchQuery};
use crate::domain::task::{KindChange, TaskStatus};
use crate::store::{NewTask, StatusLimits, Store};

/// Where the bugs of the scenario were found.
fn run() -> TaskLink {
    TaskLink {
        label: Some("ci".to_owned()),
        target: "https://github.com/o/r/actions/runs/7".to_owned(),
    }
}

/// Corrects the kind of task `number` to `kind`, found where `found_in`
/// says, as `admin`.
async fn correct(
    store: &dyn Store,
    number: u64,
    kind: TaskKind,
    found_in: Option<TaskLink>,
) -> Result<(), SyncError> {
    store
        .change_task_kind(
            &key()?,
            number,
            KindChange {
                review: None,
                found_in,
                kind,
                research: None,
            },
            &admin(),
            Some("triage".to_owned()),
            TEST_NOW_MS,
        )
        .await?;

    Ok(())
}

pub(crate) async fn a_bug_names_where_it_was_found_and_its_kind_is_corrected_while_open(
    store: &dyn Store,
) -> TestResult {
    // Arrange
    seed(store).await?;
    store
        .create_task(
            &key()?,
            NewTask {
                kind: KindChange {
                    review: None,
                    research: None,
                    found_in: Some(run()),
                    kind: TaskKind::Bug,
                },
                ..new_task("Reconnect loops")?
            },
        )
        .await?;
    create_tasks(store, &["Filed as work", "Closed"]).await?;
    store
        .cancel_task(&key()?, 3, &cancellation(), &admin(), TEST_NOW_MS)
        .await?;

    // Act
    correct(store, 2, TaskKind::Bug, None).await?;
    correct(store, 2, TaskKind::Bug, None).await?;
    correct(store, 2, TaskKind::Bug, Some(run())).await?;
    correct(store, 1, TaskKind::Bug, Some(run())).await?;
    let both_bugs = store.list_projects(OWNER, at(0)).await?;
    correct(store, 2, TaskKind::Task, None).await?;
    let closed = correct(store, 3, TaskKind::Bug, None).await;
    let first = store.task(&key()?, 1, None).await?;
    let second = store.task(&key()?, 2, None).await?;
    let status = store.status(&key()?, StatusLimits::ANSWER, at(0)).await?;
    let bugs = store
        .search(
            &key()?,
            &SearchQuery {
                kind: Some(TaskKind::Bug),
                ..SearchQuery::new("reconnect loops work", Scope::All, None)?
            },
        )
        .await?;

    // Assert
    assert_eq!(first.entry.task.kind, TaskKind::Bug);
    assert_eq!(first.entry.task.found_in, Some(run()));
    assert_eq!(second.entry.task.kind, TaskKind::Task);
    assert_eq!(second.entry.task.found_in, None);
    let changes: Vec<(EventKind, Option<&str>, Option<&str>)> = second
        .events
        .iter()
        .skip(1)
        .map(|event| (event.kind, event.body.as_deref(), event.session.as_deref()))
        .collect();
    assert_eq!(
        changes,
        [
            (EventKind::TaskKindChanged, Some("bug"), Some("triage")),
            (
                EventKind::TaskKindChanged,
                Some("bug, found in https://github.com/o/r/actions/runs/7"),
                Some("triage")
            ),
            (EventKind::TaskKindChanged, Some("task"), Some("triage")),
        ],
        "naming the kind a task has appends nothing"
    );
    assert_eq!(first.events.len(), 1);
    assert!(
        matches!(
            closed,
            Err(SyncError::Refused(Refusal::TaskClosed {
                by_merge: false,
                number: 3,
                status: TaskStatus::Canceled
            }))
        ),
        "{closed:?}"
    );
    assert_eq!(
        both_bugs.first().map(|listed| listed.counts.open_bugs),
        Some(2)
    );
    assert_eq!(status.counts.open_bugs, 1);
    let found: Vec<u64> = bugs
        .found
        .iter()
        .map(|found| found.entry.task.number)
        .collect();
    assert_eq!(found, [1], "only bugs are searched");

    Ok(())
}
