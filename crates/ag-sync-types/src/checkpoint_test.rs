use std::collections::{BTreeMap, BTreeSet};

use crate::checkpoint::{
    OpenGraph, PastHorizon, RewireRefused, check_change, check_finish, check_horizon,
    check_takeover, past_horizon, rewire,
};
use crate::dependency::{Change, Cycle, Edge};
use crate::model::TaskKind;

fn edge(task: u64, depends_on: u64) -> Edge {
    Edge { depends_on, task }
}

/// Returns open tasks 1 to `last` where each depends on the one before:
/// task `n` is at depth `n - 1`.
fn chain(last: u64) -> OpenGraph {
    OpenGraph {
        edges: (2..=last).map(|task| edge(task, task - 1)).collect(),
        tasks: (1..=last).collect(),
    }
}

/// Returns `graph` with task `task`, open, depending on `depends_on`.
fn with(graph: &OpenGraph, task: u64, depends_on: &[u64]) -> OpenGraph {
    let mut after = graph.clone();
    after.tasks.insert(task);
    after
        .edges
        .extend(depends_on.iter().map(|target| edge(task, *target)));

    after
}

#[test]
fn a_task_may_be_ten_deep_and_must_be_a_checkpoint_past_that() {
    // Arrange: #1 to #11 are a chain, so #11 is ten deep.
    let before = chain(11);

    // Act
    let ten = check_horizon(&chain(10), &before, |_| false);
    let eleven = check_horizon(&before, &with(&before, 12, &[11]), |_| false);
    let checkpoint = check_horizon(&before, &with(&before, 12, &[11]), |task| task == 12);
    let fifteen = check_horizon(&chain(15), &with(&chain(15), 16, &[15]), |task| task == 16);

    // Assert
    assert_eq!(ten, Ok(()));
    assert_eq!(
        eleven,
        Err(PastHorizon {
            depth: 11,
            from: 1,
            task: 12
        })
    );
    assert_eq!(checkpoint, Ok(()));
    assert_eq!(fifteen, Ok(()));
}

#[test]
fn done_and_canceled_tasks_count_for_nothing() {
    // Arrange: #1 to #3 are closed, so #4 starts the open chain and #13 is
    // nine deep.
    let mut before = chain(13);
    for closed in 1..=3 {
        before.tasks.remove(&closed);
    }

    // Act
    let checked = check_horizon(&before, &with(&before, 14, &[13]), |_| false);

    // Assert
    assert_eq!(checked, Ok(()));
}

#[test]
fn a_change_is_refused_through_the_first_task_it_takes_past_the_horizon() {
    // Arrange: #1 to #6 and #7 to #12 are two chains of six; the change
    // makes #7 depend on #6, which deepens #7 to #12.
    let mut graph = chain(6);
    for task in 7..=12 {
        graph.tasks.insert(task);
    }
    graph
        .edges
        .extend((8..=12).map(|task| edge(task, task - 1)));

    // Act
    let after = OpenGraph {
        edges: graph.edges.iter().copied().chain([edge(7, 6)]).collect(),
        tasks: graph.tasks.clone(),
    };
    let refused = check_horizon(&graph, &after, |_| false);

    // Assert: #12, eleven deep, is the first past the horizon.
    assert_eq!(
        refused,
        Err(PastHorizon {
            depth: 11,
            from: 1,
            task: 12
        })
    );
    assert_eq!(
        refused.map_err(|past| past.message_for("add")),
        Err(
            "add would put #12 after a chain of 11 open tasks from #1, past the planning horizon \
             of 10: make #12 a checkpoint with kind=checkpoint, or plan only up to a checkpoint \
             and leave the rest to it"
                .to_owned()
        )
    );
}

#[test]
fn a_change_is_checked_only_when_it_adds_an_open_dependency() {
    // Arrange: #12 depends on #11, the end of the chain #1 to #11.
    let mut before = chain(11);
    before.tasks.insert(12);
    before.edges.push(edge(12, 11));
    let mut shallow = before.clone();
    shallow.edges.retain(|edge| edge.task != 12);
    let done_only = Change {
        added: vec![11],
        added_open: Vec::new(),
        removed: Vec::new(),
    };
    let deepening = Change {
        added: vec![11],
        added_open: vec![11],
        removed: Vec::new(),
    };
    let replacing = Change {
        added: vec![3],
        added_open: vec![3],
        removed: vec![11],
    };

    // Act
    // The same edge, given as a done task's, would deepen #12 if followed.
    let unchecked = check_change(&shallow, 12, &done_only, |_| false);
    let refused = check_change(&shallow, 12, &deepening, |_| false);
    let checkpoint = check_change(&shallow, 12, &deepening, |task| task == 12);
    let replaced = check_change(&before, 12, &replacing, |_| false);

    // Assert
    assert_eq!(unchecked, Ok(()));
    assert_eq!(
        refused,
        Err(PastHorizon {
            depth: 11,
            from: 1,
            task: 12
        })
    );
    assert_eq!(checkpoint, Ok(()));
    assert_eq!(replaced, Ok(()));
}

#[test]
fn a_change_may_not_deepen_an_open_task_that_depends_on_the_changed_one() {
    // Arrange: #13 depends on #12, which has no dependencies yet; adding #11
    // below #12 takes #13 to depth 12 too.
    let mut before = chain(11);
    before.tasks.extend([12, 13]);
    before.edges.push(edge(13, 12));
    let change = Change {
        added: vec![11],
        added_open: vec![11],
        removed: Vec::new(),
    };

    // Act
    let refused = check_change(&before, 12, &change, |_| false);
    let spared = check_change(&before, 12, &change, |task| task == 12);

    // Assert
    assert_eq!(
        refused,
        Err(PastHorizon {
            depth: 11,
            from: 1,
            task: 12
        })
    );
    assert_eq!(
        spared.map_err(|past| past.task),
        Err(13),
        "a checkpoint changed task does not spare its dependent"
    );
}

#[test]
fn a_task_already_past_the_horizon_stays_unless_it_gets_deeper() {
    // Arrange: #12 is eleven deep already.
    let before = chain(12);
    let mut shallower = before.clone();
    shallower.edges.retain(|edge| edge.task != 2);
    let deeper = with(&before, 0, &[]);
    let mut deeper = deeper;
    deeper.edges.push(edge(1, 0));

    // Act
    let unchanged = check_horizon(&before, &before, |_| false);
    let removed = check_horizon(&before, &shallower, |_| false);
    let lengthened = check_horizon(&before, &deeper, |_| false);

    // Assert
    assert_eq!(unchanged, Ok(()));
    assert_eq!(removed, Ok(()));
    assert_eq!(
        lengthened.map_err(|past| (past.task, past.depth, past.from)),
        Err((11, 11, 0))
    );
}

#[test]
fn a_checkpoint_past_the_horizon_must_stay_one() {
    // Arrange
    let graph = chain(12);

    // Act
    let deep = past_horizon(&graph, 12);
    let at_ten = past_horizon(&graph, 11);
    let unknown = past_horizon(&graph, 99);

    // Assert
    assert_eq!(
        deep,
        Some(PastHorizon {
            depth: 11,
            from: 1,
            task: 12
        })
    );
    assert_eq!(at_ten, None);
    assert_eq!(
        deep.map(|past| past.message_for_kind()),
        Some(
            "kind must stay checkpoint: #12 comes after a chain of 11 open tasks from #1, past \
             the planning horizon of 10; keep #12 a checkpoint, or first remove the dependencies \
             that put it past 10"
                .to_owned()
        )
    );
    assert_eq!(unknown, None);
}

#[test]
fn a_chain_start_stops_at_what_a_cycle_left_over() {
    // Arrange: #20 and #21 depend on each other, and #22 on #21; the
    // leftovers all take the wave after the chain's.
    let mut graph = chain(12);
    graph.tasks.extend([20, 21]);
    graph.edges.extend([edge(20, 21), edge(21, 20)]);

    // Act
    let past = past_horizon(&graph, 20);

    // Assert
    assert_eq!(
        past,
        Some(PastHorizon {
            depth: 12,
            from: 20,
            task: 20
        })
    );
}

#[test]
fn a_checkpoint_finishes_with_a_produced_task_or_nothing_needed_and_no_pull_request() {
    // Arrange
    let pull = Some("https://github.com/acme/docs/pull/12");
    let plan = Some("https://example.com/plan.md");

    // Act
    let cases = [
        check_finish(9, TaskKind::Checkpoint, (2, 2), false, plan),
        check_finish(9, TaskKind::Checkpoint, (0, 0), true, None),
        check_finish(9, TaskKind::Checkpoint, (3, 1), true, None),
        check_finish(9, TaskKind::Checkpoint, (3, 2), true, None),
        check_finish(9, TaskKind::Checkpoint, (3, 0), true, None),
        check_finish(9, TaskKind::Checkpoint, (0, 0), false, None),
        check_finish(9, TaskKind::Checkpoint, (1, 1), false, pull),
        check_finish(9, TaskKind::Task, (0, 0), false, pull),
        check_finish(9, TaskKind::Bug, (0, 0), true, None),
    ];

    // Assert
    assert_eq!(
        cases,
        [
            Ok(()),
            Ok(()),
            Err(
                "nothing_needed is true but 1 open task follows #9 up: finish it without \
                 nothing_needed"
                    .to_owned()
            ),
            Err(
                "nothing_needed is true but 2 open tasks follow #9 up: finish it without \
                 nothing_needed"
                    .to_owned()
            ),
            Ok(()),
            Err(
                "nothing_needed must be true to finish checkpoint #9, which produced no task: \
                 file its tasks with follows_up=9 while you hold it, or say in the summary why \
                 none is needed"
                    .to_owned()
            ),
            Err(
                "result_url names a pull request, and checkpoint #9 leads to none: give the plan \
                 or no result_url"
                    .to_owned()
            ),
            Ok(()),
            Err(
                "nothing_needed is for a checkpoint only, and #9 is a bug: finish it without \
                 nothing_needed"
                    .to_owned()
            ),
        ]
    );
}

#[test]
fn a_finish_rewires_the_open_dependents_onto_the_last_produced_tasks() {
    // Arrange: checkpoint #9; #20 and #21 depend on it, #21 already on #31;
    // #30 to #32 are the open produced tasks, #31 and #32 depending on #30.
    let produced: BTreeSet<u64> = [30, 31, 32].into();
    let edges = [
        edge(9, 1),
        edge(20, 9),
        edge(21, 9),
        edge(21, 31),
        edge(31, 30),
        edge(32, 30),
    ];

    // Act
    let added = rewire(9, &produced, &edges);
    let none = rewire(9, &BTreeSet::new(), &edges);
    let one = rewire(9, &[30].into(), &edges);

    // Assert
    assert_eq!(added, Ok(vec![edge(20, 31), edge(20, 32), edge(21, 32)]));
    assert_eq!(none, Ok(Vec::new()));
    assert_eq!(one, Ok(vec![edge(20, 30), edge(21, 30)]));
}

#[test]
fn a_produced_task_that_depends_on_the_checkpoint_is_not_rewired() {
    // Arrange: #30 is produced and depends on checkpoint #9, and #20 too;
    // in the second, the produced #31 depends on #30.
    let edges = [edge(30, 9), edge(20, 9)];
    let chained = [edge(30, 9), edge(31, 30)];

    // Act
    let added = rewire(9, &[30].into(), &edges);
    let within = rewire(9, &[30, 31].into(), &chained);

    // Assert
    assert_eq!(added, Ok(vec![edge(20, 30)]));
    assert_eq!(within, Ok(Vec::new()));
}

#[test]
fn a_rewiring_past_twenty_dependencies_or_into_a_cycle_is_refused() {
    // Arrange: #20 depends on #9 and on 18 others; #40 depends on #9, and
    // the produced #30 depends on #40.
    let mut crowded: Vec<Edge> = (100..118).map(|target| edge(20, target)).collect();
    crowded.push(edge(20, 9));
    let looping = [edge(40, 9), edge(30, 40)];

    // Act
    let full = rewire(9, &[30, 31].into(), &crowded);
    let at_limit = rewire(9, &[30].into(), &crowded);
    let cycle = rewire(9, &[30].into(), &looping);
    let longer = rewire(9, &[30].into(), &[edge(40, 9), edge(30, 41), edge(41, 40)]);

    // Assert
    assert_eq!(
        full,
        Err(RewireRefused::TooManyDependencies {
            count: 21,
            task: 20
        })
    );
    assert_eq!(
        full.map_err(|refused| refused.message(9)),
        Err(
            "finishing #9 would make #20 depend on 21 tasks, and a task depends on at most 20: \
             remove the dependencies of #20 that no longer hold first"
                .to_owned()
        )
    );
    assert_eq!(at_limit.map(|added| added.len()), Ok(1));
    assert_eq!(
        cycle,
        Err(RewireRefused::Cycle(Cycle {
            between: Vec::new(),
            depends_on: 30,
            task: 40
        }))
    );
    assert_eq!(
        cycle.map_err(|refused| refused.message(9)),
        Err(
            "finishing #9 would make #40 depend on #30, which reaches #40: remove one of the \
             dependencies on that path, or refile the produced tasks without it, then finish"
                .to_owned()
        )
    );
    assert_eq!(
        longer.map_err(|refused| refused.message(9)),
        Err(
            "finishing #9 would make #40 depend on #30, which reaches #40 through #41: remove one \
             of the dependencies on that path, or refile the produced tasks without it, then \
             finish"
                .to_owned()
        )
    );
}

#[test]
fn a_start_of_work_takes_over_any_task_but_a_checkpoint() {
    // Act
    let task = check_takeover(4, TaskKind::Task);
    let bug = check_takeover(4, TaskKind::Bug);
    let checkpoint = check_takeover(4, TaskKind::Checkpoint);

    // Assert
    assert_eq!(task, Ok(()));
    assert_eq!(bug, Ok(()));
    assert_eq!(
        checkpoint,
        Err(
            "takeover names #4, a checkpoint, which is planned through the MCP tools: claim it \
             with claim_task from an agent"
                .to_owned()
        )
    );
}

#[test]
fn created_tasks_join_the_graph_with_their_dependencies() {
    // Arrange
    let before = chain(2);

    // Act
    let after = before.with_created([(3, [2].as_slice()), (4, [].as_slice())]);

    // Assert
    assert_eq!(after.tasks, (1..=4).collect());
    assert_eq!(after.edges, vec![edge(2, 1), edge(3, 2)]);
    assert_eq!(before, chain(2));
}

#[test]
fn a_change_leaves_the_graph_without_its_removed_edges_and_with_its_added_ones() {
    // Arrange: #3 depends on #2, which depends on #1, and #4 depends on #2.
    let mut before = chain(3);
    before.tasks.insert(4);
    before.edges.push(edge(4, 2));
    let change = Change {
        added: vec![1, 9],
        added_open: vec![1],
        removed: vec![2],
    };

    // Act
    let after = before.with_change(3, &change);

    // Assert
    assert_eq!(after.tasks, before.tasks);
    assert_eq!(
        after.edges,
        vec![edge(2, 1), edge(4, 2), edge(3, 1), edge(3, 9)]
    );
}

#[test]
fn a_graph_answers_whether_a_new_edge_would_be_implied() {
    // Arrange: #1 <- #2 <- #3, #4 on its own, and #5 depending on #3.
    let mut graph = chain(3);
    graph.tasks.extend([4, 5]);
    graph.edges.push(edge(5, 3));

    // Act
    let through_chain = graph.implies(edge(3, 1));
    let through_dependent = graph.implies(edge(5, 2));
    let unrelated = graph.implies(edge(5, 4));
    let present = graph.implies(edge(5, 3));
    let cycle = graph.implies(edge(1, 3));
    let closed = graph.implies(edge(5, 9));

    // Assert
    assert!(through_chain);
    assert!(through_dependent);
    assert!(!unrelated);
    assert!(!present);
    assert!(!cycle);
    assert!(!closed);
    assert_eq!(graph.implied(), BTreeMap::new());
}

#[test]
fn an_edge_the_graph_already_holds_is_implied_by_another_path() {
    // Arrange: #3 depends on #2 and on #1, which #2 depends on.
    let mut graph = chain(3);
    graph.edges.push(edge(3, 1));

    // Act
    let implied = graph.implies(edge(3, 1));

    // Assert
    assert!(implied);
    assert!(!graph.implies(edge(3, 2)));
    assert_eq!(graph.implied(), BTreeMap::from([(3, vec![1])]));
}
