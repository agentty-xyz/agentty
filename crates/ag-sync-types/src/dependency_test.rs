use crate::dependency::{
    CallRefused, Change, Cycle, Edge, Invalid, Refused, Status, Subject, closes_cycle, plan,
    plan_call, plan_new,
};
use crate::limit::DEPENDENCIES_MAX;

/// The task every change below is of.
const TASK: u64 = 9;

/// Answers the stored status of a project whose tasks 1 to 30 are open,
/// but #2 canceled and #3 done; any other number names no task.
fn status(number: u64) -> Option<Status> {
    match number {
        2 => Some(Status::Canceled),
        3 => Some(Status::Done),
        1..=30 => Some(Status::Open),
        _ => None,
    }
}

/// Plans a change of the open task [`TASK`].
fn plan_open(current: &[u64], add: &[u64], remove: &[u64]) -> Result<Change, Refused> {
    plan(TASK, Status::Open, current, add, remove, status)
}

/// Returns the edge `task -> depends_on`.
fn edge(task: u64, depends_on: u64) -> Edge {
    Edge { depends_on, task }
}

#[test]
fn a_number_in_both_add_and_remove_is_refused() {
    // Arrange
    let add = [4, 5, 5];
    let remove = [6, 5];

    // Act
    let refused = plan_open(&[], &add, &remove);

    // Assert
    assert_eq!(refused, Err(Refused::Invalid(Invalid::InBoth(5))));
}

#[test]
fn duplicates_inside_add_and_inside_remove_collapse() {
    // Arrange
    let current = [4];

    // Act
    let change = plan_open(&current, &[6, 5, 6], &[4, 4]);

    // Assert
    assert_eq!(
        change,
        Ok(Change {
            added: vec![5, 6],
            added_open: vec![5, 6],
            removed: vec![4],
        })
    );
}

#[test]
fn remove_takes_canceled_done_unknown_and_absent_numbers() {
    // Arrange
    let current = [2, 3, 4];

    // Act
    let change = plan_open(&current, &[], &[2, 3, 99, 7]);

    // Assert
    assert_eq!(
        change,
        Ok(Change {
            added: Vec::new(),
            added_open: Vec::new(),
            removed: vec![2, 3],
        })
    );
}

#[test]
fn add_refuses_the_task_itself_an_unknown_number_and_a_canceled_task() {
    // Arrange
    let cases = [
        (TASK, Invalid::Itself(TASK)),
        (99, Invalid::Unknown(99)),
        (2, Invalid::Canceled(2)),
    ];

    for (number, invalid) in cases {
        // Act
        let refused = plan_open(&[], &[number], &[]);

        // Assert
        assert_eq!(refused, Err(Refused::Invalid(invalid)), "add {number}");
    }
}

#[test]
fn a_done_task_is_added_without_a_cycle_check() {
    // Arrange
    let add = [3, 4];

    // Act
    let change = plan_open(&[], &add, &[]);

    // Assert
    assert_eq!(
        change,
        Ok(Change {
            added: vec![3, 4],
            added_open: vec![4],
            removed: Vec::new(),
        })
    );
}

#[test]
fn a_number_the_task_already_depends_on_is_ignored_even_when_canceled() {
    // Arrange
    let current = [2, 4];

    // Act
    let change = plan_open(&current, &[2, 4], &[]);

    // Assert
    let change = change.expect("re-adding is allowed");
    assert!(change.is_empty());
}

#[test]
fn removing_a_dependency_and_adding_it_back_in_one_change_is_refused() {
    // Arrange
    let current = [4];

    // Act
    let refused = plan_open(&current, &[4], &[4]);

    // Assert
    assert_eq!(refused, Err(Refused::Invalid(Invalid::InBoth(4))));
}

#[test]
fn twenty_dependencies_after_the_removes_pass_and_twenty_one_are_refused() {
    // Arrange
    let current: Vec<u64> = (10..30).collect();

    // Act
    let after_a_remove = plan_open(&current, &[4], &[10]);
    let one_too_many = plan_open(&current, &[4], &[]);

    // Assert
    assert_eq!(
        after_a_remove,
        Ok(Change {
            added: vec![4],
            added_open: vec![4],
            removed: vec![10],
        })
    );
    assert_eq!(
        one_too_many,
        Err(Refused::Invalid(Invalid::TooManyDependencies(21)))
    );
}

#[test]
fn add_or_remove_naming_more_than_the_limit_is_refused() {
    // Arrange
    let numbers: Vec<u64> = (1..=21).map(|_| 4).collect();
    let at_the_limit = &numbers[..DEPENDENCIES_MAX];

    // Act
    let too_many_added = plan_open(&[], &numbers, &[]);
    let too_many_removed = plan_open(&[], &[], &numbers);
    let at_the_limit = plan_open(&[], at_the_limit, &[]);

    // Assert
    assert_eq!(
        too_many_added,
        Err(Refused::Invalid(Invalid::TooManyNamed("add")))
    );
    assert_eq!(
        too_many_removed,
        Err(Refused::Invalid(Invalid::TooManyNamed("remove")))
    );
    assert!(at_the_limit.is_ok());
}

#[test]
fn a_closed_task_changes_no_dependency() {
    // Arrange
    let closed = [Status::Done, Status::Canceled];

    for task_status in closed {
        // Act
        let refused = plan(TASK, task_status, &[4], &[], &[4], status);

        // Assert
        assert_eq!(refused, Err(Refused::TaskClosed), "{task_status:?}");
    }
}

#[test]
fn a_change_that_leaves_the_task_as_it_was_is_empty() {
    // Arrange
    let current = [4];

    // Act
    let change = plan_open(&current, &[4], &[5]);

    // Assert
    let change = change.expect("an empty change is allowed");
    assert!(change.is_empty());
    assert_eq!(change, Change::default());
}

#[test]
fn each_refusal_names_its_field_first() {
    // Arrange
    let invalid = [
        Invalid::TooManyNamed("remove"),
        Invalid::InBoth(5),
        Invalid::Itself(9),
        Invalid::Unknown(99),
        Invalid::Canceled(2),
        Invalid::TooManyDependencies(21),
    ];

    // Act
    let messages: Vec<String> = invalid.iter().map(Invalid::message).collect();

    // Assert
    assert_eq!(
        messages,
        [
            "remove must name at most 20 tasks",
            "add and remove both name #5",
            "add names #9, the task itself",
            "add names #99, which is no task of the project",
            "add names #2, which is canceled: depend on the task that replaces it",
            "add would make 21 dependencies; a task depends on at most 20",
        ]
    );
}

#[test]
fn a_milestone_refusal_names_milestones() {
    // Arrange
    let invalid = [
        Invalid::TooManyNamed("add"),
        Invalid::InBoth(5),
        Invalid::Itself(4),
        Invalid::Unknown(99),
        Invalid::Canceled(2),
        Invalid::TooManyDependencies(21),
    ];

    // Act
    let messages: Vec<String> = invalid
        .iter()
        .map(|invalid| invalid.message_of(Subject::Milestone, "depends_on"))
        .collect();

    // Assert
    assert_eq!(
        messages,
        [
            "depends_on must name at most 20 milestones",
            "depends_on and remove both name M5",
            "depends_on names M4, the milestone itself",
            "depends_on names M99, which is no milestone of the project",
            "depends_on names M2, which is canceled: depend on the milestone that replaces it",
            "depends_on would make 21 dependencies; a milestone depends on at most 20",
        ]
    );
}

#[test]
fn a_milestone_cycle_names_milestones() {
    // Arrange
    let edges = [edge(2, 3), edge(3, 4)];

    // Act
    let cycle = closes_cycle(4, &[2], &edges, |_| true);

    // Assert
    let cycle = cycle.expect("M2 depends on M4 through M3");
    assert_eq!(
        cycle.text_of(Subject::Milestone),
        "M4 cannot depend on M2: M2 already depends on M4 through M3"
    );
}

#[test]
fn a_new_task_depends_on_open_and_done_tasks_once_each_in_order() {
    // Arrange
    let named = [7, 3, 7, 1];

    // Act
    let planned = plan_new(TASK, &named, status);

    // Assert
    assert_eq!(planned, Ok(vec![1, 3, 7]));
}

#[test]
fn a_new_task_refuses_what_an_added_dependency_refuses() {
    // Arrange
    let twenty_one: Vec<u64> = (1..=21).collect();
    let cases = [
        (vec![TASK], Invalid::Itself(TASK)),
        (vec![99], Invalid::Unknown(99)),
        (vec![2], Invalid::Canceled(2)),
        (twenty_one, Invalid::TooManyNamed("add")),
    ];

    for (named, expected) in cases {
        // Act
        let planned = plan_new(TASK, &named, status);

        // Assert
        assert_eq!(planned, Err(expected));
    }
}

#[test]
fn a_new_task_may_depend_on_as_many_tasks_as_any_task() {
    // Arrange
    let numbers: Vec<u64> = (10..30).collect();

    // Act
    let planned = plan_new(TASK, &numbers, status);

    // Assert
    assert_eq!(planned.map(|added| added.len()), Ok(DEPENDENCIES_MAX));
}

#[test]
fn a_creation_names_its_own_field_for_the_dependencies_it_adds() {
    // Arrange
    let invalid = [
        Invalid::TooManyNamed("add"),
        Invalid::TooManyNamed("remove"),
        Invalid::InBoth(5),
        Invalid::Itself(9),
        Invalid::Unknown(99),
        Invalid::Canceled(2),
        Invalid::TooManyDependencies(21),
    ];

    // Act
    let messages: Vec<String> = invalid
        .iter()
        .map(|invalid| invalid.message_for("depends_on"))
        .collect();

    // Assert
    assert_eq!(
        messages,
        [
            "depends_on must name at most 20 tasks",
            "remove must name at most 20 tasks",
            "depends_on and remove both name #5",
            "depends_on names #9, the task itself",
            "depends_on names #99, which is no task of the project",
            "depends_on names #2, which is canceled: depend on the task that replaces it",
            "depends_on would make 21 dependencies; a task depends on at most 20",
        ]
    );
}

#[test]
fn a_cycle_of_two_is_found() {
    // Arrange
    let edges = [edge(7, TASK)];

    // Act
    let cycle = closes_cycle(TASK, &[7], &edges, |_| true);

    // Assert
    let cycle = cycle.expect("#7 depends on #9");
    assert_eq!(
        cycle,
        Cycle {
            between: Vec::new(),
            depends_on: 7,
            task: TASK,
        }
    );
    assert_eq!(
        cycle.text(),
        "#9 cannot depend on #7: #7 already depends on #9"
    );
}

#[test]
fn a_cycle_of_three_names_the_task_between() {
    // Arrange
    let edges = [edge(7, 8), edge(8, TASK)];

    // Act
    let cycle = closes_cycle(TASK, &[7], &edges, |_| true);

    // Assert
    let cycle = cycle.expect("#7 depends on #9 through #8");
    assert_eq!(cycle.between, [8]);
    assert_eq!(
        cycle.text(),
        "#9 cannot depend on #7: #7 already depends on #9 through #8"
    );
}

#[test]
fn a_path_through_a_closed_task_is_no_cycle() {
    // Arrange
    let edges = [edge(7, 8), edge(8, TASK)];

    // Act
    let cycle = closes_cycle(TASK, &[7], &edges, |number| number != 8);

    // Assert
    assert_eq!(cycle, None);
}

#[test]
fn the_shortest_path_from_the_lowest_target_is_answered() {
    // Arrange
    let edges = [
        edge(5, 6),
        edge(6, 7),
        edge(7, TASK),
        edge(5, 8),
        edge(8, TASK),
        edge(4, TASK),
    ];

    // Act
    let cycle = closes_cycle(TASK, &[5, 4], &edges, |_| true);

    // Assert
    assert_eq!(
        cycle,
        Some(Cycle {
            between: Vec::new(),
            depends_on: 4,
            task: TASK,
        })
    );
    assert_eq!(
        closes_cycle(TASK, &[5], &edges, |_| true).map(|cycle| cycle.between),
        Some(vec![8])
    );
}

#[test]
fn a_long_path_names_three_tasks_between_and_counts_the_rest() {
    // Arrange
    let task = 45;
    let edges: Vec<Edge> = (1..task).map(|number| edge(number, number + 1)).collect();

    // Act
    let cycle = closes_cycle(task, &[1], &edges, |_| true);

    // Assert
    let cycle = cycle.expect("#1 depends on #45 through 43 tasks");
    assert_eq!(cycle.between.len(), 43);
    assert_eq!(
        cycle.text(),
        "#45 cannot depend on #1: #1 already depends on #45 through #2, #3, #4 and 40 others"
    );
}

#[test]
fn the_tasks_between_read_as_a_list() {
    // Arrange
    let cases = [
        (vec![8, 10], "through #8 and #10"),
        (vec![8, 10, 11], "through #8, #10 and #11"),
        (vec![8, 10, 11, 12], "through #8, #10, #11 and 1 other"),
    ];

    for (between, expected) in cases {
        let cycle = Cycle {
            between,
            depends_on: 7,
            task: TASK,
        };

        // Act
        let text = cycle.text();

        // Assert
        assert!(text.ends_with(expected), "{text}");
    }
}

#[test]
fn a_search_over_edges_that_already_hold_a_cycle_ends() {
    // Arrange
    let edges = [edge(1, 2), edge(2, 1), edge(2, 3), edge(3, 3)];

    // Act
    let cycle = closes_cycle(TASK, &[1, 2, 3], &edges, |_| true);

    // Assert
    assert_eq!(cycle, None);
}

#[test]
fn the_dependencies_of_a_call_name_existing_tasks_and_earlier_positions() {
    // Arrange
    let existing: Vec<u64> = (4..=18).collect();
    let earlier: Vec<u64> = (1..=10).collect();
    let refused = |position: usize, message: &str| {
        Err(CallRefused {
            message: message.to_owned(),
            position,
        })
    };
    let no_earlier = |position: u64| {
        format!("depends_on_new names @{position}, which is no earlier task of this call")
    };

    // Act
    let resolved = plan_call(
        31,
        &[(&[1, 3], &[]), (&[], &[1]), (&[4], &[2, 1, 2])],
        status,
    );
    let none = plan_call(31, &[(&[], &[0])], status);
    let own = plan_call(31, &[(&[], &[]), (&[], &[2])], status);
    let new_by_number = plan_call(31, &[(&[], &[]), (&[31], &[])], status);
    let canceled = plan_call(31, &[(&[2], &[])], status);
    let mut tasks: Vec<(&[u64], &[u64])> = vec![(&[], &[]); 20];
    tasks.push((&existing[..10], &earlier));
    let twenty_exactly = plan_call(31, &tasks, status);
    tasks[20] = (&existing, &earlier);
    let too_many = plan_call(31, &tasks, status);

    // Assert
    assert_eq!(resolved, Ok(vec![vec![1, 3], vec![31], vec![4, 31, 32]]));
    assert_eq!(none, refused(1, &no_earlier(0)));
    assert_eq!(own, refused(2, &no_earlier(2)));
    assert_eq!(
        new_by_number,
        refused(2, "depends_on names #31, which is no task of the project")
    );
    assert_eq!(
        canceled,
        refused(
            1,
            "depends_on names #2, which is canceled: depend on the task that replaces it"
        )
    );
    assert_eq!(
        twenty_exactly.map(|all| all.last().map(Vec::len)),
        Ok(Some(20))
    );
    assert_eq!(
        too_many,
        refused(
            21,
            "depends_on and depends_on_new name 25 tasks; a task depends on at most 20"
        )
    );
}
