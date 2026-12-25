//! What every store does in a project whose ideas a migration deleted: the
//! milestone and the tasks an accepted idea created stay, and the log is read
//! and appended to across the gaps in its `seq`. Each database store's suite
//! writes the rows of the version before the migration itself.

use std::sync::Arc;

use ag_sync_types::human_input::Topic;
use ag_sync_types::model::EventKind;
use tokio::sync::Notify;

use super::support_test::{TestResult, at, claim, key};
use crate::clock::test_support::{ManualClock, TEST_NOW_MS};
use crate::domain::claim::Note;
use crate::domain::event::Event;
use crate::domain::secret::SecretHash;
use crate::domain::task::{Finish, TaskStatus};
use crate::entropy::test_support::CountingEntropy;
use crate::service::SyncService;
use crate::service::test_support::{STALE_AFTER_MS, octocat};
use crate::store::{StatusLimits, Store};

/// The `seq`, kind, and body of each event of an idea. The project's other
/// events are [`KEPT_EVENTS`], so the log has a gap inside it and one at its
/// end once these are deleted.
pub(crate) const IDEA_EVENTS: [(i64, &str, &str); 6] = [
    (3, "idea_submitted", "idea_1"),
    (4, "idea_proposed", "idea_1"),
    (5, "idea_failed", "idea_2"),
    (6, "idea_accepted", "idea_1: milestone 1, tasks #1"),
    (7, "idea_rejected", "idea_3: Not now"),
    (9, "idea_submitted", "idea_4"),
];

/// The `seq` and kind of each event that names no idea: the milestone's, task
/// 1's, and task 2's.
const KEPT_EVENTS: [(u64, EventKind); 3] = [
    (1, EventKind::MilestoneCreated),
    (2, EventKind::TaskCreated),
    (8, EventKind::TaskCreated),
];

/// Returns the `seq` and kind of each of `events`.
fn named(events: &[Event]) -> Vec<(u64, EventKind)> {
    events.iter().map(|event| (event.seq, event.kind)).collect()
}

/// Returns how many events a reader of `list_changes` gets from the start
/// for each limit, and the latest `seq` its answer goes by: none, one that
/// ends before the last event, and one that ends with it.
async fn pages(store: Arc<dyn Store>) -> TestResult<Vec<(usize, u64)>> {
    let service = SyncService::new(
        store,
        Arc::new(ManualClock::new()),
        Arc::new(CountingEntropy::default()),
        STALE_AFTER_MS,
        Arc::new(Notify::new()),
    );
    let mut pages = Vec::new();
    for limit in [None, Some(2), Some(3)] {
        let (events, latest_seq) = service.changes(&key()?, 0, limit).await?;
        pages.push((events.len(), latest_seq));
    }

    Ok(pages)
}

/// Reads and changes the migrated project, which holds milestone 1, tasks 1
/// and 2, and [`KEPT_EVENTS`], and whose next event takes `next`.
pub(crate) async fn a_project_whose_ideas_are_gone_is_read_and_changed_across_the_gaps(
    store: Arc<dyn Store>,
    next: u64,
) -> TestResult {
    // Act
    let whole = store.changes(&key()?, 0, 10).await?;
    let first_page = store.changes(&key()?, 0, 2).await?;
    let second_page = store.changes(&key()?, 2, 2).await?;
    let inside_the_gap = store.changes(&key()?, 5, 10).await?;
    let caught_up = store.changes(&key()?, 8, 10).await?;
    let pages = pages(Arc::clone(&store)).await?;
    let heads_before = store.project_heads().await?;
    let board = store.overview(&key()?, 10, 2, at(0)).await?;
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
    let appended = store.changes(&key()?, 8, 10).await?;
    let heads_after = store.project_heads().await?;
    let status = store.status(&key()?, StatusLimits::ANSWER, at(3)).await?;
    let task = store.task(&key()?, 1, None).await?;

    // Assert
    assert_eq!(named(&whole.events), KEPT_EVENTS);
    assert_eq!(named(&first_page.events), KEPT_EVENTS[..2]);
    assert_eq!(named(&second_page.events), KEPT_EVENTS[2..]);
    assert_eq!(named(&inside_the_gap.events), KEPT_EVENTS[2..]);
    assert_eq!(named(&caught_up.events), []);
    assert_eq!(caught_up.latest_seq, next - 1);
    assert_eq!(
        pages,
        [(3, 8), (2, next - 1), (3, 8)],
        "only a page that events follow says so"
    );
    assert_eq!(
        heads_before
            .iter()
            .map(|head| head.latest_seq)
            .collect::<Vec<_>>(),
        [next - 1]
    );
    assert_eq!(named(&board.events), KEPT_EVENTS[1..]);
    assert_eq!(board.latest_seq, next - 1);
    assert_eq!(
        board
            .milestones
            .iter()
            .map(|entry| (entry.milestone.number, entry.milestone.title.as_str()))
            .collect::<Vec<_>>(),
        [(1, "Ship")]
    );
    assert_eq!(
        board
            .open
            .iter()
            .map(|entry| (entry.task.number, entry.task.title.as_str()))
            .collect::<Vec<_>>(),
        [(1, "One"), (2, "Two")]
    );
    assert_eq!(
        named(&appended.events),
        [
            (next, EventKind::TaskClaimed),
            (next + 1, EventKind::NoteAdded),
            (next + 2, EventKind::TaskFinished),
            (next + 3, EventKind::DecisionSet),
        ]
    );
    assert_eq!(
        heads_after
            .iter()
            .map(|head| head.latest_seq)
            .collect::<Vec<_>>(),
        [next + 3]
    );
    assert_eq!((status.counts.done, status.counts.unclaimed), (1, 1));
    assert_eq!(task.entry.task.status, TaskStatus::Done);

    Ok(())
}
