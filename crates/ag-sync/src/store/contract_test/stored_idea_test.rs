//! What a database may still hold of ideas, and what every store does beside
//! it: the rows are neither read nor written, and the log answers the events.
//! Each database store's suite writes the rows itself, since no method does.

use ag_sync_types::human_input::Topic;
use ag_sync_types::model::EventKind;

use super::support_test::{TestResult, at, claim, create_tasks, key, seed};
use crate::clock::test_support::TEST_NOW_MS;
use crate::domain::claim::Note;
use crate::domain::secret::SecretHash;
use crate::domain::task::{Finish, TaskStatus};
use crate::service::test_support::octocat;
use crate::store::{StatusLimits, Store};

/// The kind and body of each event of an idea, in the order a log holds
/// them after the two events of [`before_ideas`].
pub(crate) const IDEA_EVENTS: [(&str, &str); 5] = [
    ("idea_submitted", "idea_1"),
    ("idea_proposed", "idea_1"),
    ("idea_failed", "idea_2"),
    ("idea_accepted", "idea_1: milestone 1, tasks #1"),
    ("idea_rejected", "idea_3: Not now"),
];

/// Creates the project of the scenario with one milestone and one task,
/// which are the first two events of its log.
pub(crate) async fn before_ideas(store: &dyn Store) -> TestResult {
    seed(store).await?;

    create_tasks(store, &["One"]).await
}

/// Reads and changes the project of [`before_ideas`], whose log then took
/// [`IDEA_EVENTS`].
pub(crate) async fn a_project_that_holds_ideas_is_read_and_changed_as_any_other(
    store: &dyn Store,
) -> TestResult {
    // Act
    let held = store.changes(&key()?, 2, 10).await?;
    create_tasks(store, &["Two"]).await?;
    store
        .claim_task(&key()?, 1, claim(octocat(), "clm_1", at(0), false)?)
        .await?;
    store
        .add_note(
            &key()?,
            1,
            SecretHash::of("clm_1"),
            &octocat(),
            Note::new("Halfway"),
            TEST_NOW_MS + 1,
        )
        .await?;
    store
        .finish_task(
            &key()?,
            1,
            SecretHash::of("clm_1"),
            &octocat(),
            Finish::new("Added it", None)?,
            TEST_NOW_MS + 2,
        )
        .await?;
    store
        .set_decision(
            &key()?,
            (Topic::Merge, "Land it"),
            &octocat(),
            TEST_NOW_MS + 3,
        )
        .await?;
    let changed = store.changes(&key()?, 7, 10).await?;
    let heads = store.project_heads().await?;
    let status = store.status(&key()?, StatusLimits::ANSWER, at(3)).await?;
    let task = store.task(&key()?, 1, None).await?;

    // Assert
    let read: Vec<(u64, &str, Option<&str>)> = held
        .events
        .iter()
        .map(|event| (event.seq, event.kind.as_str(), event.body.as_deref()))
        .collect();
    let stored: Vec<(u64, &str, Option<&str>)> = (3..)
        .zip(IDEA_EVENTS)
        .map(|(seq, (kind, body))| (seq, kind, Some(body)))
        .collect();
    assert_eq!(read, stored);
    assert_eq!(
        changed
            .events
            .iter()
            .map(|event| (event.seq, event.kind))
            .collect::<Vec<_>>(),
        [
            (8, EventKind::TaskCreated),
            (9, EventKind::TaskClaimed),
            (10, EventKind::NoteAdded),
            (11, EventKind::TaskFinished),
            (12, EventKind::DecisionSet),
        ]
    );
    assert_eq!(
        heads.iter().map(|head| head.latest_seq).collect::<Vec<_>>(),
        [12]
    );
    assert_eq!((status.counts.done, status.counts.unclaimed), (1, 1));
    assert_eq!(task.entry.task.status, TaskStatus::Done);

    Ok(())
}
