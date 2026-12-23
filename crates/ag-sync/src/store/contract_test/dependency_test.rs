//! A task's dependencies: stored, logged on the dependent alone, refused
//! whole, and never closing a cycle among open tasks.

use std::collections::BTreeMap;

use ag_sync_types::dependency::Edge;
use ag_sync_types::model::EventKind;
use ag_sync_types::roadmap::Unmet;
use futures_util::future::join;

use super::support_test::{
    STRANGER, TestResult, admin, at, cancellation, claim, create_tasks, key, new_task, owned, seed,
};
use crate::clock::test_support::TEST_NOW_MS;
use crate::domain::dependency::{Cost, DependencyChange};
use crate::domain::event::Event;
use crate::domain::refusal::{Refusal, SyncError};
use crate::domain::secret::SecretHash;
use crate::domain::task::{Finish, TaskEntry, TaskStatus};
use crate::service::test_support::{PROJECT_KEY, octocat};
use crate::store::{MilestoneLimits, NewTask, PlannedTask, Store};

/// Changes what task `number` depends on as `admin` with the label
/// `planner`, `offset_ms` after [`TEST_NOW_MS`].
async fn change(
    store: &dyn Store,
    number: u64,
    add: &[u64],
    remove: &[u64],
    offset_ms: u64,
) -> Result<(), SyncError> {
    let change = DependencyChange {
        add: add.to_vec(),
        remove: remove.to_vec(),
    };
    store
        .change_task_dependencies(
            &key()?,
            number,
            change,
            &admin(),
            Some("planner".to_owned()),
            TEST_NOW_MS + offset_ms,
        )
        .await?;

    Ok(())
}

/// Returns the project's events after `seq`.
async fn events_after(store: &dyn Store, seq: u64) -> TestResult<Vec<Event>> {
    Ok(store.changes(&key()?, seq, 50).await?.events)
}

pub(crate) async fn dependencies_are_stored_and_logged_on_the_dependent(
    store: &dyn Store,
) -> TestResult {
    // Arrange
    seed(store).await?;
    create_tasks(store, &["One", "Two", "Three", "Four"]).await?;
    let before = store.changes(&key()?, 0, 0).await?.latest_seq;

    // Act
    change(store, 4, &[2, 1, 2], &[], 5).await?;
    let first = store.task(&key()?, 4, None).await?;
    change(store, 4, &[3], &[1, 9], 6).await?;
    let second = store.task(&key()?, 4, None).await?;
    let target = store.task(&key()?, 1, None).await?;
    let logged = events_after(store, before).await?;

    // Assert
    assert_eq!(first.depends_on, [1, 2]);
    assert_eq!(second.depends_on, [2, 3]);
    assert_eq!(second.entry.task.updated_at_ms, TEST_NOW_MS + 6);
    assert_eq!(
        target.entry.task.updated_at_ms, TEST_NOW_MS,
        "only the dependent changes"
    );
    assert_eq!(target.depends_on, Vec::<u64>::new());
    let summary: Vec<(EventKind, Option<u64>, Option<&str>)> = logged
        .iter()
        .map(|event| (event.kind, event.task, event.body.as_deref()))
        .collect();
    let added = EventKind::TaskDependencyAdded;
    let removed = EventKind::TaskDependencyRemoved;
    assert_eq!(
        summary,
        [
            (added, Some(4), Some("#1")),
            (added, Some(4), Some("#2")),
            (removed, Some(4), Some("#1")),
            (added, Some(4), Some("#3")),
        ]
    );
    assert!(logged.iter().all(|event| {
        event.milestone.is_none()
            && event.actor == "admin"
            && event.session.as_deref() == Some("planner")
    }));

    Ok(())
}

pub(crate) async fn a_change_that_changes_nothing_appends_nothing(store: &dyn Store) -> TestResult {
    // Arrange
    seed(store).await?;
    create_tasks(store, &["One", "Two"]).await?;
    change(store, 2, &[1], &[], 0).await?;
    let before = store.changes(&key()?, 0, 0).await?.latest_seq;

    // Act
    change(store, 2, &[1], &[7], 5).await?;
    let view = store.task(&key()?, 2, None).await?;

    // Assert
    assert_eq!(events_after(store, before).await?, Vec::new());
    assert_eq!(view.depends_on, [1]);
    assert_eq!(view.entry.task.updated_at_ms, TEST_NOW_MS);

    Ok(())
}

pub(crate) async fn a_refused_change_changes_nothing(store: &dyn Store) -> TestResult {
    // Arrange
    seed(store).await?;
    create_tasks(store, &["One", "Two", "Three", "Four"]).await?;
    store
        .cancel_task(&key()?, 3, &cancellation(), &admin(), TEST_NOW_MS)
        .await?;
    let before = store.changes(&key()?, 0, 0).await?.latest_seq;

    // Act
    let unknown_task = change(store, 9, &[1], &[], 1).await;
    let closed = change(store, 3, &[1], &[], 1).await;
    let canceled = change(store, 4, &[1, 3], &[], 1).await;
    let unknown = change(store, 4, &[1, 99], &[], 1).await;
    let itself = change(store, 4, &[4], &[], 1).await;
    let in_both = change(store, 4, &[1], &[1], 1).await;
    let another_account = store
        .change_task_dependencies(
            &owned(PROJECT_KEY, STRANGER)?,
            4,
            DependencyChange::default(),
            &admin(),
            None,
            TEST_NOW_MS,
        )
        .await;
    let view = store.task(&key()?, 4, None).await?;

    // Assert
    assert!(
        matches!(
            unknown_task,
            Err(SyncError::Refused(Refusal::TaskNotFound(9)))
        ),
        "{unknown_task:?}"
    );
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
    let invalid = |outcome: &Result<(), SyncError>| match outcome {
        Err(SyncError::Refused(Refusal::Invalid(message))) => message.clone(),
        other => format!("{other:?}"),
    };
    assert_eq!(
        invalid(&canceled),
        "add names #3, which is canceled: depend on the task that replaces it"
    );
    assert_eq!(
        invalid(&unknown),
        "add names #99, which is no task of the project"
    );
    assert_eq!(invalid(&itself), "add names #4, the task itself");
    assert_eq!(invalid(&in_both), "add and remove both name #1");
    assert!(
        matches!(
            another_account,
            Err(SyncError::Refused(Refusal::ProjectNotFound))
        ),
        "another account's change finds no project"
    );
    assert_eq!(
        view.depends_on,
        Vec::<u64>::new(),
        "a refusal applies nothing"
    );
    assert_eq!(events_after(store, before).await?, Vec::new());

    Ok(())
}

/// Returns the numbers of `entries`.
fn numbers(entries: &[TaskEntry]) -> Vec<u64> {
    entries.iter().map(|entry| entry.task.number).collect()
}

pub(crate) async fn a_task_is_created_with_its_dependencies_in_one_step(
    store: &dyn Store,
) -> TestResult {
    // Arrange
    seed(store).await?;
    create_tasks(store, &["One", "Two", "Three"]).await?;
    store
        .claim_task(&key()?, 3, claim(octocat(), "clm_3", at(0), false)?)
        .await?;
    store
        .finish_task(
            &key()?,
            3,
            SecretHash::of("clm_3"),
            &octocat(),
            Finish::new("Done", None)?,
            TEST_NOW_MS,
        )
        .await?;
    let before = store.changes(&key()?, 0, 0).await?.latest_seq;
    let planned = NewTask {
        depends_on: vec![3, 1, 3],
        ..new_task("Four")?
    };

    // Act
    let created = store.create_task(&key()?, planned).await?.value;
    let view = store.task(&key()?, 4, None).await?;
    let target = store.task(&key()?, 1, None).await?;
    change(store, 2, &[1], &[], 5).await?;
    let both = store.task(&key()?, 1, None).await?;
    let logged = events_after(store, before).await?;

    // Assert
    assert_eq!(created.task.number, 4);
    assert_eq!(view.depends_on, [1, 3]);
    assert_eq!(numbers(&view.dependencies), [1, 3]);
    assert_eq!(view.dependencies[1].task.status, TaskStatus::Done);
    assert_eq!(numbers(&target.dependents), [4]);
    assert_eq!(numbers(&both.dependents), [2, 4]);
    assert_eq!(both.more_dependents, 0);
    assert_eq!(target.dependencies, Vec::new());
    let summary: Vec<(EventKind, Option<u64>)> = logged
        .iter()
        .map(|event| (event.kind, event.task))
        .collect();
    assert_eq!(
        summary,
        [
            (EventKind::TaskCreated, Some(4)),
            (EventKind::TaskDependencyAdded, Some(2))
        ],
        "the created task appends task_created alone"
    );

    Ok(())
}

pub(crate) async fn a_creation_with_a_bad_dependency_creates_nothing(
    store: &dyn Store,
) -> TestResult {
    // Arrange
    seed(store).await?;
    create_tasks(store, &["One", "Two"]).await?;
    store
        .cancel_task(&key()?, 2, &cancellation(), &admin(), TEST_NOW_MS)
        .await?;
    let before = store.changes(&key()?, 0, 0).await?.latest_seq;
    let create = |depends_on: Vec<u64>| async move {
        store
            .create_task(
                &key()?,
                NewTask {
                    depends_on,
                    ..new_task("Three")?
                },
            )
            .await
    };

    // Act
    let canceled = create(vec![1, 2]).await;
    let unknown = create(vec![1, 99]).await;
    let itself = create(vec![3]).await;
    let too_many = create((1..=21).collect()).await;
    let missing = store.task(&key()?, 3, None).await;

    // Assert
    for (refused, expected) in [
        (
            canceled,
            "depends_on names #2, which is canceled: depend on the task that replaces it",
        ),
        (
            unknown,
            "depends_on names #99, which is no task of the project",
        ),
        (itself, "depends_on names #3, the task itself"),
        (too_many, "depends_on must name at most 20 tasks"),
    ] {
        assert!(
            matches!(&refused, Err(SyncError::Refused(Refusal::Invalid(message))) if message == expected),
            "{refused:?}"
        );
    }
    assert!(matches!(
        missing,
        Err(SyncError::Refused(Refusal::TaskNotFound(3)))
    ));
    assert_eq!(events_after(store, before).await?, Vec::new());

    Ok(())
}

pub(crate) async fn a_task_answers_twenty_dependents_and_counts_the_rest(
    store: &dyn Store,
) -> TestResult {
    // Arrange
    seed(store).await?;
    create_tasks(store, &["Target"]).await?;
    for index in 1..=21 {
        let dependent = NewTask {
            depends_on: vec![1],
            ..new_task(&format!("Dependent {index}"))?
        };
        store.create_task(&key()?, dependent).await?;
    }

    // Act
    let view = store.task(&key()?, 1, None).await?;
    let dependent = store.task(&key()?, 22, None).await?;

    // Assert
    assert_eq!(numbers(&view.dependents), (2..=21).collect::<Vec<u64>>());
    assert_eq!(view.more_dependents, 1);
    assert_eq!(numbers(&dependent.dependencies), [1]);
    assert_eq!(dependent.dependents, Vec::new());

    Ok(())
}

pub(crate) async fn a_canceled_dependency_stays_until_removed(store: &dyn Store) -> TestResult {
    // Arrange
    seed(store).await?;
    create_tasks(store, &["One", "Two", "Three"]).await?;
    change(store, 3, &[1, 2], &[], 0).await?;
    store
        .cancel_task(&key()?, 1, &cancellation(), &admin(), TEST_NOW_MS + 1)
        .await?;

    // Act
    let kept = store.task(&key()?, 3, None).await?;
    change(store, 3, &[], &[1], 2).await?;
    let removed = store.task(&key()?, 3, None).await?;

    // Assert
    assert_eq!(kept.depends_on, [1, 2], "a canceled dependency stays");
    assert_eq!(removed.depends_on, [2], "and can always be removed");

    Ok(())
}

pub(crate) async fn a_cycle_is_refused_through_open_tasks_only(store: &dyn Store) -> TestResult {
    // Arrange
    seed(store).await?;
    create_tasks(store, &["One", "Two", "Three", "Four"]).await?;
    change(store, 1, &[2], &[], 0).await?;
    change(store, 2, &[3], &[], 0).await?;
    let before = store.changes(&key()?, 0, 0).await?.latest_seq;

    // Act
    let through_two = change(store, 3, &[4, 1], &[], 1).await;
    let direct = change(store, 2, &[1], &[], 1).await;
    store
        .cancel_task(&key()?, 2, &cancellation(), &admin(), TEST_NOW_MS + 2)
        .await?;
    let around_a_closed_task = change(store, 3, &[1], &[], 3).await;
    let view = store.task(&key()?, 3, None).await?;

    // Assert
    let cycle = |outcome: &Result<(), SyncError>| match outcome {
        Err(SyncError::Refused(Refusal::DependencyCycle(text))) => text.clone(),
        other => format!("{other:?}"),
    };
    assert_eq!(
        cycle(&through_two),
        "#3 cannot depend on #1: #1 already depends on #3 through #2"
    );
    assert_eq!(
        cycle(&direct),
        "#2 cannot depend on #1: #1 already depends on #2"
    );
    assert!(
        around_a_closed_task.is_ok(),
        "a path through a closed task is no cycle: {around_a_closed_task:?}"
    );
    assert_eq!(view.depends_on, [1], "the refused change added nothing");
    let kinds: Vec<EventKind> = events_after(store, before)
        .await?
        .iter()
        .map(|event| event.kind)
        .collect();
    assert_eq!(
        kinds,
        [EventKind::TaskCanceled, EventKind::TaskDependencyAdded]
    );

    Ok(())
}

pub(crate) async fn simultaneous_halves_of_a_cycle_pass_once(store: &dyn Store) -> TestResult {
    // Arrange
    seed(store).await?;
    create_tasks(store, &["One", "Two", "Three"]).await?;
    change(store, 2, &[3], &[], 0).await?;

    // Act
    let (first, second) = join(
        change(store, 1, &[2], &[], 1),
        change(store, 3, &[1], &[], 1),
    )
    .await;
    let one = store.task(&key()?, 1, None).await?.depends_on;
    let three = store.task(&key()?, 3, None).await?.depends_on;

    // Assert
    let outcomes = [&first, &second];
    let passed = outcomes.iter().filter(|outcome| outcome.is_ok()).count();
    let refused = outcomes
        .iter()
        .filter(|outcome| {
            matches!(
                outcome,
                Err(SyncError::Refused(Refusal::DependencyCycle(_)))
            )
        })
        .count();
    assert_eq!((passed, refused), (1, 1), "{first:?} {second:?}");
    assert_eq!(one.len() + three.len(), 1, "one half is stored");

    Ok(())
}

pub(crate) async fn every_read_says_what_a_task_waits_on_as_its_dependencies_close(
    store: &dyn Store,
) -> TestResult {
    // Arrange
    seed(store).await?;
    let project = key()?;
    for title in ["One", "Two", "Three", "Four"] {
        store.create_task(&project, new_task(title)?).await?;
    }
    change(store, 3, &[1, 2], &[], 0).await?;
    change(store, 4, &[2], &[], 0).await?;
    let before = store.overview(&project, 10, 0, at(0)).await?.unmet;
    store
        .claim_task(&project, 1, claim(octocat(), "clm_1", at(0), false)?)
        .await?;

    // Act
    store
        .finish_task(
            &project,
            1,
            SecretHash::of("clm_1"),
            &octocat(),
            Finish::new("Done", None)?,
            TEST_NOW_MS,
        )
        .await?;
    store
        .cancel_task(&project, 2, &cancellation(), &admin(), TEST_NOW_MS)
        .await?;
    let board = store.overview(&project, 10, 0, at(0)).await?.unmet;
    let milestone = store
        .milestone(&project, 1, MilestoneLimits::ANSWER, at(0))
        .await?
        .unmet;

    // Assert
    let unmet = |broken: &[u64], waits_on: &[u64]| Unmet {
        broken: broken.to_vec(),
        milestones: Vec::new(),
        waits_on: waits_on.to_vec(),
    };
    let expected_before: BTreeMap<u64, Unmet> =
        [(3, unmet(&[], &[1, 2])), (4, unmet(&[], &[2]))].into();
    assert_eq!(before, expected_before);
    let expected: BTreeMap<u64, Unmet> = [(3, unmet(&[2], &[])), (4, unmet(&[2], &[]))].into();
    assert_eq!(
        board, expected,
        "a done dependency is met, a canceled one broken"
    );
    assert_eq!(milestone, expected);

    Ok(())
}

/// Makes task `number` also depend on `add` as `admin`, and answers what
/// the change's new dependencies cost.
async fn costs_of_change(
    store: &dyn Store,
    number: u64,
    add: &[u64],
    remove: &[u64],
) -> TestResult<Vec<Cost>> {
    let change = DependencyChange {
        add: add.to_vec(),
        remove: remove.to_vec(),
    };

    Ok(store
        .change_task_dependencies(&key()?, number, change, &admin(), None, TEST_NOW_MS)
        .await?
        .costs)
}

pub(crate) async fn each_new_dependency_answers_what_it_costs(store: &dyn Store) -> TestResult {
    // Arrange
    seed(store).await?;
    create_tasks(store, &["One", "Two", "Three", "Four"]).await?;
    let edge = |task, depends_on| Edge { depends_on, task };

    // Act: #2 waits on #1, then #5 on both, then #7 on #5 and on #6, which
    // the same call files, then #4 on #3, #7 on #1, and #6 on #4; last #4
    // moves from #3 to #5.
    let changed = costs_of_change(store, 2, &[1], &[]).await?;
    let created = store
        .create_task(
            &key()?,
            NewTask {
                depends_on: vec![2, 1],
                ..new_task("Five")?
            },
        )
        .await?
        .costs;
    let call = store
        .create_tasks(
            &key()?,
            vec![
                PlannedTask {
                    depends_on_new: Vec::new(),
                    task: NewTask {
                        depends_on: vec![3],
                        ..new_task("Six")?
                    },
                },
                PlannedTask {
                    depends_on_new: vec![1],
                    task: NewTask {
                        depends_on: vec![5],
                        ..new_task("Seven")?
                    },
                },
            ],
        )
        .await?
        .costs;
    let parallel = costs_of_change(store, 4, &[3], &[]).await?;
    let implied = costs_of_change(store, 7, &[1], &[]).await?;
    let level = costs_of_change(store, 6, &[4], &[]).await?;
    let moved = costs_of_change(store, 4, &[5], &[3]).await?;

    // Assert
    assert_eq!(
        changed,
        [Cost::Lengthens {
            edge: edge(2, 1),
            now: 2,
            was: 1,
        }]
    );
    assert_eq!(
        created,
        [
            Cost::Implied {
                by: 2,
                edge: edge(5, 1),
            },
            Cost::Lengthens {
                edge: edge(5, 2),
                now: 3,
                was: 2,
            },
        ]
    );
    assert_eq!(
        call,
        [Cost::Lengthens {
            edge: edge(7, 5),
            now: 4,
            was: 3,
        }]
    );
    assert_eq!(
        parallel,
        [],
        "a dependency beside the longest chain costs nothing"
    );
    assert_eq!(
        implied,
        [Cost::Implied {
            by: 5,
            edge: edge(7, 1),
        }]
    );
    assert_eq!(
        level,
        [],
        "a dependency that makes a chain as long as the longest costs nothing"
    );
    assert_eq!(
        moved,
        [Cost::Lengthens {
            edge: edge(4, 5),
            now: 6,
            was: 4,
        }]
    );

    Ok(())
}
