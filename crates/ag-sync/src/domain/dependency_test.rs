use ag_sync_types::checkpoint::OpenGraph;
use ag_sync_types::dependency::{Change, Edge};

use crate::domain::dependency::{
    Cost, DependencyChange, check_cycle, costs, event_body, plan, plan_call, plan_new,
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
            by_merge: false,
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

fn edge(task: u64, depends_on: u64) -> Edge {
    Edge { depends_on, task }
}

/// Returns open tasks 1 to `last`, where each of 2 to `chain` depends on
/// the one before and the rest stand alone.
fn graph(chain: u64, last: u64) -> OpenGraph {
    OpenGraph {
        edges: (2..=chain).map(|task| edge(task, task - 1)).collect(),
        tasks: (1..=last).collect(),
    }
}

/// Returns `before` with `added` and what they cost.
fn costs_of(before: &OpenGraph, added: &[Edge]) -> Vec<Cost> {
    let mut after = before.clone();
    after.edges.extend(added);

    costs(before, &after)
}

#[test]
fn a_dependency_that_lengthens_the_longest_chain_costs_its_old_and_new_length() {
    // Arrange: #1 <- #2 <- #3, and #4 and #5 on their own.
    let before = graph(3, 5);

    // Act
    let longer = costs_of(&before, &[edge(4, 3)]);
    let shorter = costs_of(&before, &[edge(4, 1)]);
    let beside = costs_of(&before, &[edge(5, 1), edge(4, 3)]);
    let steps = costs_of(&before, &[edge(5, 4), edge(5, 1), edge(4, 3)]);

    // Assert
    let lengthens = |edge, now| Cost::Lengthens { edge, now, was: 3 };
    assert_eq!(longer, vec![lengthens(edge(4, 3), 4)]);
    assert_eq!(longer[0].edge(), edge(4, 3));
    assert_eq!(shorter, Vec::new());
    assert_eq!(beside, vec![lengthens(edge(4, 3), 4)]);
    assert_eq!(
        steps,
        vec![
            lengthens(edge(4, 3), 5),
            Cost::Implied {
                by: 4,
                edge: edge(5, 1),
            },
            lengthens(edge(5, 4), 5),
        ]
    );
}

#[test]
fn a_dependency_another_open_path_implies_adds_no_order() {
    // Arrange: #1 <- #2 <- #3, and #3 also depends on #4, which reaches #7
    // through both #5 and #6 and never reaches #1.
    let mut before = graph(3, 7);
    before
        .edges
        .extend([edge(3, 4), edge(4, 5), edge(4, 6), edge(5, 7), edge(6, 7)]);

    // Act
    let implied = costs_of(&before, &[edge(3, 1)]);

    // Assert
    let cost = Cost::Implied {
        by: 2,
        edge: edge(3, 1),
    };
    assert_eq!(implied, vec![cost]);
    assert_eq!(cost.edge(), edge(3, 1));
}

#[test]
fn a_dependency_on_a_closed_task_or_with_no_cost_adds_nothing() {
    // Arrange: #1 <- #2, and #3 on its own; #9 is closed.
    let before = graph(2, 3);

    // Act
    let closed = costs_of(&before, &[edge(3, 9)]);
    let none = costs_of(&before, &[]);
    let parallel = costs_of(&before, &[edge(3, 1)]);

    // Assert
    assert_eq!(closed, Vec::new());
    assert_eq!(none, Vec::new());
    assert_eq!(parallel, Vec::new());
}

#[test]
fn a_projects_first_dependency_lengthens_a_chain_of_one() {
    // Arrange: a project with no open task before a call that files #1 and
    // #2, the second waiting on the first.
    let before = OpenGraph::default();
    let after = OpenGraph {
        edges: vec![edge(2, 1)],
        tasks: [1, 2].into(),
    };

    // Act
    let first = costs(&before, &after);

    // Assert
    assert_eq!(
        first,
        vec![Cost::Lengthens {
            edge: edge(2, 1),
            now: 2,
            was: 1,
        }]
    );
}

#[test]
fn a_change_that_moves_a_task_to_an_equal_chain_costs_nothing() {
    // Arrange: #1 <- #2 <- #3 <- #6 and #7 <- #4 <- #5; #6 moves from #3 to
    // #5, so the longest chain holds four tasks before and after.
    let mut before = graph(3, 7);
    before.edges.extend([edge(6, 3), edge(4, 7), edge(5, 4)]);
    let change = Change {
        added: vec![5],
        added_open: vec![5],
        removed: vec![3],
    };

    // Act
    let moved = costs(&before, &before.with_change(6, &change));

    // Assert
    assert_eq!(moved, Vec::new());
}
