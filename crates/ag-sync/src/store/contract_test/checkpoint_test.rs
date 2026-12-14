//! Checkpoints: work not planned yet, whose holder files the tasks it
//! produces, whose finish adds its dependents' dependencies on the last of
//! them, and the planning horizon past which a task must be one.

use ag_sync_types::model::{EventKind, TaskKind};

use super::support_test::{
    RELAY_GOAL, TestResult, at, claim, key, new_task, seed, seed_repository, start, starting,
};
use crate::clock::test_support::TEST_NOW_MS;
use crate::domain::dependency::DependencyChange;
use crate::domain::refusal::{Refusal, SyncError};
use crate::domain::secret::SecretHash;
use crate::domain::task::{Finish, KindChange, TaskEntry};
use crate::service::test_support::{hubot, octocat};
use crate::store::{Costed, NewTask, PlannedTask, Store};

/// Returns a new task titled `title` of `kind` that depends on
/// `depends_on` and follows up `follows_up`.
fn task_of(
    title: &str,
    kind: TaskKind,
    depends_on: &[u64],
    follows_up: Option<u64>,
) -> TestResult<NewTask> {
    Ok(NewTask {
        depends_on: depends_on.to_vec(),
        follows_up,
        kind: KindChange {
            found_in: None,
            kind,
        },
        ..new_task(title)?
    })
}

/// An event's kind, task, session label, and body.
type EventRow<'event> = (
    EventKind,
    Option<u64>,
    Option<&'event str>,
    Option<&'event str>,
);

/// Returns `finish` of a checkpoint, with `nothing_needed` and
/// `result_url`.
fn finish_of(nothing_needed: bool, result_url: Option<&str>) -> TestResult<Finish> {
    Ok(Finish {
        nothing_needed,
        ..Finish::new("Planned", result_url)?
    })
}

/// Finishes task `number` with the claim `claim_id`.
async fn finish(
    store: &dyn Store,
    number: u64,
    claim_id: &str,
    finish: Finish,
) -> Result<(), SyncError> {
    store
        .finish_task(
            &key()?,
            number,
            SecretHash::of(claim_id),
            &octocat(),
            finish,
            TEST_NOW_MS,
        )
        .await
        .map(|_| ())
}

/// Returns the message of an invalid-value refusal, or the refusal.
fn message<T: std::fmt::Debug>(outcome: Result<T, SyncError>) -> String {
    match outcome {
        Err(SyncError::Refused(Refusal::Invalid(message))) => message,
        Err(SyncError::Refused(Refusal::DependencyCycle(cycle))) => format!("cycle: {cycle}"),
        other => format!("{other:?}"),
    }
}

/// Makes task `number` also depend on `add`, and answers the message of
/// a refusal, or `ok`.
async fn depend(store: &dyn Store, number: u64, add: u64) -> TestResult<String> {
    let changed = store
        .change_task_dependencies(
            &key()?,
            number,
            DependencyChange {
                add: vec![add],
                remove: Vec::new(),
            },
            &octocat(),
            None,
            TEST_NOW_MS,
        )
        .await;

    Ok(changed.map_or_else(|refused| message::<()>(Err(refused)), |_| "ok".to_owned()))
}

/// Creates the chain #1 to #`last`, each depending on the one before.
async fn chain(store: &dyn Store, last: u64) -> TestResult {
    for number in 1..=last {
        let depends_on: Vec<u64> = (number > 1).then(|| number - 1).into_iter().collect();
        store
            .create_task(
                &key()?,
                task_of(&format!("Step {number}"), TaskKind::Task, &depends_on, None)?,
            )
            .await?;
    }

    Ok(())
}

/// Seeds checkpoint #1, which #2 and #3 depend on, #3 also on #2, and
/// answers what following #1 up answered before and after octocat claimed
/// it with `clm_1`, the second as hubot.
async fn seed_checkpoint(
    store: &dyn Store,
) -> TestResult<(
    Result<Costed<TaskEntry>, SyncError>,
    Result<Costed<TaskEntry>, SyncError>,
)> {
    seed(store).await?;
    store
        .create_task(
            &key()?,
            task_of("Plan the search", TaskKind::Checkpoint, &[], None)?,
        )
        .await?;
    store
        .create_task(&key()?, task_of("Ship search", TaskKind::Task, &[1], None)?)
        .await?;
    store
        .create_task(
            &key()?,
            task_of("Announce search", TaskKind::Task, &[1, 2], None)?,
        )
        .await?;
    let unheld = store
        .create_task(
            &key()?,
            task_of("Index titles", TaskKind::Task, &[], Some(1))?,
        )
        .await;
    store
        .claim_task(&key()?, 1, claim(octocat(), "clm_1", at(0), false)?)
        .await?;
    let not_holder = store
        .create_task(
            &key()?,
            NewTask {
                creator: hubot(),
                ..task_of("Index titles", TaskKind::Task, &[], Some(1))?
            },
        )
        .await;

    Ok((unheld, not_holder))
}

pub(crate) async fn a_held_checkpoint_produces_tasks_and_its_finish_rewires_its_dependents(
    store: &dyn Store,
) -> TestResult {
    // Arrange: #1 is a checkpoint, #2 and #3 depend on it, #3 also on #2.
    let (unheld, not_holder) = seed_checkpoint(store).await?;

    // Act: #4 and #5 follow #1 up, and the guard does not count #1 as a
    // duplicate of a produced task with its words.
    let produced = store
        .create_tasks(
            &key()?,
            vec![
                PlannedTask {
                    depends_on_new: Vec::new(),
                    task: NewTask {
                        guard: Some(Vec::new()),
                        ..task_of("Plan the search index", TaskKind::Task, &[], Some(1))?
                    },
                },
                PlannedTask {
                    depends_on_new: vec![1],
                    task: NewTask {
                        guard: Some(Vec::new()),
                        ..task_of("Rank the search", TaskKind::Task, &[], Some(1))?
                    },
                },
            ],
        )
        .await?;
    let pull_request = finish(
        store,
        1,
        "clm_1",
        finish_of(false, Some("https://github.com/o/r/pull/3"))?,
    )
    .await;
    finish(
        store,
        1,
        "clm_1",
        finish_of(false, Some("https://example.com/plan"))?,
    )
    .await?;
    let ship = store.task(&key()?, 2, None).await?;
    let announce = store.task(&key()?, 3, None).await?;
    let changes = store.changes(&key()?, 0, 50).await?;

    // Assert
    assert_eq!(
        message(unheld),
        "follows_up names #1, a checkpoint you do not hold: claim it, then file the tasks it \
         produces while you hold it"
    );
    assert_eq!(
        message(not_holder),
        "follows_up names #1, a checkpoint you do not hold: claim it, then file the tasks it \
         produces while you hold it"
    );
    assert_eq!(produced.value.len(), 2);
    assert_eq!(
        message(pull_request),
        "result_url names a pull request, and checkpoint #1 leads to none: give the plan or no \
         result_url"
    );
    assert_eq!(ship.depends_on, [1, 5]);
    assert_eq!(announce.depends_on, [1, 2, 5]);
    let added: Vec<EventRow<'_>> = changes
        .events
        .iter()
        .rev()
        .take(3)
        .rev()
        .map(|event| {
            (
                event.kind,
                event.task,
                event.session.as_deref(),
                event.body.as_deref(),
            )
        })
        .collect();
    assert_eq!(
        added,
        [
            (
                EventKind::TaskFinished,
                Some(1),
                Some("api"),
                Some("Planned")
            ),
            (
                EventKind::TaskDependencyAdded,
                Some(2),
                Some("api"),
                Some("#5")
            ),
            (
                EventKind::TaskDependencyAdded,
                Some(3),
                Some("api"),
                Some("#5")
            ),
        ]
    );

    Ok(())
}

pub(crate) async fn a_checkpoint_finishes_only_with_what_it_produced_or_nothing_needed(
    store: &dyn Store,
) -> TestResult {
    // Arrange: #1 and #2 are checkpoints, #3 a task, all held; #4 depends
    // on #2.
    seed(store).await?;
    for (title, kind) in [
        ("Plan the search", TaskKind::Checkpoint),
        ("Plan the index", TaskKind::Checkpoint),
        ("Ship search", TaskKind::Task),
    ] {
        store
            .create_task(&key()?, task_of(title, kind, &[], None)?)
            .await?;
    }
    store
        .create_task(
            &key()?,
            task_of("Use the index", TaskKind::Task, &[2], None)?,
        )
        .await?;
    for number in 1..=3 {
        store
            .claim_task(
                &key()?,
                number,
                claim(octocat(), &format!("clm_{number}"), at(0), false)?,
            )
            .await?;
    }

    // Act
    let unproduced = finish(store, 1, "clm_1", finish_of(false, None)?).await;
    store
        .create_task(
            &key()?,
            task_of("Index titles", TaskKind::Task, &[], Some(1))?,
        )
        .await?;
    let contradicted = finish(store, 1, "clm_1", finish_of(true, None)?).await;
    let not_a_checkpoint = finish(store, 3, "clm_3", finish_of(true, None)?).await;
    finish(store, 2, "clm_2", finish_of(true, None)?).await?;
    let uses = store.task(&key()?, 4, None).await?;

    // Assert
    assert_eq!(
        message(unproduced),
        "nothing_needed must be true to finish checkpoint #1, which produced no task: file its \
         tasks with follows_up=1 while you hold it, or say in the summary why none is needed"
    );
    assert_eq!(
        message(contradicted),
        "nothing_needed is true but 1 open task follows #1 up: finish it without nothing_needed"
    );
    assert_eq!(
        message(not_a_checkpoint),
        "nothing_needed is for a checkpoint only, and #3 is a task: finish it without \
         nothing_needed"
    );
    assert_eq!(uses.depends_on, [2]);

    Ok(())
}

pub(crate) async fn a_rewiring_into_a_cycle_or_past_twenty_refuses_the_finish(
    store: &dyn Store,
) -> TestResult {
    // Arrange: checkpoint #1; #2 depends on it; produced #3 depends on #2,
    // so rewiring #2 onto #3 closes a cycle. Checkpoint #4; #5 depends on
    // it and on #6 to #24.
    seed(store).await?;
    store
        .create_task(
            &key()?,
            task_of("Plan the search", TaskKind::Checkpoint, &[], None)?,
        )
        .await?;
    store
        .create_task(&key()?, task_of("Ship search", TaskKind::Task, &[1], None)?)
        .await?;
    store
        .claim_task(&key()?, 1, claim(octocat(), "clm_1", at(0), false)?)
        .await?;
    store
        .create_task(
            &key()?,
            task_of("Index titles", TaskKind::Task, &[2], Some(1))?,
        )
        .await?;
    store
        .create_task(
            &key()?,
            task_of("Plan the index", TaskKind::Checkpoint, &[], None)?,
        )
        .await?;
    store
        .create_task(
            &key()?,
            task_of("Use the index", TaskKind::Task, &[4], None)?,
        )
        .await?;
    for number in 6..=24 {
        store
            .create_task(
                &key()?,
                task_of(&format!("Part {number}"), TaskKind::Task, &[], None)?,
            )
            .await?;
    }
    store
        .change_task_dependencies(
            &key()?,
            5,
            DependencyChange {
                add: (6..=24).collect(),
                remove: Vec::new(),
            },
            &octocat(),
            None,
            TEST_NOW_MS,
        )
        .await?;
    store
        .claim_task(&key()?, 4, claim(octocat(), "clm_4", at(0), false)?)
        .await?;
    store
        .create_task(
            &key()?,
            task_of("Build the index", TaskKind::Task, &[], Some(4))?,
        )
        .await?;

    // Act
    let cycle = finish(store, 1, "clm_1", finish_of(false, None)?).await;
    let crowded = finish(store, 4, "clm_4", finish_of(false, None)?).await;
    let first = store.task(&key()?, 1, None).await?;

    // Assert
    assert_eq!(
        message(cycle),
        "cycle: finishing #1 would make #2 depend on #3, which reaches #2: remove one of the \
         dependencies on that path, or refile the produced tasks without it, then finish"
    );
    assert_eq!(
        message(crowded),
        "finishing #4 would make #5 depend on 21 tasks, and a task depends on at most 20: remove \
         the dependencies of #5 that no longer hold first"
    );
    assert_eq!(
        first.entry.task.status,
        crate::domain::task::TaskStatus::Open
    );

    Ok(())
}

pub(crate) async fn a_task_past_the_planning_horizon_must_be_a_checkpoint(
    store: &dyn Store,
) -> TestResult {
    // Arrange: #1 to #11 are a chain, so #11 is ten deep; #12 stands alone.
    seed(store).await?;
    chain(store, 11).await?;
    store
        .create_task(&key()?, task_of("Alone", TaskKind::Task, &[], None)?)
        .await?;

    // Act
    let deep = store
        .create_task(&key()?, task_of("Step 12", TaskKind::Task, &[11], None)?)
        .await;
    let checkpoint = store
        .create_task(
            &key()?,
            task_of("Plan the rest", TaskKind::Checkpoint, &[11], None)?,
        )
        .await?
        .value;
    let past = store
        .create_task(&key()?, task_of("Past it", TaskKind::Task, &[13], None)?)
        .await;
    let made_task = message(
        store
            .change_task_kind(
                &key()?,
                13,
                KindChange::default(),
                &octocat(),
                None,
                TEST_NOW_MS,
            )
            .await,
    );
    let downstream = store
        .create_task(
            &key()?,
            task_of("After alone", TaskKind::Task, &[12], None)?,
        )
        .await?
        .value;
    let lengthened = depend(store, 12, 10).await?;
    let shallow = depend(store, 12, 9).await?;
    let call = message(
        store
            .create_tasks(
                &key()?,
                (1..=11)
                    .map(|position: u64| {
                        Ok(PlannedTask {
                            depends_on_new: (position > 1)
                                .then(|| position - 1)
                                .into_iter()
                                .collect(),
                            task: task_of(
                                &format!("Phase {position}"),
                                TaskKind::Task,
                                &[1],
                                None,
                            )?,
                        })
                    })
                    .collect::<TestResult<Vec<_>>>()?,
            )
            .await,
    );

    // Assert
    assert_eq!(
        message(deep),
        "depends_on would put #13 after a chain of 11 open tasks from #1, past the planning \
         horizon of 10: make #13 a checkpoint with kind=checkpoint, or plan only up to a \
         checkpoint and leave the rest to it"
    );
    assert_eq!(checkpoint.task.number, 13);
    assert!(message(past).starts_with("depends_on would put #14 after a chain of 12"));
    assert!(
        made_task.starts_with("kind must stay checkpoint: #13 comes after a chain of 11"),
        "{made_task}"
    );
    assert_eq!(downstream.task.number, 14);
    assert!(
        lengthened.starts_with("add would put #14 after a chain of 11 open tasks from #1"),
        "{lengthened}"
    );
    assert_eq!(shallow, "ok");
    assert!(
        call.starts_with("@11: depends_on would put #25 after a chain of 11"),
        "{call}"
    );

    Ok(())
}

pub(crate) async fn a_start_of_work_never_takes_a_checkpoint(store: &dyn Store) -> TestResult {
    // Arrange: #1 is a checkpoint that octocat holds, with the title a
    // start asks for.
    seed_repository(store, RELAY_GOAL).await?;
    store
        .create_task(
            &key()?,
            task_of("Fix the oven reconnect", TaskKind::Checkpoint, &[], None)?,
        )
        .await?;
    store
        .claim_task(&key()?, 1, claim(octocat(), "clm_1", at(0), false)?)
        .await?;
    let takeover = starting(&hubot(), "clm_t", "Plan the oven", at(5), |request| {
        request.takeover = Some(1);
    })?;

    // Act
    let started = store
        .start_work(
            &key()?,
            start(&hubot(), "clm_h", "Fix the oven reconnect", at(5))?,
        )
        .await?;
    let taken = store.start_work(&key()?, takeover).await;

    // Assert
    assert!(started.created);
    assert_eq!(started.entry.task.number, 2);
    assert_eq!(started.entry.task.kind, TaskKind::Task);
    assert_eq!(
        message(taken),
        "takeover names #1, a checkpoint, which is planned through the MCP tools: claim it with \
         claim_task from an agent"
    );

    Ok(())
}
