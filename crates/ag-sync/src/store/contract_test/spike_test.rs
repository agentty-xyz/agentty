//! A spike: its experiment is kept and read back by every store, the
//! account that created or holds it changes the experiment while it is open,
//! and its kind never changes.

use ag_sync_types::edit::Request as EditRequest;
use ag_sync_types::model::{EventKind, Spike, SpikeOutcome, TaskKind};
use ag_sync_types::spike::Edit;

use super::support_test::{
    TestResult, admin, at, cancellation, claim, create_tasks, key, new_task, seed,
};
use crate::clock::test_support::TEST_NOW_MS;
use crate::domain::account::Account;
use crate::domain::refusal::{Refusal, SyncError};
use crate::domain::search::{Scope, SearchQuery};
use crate::domain::task::KindChange;
use crate::service::test_support::{hubot, octocat};
use crate::store::{NewTask, PlannedTask, Store};

/// The experiment the scenarios file.
fn experiment() -> Spike {
    Spike {
        hypothesis: "A fixed pool halves the build time".to_owned(),
        out_of_scope: vec!["Windows".to_owned()],
        signal: "The cold build takes under ten minutes".to_owned(),
        time_box_hours: 8,
    }
}

/// Returns `octocat`'s new spike titled `title`, which tests [`experiment`].
pub(crate) fn new_spike(title: &str) -> TestResult<NewTask> {
    Ok(NewTask {
        kind: KindChange {
            kind: TaskKind::Spike,
            spike: Some(experiment()),
            ..KindChange::default()
        },
        ..new_task(title)?
    })
}

/// Changes the spike `number` as `actor` by `edit`.
async fn change(
    store: &dyn Store,
    number: u64,
    edit: Edit,
    actor: &Account,
) -> Result<(), SyncError> {
    let request = EditRequest::new(None, None, None, None, Some(edit)).map_err(Refusal::Invalid)?;
    store
        .edit_task(
            &key()?,
            number,
            request,
            actor,
            Some("research".to_owned()),
            TEST_NOW_MS,
        )
        .await?;

    Ok(())
}

/// What a read of a task shows of its spike: its kind, spike, outcome, when
/// its time box ends, and the bodies of its edits, kept small so that a
/// scenario holds no whole read across its steps.
#[derive(Debug, PartialEq)]
struct Shown {
    edits: Vec<(Option<String>, Option<String>)>,
    ends_at_ms: Option<u64>,
    events: usize,
    kind: TaskKind,
    outcome: Option<SpikeOutcome>,
    spike: Option<Spike>,
}

/// Reads task `number` and returns what it shows of its spike.
async fn shown(store: &dyn Store, number: u64) -> TestResult<Shown> {
    let read = store.task(&key()?, number, None).await?;

    Ok(Shown {
        edits: read
            .events
            .iter()
            .filter(|event| event.kind == EventKind::TaskEdited)
            .map(|event| (event.body.clone(), event.session.clone()))
            .collect(),
        ends_at_ms: read.entry.time_box_ends_at_ms(),
        events: read.events.len(),
        kind: read.entry.task.kind,
        outcome: read.entry.task.spike_outcome,
        spike: read.entry.task.spike,
    })
}

/// Returns an edit that sets the time box to `hours`.
fn time_box(hours: u64) -> Edit {
    Edit {
        time_box_hours: Some(hours),
        ..Edit::default()
    }
}

pub(crate) async fn a_spike_keeps_its_experiment_and_every_read_shows_it(
    store: &dyn Store,
) -> TestResult {
    // Arrange
    seed(store).await?;
    create_tasks(store, &["Plain task"]).await?;
    store
        .create_task(&key()?, new_spike("Try the pool")?)
        .await?;
    let in_a_call = PlannedTask {
        depends_on_new: Vec::new(),
        task: NewTask {
            kind: KindChange {
                kind: TaskKind::Spike,
                spike: Some(Spike {
                    out_of_scope: Vec::new(),
                    time_box_hours: 40,
                    ..experiment()
                }),
                ..KindChange::default()
            },
            guard: Some(Vec::new()),
            ..new_task("Try the cache")?
        },
    };
    store.create_tasks(&key()?, vec![in_a_call]).await?;
    let unclaimed = shown(store, 2).await?;
    store
        .claim_task(&key()?, 2, claim(octocat(), "clm_2", at(0), false)?)
        .await?;

    // Act
    let plain = shown(store, 1).await?;
    let held = shown(store, 2).await?;
    let called = shown(store, 3).await?;
    let found = store
        .search(
            &key()?,
            &SearchQuery {
                kind: Some(TaskKind::Spike),
                ..SearchQuery::new("Try the pool cache", Scope::All, None)?
            },
        )
        .await?;
    let numbers: Vec<u64> = found
        .found
        .iter()
        .map(|found| found.entry.task.number)
        .collect();

    // Assert
    assert_eq!((plain.spike, plain.outcome), (None, None));
    assert_eq!(held.kind, TaskKind::Spike);
    assert_eq!((held.spike, held.outcome), (Some(experiment()), None));
    assert_eq!(
        called.spike,
        Some(Spike {
            out_of_scope: Vec::new(),
            time_box_hours: 40,
            ..experiment()
        })
    );
    assert_eq!(unclaimed.ends_at_ms, None);
    assert_eq!(held.ends_at_ms, Some(TEST_NOW_MS + 8 * 3_600_000));
    assert_eq!(numbers.len(), 2, "only the spikes are found: {numbers:?}");
    assert!(numbers.iter().all(|number| [2, 3].contains(number)));

    Ok(())
}

pub(crate) async fn the_creator_or_the_holder_changes_the_experiment_while_it_is_open(
    store: &dyn Store,
) -> TestResult {
    // Arrange
    seed(store).await?;
    store
        .create_task(&key()?, new_spike("Try the pool")?)
        .await?;
    create_tasks(store, &["Plain task"]).await?;

    // Act
    change(store, 1, time_box(16), &octocat()).await?;
    change(store, 1, time_box(16), &octocat()).await?;
    let stranger = change(store, 1, time_box(24), &admin()).await;
    store
        .claim_task(&key()?, 1, claim(hubot(), "clm_1", at(0), false)?)
        .await?;
    change(
        store,
        1,
        Edit {
            hypothesis: Some("A larger pool halves the build time".to_owned()),
            out_of_scope: Some(Vec::new()),
            ..Edit::default()
        },
        &hubot(),
    )
    .await?;
    let not_a_spike = change(store, 2, time_box(16), &octocat()).await;
    let too_long = change(store, 1, time_box(41), &octocat()).await;
    let read = shown(store, 1).await?;
    store
        .cancel_task(&key()?, 1, &cancellation(), &admin(), TEST_NOW_MS)
        .await?;
    let closed = change(store, 1, time_box(20), &octocat()).await;

    // Assert
    assert!(
        matches!(&stranger, Err(SyncError::Refused(Refusal::Invalid(text))) if text.starts_with("spike of #1 can change only")),
        "{stranger:?}"
    );
    assert!(
        matches!(&not_a_spike, Err(SyncError::Refused(Refusal::Invalid(text))) if text.starts_with("spike is for a spike only")),
        "{not_a_spike:?}"
    );
    assert!(
        matches!(&too_long, Err(SyncError::Refused(Refusal::Invalid(text))) if text.starts_with("time_box_hours")),
        "{too_long:?}"
    );
    assert!(
        matches!(&closed, Err(SyncError::Refused(Refusal::Invalid(text))) if text.starts_with("spike can change only while a task is open")),
        "{closed:?}"
    );
    assert_eq!(
        read.spike,
        Some(Spike {
            hypothesis: "A larger pool halves the build time".to_owned(),
            out_of_scope: Vec::new(),
            time_box_hours: 16,
            ..experiment()
        })
    );
    assert_eq!(
        read.edits,
        [
            (Some("time box".to_owned()), Some("research".to_owned())),
            (
                Some("hypothesis and out of scope".to_owned()),
                Some("research".to_owned())
            ),
        ],
        "naming the time box it has appends nothing"
    );

    Ok(())
}

pub(crate) async fn a_spike_keeps_its_kind(store: &dyn Store) -> TestResult {
    // Arrange
    seed(store).await?;
    store
        .create_task(&key()?, new_spike("Try the pool")?)
        .await?;

    // Act
    let refused = store
        .change_task_kind(
            &key()?,
            1,
            KindChange {
                kind: TaskKind::Task,
                ..KindChange::default()
            },
            &octocat(),
            None,
            TEST_NOW_MS,
        )
        .await;
    let read = shown(store, 1).await?;

    // Assert
    assert!(
        matches!(&refused, Err(SyncError::Refused(Refusal::Invalid(text))) if text.starts_with("kind of spike #1 cannot be changed")),
        "{refused:?}"
    );
    assert_eq!(read.kind, TaskKind::Spike);
    assert_eq!(read.spike, Some(experiment()));
    assert_eq!(read.events, 1);

    Ok(())
}
