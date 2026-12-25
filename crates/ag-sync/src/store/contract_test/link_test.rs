//! A task's links: kept in the order they were added, logged, refused
//! whole, answered as the latest for a held task, and holding a finish to
//! the task's pull request.

use ag_sync_types::model::{EventKind, TaskLink};

use super::support_test::{
    TestResult, admin, at, cancellation, claim, create_tasks, key, new_task, seed,
};
use crate::clock::test_support::TEST_NOW_MS;
use crate::domain::event::Event;
use crate::domain::link::LinkChange;
use crate::domain::refusal::{Refusal, SyncError};
use crate::domain::secret::SecretHash;
use crate::domain::task::{Finish, TaskStatus};
use crate::service::test_support::octocat;
use crate::store::{NewTask, StatusLimits, Store};

/// A pull request's address.
const PULL: &str = "https://github.com/acme/web/pull/12";

/// Returns the link to `target` labeled `label`.
pub(crate) fn link(label: Option<&str>, target: &str) -> TaskLink {
    TaskLink {
        label: label.map(str::to_owned),
        target: target.to_owned(),
    }
}

/// Changes the links of task `number` as `admin` with the label `planner`.
pub(crate) async fn change(
    store: &dyn Store,
    number: u64,
    add: Vec<TaskLink>,
    remove: &[&str],
) -> Result<(), SyncError> {
    let change = LinkChange {
        add,
        remove: remove.iter().map(|target| (*target).to_owned()).collect(),
    };
    store
        .change_task_links(
            &key()?,
            number,
            change,
            &admin(),
            Some("planner".to_owned()),
            TEST_NOW_MS,
        )
        .await?;

    Ok(())
}

/// Returns the kind and body of each event after `after`.
async fn logged(store: &dyn Store, after: u64) -> TestResult<Vec<(EventKind, Option<String>)>> {
    let changes = store.changes(&key()?, after, 50).await?;

    Ok(changes
        .events
        .into_iter()
        .map(|Event { kind, body, .. }| (kind, body))
        .collect())
}

pub(crate) async fn links_keep_their_order_and_each_change_is_logged(
    store: &dyn Store,
) -> TestResult {
    // Arrange
    seed(store).await?;
    create_tasks(store, &["Links"]).await?;

    // Act
    change(
        store,
        1,
        vec![link(Some("branch"), "sync-links"), link(None, "plan.md, 4")],
        &[],
    )
    .await?;
    change(
        store,
        1,
        vec![
            link(Some("pull request"), PULL),
            link(Some("work"), "sync-links"),
        ],
        &["plan.md, 4"],
    )
    .await?;
    change(
        store,
        1,
        vec![link(Some("work"), "sync-links")],
        &["absent"],
    )
    .await?;
    let view = store.task(&key()?, 1, None).await?;
    let events = logged(store, 2).await?;

    // Assert
    assert_eq!(
        view.links,
        [
            link(Some("work"), "sync-links"),
            link(Some("pull request"), PULL),
        ],
        "a relabeled link keeps its place"
    );
    let body = |text: &str| Some(text.to_owned());
    assert_eq!(
        events,
        [
            (EventKind::TaskLinkAdded, body("branch: sync-links")),
            (EventKind::TaskLinkAdded, body("plan.md, 4")),
            (EventKind::TaskLinkRemoved, body("plan.md, 4")),
            (EventKind::TaskLinkAdded, body("work: sync-links")),
            (
                EventKind::TaskLinkAdded,
                body(&format!("pull request: {PULL}"))
            ),
        ],
        "a change that changes nothing appends nothing"
    );

    Ok(())
}

pub(crate) async fn a_held_task_answers_its_latest_link_on_the_board_and_the_status(
    store: &dyn Store,
) -> TestResult {
    // Arrange
    seed(store).await?;
    create_tasks(store, &["Held", "Unclaimed"]).await?;
    change(
        store,
        1,
        vec![link(None, "first"), link(None, "second")],
        &[],
    )
    .await?;
    change(store, 2, vec![link(None, "unheld")], &[]).await?;
    store
        .claim_task(&key()?, 1, claim(octocat(), "clm_1", at(0), false)?)
        .await?;

    // Act
    let overview = store.overview(&key()?, 10, 10, at(0)).await?;
    let status = store.status(&key()?, StatusLimits::ANSWER, at(0)).await?;
    let view = store.task(&key()?, 1, None).await?;

    // Assert
    let latest: Vec<(u64, Option<TaskLink>)> = overview
        .open
        .iter()
        .map(|entry| (entry.task.number, entry.link.clone()))
        .collect();
    assert_eq!(
        latest,
        [(1, Some(link(None, "second"))), (2, None)],
        "only a held task answers its latest link"
    );
    assert_eq!(
        status.active.first().map(|entry| entry.link.clone()),
        Some(Some(link(None, "second")))
    );
    assert_eq!(view.entry.link, None, "a task's read answers all its links");

    Ok(())
}

pub(crate) async fn a_task_created_with_links_appends_its_creation_alone(
    store: &dyn Store,
) -> TestResult {
    // Arrange
    seed(store).await?;
    let task = NewTask {
        links: vec![link(None, "sync-links"), link(Some("pull request"), PULL)],
        ..new_task("Linked")?
    };

    // Act
    store.create_task(&key()?, task).await?;
    change(store, 1, vec![link(None, "third")], &[]).await?;
    let view = store.task(&key()?, 1, None).await?;
    let events = logged(store, 1).await?;

    // Assert
    assert_eq!(
        view.links,
        [
            link(None, "sync-links"),
            link(Some("pull request"), PULL),
            link(None, "third"),
        ]
    );
    let kinds: Vec<EventKind> = events.into_iter().map(|(kind, _)| kind).collect();
    assert_eq!(kinds, [EventKind::TaskCreated, EventKind::TaskLinkAdded]);

    Ok(())
}

pub(crate) async fn a_change_is_refused_whole_and_a_finish_keeps_to_the_pull_request(
    store: &dyn Store,
) -> TestResult {
    // Arrange
    seed(store).await?;
    create_tasks(store, &["Linked", "Closed"]).await?;
    change(store, 1, vec![link(None, PULL)], &[]).await?;
    store
        .cancel_task(&key()?, 2, &cancellation(), &admin(), TEST_NOW_MS)
        .await?;
    store
        .claim_task(&key()?, 1, claim(octocat(), "clm_1", at(0), false)?)
        .await?;
    let finish = |result: &str| Finish::new("Done", Some(result));

    // Act
    let second = change(
        store,
        1,
        vec![
            link(None, "branch"),
            link(None, "https://github.com/acme/web/pull/13"),
        ],
        &[],
    )
    .await;
    let closed = change(store, 2, vec![link(None, "branch")], &[]).await;
    let other = store
        .finish_task(
            &key()?,
            1,
            SecretHash::of("clm_1"),
            &octocat(),
            finish("https://github.com/acme/web/pull/99")?,
            TEST_NOW_MS,
        )
        .await;
    let finished = store
        .finish_task(
            &key()?,
            1,
            SecretHash::of("clm_1"),
            &octocat(),
            finish(PULL)?,
            TEST_NOW_MS,
        )
        .await?;
    let view = store.task(&key()?, 1, None).await?;

    // Assert
    assert!(
        matches!(&second, Err(SyncError::Refused(Refusal::Invalid(message)))
            if message.starts_with("add names a second pull request")),
        "{second:?}"
    );
    assert!(
        matches!(
            closed,
            Err(SyncError::Refused(Refusal::TaskClosed {
                by_merge: false,
                number: 2,
                status: TaskStatus::Canceled
            }))
        ),
        "{closed:?}"
    );
    assert!(
        matches!(&other, Err(SyncError::Refused(Refusal::Invalid(message)))
            if message.starts_with("result_url must be the task's pull request")),
        "{other:?}"
    );
    assert_eq!(finished.entry.task.result_url.as_deref(), Some(PULL));
    assert_eq!(
        view.links,
        [link(None, PULL)],
        "nothing of the refused change"
    );

    Ok(())
}
