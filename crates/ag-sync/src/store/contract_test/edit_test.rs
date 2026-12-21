//! A task's title and brief: the title is corrected in any state, the brief
//! only while the task is open, each correction is logged once, and search
//! and the duplicate guard see the corrected title.

use ag_sync_types::edit::Request as EditRequest;
use ag_sync_types::model::EventKind;

use super::support_test::{
    OWNER, STRANGER, TestResult, admin, cancellation, create_tasks, key, new_task, owned, seed,
};
use crate::clock::test_support::TEST_NOW_MS;
use crate::domain::refusal::{Refusal, SyncError};
use crate::domain::search::{Scope, SearchQuery};
use crate::domain::task::TaskEntry;
use crate::store::{NewTask, Store};

/// Corrects task `number` to `title` and `brief`, as `admin` in the session
/// `cleanup`.
async fn correct(
    store: &dyn Store,
    number: u64,
    title: Option<&str>,
    brief: Option<&str>,
) -> Result<TaskEntry, SyncError> {
    let request = EditRequest::new(title, brief, None, None, None).map_err(Refusal::Invalid)?;

    store
        .edit_task(
            &key()?,
            number,
            request,
            &admin(),
            Some("cleanup".to_owned()),
            TEST_NOW_MS,
        )
        .await
        .map(|edited| edited.entry)
}

pub(crate) async fn a_title_is_corrected_in_any_state_and_a_brief_while_open(
    store: &dyn Store,
) -> TestResult {
    // Arrange
    seed(store).await?;
    create_tasks(
        store,
        &["Roadmap entry 14: Draw it", "Bug: Reconnect loops"],
    )
    .await?;
    store
        .cancel_task(&key()?, 2, &cancellation(), &admin(), TEST_NOW_MS)
        .await?;

    // Act
    let renamed = correct(store, 1, Some("Draw the garden map"), None).await?;
    correct(
        store,
        1,
        Some("Draw the garden map"),
        Some("Brief of Roadmap entry 14: Draw it"),
    )
    .await?;
    correct(store, 1, None, Some("Goal: a page of the roadmap.")).await?;
    correct(
        store,
        1,
        Some("Draw the garden map page"),
        Some("Goal: the page."),
    )
    .await?;
    let closed = correct(store, 2, Some("Reconnect loops"), None).await?;
    let closed_brief = correct(store, 2, Some("Fix reconnects"), Some("Retry less")).await;
    let missing = correct(store, 3, Some("Ghost"), None).await;
    let open = store.task(&key()?, 1, None).await?;
    let canceled = store.task(&key()?, 2, None).await?;

    // Assert
    assert_eq!(renamed.task.title, "Draw the garden map");
    assert_eq!(open.entry.task.title, "Draw the garden map page");
    assert_eq!(open.entry.task.brief, "Goal: the page.");
    let corrections: Vec<(EventKind, Option<&str>, Option<&str>)> = open
        .events
        .iter()
        .skip(1)
        .map(|event| (event.kind, event.body.as_deref(), event.session.as_deref()))
        .collect();
    assert_eq!(
        corrections,
        [
            (
                EventKind::TaskEdited,
                Some("title, was \"Roadmap entry 14: Draw it\""),
                Some("cleanup")
            ),
            (EventKind::TaskEdited, Some("brief"), Some("cleanup")),
            (
                EventKind::TaskEdited,
                Some("title and brief, title was \"Draw the garden map\""),
                Some("cleanup")
            ),
        ],
        "naming what the task has appends nothing"
    );
    assert_eq!(
        closed.task.title, "Reconnect loops",
        "renaming keeps it closed"
    );
    assert_eq!(canceled.entry.task.title, "Reconnect loops");
    assert_eq!(canceled.entry.task.brief, "Brief of Bug: Reconnect loops");
    assert_eq!(canceled.entry.task.status, closed.task.status);
    let canceled_kinds: Vec<EventKind> = canceled.events.iter().map(|event| event.kind).collect();
    assert_eq!(
        canceled_kinds,
        [
            EventKind::TaskCreated,
            EventKind::TaskCanceled,
            EventKind::TaskEdited
        ],
        "a refused correction appends nothing"
    );
    assert!(
        matches!(
            &closed_brief,
            Err(SyncError::Refused(Refusal::Invalid(message)))
                if message.starts_with("brief can change only while a task is open")
        ),
        "{closed_brief:?}"
    );
    assert!(
        matches!(missing, Err(SyncError::Refused(Refusal::TaskNotFound(3)))),
        "{missing:?}"
    );

    Ok(())
}

pub(crate) async fn a_corrected_title_is_searched_and_guarded_only_in_its_project(
    store: &dyn Store,
) -> TestResult {
    // Arrange
    seed(store).await?;
    create_tasks(
        store,
        &["Roadmap entry 14: Draw it", "Fix the reconnect loop"],
    )
    .await?;

    // Act
    let mut elsewhere = Vec::new();
    for unknown in [owned("unknown", OWNER)?, owned("acme", STRANGER)?] {
        elsewhere.push(
            store
                .edit_task(
                    &unknown,
                    1,
                    EditRequest::new(Some("Elsewhere"), None, None, None, None)
                        .map_err(Refusal::Invalid)?,
                    &admin(),
                    None,
                    TEST_NOW_MS,
                )
                .await
                .err(),
        );
    }
    correct(store, 1, Some("Draw the garden map page"), None).await?;
    let found = store
        .search(&key()?, &SearchQuery::new("page", Scope::All, None)?)
        .await?;
    let duplicate = store
        .create_task(
            &key()?,
            NewTask {
                guard: Some(Vec::new()),
                ..new_task("Draw the garden map page")?
            },
        )
        .await;

    // Assert
    for refusal in elsewhere {
        assert!(
            matches!(refusal, Some(SyncError::Refused(Refusal::ProjectNotFound))),
            "{refusal:?}"
        );
    }
    let numbers: Vec<u64> = found
        .found
        .iter()
        .map(|found| found.entry.task.number)
        .collect();
    assert_eq!(numbers, [1], "the corrected title is searched");
    let Err(SyncError::Refused(Refusal::PossibleDuplicates { blocking, .. })) = duplicate else {
        return Err(SyncError::Internal(format!("{duplicate:?}").into()));
    };
    let blocking: Vec<u64> = blocking.iter().map(|task| task.number).collect();
    assert_eq!(blocking, [1], "the guard sees the corrected title");

    Ok(())
}
