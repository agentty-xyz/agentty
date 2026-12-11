use ag_sync_types::checkpoint::OpenGraph;
use ag_sync_types::dependency::{Change, Edge};
use ag_sync_types::model::TaskKind;

use crate::domain::checkpoint::{
    check_change, check_finish, check_horizon, check_kind, open_numbers, rewire, with_created,
};
use crate::domain::refusal::Refusal;
use crate::domain::task::test_support::open_task;
use crate::domain::task::{Finish, Task, TaskStatus};

fn edge(task: u64, depends_on: u64) -> Edge {
    Edge { depends_on, task }
}

/// Returns open tasks 1 to `last`, each depending on the one before.
fn chain(last: u64) -> OpenGraph {
    OpenGraph {
        edges: (2..=last).map(|task| edge(task, task - 1)).collect(),
        tasks: (1..=last).collect(),
    }
}

fn checkpoint(number: u64) -> Task {
    Task {
        kind: TaskKind::Checkpoint,
        ..open_task(number, "Plan the rest")
    }
}

#[test]
fn a_creation_past_the_horizon_names_the_field_and_a_call_the_position() {
    // Arrange
    let before = chain(11);
    let after = with_created(&before, [(12, [11].as_slice()), (13, [].as_slice())]);

    // Act
    let single = check_horizon(&before, &after, |_| false, "depends_on", |_| None);
    let in_call = check_horizon(&before, &after, |_| false, "depends_on", |_| Some(1));
    let as_checkpoint = check_horizon(&before, &after, |task| task == 12, "depends_on", |_| None);

    // Assert
    let message = "depends_on would put #12 after a chain of 11 open tasks from #1, past the \
                   planning horizon of 10: make #12 a checkpoint with kind=checkpoint, or plan \
                   only up to a checkpoint and leave the rest to it";
    assert_eq!(after.tasks.len(), 13);
    assert_eq!(single, Err(Refusal::invalid(message)));
    assert_eq!(in_call, Err(Refusal::invalid(format!("@1: {message}"))));
    assert_eq!(as_checkpoint, Ok(()));
}

#[test]
fn a_change_past_the_horizon_is_refused_naming_add() {
    // Arrange: #12 depends on #11, the end of the chain #1 to #11.
    let mut before = chain(11);
    before.tasks.insert(12);
    let deepening = Change {
        added: vec![11],
        added_open: vec![11],
        removed: Vec::new(),
    };

    // Act
    let refused = check_change(&before, 12, &deepening, |_| false);
    let checkpoint = check_change(&before, 12, &deepening, |task| task == 12);

    // Assert
    assert_eq!(
        refused,
        Err(Refusal::invalid(
            "add would put #12 after a chain of 11 open tasks from #1, past the planning horizon \
             of 10: make #12 a checkpoint with kind=checkpoint, or plan only up to a checkpoint \
             and leave the rest to it"
        ))
    );
    assert_eq!(checkpoint, Ok(()));
}

#[test]
fn only_a_deep_checkpoint_must_stay_one() {
    // Arrange
    let graph = chain(12);

    // Act
    let deep = check_kind(&graph, &checkpoint(12), TaskKind::Bug);
    let kept = check_kind(&graph, &checkpoint(12), TaskKind::Checkpoint);
    let shallow = check_kind(&graph, &checkpoint(3), TaskKind::Task);
    let ordinary = check_kind(&graph, &open_task(12, "Ship it"), TaskKind::Bug);

    // Assert
    assert!(
        matches!(&deep, Err(Refusal::Invalid(message)) if message.starts_with("kind must stay checkpoint: #12 comes after a chain of 11")),
        "{deep:?}"
    );
    assert_eq!(kept, Ok(()));
    assert_eq!(shallow, Ok(()));
    assert_eq!(ordinary, Ok(()));
}

#[test]
fn a_finish_and_its_rewiring_answer_sync_refusals() -> Result<(), Refusal> {
    // Arrange
    let finish = Finish::new("Planned", None)?;
    let crowded: Vec<Edge> = (100..120)
        .map(|target| edge(20, target))
        .chain([edge(20, 9)])
        .collect();

    // Act
    let unproduced = check_finish(&checkpoint(9), &[], &finish);
    let produced = check_finish(&checkpoint(9), &[(30, TaskStatus::Done)], &finish);
    let cycle = rewire(9, &[30].into(), &[edge(40, 9), edge(30, 40)]);
    let full = rewire(9, &[30].into(), &crowded);
    let added = rewire(9, &[30].into(), &[edge(40, 9)]);

    // Assert
    assert!(matches!(unproduced, Err(Refusal::Invalid(_))));
    assert_eq!(produced, Ok(()));
    assert_eq!(
        cycle,
        Err(Refusal::DependencyCycle(
            "finishing #9 would make #40 depend on #30, which reaches #40: remove one of the \
             dependencies on that path, or refile the produced tasks without it, then finish"
                .to_owned()
        ))
    );
    assert!(matches!(full, Err(Refusal::Invalid(_))), "{full:?}");
    assert_eq!(added, Ok(vec![edge(40, 30)]));

    Ok(())
}

#[test]
fn open_numbers_keep_the_open_tasks() {
    // Act
    let open = open_numbers(&[
        (3, TaskStatus::Open),
        (4, TaskStatus::Done),
        (5, TaskStatus::Canceled),
        (6, TaskStatus::Open),
    ]);

    // Assert
    assert_eq!(open, [3, 6].into());
}
