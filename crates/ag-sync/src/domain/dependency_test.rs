use ag_sync_types::dependency::{Change, Edge};

use crate::domain::dependency::{
    DependencyChange, check_cycle, event_body, plan, plan_call, plan_new,
};
use crate::domain::refusal::Refusal;
use crate::domain::task::test_support::open_task;
use crate::domain::task::{Task, TaskStatus};

/// Answers the stored status of a project whose tasks 1 to 5 are open, but
/// #2 canceled and #3 done.
fn status(number: u64) -> Option<TaskStatus> {
    match number {
        2 => Some(TaskStatus::Canceled),
        3 => Some(TaskStatus::Done),
        1..=5 => Some(TaskStatus::Open),
        _ => None,
    }
}

fn change(add: &[u64], remove: &[u64]) -> DependencyChange {
    DependencyChange {
        add: add.to_vec(),
        remove: remove.to_vec(),
    }
}

#[test]
fn a_change_follows_the_shared_rules() {
    // Arrange
    let task = open_task(5, "Ship it");

    // Act
    let planned = plan(&task, &[4], &change(&[1, 3], &[4]), status);

    // Assert
    assert_eq!(
        planned,
        Ok(Change {
            added: vec![1, 3],
            added_open: vec![1],
            removed: vec![4],
        })
    );
}

#[test]
fn a_closed_task_is_refused_with_its_status() {
    // Arrange
    let task = Task {
        status: TaskStatus::Canceled,
        ..open_task(5, "Ship it")
    };

    // Act
    let refused = plan(&task, &[], &change(&[1], &[]), status);

    // Assert
    assert_eq!(
        refused,
        Err(Refusal::TaskClosed {
            number: 5,
            status: TaskStatus::Canceled,
        })
    );
}

#[test]
fn an_invalid_change_names_its_field() {
    // Arrange
    let task = open_task(5, "Ship it");

    // Act
    let refused = plan(&task, &[], &change(&[2], &[]), status);

    // Assert
    assert_eq!(
        refused,
        Err(Refusal::invalid(
            "add names #2, which is canceled: depend on the task that replaces it"
        ))
    );
}

#[test]
fn a_new_task_names_depends_on_in_what_it_refuses() {
    // Act
    let planned = plan_new(6, &[3, 1, 3], status);
    let canceled = plan_new(6, &[2], status);
    let unknown = plan_new(6, &[9], status);

    // Assert
    assert_eq!(planned, Ok(vec![1, 3]));
    assert_eq!(
        canceled,
        Err(Refusal::invalid(
            "depends_on names #2, which is canceled: depend on the task that replaces it"
        ))
    );
    assert_eq!(
        unknown,
        Err(Refusal::invalid(
            "depends_on names #9, which is no task of the project"
        ))
    );
}

#[test]
fn a_cycle_is_refused_with_its_numbers_and_anything_else_passes() {
    // Arrange
    let adds_one = Change {
        added: vec![1],
        added_open: vec![1],
        removed: Vec::new(),
    };
    let edges = [Edge {
        depends_on: 5,
        task: 1,
    }];

    // Act
    let closes = check_cycle(5, &adds_one, &edges, |_| true);
    let passes = check_cycle(5, &Change::default(), &edges, |_| true);

    // Assert
    assert_eq!(
        closes,
        Err(Refusal::DependencyCycle(
            "#5 cannot depend on #1: #1 already depends on #5".to_owned()
        ))
    );
    assert_eq!(passes, Ok(()));
}

#[test]
fn an_event_names_the_other_task() {
    // Act
    let body = event_body(12);

    // Assert
    assert_eq!(body, "#12");
}

#[test]
fn a_call_resolves_earlier_positions_and_refuses_the_rest() {
    // Arrange: the call's first task is created as #6.
    let twenty: Vec<u64> = vec![1, 3, 4, 5];
    let earlier: Vec<u64> = (1..=17).collect();

    // Act
    let resolved = plan_call(
        6,
        &[(&[1, 3], &[]), (&[], &[1]), (&[4], &[2, 1, 2])],
        status,
    );
    let none = plan_call(6, &[(&[], &[0])], status);
    let own = plan_call(6, &[(&[], &[]), (&[], &[2])], status);
    let later = plan_call(6, &[(&[], &[2]), (&[], &[])], status);
    let new_by_number = plan_call(6, &[(&[], &[]), (&[6], &[])], status);
    let canceled = plan_call(6, &[(&[2], &[])], status);
    let mut tasks: Vec<(&[u64], &[u64])> = vec![(&[], &[]); 18];
    tasks.push((&twenty, &earlier));
    let too_many = plan_call(6, &tasks, status);
    tasks[18] = (&twenty[..3], &earlier);
    let twenty_exactly = plan_call(6, &tasks, status);

    // Assert
    assert_eq!(resolved, Ok(vec![vec![1, 3], vec![6], vec![4, 6, 7]]));
    let message = |position: u64| {
        format!("depends_on_new names @{position}, which is no earlier task of this call")
    };
    assert_eq!(none, Err(Refusal::invalid(format!("@1: {}", message(0)))));
    assert_eq!(own, Err(Refusal::invalid(format!("@2: {}", message(2)))));
    assert_eq!(later, Err(Refusal::invalid(format!("@1: {}", message(2)))));
    assert_eq!(
        new_by_number,
        Err(Refusal::invalid(
            "@2: depends_on names #6, which is no task of the project"
        ))
    );
    assert_eq!(
        canceled,
        Err(Refusal::invalid(
            "@1: depends_on names #2, which is canceled: depend on the task that replaces it"
        ))
    );
    assert_eq!(
        too_many,
        Err(Refusal::invalid(
            "@19: depends_on and depends_on_new name 21 tasks; a task depends on at most 20"
        ))
    );
    assert_eq!(
        twenty_exactly.map(|all| all.last().map(Vec::len)),
        Ok(Some(20))
    );
}
