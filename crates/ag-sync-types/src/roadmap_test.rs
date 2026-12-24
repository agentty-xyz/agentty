use std::collections::{BTreeMap, BTreeSet};

use serde_json::{Value, json};

use crate::dependency::{Edge, Status};
use crate::model::{
    Blocked, ChainDependency, ChainStep, DoneWork, Holder, MilestoneStatus, Parallel, Project,
    Roadmap, RoadmapCounts, RoadmapScope, TaskCounts, TaskKind, TaskLink, TaskState, Wait,
    WaitedOn, WaveWidth,
};
use crate::roadmap::{
    DoneTask, LaneMilestone, OpenRead, OpenTask, ReadDependency, ReadTime, RoadmapLimits,
    RoadmapRead, RoadmapState, StateCount, Unmet, build, implied, waves,
};

/// Result type for tests.
type TestResult = Result<(), Box<dyn std::error::Error>>;

/// The time every roadmap below is read at.
const TIME: ReadTime = ReadTime {
    read_at_ms: 100_000,
    stale_after_ms: 1_000,
};

fn project() -> Project {
    Project {
        agents_decide: true,
        created_at_ms: 1,
        key: "acme".to_owned(),
        name: "Acme".to_owned(),
        repositories: Vec::new(),
    }
}

/// Returns open task `number` under `milestone`, held by no session.
fn open(number: u64, milestone: u64) -> OpenTask {
    OpenTask {
        blocked: None,
        holder: None,
        kind: TaskKind::Task,
        link: None,
        milestone,
        number,
        repository: None,
        title: format!("Task {number}"),
    }
}

/// Returns open task `number` under `milestone`, held and last active at
/// `active_at_ms`.
fn held(number: u64, milestone: u64, active_at_ms: u64) -> OpenTask {
    OpenTask {
        holder: Some(Holder {
            claimed_at_ms: 1,
            github_login: "octocat".to_owned(),
            last_activity_at_ms: active_at_ms,
            session: None,
            worker: None,
            held_until_ms: None,
        }),
        ..open(number, milestone)
    }
}

/// Returns the dependency of `task` on `depends_on`, stored as `status`.
fn dependency(task: u64, depends_on: u64, status: Status) -> ReadDependency {
    ReadDependency {
        depends_on,
        status,
        task,
    }
}

/// Returns open milestone `number`.
fn milestone(number: u64, status: MilestoneStatus) -> LaneMilestone {
    LaneMilestone {
        depends_on: Vec::new(),
        number,
        position: number,
        status,
        title: format!("Milestone {number}"),
    }
}

/// Returns a read of `open` tasks with `dependencies` and `milestones`.
fn read(
    open: Vec<OpenTask>,
    dependencies: Vec<ReadDependency>,
    milestones: Vec<LaneMilestone>,
) -> RoadmapRead {
    RoadmapRead {
        closed: Vec::new(),
        dependencies,
        done: Vec::new(),
        milestones,
        open: OpenRead::Tasks(open),
        project: project(),
    }
}

/// Builds `read` for `scope` within the internal API's limits.
fn answer(read: RoadmapRead, scope: RoadmapScope) -> Roadmap {
    build(read, scope, None, RoadmapLimits::ANSWER, TIME)
}

/// Returns each answered task's number, wave, and whether it is outside.
fn answered(roadmap: &Roadmap) -> Vec<(u64, Option<u64>, bool)> {
    roadmap
        .tasks
        .iter()
        .map(|task| (task.number, task.wave, task.outside))
        .collect()
}

#[test]
fn each_roadmap_state_takes_its_place_in_the_precedence() {
    // Arrange
    let none = Unmet::default();
    let waits = Unmet {
        broken: Vec::new(),
        milestones: Vec::new(),
        waits_on: vec![3],
    };
    let milestone = Unmet {
        milestones: vec![2],
        ..Unmet::default()
    };
    let broken = Unmet {
        broken: vec![4],
        milestones: Vec::new(),
        waits_on: vec![3],
    };
    let cases = [
        (TaskState::Done, &broken, true, RoadmapState::Done),
        (TaskState::Canceled, &broken, true, RoadmapState::Canceled),
        (TaskState::Stale, &broken, false, RoadmapState::Blocked),
        (TaskState::Unclaimed, &broken, false, RoadmapState::Blocked),
        (TaskState::InProgress, &none, true, RoadmapState::Blocked),
        (TaskState::Unclaimed, &waits, true, RoadmapState::Blocked),
        (TaskState::Stale, &waits, false, RoadmapState::Stale),
        (
            TaskState::InProgress,
            &waits,
            false,
            RoadmapState::InProgress,
        ),
        (TaskState::Unclaimed, &waits, false, RoadmapState::Waiting),
        (
            TaskState::Unclaimed,
            &milestone,
            false,
            RoadmapState::Waiting,
        ),
        (
            TaskState::InProgress,
            &milestone,
            false,
            RoadmapState::InProgress,
        ),
        (
            TaskState::Unclaimed,
            &milestone,
            true,
            RoadmapState::Blocked,
        ),
        (TaskState::Unclaimed, &none, false, RoadmapState::Ready),
    ];

    for (state, unmet, blocked, expected) in cases {
        // Act
        let derived = RoadmapState::of(state, unmet, blocked);

        // Assert
        assert_eq!(derived, expected, "{state:?} with {unmet:?}, {blocked}");
    }
}

#[test]
fn roadmap_states_serialize_as_their_names() -> TestResult {
    // Arrange
    let states = [
        RoadmapState::Done,
        RoadmapState::Canceled,
        RoadmapState::Blocked,
        RoadmapState::Stale,
        RoadmapState::InProgress,
        RoadmapState::Waiting,
        RoadmapState::Ready,
    ];

    // Act
    let names = serde_json::to_value(states)?;

    // Assert
    assert_eq!(names, json!(states.map(RoadmapState::as_str)));
    assert_eq!(
        names,
        json!([
            "done",
            "canceled",
            "blocked",
            "stale",
            "in_progress",
            "waiting",
            "ready"
        ])
    );

    Ok(())
}

#[test]
fn unmet_dependencies_are_the_open_and_canceled_ones() {
    // Arrange
    let dependencies = [
        (9, Status::Open),
        (2, Status::Done),
        (7, Status::Canceled),
        (3, Status::Open),
    ];

    // Act
    let unmet = Unmet::of(dependencies);

    // Assert
    assert_eq!(
        unmet,
        Unmet {
            broken: vec![7],
            milestones: Vec::new(),
            waits_on: vec![3, 9],
        }
    );
}

#[test]
fn waves_follow_the_worked_example() {
    // Arrange
    let open: BTreeSet<u64> = (1..=8).collect();
    let edges: Vec<Edge> = [
        (2, 1),
        (3, 2),
        (4, 3),
        (4, 1),
        (4, 6),
        (6, 5),
        (7, 4),
        (7, 8),
    ]
    .into_iter()
    .map(|(task, depends_on)| Edge { depends_on, task })
    .collect();

    // Act
    let waves = waves(&open, &edges);

    // Assert
    let expected: BTreeMap<u64, u64> = [
        (1, 0),
        (2, 1),
        (3, 2),
        (4, 3),
        (5, 0),
        (6, 1),
        (7, 4),
        (8, 0),
    ]
    .into_iter()
    .collect();
    assert_eq!(waves, expected);
}

#[test]
fn tasks_a_cycle_leaves_over_take_the_wave_after_the_largest_and_it_ends() {
    // Arrange
    let open: BTreeSet<u64> = (1..=4).collect();
    let edge = |task, depends_on| Edge { depends_on, task };
    let edges = [edge(2, 1), edge(3, 4), edge(4, 3), edge(1, 9)];
    let only_a_cycle: BTreeSet<u64> = [1, 2].into_iter().collect();

    // Act
    let waves_with_a_cycle = waves(&open, &edges);
    let waves_of_a_cycle = waves(&only_a_cycle, &[edge(1, 2), edge(2, 1)]);

    // Assert
    let expected: BTreeMap<u64, u64> = [(1, 0), (2, 1), (3, 2), (4, 2)].into_iter().collect();
    assert_eq!(
        waves_with_a_cycle, expected,
        "#9 is not open, so it is no edge"
    );
    let both_first: BTreeMap<u64, u64> = [(1, 0), (2, 0)].into_iter().collect();
    assert_eq!(waves_of_a_cycle, both_first);
}

#[test]
fn a_project_without_tasks_answers_an_empty_roadmap() {
    // Arrange
    let empty = read(
        Vec::new(),
        Vec::new(),
        vec![milestone(1, MilestoneStatus::Open)],
    );

    // Act
    let roadmap = answer(empty, RoadmapScope::All);

    // Assert
    assert_eq!(
        roadmap.lanes,
        Vec::new(),
        "a milestone without tasks has no lane"
    );
    assert_eq!(roadmap.tasks, Vec::new());
    assert_eq!(roadmap.waves, 0);
    assert_eq!(roadmap.counts, Some(RoadmapCounts::default()));
    assert_eq!((roadmap.more_lanes, roadmap.more_tasks), (0, 0));
    assert_eq!(
        roadmap.parallel,
        Some(Parallel {
            chain_length: 0,
            chain_ties: false,
            most_waited_on: Vec::new(),
            open: 0,
            ready: 0,
            sets_chain: Vec::new(),
            wave_widths: Vec::new(),
            widest_wave: None,
        })
    );
    assert!(!roadmap.overflow);
    assert_eq!(
        (roadmap.read_at_ms, roadmap.stale_after_ms),
        (100_000, 1_000)
    );
}

#[test]
fn a_task_held_on_purpose_is_in_progress_until_its_date_passes() {
    // Arrange: every task has been quiet past the threshold.
    let until = |number, held_until_ms| {
        let mut task = held(number, 1, 1);
        if let Some(holder) = &mut task.holder {
            holder.held_until_ms = Some(held_until_ms);
        }

        task
    };
    let tasks = vec![
        until(1, TIME.read_at_ms + 1),
        until(2, TIME.read_at_ms),
        held(3, 1, 1),
    ];

    // Act
    let roadmap = answer(
        read(tasks, Vec::new(), vec![milestone(1, MilestoneStatus::Open)]),
        RoadmapScope::All,
    );

    // Assert
    let states: Vec<RoadmapState> = roadmap.tasks.iter().map(|task| task.state).collect();
    assert_eq!(
        states,
        [
            RoadmapState::InProgress,
            RoadmapState::Stale,
            RoadmapState::Stale
        ]
    );
}

#[test]
fn tasks_without_dependencies_are_ready_held_or_stale_in_one_wave() {
    // Arrange
    let tasks = vec![open(1, 1), held(2, 1, 99_500), held(3, 1, 1)];

    // Act
    let roadmap = answer(
        read(tasks, Vec::new(), vec![milestone(1, MilestoneStatus::Open)]),
        RoadmapScope::All,
    );

    // Assert
    let states: Vec<RoadmapState> = roadmap.tasks.iter().map(|task| task.state).collect();
    assert_eq!(
        states,
        [
            RoadmapState::Ready,
            RoadmapState::InProgress,
            RoadmapState::Stale
        ]
    );
    assert_eq!(roadmap.waves, 1);
    assert_eq!(roadmap.lanes.len(), 1);
    let lane = &roadmap.lanes[0];
    assert_eq!(
        (lane.milestone, lane.status, lane.title.as_str()),
        (1, MilestoneStatus::Open, "Milestone 1")
    );
    assert_eq!(
        lane.states,
        TaskCounts {
            in_progress: 1,
            stale: 1,
            unclaimed: 1,
            ..TaskCounts::default()
        }
    );
    assert_eq!(lane.waves.len(), 1);
    assert_eq!(lane.waves[0].wave, 0);
    assert_eq!(lane.waves[0].counts.ready, 1);
}

#[test]
fn a_chain_and_a_diamond_wait_in_order() {
    // Arrange
    let tasks = (1..=5).map(|number| open(number, 1)).collect();
    let dependencies = vec![
        dependency(2, 1, Status::Open),
        dependency(3, 1, Status::Open),
        dependency(4, 2, Status::Open),
        dependency(4, 3, Status::Open),
        dependency(5, 4, Status::Open),
    ];

    // Act
    let roadmap = answer(
        read(
            tasks,
            dependencies,
            vec![milestone(1, MilestoneStatus::Open)],
        ),
        RoadmapScope::All,
    );

    // Assert
    assert_eq!(
        answered(&roadmap),
        [
            (1, Some(0), false),
            (2, Some(1), false),
            (3, Some(1), false),
            (4, Some(2), false),
            (5, Some(3), false)
        ]
    );
    assert_eq!(roadmap.tasks[3].waits_on, [2, 3]);
    assert_eq!(roadmap.tasks[3].depends_on, [2, 3]);
    assert_eq!(roadmap.tasks[3].state, RoadmapState::Waiting);
    assert_eq!(roadmap.waves, 4);
    let lane = &roadmap.lanes[0];
    assert_eq!(lane.title, "Milestone 1");
    let per_wave: Vec<(u64, u64, u64)> = lane
        .waves
        .iter()
        .map(|wave| (wave.wave, wave.counts.ready, wave.counts.waiting))
        .collect();
    assert_eq!(per_wave, [(0, 1, 0), (1, 0, 2), (2, 0, 1), (3, 0, 1)]);
}

#[test]
fn a_canceled_dependency_blocks_and_a_done_one_is_met() {
    // Arrange
    let tasks = vec![open(2, 1), held(3, 1, 99_900), open(4, 1)];
    let dependencies = vec![
        dependency(2, 1, Status::Canceled),
        dependency(3, 1, Status::Canceled),
        dependency(4, 5, Status::Done),
    ];
    let mut with_closed = read(
        tasks,
        dependencies,
        vec![milestone(1, MilestoneStatus::Open)],
    );
    with_closed.closed = vec![
        StateCount {
            count: 1,
            milestone: 1,
            state: TaskState::Canceled,
        },
        StateCount {
            count: 1,
            milestone: 1,
            state: TaskState::Done,
        },
    ];

    // Act
    let roadmap = answer(with_closed, RoadmapScope::All);

    // Assert
    let states: Vec<(u64, RoadmapState, Vec<u64>)> = roadmap
        .tasks
        .iter()
        .map(|task| (task.number, task.state, task.broken.clone()))
        .collect();
    assert_eq!(
        states,
        [
            (2, RoadmapState::Blocked, vec![1]),
            (3, RoadmapState::Blocked, vec![1]),
            (4, RoadmapState::Ready, Vec::new())
        ]
    );
    assert_eq!(roadmap.tasks[2].depends_on, [5]);
    assert_eq!(
        roadmap.counts,
        Some(RoadmapCounts {
            blocked: 2,
            canceled: 1,
            done: 1,
            ready: 1,
            ..RoadmapCounts::default()
        })
    );
    assert_eq!(roadmap.states.closed, 2);
    assert_eq!(roadmap.states.in_progress, 1);
    assert_eq!(roadmap.lanes[0].waves[0].counts.blocked, 2);
}

#[test]
fn a_blocked_task_answers_its_reason_and_a_held_one_its_latest_link() {
    // Arrange
    let block = Blocked {
        reason: "the owner's decision".to_owned(),
        since_ms: 5,
        waits_on: Wait::Outside,
        check_at_ms: None,
    };
    let link = TaskLink {
        label: Some("branch".to_owned()),
        target: "sync-blocks".to_owned(),
    };
    let tasks = vec![
        OpenTask {
            blocked: Some(block.clone()),
            ..held(1, 1, TIME.read_at_ms)
        },
        OpenTask {
            link: Some(link.clone()),
            ..held(2, 1, TIME.read_at_ms)
        },
        open(3, 1),
    ];

    // Act
    let roadmap = answer(read(tasks, Vec::new(), Vec::new()), RoadmapScope::All);

    // Assert
    let answered: Vec<(u64, RoadmapState, Option<Blocked>, Option<TaskLink>)> = roadmap
        .tasks
        .iter()
        .map(|task| {
            (
                task.number,
                task.state,
                task.blocked.clone(),
                task.link.clone(),
            )
        })
        .collect();
    assert_eq!(
        answered,
        [
            (1, RoadmapState::Blocked, Some(block), None),
            (2, RoadmapState::InProgress, None, Some(link)),
            (3, RoadmapState::Ready, None, None),
        ]
    );
    assert_eq!(
        roadmap.states.in_progress, 2,
        "a block changes no claim, so the state bar keeps it held"
    );
}

#[test]
fn a_scope_answers_its_tasks_after_the_outside_tasks_they_wait_on() {
    // Arrange
    let tasks = vec![open(1, 1), open(2, 1), open(3, 2), open(4, 2), open(5, 1)];
    let dependencies = vec![
        dependency(3, 1, Status::Open),
        dependency(4, 1, Status::Open),
        dependency(4, 3, Status::Open),
        dependency(5, 2, Status::Open),
    ];
    let milestones = vec![
        milestone(1, MilestoneStatus::Open),
        milestone(2, MilestoneStatus::Open),
    ];

    // Act
    let second = answer(
        read(tasks.clone(), dependencies.clone(), milestones.clone()),
        RoadmapScope::Milestone(2),
    );
    let first = answer(
        read(tasks, dependencies, milestones),
        RoadmapScope::Milestone(1),
    );

    // Assert
    assert_eq!(
        answered(&second),
        [(1, Some(0), true), (3, Some(1), false), (4, Some(2), false)]
    );
    assert_eq!(second.states.unclaimed, 2, "the scope counts its own tasks");
    assert_eq!(second.lanes.len(), 2, "the lanes are the project's");
    assert_eq!(second.waves, 3);
    assert_eq!(second.scope, RoadmapScope::Milestone(2));
    assert_eq!(
        answered(&first),
        [
            (1, Some(0), false),
            (2, Some(0), false),
            (5, Some(1), false)
        ]
    );
}

#[test]
fn the_cut_stops_before_a_task_whose_outside_tasks_would_pass_the_limit() {
    // Arrange
    let tasks = vec![open(1, 1), open(2, 1), open(3, 2), open(4, 2), open(5, 2)];
    let dependencies = vec![
        dependency(4, 1, Status::Open),
        dependency(4, 2, Status::Open),
        dependency(5, 4, Status::Open),
    ];
    let limits = RoadmapLimits {
        tasks: 3,
        ..RoadmapLimits::ANSWER
    };

    // Act
    let roadmap = build(
        read(tasks, dependencies, Vec::new()),
        RoadmapScope::Milestone(2),
        None,
        limits,
        TIME,
    );

    // Assert
    assert_eq!(answered(&roadmap), [(3, Some(0), false)]);
    assert_eq!(roadmap.more_tasks, 2);
}

#[test]
fn three_hundred_and_one_tasks_answer_three_hundred() {
    // Arrange
    let tasks = (1..=301).map(|number| open(number, 1)).collect();

    // Act
    let roadmap = answer(
        read(tasks, Vec::new(), vec![milestone(1, MilestoneStatus::Open)]),
        RoadmapScope::All,
    );

    // Assert
    assert_eq!(roadmap.tasks.len(), 300);
    assert_eq!(roadmap.more_tasks, 1);
    assert_eq!(
        roadmap.lanes[0].states.unclaimed, 301,
        "lanes count every task"
    );
}

/// Returns a read of `open` unclaimed tasks, numbered from 1, and `done`
/// done ones, numbered after them and closed in the order of their numbers,
/// all under milestone `under`, with `canceled` canceled tasks counted beside
/// them. Each done task depends on the open task 1, as a dependency.
fn read_with_done(open_tasks: u64, done: u64, canceled: u64, under: u64) -> RoadmapRead {
    let mut counted = Vec::new();
    for (count, state) in [(done, TaskState::Done), (canceled, TaskState::Canceled)] {
        counted.push(StateCount {
            count,
            milestone: under,
            state,
        });
    }

    RoadmapRead {
        closed: counted,
        done: (open_tasks + 1..=open_tasks + done)
            .rev()
            .map(|number| DoneTask {
                depends_on: vec![1],
                kind: TaskKind::Task,
                milestone: under,
                number,
                repository: None,
                title: format!("Done {number}"),
            })
            .collect(),
        ..read(
            (1..=open_tasks).map(|number| open(number, under)).collect(),
            Vec::new(),
            vec![milestone(under, MilestoneStatus::Open)],
        )
    }
}

#[test]
fn done_work_is_shown_for_at_most_twenty_four_tasks_and_folded_for_more() {
    // Arrange: open and done tasks together, canceled ones not counted
    let cases = [
        (0, 0, 0, true),
        (10, 14, 0, true),
        (10, 14, 30, true),
        (11, 14, 0, false),
        (0, 25, 0, false),
        (25, 0, 0, false),
    ];

    for (open_tasks, done, canceled, shown) in cases {
        // Act
        let roadmap = build(
            read_with_done(open_tasks, done, canceled, 1),
            RoadmapScope::All,
            None,
            RoadmapLimits::ANSWER,
            TIME,
        );

        // Assert
        assert_eq!(
            roadmap.done_shown, shown,
            "{open_tasks} open, {done} done, {canceled} canceled"
        );
        let answered_done = roadmap
            .tasks
            .iter()
            .filter(|task| task.state == RoadmapState::Done)
            .count();
        assert_eq!(
            answered_done,
            if shown {
                usize::try_from(done).unwrap_or_default()
            } else {
                0
            }
        );
        assert_eq!(
            roadmap.states.done, done,
            "the counts hold the done tasks either way"
        );
    }
}

#[test]
fn a_request_decides_done_work_over_the_default() {
    // Arrange
    let cases = [
        (25, Some(DoneWork::Show), true),
        (25, None, false),
        (3, Some(DoneWork::Fold), false),
        (3, None, true),
    ];

    for (done, choice, shown) in cases {
        // Act
        let roadmap = build(
            read_with_done(1, done, 0, 1),
            RoadmapScope::All,
            choice,
            RoadmapLimits::ANSWER,
            TIME,
        );

        // Assert
        assert_eq!(roadmap.done_shown, shown, "{done} done, {choice:?}");
        assert_eq!(roadmap.tasks.len() > 1, shown);
    }
}

#[test]
fn done_tasks_follow_the_open_ones_latest_first_without_a_wave() {
    // Arrange
    let mut read = read_with_done(2, 3, 0, 1);
    read.done[0].depends_on = vec![1, 2];

    // Act
    let roadmap = build(
        read,
        RoadmapScope::Milestone(1),
        None,
        RoadmapLimits::ANSWER,
        TIME,
    );

    // Assert
    let rows: Vec<(u64, RoadmapState, Option<u64>, bool)> = roadmap
        .tasks
        .iter()
        .map(|task| (task.number, task.state, task.wave, task.outside))
        .collect();
    assert_eq!(
        rows,
        [
            (1, RoadmapState::Ready, Some(0), false),
            (2, RoadmapState::Ready, Some(0), false),
            (5, RoadmapState::Done, None, false),
            (4, RoadmapState::Done, None, false),
            (3, RoadmapState::Done, None, false),
        ]
    );
    let done = &roadmap.tasks[2];
    assert_eq!(done.depends_on, [1, 2]);
    assert_eq!(done.title, "Done 5");
    assert_eq!(
        (done.holds_up, &done.holder, &done.blocked, &done.link),
        (0, &None, &None, &None)
    );
    assert_eq!(
        (
            done.waits_on.as_slice(),
            done.broken.as_slice(),
            done.implied.as_slice()
        ),
        (&[][..], &[][..], &[][..])
    );
    assert_eq!(roadmap.more_tasks, 0);
}

#[test]
fn done_tasks_take_only_what_the_open_ones_leave_of_the_cut() {
    // Arrange
    let limits = RoadmapLimits {
        tasks: 4,
        ..RoadmapLimits::ANSWER
    };
    let answer = |open_tasks: u64| {
        build(
            read_with_done(open_tasks, 5, 0, 1),
            RoadmapScope::All,
            Some(DoneWork::Show),
            limits,
            TIME,
        )
    };

    // Act
    let one_left = answer(3);
    let none_left = answer(4);
    let over = answer(6);

    // Assert
    let numbers =
        |roadmap: &Roadmap| -> Vec<u64> { roadmap.tasks.iter().map(|task| task.number).collect() };
    assert_eq!(numbers(&one_left), [1, 2, 3, 8]);
    assert_eq!(numbers(&none_left), [1, 2, 3, 4]);
    assert_eq!(numbers(&over), [1, 2, 3, 4]);
    assert_eq!(over.more_tasks, 2);
    assert!(none_left.done_shown, "it was shown, though none fits");
}

#[test]
fn done_work_counts_only_the_scopes_tasks_and_is_never_shown_under_overflow() {
    // Arrange: 20 tasks under M1, and 10 under M2, whose done ones are 6
    let mut read = read_with_done(10, 10, 0, 1);
    read.closed.push(StateCount {
        count: 6,
        milestone: 2,
        state: TaskState::Done,
    });
    let OpenRead::Tasks(open_tasks) = &mut read.open else {
        return;
    };
    open_tasks.extend((11..=14).map(|number| open(number, 2)));
    let overflowing = RoadmapRead {
        open: OpenRead::Counted(Vec::new()),
        ..read.clone()
    };

    // Act
    let first = build(
        read.clone(),
        RoadmapScope::Milestone(1),
        None,
        RoadmapLimits::ANSWER,
        TIME,
    );
    let second = build(
        read.clone(),
        RoadmapScope::Milestone(2),
        None,
        RoadmapLimits::ANSWER,
        TIME,
    );
    let whole = build(read, RoadmapScope::All, None, RoadmapLimits::ANSWER, TIME);
    let counted = build(
        overflowing,
        RoadmapScope::All,
        Some(DoneWork::Show),
        RoadmapLimits::ANSWER,
        TIME,
    );

    // Assert
    assert!(first.done_shown, "10 open and 10 done in M1 are 20");
    assert!(second.done_shown, "4 open and 6 done in M2 are 10");
    assert!(!whole.done_shown, "30 together");
    assert!(!counted.done_shown, "an overflow answers no task");
    assert_eq!(counted.tasks, Vec::new());
}

#[test]
fn a_bug_keeps_its_kind_on_a_roadmap_open_or_done() {
    // Arrange
    let mut read = read_with_done(2, 2, 0, 1);
    if let OpenRead::Tasks(open_tasks) = &mut read.open {
        open_tasks[1].kind = TaskKind::Bug;
    }
    read.done[0].kind = TaskKind::Bug;

    // Act
    let roadmap = build(read, RoadmapScope::All, None, RoadmapLimits::ANSWER, TIME);

    // Assert
    let kinds: Vec<(u64, TaskKind)> = roadmap
        .tasks
        .iter()
        .map(|task| (task.number, task.kind))
        .collect();
    assert_eq!(
        kinds,
        [
            (1, TaskKind::Task),
            (2, TaskKind::Bug),
            (4, TaskKind::Bug),
            (3, TaskKind::Task)
        ]
    );
}

#[test]
fn a_task_keeps_its_repository_on_a_roadmap_open_or_done() {
    // Arrange
    let mut read = read_with_done(2, 2, 0, 1);
    if let OpenRead::Tasks(open_tasks) = &mut read.open {
        open_tasks[1].repository = Some("acme/app".to_owned());
    }
    read.done[0].repository = Some("acme/docs".to_owned());

    // Act
    let roadmap = build(read, RoadmapScope::All, None, RoadmapLimits::ANSWER, TIME);

    // Assert
    let repositories: Vec<(u64, Option<&str>)> = roadmap
        .tasks
        .iter()
        .map(|task| (task.number, task.repository.as_deref()))
        .collect();
    assert_eq!(
        repositories,
        [
            (1, None),
            (2, Some("acme/app")),
            (4, Some("acme/docs")),
            (3, None)
        ]
    );
}

#[test]
fn a_choice_of_done_work_is_show_or_fold() {
    // Assert
    assert_eq!(DoneWork::parse("show"), Some(DoneWork::Show));
    assert_eq!(DoneWork::parse("fold"), Some(DoneWork::Fold));
    for other in ["", "Show", "maybe", "show "] {
        assert_eq!(DoneWork::parse(other), None, "{other:?}");
    }
}

#[test]
fn too_many_open_tasks_answer_their_counts_only() {
    // Arrange
    let limits = RoadmapLimits::ANSWER;
    let counted = RoadmapRead {
        closed: vec![StateCount {
            count: 3,
            milestone: 1,
            state: TaskState::Done,
        }],
        dependencies: Vec::new(),
        done: Vec::new(),
        milestones: vec![
            milestone(1, MilestoneStatus::Open),
            milestone(2, MilestoneStatus::Open),
        ],
        open: OpenRead::Counted(vec![
            StateCount {
                count: 1_990,
                milestone: 1,
                state: TaskState::Unclaimed,
            },
            StateCount {
                count: 11,
                milestone: 2,
                state: TaskState::InProgress,
            },
        ]),
        project: project(),
    };

    // Act
    let roadmap = build(counted, RoadmapScope::Milestone(1), None, limits, TIME);

    // Assert
    assert!(!limits.overflows(2_000));
    assert!(limits.overflows(2_001));
    assert!(roadmap.overflow);
    assert_eq!((roadmap.chain.len(), roadmap.chain_length), (0, 0));
    assert!(!roadmap.chain_passes_checkpoint);
    assert_eq!(roadmap.checkpoints, 0);
    assert_eq!(roadmap.counts, None);
    assert_eq!(roadmap.tasks, Vec::new());
    assert_eq!(roadmap.parallel, None, "the figures need the dependencies");
    assert_eq!(roadmap.waves, 0);
    assert_eq!(roadmap.more_tasks, 1_990);
    assert_eq!(roadmap.states.unclaimed, 1_990);
    assert_eq!(roadmap.states.done, 3);
    let lanes: Vec<(u64, Option<RoadmapCounts>, u64, usize)> = roadmap
        .lanes
        .iter()
        .map(|lane| {
            (
                lane.milestone,
                lane.counts,
                lane.states.total(),
                lane.waves.len(),
            )
        })
        .collect();
    assert_eq!(lanes, [(1, None, 1_993, 0), (2, None, 11, 0)]);
}

#[test]
fn at_most_a_hundred_milestone_lanes_are_answered_open_ones_first() {
    // Arrange
    let mut milestones: Vec<LaneMilestone> = (1..=101)
        .map(|number| milestone(number, MilestoneStatus::Open))
        .collect();
    milestones.insert(0, milestone(200, MilestoneStatus::Done));
    milestones.push(milestone(300, MilestoneStatus::Open));
    let mut tasks: Vec<OpenTask> = (1..=101).map(|number| open(number, number)).collect();
    tasks.push(open(102, 200));
    tasks.push(open(103, 1));

    // Act
    let roadmap = answer(read(tasks, Vec::new(), milestones), RoadmapScope::All);

    // Assert
    let lanes: Vec<u64> = roadmap.lanes.iter().map(|lane| lane.milestone).collect();
    let expected: Vec<u64> = (1..=100).collect();
    assert_eq!(lanes, expected);
    assert_eq!(roadmap.more_lanes, 2, "#101 and the done milestone");
    assert_eq!(roadmap.lanes[0].status, MilestoneStatus::Open, "open first");
}

#[test]
fn open_lanes_are_ordered_by_position_and_closed_ones_by_number() {
    // Arrange
    let positioned = |number, status, position| LaneMilestone {
        position,
        ..milestone(number, status)
    };
    let milestones = vec![
        positioned(1, MilestoneStatus::Open, 6),
        positioned(2, MilestoneStatus::Done, 1),
        positioned(3, MilestoneStatus::Open, 4),
        positioned(4, MilestoneStatus::Open, 2),
        positioned(5, MilestoneStatus::Canceled, 5),
        positioned(6, MilestoneStatus::Open, 3),
    ];
    let tasks: Vec<OpenTask> = (1..=6).map(|number| open(number, number)).collect();

    // Act
    let roadmap = answer(read(tasks, Vec::new(), milestones), RoadmapScope::All);

    // Assert
    let lanes: Vec<(u64, u64)> = roadmap
        .lanes
        .iter()
        .map(|lane| (lane.milestone, lane.position))
        .collect();
    assert_eq!(lanes, [(4, 2), (6, 3), (3, 4), (1, 6), (2, 1), (5, 5)]);
}

#[test]
fn open_lanes_come_after_the_open_milestones_they_depend_on() {
    // Arrange: M1 (pos 1) depends on M3 (pos 4), so M3 takes M1's effective
    // position and comes first; M2 (pos 3) depends on the done M4.
    let lane = |number, status, position, depends_on: &[u64]| LaneMilestone {
        depends_on: depends_on.to_vec(),
        position,
        ..milestone(number, status)
    };
    let milestones = vec![
        lane(1, MilestoneStatus::Open, 1, &[3]),
        lane(2, MilestoneStatus::Open, 3, &[4]),
        lane(3, MilestoneStatus::Open, 4, &[]),
        lane(4, MilestoneStatus::Done, 2, &[]),
    ];
    let tasks: Vec<OpenTask> = (1..=4).map(|number| open(number, number)).collect();

    // Act
    let roadmap = answer(read(tasks, Vec::new(), milestones), RoadmapScope::All);

    // Assert
    let lanes: Vec<(u64, Vec<u64>)> = roadmap
        .lanes
        .iter()
        .map(|lane| (lane.milestone, lane.depends_on.clone()))
        .collect();
    assert_eq!(
        lanes,
        [(3, vec![]), (1, vec![3]), (2, vec![4]), (4, vec![])]
    );
}

#[test]
fn a_task_waits_on_the_open_milestones_its_milestone_depends_on() {
    // Arrange: M2 depends on the open M1 and the canceled M3; M4 depends
    // on the done M5.
    let lane = |number, status, depends_on: &[u64]| LaneMilestone {
        depends_on: depends_on.to_vec(),
        ..milestone(number, status)
    };
    let milestones = vec![
        lane(1, MilestoneStatus::Open, &[]),
        lane(2, MilestoneStatus::Open, &[1, 3]),
        lane(3, MilestoneStatus::Canceled, &[]),
        lane(4, MilestoneStatus::Open, &[5]),
        lane(5, MilestoneStatus::Done, &[]),
    ];
    let tasks = vec![
        open(1, 1),
        open(2, 2),
        held(3, 2, TIME.read_at_ms),
        open(4, 4),
    ];

    // Act
    let roadmap = answer(read(tasks, Vec::new(), milestones), RoadmapScope::All);

    // Assert
    let states: Vec<(u64, RoadmapState, Vec<u64>, Option<u64>)> = roadmap
        .tasks
        .iter()
        .map(|task| {
            (
                task.number,
                task.state,
                task.waits_on_milestones.clone(),
                task.wave,
            )
        })
        .collect();
    assert_eq!(
        states,
        [
            (1, RoadmapState::Ready, vec![], Some(0)),
            (2, RoadmapState::Waiting, vec![1], Some(0)),
            (3, RoadmapState::InProgress, vec![1], Some(0)),
            (4, RoadmapState::Ready, vec![], Some(0)),
        ],
        "a milestone wait counts for no wave, and a canceled or done milestone holds nothing back"
    );
}

#[test]
fn a_dependency_that_runs_against_the_milestones_is_flagged() {
    // Arrange: M2 depends on M1; #1 of M1 depends on #2 of M2, against
    // them, and on #3 of M1 and the done #4 of M2; #5 of M2 depends on #6
    // of M1, along them.
    let milestones = vec![
        milestone(1, MilestoneStatus::Open),
        LaneMilestone {
            depends_on: vec![1],
            ..milestone(2, MilestoneStatus::Open)
        },
    ];
    let tasks = vec![open(1, 1), open(2, 2), open(3, 1), open(5, 2), open(6, 1)];
    let dependencies = vec![
        dependency(1, 2, Status::Open),
        dependency(1, 3, Status::Open),
        dependency(1, 4, Status::Done),
        dependency(5, 6, Status::Open),
    ];

    // Act
    let roadmap = answer(read(tasks, dependencies, milestones), RoadmapScope::All);

    // Assert
    let against: Vec<(u64, Vec<u64>)> = roadmap
        .tasks
        .iter()
        .map(|task| (task.number, task.against.clone()))
        .collect();
    assert_eq!(
        against,
        [
            (2, vec![]),
            (3, vec![]),
            (6, vec![]),
            (1, vec![2]),
            (5, vec![]),
        ]
    );
}

/// Returns the fixture of a sample project: its tasks, with the wave and the
/// holds-up count each should have, and its longest chain.
fn fixture() -> Result<Value, serde_json::Error> {
    serde_json::from_str(include_str!("fixtures/sample_project.json"))
}

/// Returns the state the fixture names for `task`.
fn state_of(task: &Value) -> String {
    task["state"].as_str().unwrap_or_default().to_owned()
}

/// Returns the read of the fixture's `tasks` as a store would make it.
fn sample_read(tasks: &[Value]) -> RoadmapRead {
    let done: BTreeSet<u64> = tasks
        .iter()
        .filter(|task| state_of(task) == "done")
        .filter_map(|task| task["number"].as_u64())
        .collect();
    let mut open_tasks = Vec::new();
    let mut dependencies = Vec::new();
    let mut closed = Vec::new();
    for task in tasks {
        let number = task["number"].as_u64().unwrap_or_default();
        let milestone = task["milestone"].as_u64().unwrap_or_default();
        match state_of(task).as_str() {
            "done" => closed.push(StateCount {
                count: 1,
                milestone,
                state: TaskState::Done,
            }),
            "working" => open_tasks.push(held(number, milestone, TIME.read_at_ms)),
            "stale" => open_tasks.push(held(number, milestone, 0)),
            "blocked" => open_tasks.push(OpenTask {
                blocked: Some(Blocked {
                    reason: "the owner's decision".to_owned(),
                    since_ms: 1,
                    waits_on: Wait::Outside,
                    check_at_ms: None,
                }),
                ..open(number, milestone)
            }),
            _ => open_tasks.push(open(number, milestone)),
        }
        for target in task["depends_on"].as_array().into_iter().flatten() {
            let target = target.as_u64().unwrap_or_default();
            let status = if done.contains(&target) {
                Status::Done
            } else {
                Status::Open
            };
            if !done.contains(&number) {
                dependencies.push(dependency(number, target, status));
            }
        }
    }
    let milestones = (1..=3)
        .map(|number| milestone(number, MilestoneStatus::Open))
        .collect();
    let mut sample = read(open_tasks, dependencies, milestones);
    sample.closed = closed;

    sample
}

#[test]
fn the_sample_project_takes_seven_waves_with_its_lanes_counted() -> TestResult {
    // Arrange
    let fixture = fixture()?;
    let tasks = fixture["tasks"].as_array().cloned().unwrap_or_default();

    // Act
    let roadmap = answer(sample_read(&tasks), RoadmapScope::All);

    // Assert
    assert_eq!(roadmap.waves, 7);
    let by_number: BTreeMap<u64, (Option<u64>, &str)> = roadmap
        .tasks
        .iter()
        .map(|task| {
            let name = match task.state {
                RoadmapState::InProgress => "working",
                other => other.as_str(),
            };

            (task.number, (task.wave, name))
        })
        .collect();
    for task in tasks.iter().filter(|task| state_of(task) != "done") {
        let number = task["number"].as_u64().unwrap_or_default();
        let expected = (task["wave"].as_u64(), state_of(task));
        let derived = by_number
            .get(&number)
            .map(|(wave, state)| (*wave, (*state).to_owned()));
        assert_eq!(derived, Some(expected), "#{number}");
    }
    let lanes: Vec<(u64, Option<RoadmapCounts>)> = roadmap
        .lanes
        .iter()
        .map(|lane| (lane.milestone, lane.counts))
        .collect();
    let counts = |blocked, done, in_progress, ready, stale, waiting| {
        Some(RoadmapCounts {
            blocked,
            canceled: 0,
            done,
            in_progress,
            ready,
            stale,
            waiting,
        })
    };
    assert_eq!(
        lanes,
        [
            (1, counts(1, 2, 1, 1, 1, 5)),
            (2, counts(0, 0, 1, 1, 0, 1)),
            (3, counts(0, 0, 0, 0, 0, 2)),
        ]
    );

    Ok(())
}

#[test]
fn the_sample_project_names_its_chain_and_what_each_task_holds_up() -> TestResult {
    // Arrange
    let fixture = fixture()?;
    let tasks = fixture["tasks"].as_array().cloned().unwrap_or_default();
    let chain: Vec<u64> = fixture["chain"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_u64)
        .collect();

    // Act
    let roadmap = answer(sample_read(&tasks), RoadmapScope::All);

    // Assert
    assert_eq!(steps(&roadmap), chain);
    assert_eq!(chain, [3, 6, 8, 10, 11, 15, 16]);
    assert_eq!(roadmap.chain_length, 7);
    let waves: Vec<u64> = roadmap.chain.iter().map(|step| step.wave).collect();
    assert_eq!(waves, (0..7).collect::<Vec<u64>>(), "step i is in wave i");
    let held_up: BTreeMap<u64, u64> = roadmap
        .tasks
        .iter()
        .map(|task| (task.number, task.holds_up))
        .collect();
    for task in tasks.iter().filter(|task| state_of(task) != "done") {
        let number = task["number"].as_u64().unwrap_or_default();
        assert_eq!(
            held_up.get(&number).copied(),
            task["holds_up"].as_u64(),
            "#{number}"
        );
    }

    Ok(())
}

/// Returns the numbers of the steps of the chain `roadmap` answers.
fn steps(roadmap: &Roadmap) -> Vec<u64> {
    roadmap.chain.iter().map(|step| step.number).collect()
}

/// Returns a read of `tasks`, each a number, a milestone, and the open tasks
/// it depends on, unclaimed, under open milestones 1 and 2.
fn chained(tasks: &[(u64, u64, &[u64])]) -> RoadmapRead {
    let open = tasks
        .iter()
        .map(|(number, milestone, _)| open(*number, *milestone))
        .collect();
    let dependencies = tasks
        .iter()
        .flat_map(|(number, _, depends_on)| {
            depends_on
                .iter()
                .map(|target| dependency(*number, *target, Status::Open))
        })
        .collect();
    let milestones = (1..=2)
        .map(|number| milestone(number, MilestoneStatus::Open))
        .collect();

    read(open, dependencies, milestones)
}

#[test]
fn the_worked_example_names_its_chain_and_what_each_task_holds_up() {
    // Arrange
    let mut example = chained(&[
        (1, 1, &[]),
        (2, 1, &[1]),
        (3, 1, &[2]),
        (4, 1, &[3, 1, 6]),
        (5, 1, &[]),
        (6, 1, &[5]),
        (7, 1, &[4, 8]),
        (8, 1, &[]),
    ]);
    if let OpenRead::Tasks(open) = &mut example.open {
        open[0] = held(1, 1, TIME.read_at_ms);
        open[7].blocked = Some(Blocked {
            reason: "the owner's decision".to_owned(),
            since_ms: 1,
            waits_on: Wait::Outside,
            check_at_ms: None,
        });
    }

    // Act
    let roadmap = answer(example, RoadmapScope::All);

    // Assert
    assert_eq!(steps(&roadmap), [1, 2, 3, 4, 7]);
    assert_eq!(roadmap.chain_length, 5);
    assert_eq!(
        roadmap.chain.first(),
        Some(&ChainStep {
            kind: TaskKind::Task,
            milestone: 1,
            number: 1,
            state: RoadmapState::InProgress,
            wave: 0,
        })
    );
    let held_up: Vec<(u64, u64)> = roadmap
        .tasks
        .iter()
        .map(|task| (task.number, task.holds_up))
        .collect::<BTreeMap<u64, u64>>()
        .into_iter()
        .collect();
    assert_eq!(
        held_up,
        [
            (1, 4),
            (2, 3),
            (3, 2),
            (4, 1),
            (5, 3),
            (6, 2),
            (7, 0),
            (8, 1)
        ]
    );
}

#[test]
fn ties_take_the_lowest_number_and_a_diamond_counts_its_shared_task_once() {
    // Arrange: #5 waits on #2 and #3, which both wait on #1; #5 and #6 are
    // the last wave's, and #6 waits on #3 only.
    let diamond = chained(&[
        (1, 1, &[]),
        (2, 1, &[1]),
        (3, 1, &[1]),
        (5, 1, &[3, 2]),
        (6, 1, &[3]),
    ]);

    // Act
    let roadmap = answer(diamond, RoadmapScope::All);

    // Assert
    assert_eq!(steps(&roadmap), [1, 2, 5]);
    let held_up: BTreeMap<u64, u64> = roadmap
        .tasks
        .iter()
        .map(|task| (task.number, task.holds_up))
        .collect();
    assert_eq!(held_up.get(&1), Some(&4), "#5 is counted once");
    assert_eq!(held_up.get(&3), Some(&2));
}

#[test]
fn under_a_scope_the_chain_ends_in_it_and_holds_up_counts_the_project() {
    // Arrange: M1's #1 and #2 hold up M2's #3, which holds up M1's #4.
    let across = || {
        chained(&[
            (1, 1, &[]),
            (2, 1, &[1]),
            (3, 2, &[2]),
            (4, 1, &[3]),
            (5, 2, &[]),
        ])
    };

    // Act
    let all = answer(across(), RoadmapScope::All);
    let second = answer(across(), RoadmapScope::Milestone(2));

    // Assert
    assert_eq!(steps(&all), [1, 2, 3, 4]);
    let milestones: Vec<u64> = all.chain.iter().map(|step| step.milestone).collect();
    assert_eq!(milestones, [1, 1, 2, 1]);
    assert_eq!(
        (steps(&second), second.chain_length),
        (vec![1, 2, 3], 3),
        "it ends in M2 and starts outside it"
    );
    let held_up: Vec<(u64, u64)> = second
        .tasks
        .iter()
        .map(|task| (task.number, task.holds_up))
        .collect();
    assert_eq!(
        held_up,
        [(5, 0), (2, 2), (3, 1)],
        "M2's #3 holds up M1's #4"
    );
}

#[test]
fn a_chain_of_more_than_fifty_steps_answers_its_first_forty_nine_and_its_last() {
    // Arrange
    let line = |length: u64| {
        let depends_on: Vec<Vec<u64>> = (1..=length)
            .map(|number| (1..number).last().into_iter().collect())
            .collect();
        let tasks: Vec<(u64, u64, &[u64])> = (1..=length)
            .zip(&depends_on)
            .map(|(number, depends_on)| (number, 1, depends_on.as_slice()))
            .collect();

        chained(&tasks)
    };

    // Act
    let fifty = answer(line(50), RoadmapScope::All);
    let fifty_one = answer(line(51), RoadmapScope::All);

    // Assert
    assert_eq!(steps(&fifty), (1..=50).collect::<Vec<u64>>());
    assert_eq!(fifty.chain_length, 50);
    let mut expected: Vec<u64> = (1..=49).collect();
    expected.push(51);
    assert_eq!(steps(&fifty_one), expected);
    assert_eq!(fifty_one.chain_length, 51);
    assert_eq!(fifty_one.chain.last().map(|step| step.wave), Some(50));
}

#[test]
fn a_walk_stops_at_what_a_cycle_left_over_whose_edges_count_for_nothing() {
    // Arrange: #1 and #2 depend on each other, and #3 on nothing.
    let cycle = chained(&[(1, 1, &[2]), (2, 1, &[1]), (3, 1, &[])]);

    // Act
    let roadmap = answer(cycle, RoadmapScope::All);

    // Assert
    assert_eq!(steps(&roadmap), [1]);
    assert_eq!(roadmap.chain_length, 2);
    let held_up: Vec<u64> = roadmap.tasks.iter().map(|task| task.holds_up).collect();
    assert_eq!(held_up, [0, 0, 0]);
}

#[test]
fn a_roadmap_counts_its_open_checkpoints_and_says_when_its_chain_passes_one() {
    // Arrange: #1 <- #2 <- #3 under milestone 1, with #2 a checkpoint, and
    // #4, a checkpoint under milestone 2 that waits on nothing.
    let mut example = chained(&[(1, 1, &[]), (2, 1, &[1]), (3, 1, &[2]), (4, 2, &[])]);
    let mut off_chain = example.clone();
    if let (OpenRead::Tasks(open), OpenRead::Tasks(off)) = (&mut example.open, &mut off_chain.open)
    {
        open[1].kind = TaskKind::Checkpoint;
        open[3].kind = TaskKind::Checkpoint;
        off[3].kind = TaskKind::Checkpoint;
    }

    // Act
    let all = answer(example.clone(), RoadmapScope::All);
    let second = answer(example, RoadmapScope::Milestone(2));
    let planned = answer(off_chain, RoadmapScope::All);

    // Assert
    assert_eq!(all.checkpoints, 2);
    assert!(all.chain_passes_checkpoint);
    let kinds: Vec<(u64, TaskKind)> = all
        .chain
        .iter()
        .map(|step| (step.number, step.kind))
        .collect();
    assert_eq!(
        kinds,
        [
            (1, TaskKind::Task),
            (2, TaskKind::Checkpoint),
            (3, TaskKind::Task)
        ]
    );
    assert_eq!(second.checkpoints, 1);
    assert!(second.chain_passes_checkpoint);
    assert_eq!(steps(&second), [4]);
    assert_eq!(planned.checkpoints, 1);
    assert!(!planned.chain_passes_checkpoint);
}

#[test]
fn a_checkpoint_the_answered_chain_leaves_out_still_counts() {
    // Arrange: a line of 60 tasks whose 55th is a checkpoint.
    let depends_on: Vec<Vec<u64>> = (1..=60_u64)
        .map(|number| (1..number).last().into_iter().collect())
        .collect();
    let tasks: Vec<(u64, u64, &[u64])> = (1..=60)
        .zip(&depends_on)
        .map(|(number, depends_on)| (number, 1, depends_on.as_slice()))
        .collect();
    let mut line = chained(&tasks);
    if let OpenRead::Tasks(open) = &mut line.open {
        open[54].kind = TaskKind::Checkpoint;
    }

    // Act
    let roadmap = answer(line, RoadmapScope::All);

    // Assert
    assert!(roadmap.chain.iter().all(|step| step.kind == TaskKind::Task));
    assert!(roadmap.chain_passes_checkpoint);
    assert_eq!(roadmap.checkpoints, 1);
}

#[test]
fn a_milestone_counts_only_its_own_checkpoints_though_its_chain_passes_another() {
    // Arrange: checkpoint #1 under milestone 2 starts the chain #1, #2, #3
    // that ends under milestone 1.
    let mut read = chained(&[(1, 2, &[]), (2, 1, &[1]), (3, 1, &[2])]);
    if let OpenRead::Tasks(open) = &mut read.open {
        open[0].kind = TaskKind::Checkpoint;
    }

    // Act
    let first = answer(read, RoadmapScope::Milestone(1));

    // Assert
    assert_eq!(steps(&first), [1, 2, 3]);
    assert_eq!(first.checkpoints, 0);
    assert!(first.chain_passes_checkpoint);
}

#[test]
fn a_done_checkpoint_keeps_its_kind_and_is_not_ahead() {
    // Arrange: one open task and a done checkpoint, shown.
    let mut read = read_with_done(1, 1, 0, 1);
    read.done[0].kind = TaskKind::Checkpoint;

    // Act
    let roadmap = build(
        read,
        RoadmapScope::Milestone(1),
        Some(DoneWork::Show),
        RoadmapLimits::ANSWER,
        TIME,
    );

    // Assert
    let done: Vec<(u64, TaskKind)> = roadmap
        .tasks
        .iter()
        .filter(|task| task.state == RoadmapState::Done)
        .map(|task| (task.number, task.kind))
        .collect();
    assert_eq!(done, [(2, TaskKind::Checkpoint)]);
    assert_eq!(roadmap.checkpoints, 0);
    assert!(!roadmap.chain_passes_checkpoint);
}

/// Returns each answered task's number with its implied dependencies, for
/// the tasks that have one.
fn implied_of(roadmap: &Roadmap) -> Vec<(u64, Vec<u64>)> {
    roadmap
        .tasks
        .iter()
        .filter(|task| !task.implied.is_empty())
        .map(|task| (task.number, task.implied.clone()))
        .collect()
}

#[test]
fn a_diamond_implies_the_direct_edge_to_its_shared_task() {
    // Arrange: #4 depends on #2 and #3, which both depend on #1, and on #1
    // directly; #2 also depends on #3.
    let diamond = chained(&[
        (1, 1, &[]),
        (2, 1, &[1, 3]),
        (3, 1, &[1]),
        (4, 2, &[1, 2, 3]),
    ]);

    // Act
    let roadmap = answer(diamond, RoadmapScope::All);

    // Assert
    assert_eq!(implied_of(&roadmap), [(2, vec![1]), (4, vec![1, 3])]);
}

#[test]
fn a_long_detour_implies_the_direct_edge_across_words_of_the_bitset() {
    // Arrange: #1 to #70 each depend on the one before, and #70 also on #1
    // and #65, which it reaches through #69.
    let mut tasks: Vec<(u64, u64, Vec<u64>)> = (1..=70)
        .map(|number| (number, 1, (1..number).rev().take(1).collect()))
        .collect();
    tasks[69].2.extend([1, 65]);
    let tasks: Vec<(u64, u64, &[u64])> = tasks
        .iter()
        .map(|(number, milestone, depends_on)| (*number, *milestone, depends_on.as_slice()))
        .collect();

    // Act
    let roadmap = answer(chained(&tasks), RoadmapScope::All);

    // Assert
    assert_eq!(implied_of(&roadmap), [(70, vec![1, 65])]);
    assert_eq!(roadmap.chain_length, 70);
}

#[test]
fn a_path_through_a_done_task_implies_nothing() {
    // Arrange: #3 depends on #1, open, and on #2, done, whatever #2 once
    // depended on.
    let through_done = read(
        vec![open(1, 1), open(3, 1)],
        vec![
            dependency(3, 1, Status::Open),
            dependency(3, 2, Status::Done),
        ],
        vec![milestone(1, MilestoneStatus::Open)],
    );

    // Act
    let roadmap = answer(through_done, RoadmapScope::All);

    // Assert
    assert_eq!(implied_of(&roadmap), []);
    assert_eq!(roadmap.tasks[1].waits_on, [1]);
}

#[test]
fn a_milestone_roadmap_implies_through_a_task_outside_it() {
    // Arrange: #4 of M2 depends on #1 and #3 of M1; #3 reaches #1 through #2,
    // also of M1, on which nothing of M2 depends.
    let across = chained(&[(1, 1, &[]), (2, 1, &[1]), (3, 1, &[2]), (4, 2, &[1, 3])]);

    // Act
    let roadmap = answer(across, RoadmapScope::Milestone(2));

    // Assert
    assert_eq!(implied_of(&roadmap), [(4, vec![1])]);
    assert_eq!(
        answered(&roadmap),
        [(1, Some(0), true), (3, Some(2), true), (4, Some(3), false)],
        "#2 is not on it"
    );
}

#[test]
fn implied_ends_on_a_cycle_whose_edges_count_for_nothing() {
    // Arrange: #1 and #2 depend on each other and both on #3; #4 depends on
    // #1 and #3, so it waits on the cycle and its path to #3 through #1
    // implies nothing; #6 depends on #3 and #5, which depends on #3.
    let open: BTreeSet<u64> = (1..=6).collect();
    let edges = [
        Edge {
            depends_on: 2,
            task: 1,
        },
        Edge {
            depends_on: 1,
            task: 2,
        },
        Edge {
            depends_on: 3,
            task: 1,
        },
        Edge {
            depends_on: 3,
            task: 2,
        },
        Edge {
            depends_on: 1,
            task: 4,
        },
        Edge {
            depends_on: 3,
            task: 4,
        },
        Edge {
            depends_on: 3,
            task: 5,
        },
        Edge {
            depends_on: 3,
            task: 6,
        },
        Edge {
            depends_on: 5,
            task: 6,
        },
        Edge {
            depends_on: 9,
            task: 6,
        },
    ];
    let waves = waves(&open, &edges);

    // Act
    let implied = implied(&open, &edges, &waves);

    // Assert
    assert_eq!(implied, BTreeMap::from([(6, vec![3])]));
}

/// Returns the figures of how much of `read` can run at once, for `scope`.
fn parallel_of(read: RoadmapRead, scope: RoadmapScope) -> Result<Parallel, &'static str> {
    answer(read, scope)
        .parallel
        .ok_or("a roadmap without overflow answers its figures")
}

/// Returns `(wave, tasks)` of each wave width of `parallel`.
fn widths(parallel: &Parallel) -> Vec<(u64, u64)> {
    parallel
        .wave_widths
        .iter()
        .map(|width| (width.wave, width.tasks))
        .collect()
}

/// Returns `(number, holds_up)` of each task `parallel` names as waited on.
fn waited_on(parallel: &Parallel) -> Vec<(u64, u64)> {
    parallel
        .most_waited_on
        .iter()
        .map(|waited| (waited.number, waited.holds_up))
        .collect()
}

/// Returns `(task, depends_on, length_without)` of each dependency that
/// sets the chain of `parallel`.
fn setting(parallel: &Parallel) -> Vec<(u64, u64, u64)> {
    parallel
        .sets_chain
        .iter()
        .map(|dependency| {
            (
                dependency.task,
                dependency.depends_on,
                dependency.length_without,
            )
        })
        .collect()
}

#[test]
fn a_chain_runs_one_task_at_a_time_and_each_of_its_dependencies_sets_it() -> TestResult {
    // Arrange: #1 <- #2 <- #3.
    let line = chained(&[(1, 1, &[]), (2, 1, &[1]), (3, 1, &[2])]);

    // Act
    let parallel = parallel_of(line, RoadmapScope::All)?;

    // Assert
    assert_eq!(
        parallel,
        Parallel {
            chain_length: 3,
            chain_ties: false,
            most_waited_on: vec![
                WaitedOn {
                    holds_up: 2,
                    number: 1
                },
                WaitedOn {
                    holds_up: 1,
                    number: 2
                },
            ],
            open: 3,
            ready: 1,
            sets_chain: vec![
                ChainDependency {
                    depends_on: 1,
                    length_without: 2,
                    task: 2
                },
                ChainDependency {
                    depends_on: 2,
                    length_without: 2,
                    task: 3
                },
            ],
            wave_widths: vec![
                WaveWidth { tasks: 1, wave: 0 },
                WaveWidth { tasks: 1, wave: 1 },
                WaveWidth { tasks: 1, wave: 2 },
            ],
            widest_wave: Some(WaveWidth { tasks: 1, wave: 0 }),
        }
    );

    Ok(())
}

#[test]
fn a_fan_out_holds_its_dependents_in_one_wave_and_its_chain_is_tied() -> TestResult {
    // Arrange: #2, #3, and #4 each wait on #1.
    let fan = chained(&[(1, 1, &[]), (2, 1, &[1]), (3, 1, &[1]), (4, 1, &[1])]);

    // Act
    let parallel = parallel_of(fan, RoadmapScope::All)?;

    // Assert
    assert_eq!(widths(&parallel), [(0, 1), (1, 3)]);
    assert_eq!(parallel.widest_wave, Some(WaveWidth { tasks: 3, wave: 1 }));
    assert_eq!(waited_on(&parallel), [(1, 3)]);
    assert_eq!(parallel.chain_length, 2);
    assert_eq!(setting(&parallel), [], "#3 and #4 keep the chain");
    assert!(parallel.chain_ties);

    Ok(())
}

#[test]
fn a_diamond_is_tied_and_names_at_most_three_tasks_waited_on() -> TestResult {
    // Arrange: #4 waits on #2 and #3, which both wait on #1.
    let diamond = chained(&[(1, 1, &[]), (2, 1, &[1]), (3, 1, &[1]), (4, 1, &[2, 3])]);

    // Act
    let parallel = parallel_of(diamond, RoadmapScope::All)?;

    // Assert
    assert_eq!(widths(&parallel), [(0, 1), (1, 2), (2, 1)]);
    assert_eq!(parallel.widest_wave, Some(WaveWidth { tasks: 2, wave: 1 }));
    assert_eq!(waited_on(&parallel), [(1, 3), (2, 1), (3, 1)]);
    assert_eq!(parallel.chain_length, 3);
    assert_eq!(setting(&parallel), [], "the other side keeps the chain");
    assert!(parallel.chain_ties);

    Ok(())
}

#[test]
fn two_equally_long_chains_tie_and_the_earliest_wave_is_the_widest() -> TestResult {
    // Arrange: #1 <- #2 and #3 <- #4.
    let pair = chained(&[(1, 1, &[]), (2, 1, &[1]), (3, 1, &[]), (4, 1, &[3])]);

    // Act
    let parallel = parallel_of(pair, RoadmapScope::All)?;

    // Assert
    assert_eq!(widths(&parallel), [(0, 2), (1, 2)]);
    assert_eq!(parallel.widest_wave, Some(WaveWidth { tasks: 2, wave: 0 }));
    assert_eq!((parallel.open, parallel.ready), (4, 2));
    assert_eq!(setting(&parallel), []);
    assert!(parallel.chain_ties);

    Ok(())
}

#[test]
fn one_bottleneck_dependency_sets_the_chain_alone() -> TestResult {
    // Arrange: #3 and #4 wait on #2, which waits on #1; #6 waits on #5.
    let bottleneck = chained(&[
        (1, 1, &[]),
        (2, 1, &[1]),
        (3, 1, &[2]),
        (4, 1, &[2]),
        (5, 1, &[]),
        (6, 1, &[5]),
    ]);

    // Act
    let parallel = parallel_of(bottleneck, RoadmapScope::All)?;

    // Assert
    assert_eq!(parallel.chain_length, 3);
    assert_eq!(setting(&parallel), [(2, 1, 2)], "#4 keeps #3's step");
    assert!(!parallel.chain_ties);
    assert_eq!(waited_on(&parallel), [(1, 3), (2, 2), (5, 1)]);
    assert_eq!(widths(&parallel), [(0, 2), (1, 2), (2, 2)]);

    Ok(())
}

#[test]
fn the_figures_end_on_a_cycle_left_over() -> TestResult {
    // Arrange: #5 waits on #1, and #2 on #5 and on #3, which waits on #2.
    let cycle = chained(&[(1, 1, &[]), (2, 1, &[3, 5]), (3, 1, &[2]), (5, 1, &[1])]);
    let stuck = chained(&[(1, 1, &[2]), (2, 1, &[1]), (3, 1, &[])]);
    // #3 waits on #2 and on #4, which waits on #3 and #6; #2 on #1, #6 on #5.
    let ending = chained(&[
        (1, 1, &[]),
        (2, 1, &[1]),
        (3, 1, &[2, 4]),
        (4, 1, &[3, 6]),
        (5, 1, &[]),
        (6, 1, &[5]),
    ]);

    // Act
    let parallel = parallel_of(cycle, RoadmapScope::All)?;
    let stuck = parallel_of(stuck, RoadmapScope::All)?;
    let ending = parallel_of(ending, RoadmapScope::All)?;

    // Assert
    assert_eq!(widths(&parallel), [(0, 1), (1, 1), (2, 2)]);
    assert_eq!(parallel.chain_length, 3);
    assert_eq!(setting(&parallel), [(5, 1, 2)]);
    assert!(!parallel.chain_ties);
    assert_eq!(
        (stuck.chain_length, setting(&stuck), stuck.chain_ties),
        (2, Vec::new(), false),
        "a chain without a dependency is not tied"
    );
    assert_eq!(widths(&stuck), [(0, 1), (1, 2)]);
    assert_eq!(widths(&ending), [(0, 2), (1, 2), (2, 2)]);
    assert_eq!(
        (ending.chain_length, setting(&ending), ending.chain_ties),
        (3, Vec::new(), false),
        "a chain that ends in a cycle is not tied"
    );

    Ok(())
}

#[test]
fn a_milestone_counts_its_own_figures_over_a_chain_that_starts_outside() -> TestResult {
    // Arrange: M1's #1 and #2 hold up M2's #3, which holds up M1's #4.
    let across = chained(&[
        (1, 1, &[]),
        (2, 1, &[1]),
        (3, 2, &[2]),
        (4, 1, &[3]),
        (5, 2, &[]),
    ]);

    // Act
    let parallel = parallel_of(across, RoadmapScope::Milestone(2))?;

    // Assert
    assert_eq!((parallel.open, parallel.ready), (2, 1));
    assert_eq!(widths(&parallel), [(0, 1), (2, 1)]);
    assert_eq!(waited_on(&parallel), [(3, 1)]);
    assert_eq!(parallel.chain_length, 3);
    assert_eq!(setting(&parallel), [(2, 1, 2), (3, 2, 1)]);

    Ok(())
}

#[test]
fn a_chain_longer_than_the_tries_is_never_called_tied() -> TestResult {
    // Arrange: two lines of 51 tasks, #1 to #51 and #101 to #151.
    let lines: Vec<Vec<u64>> = (1..=51)
        .chain(101..=151)
        .map(|number| match number {
            1 | 101 => Vec::new(),
            _ => vec![number - 1],
        })
        .collect();
    let tasks: Vec<(u64, u64, &[u64])> = (1..=51)
        .chain(101..=151)
        .zip(&lines)
        .map(|(number, depends_on)| (number, 1, depends_on.as_slice()))
        .collect();
    let single: Vec<(u64, u64, &[u64])> = tasks.iter().copied().take(51).collect();

    // Act
    let parallel = parallel_of(chained(&tasks), RoadmapScope::All)?;
    let single = parallel_of(chained(&single), RoadmapScope::All)?;

    // Assert
    assert_eq!(parallel.chain_length, 51);
    assert_eq!(setting(&parallel), []);
    assert!(!parallel.chain_ties, "its last dependency was not tried");
    assert_eq!(single.sets_chain.len(), 49, "the first 49 are tried");
    assert_eq!(
        single.sets_chain.first(),
        Some(&ChainDependency {
            depends_on: 1,
            length_without: 50,
            task: 2
        })
    );
    assert_eq!(
        single.sets_chain.last(),
        Some(&ChainDependency {
            depends_on: 49,
            length_without: 49,
            task: 50
        })
    );

    Ok(())
}

#[test]
fn the_tasks_most_work_waits_on_are_at_most_three_by_count_then_number() -> TestResult {
    // Arrange: the worked example, where #1 holds up 4, and #2 and #5 3.
    let example = chained(&[
        (1, 1, &[]),
        (2, 1, &[1]),
        (3, 1, &[2]),
        (4, 1, &[3, 1, 6]),
        (5, 1, &[]),
        (6, 1, &[5]),
        (7, 1, &[4, 8]),
        (8, 1, &[]),
    ]);

    // Act
    let parallel = parallel_of(example, RoadmapScope::All)?;

    // Assert
    assert_eq!(waited_on(&parallel), [(1, 4), (2, 3), (5, 3)]);

    Ok(())
}

#[test]
fn ready_counts_only_the_ready_tasks_of_the_first_wave() -> TestResult {
    // Arrange: M2 depends on M1; #1 of M1 is held, #2 of M1 is ready, #3 of
    // M2 waits on M1, and #4 of M1 waits on #2.
    let mut milestones = vec![
        milestone(1, MilestoneStatus::Open),
        milestone(2, MilestoneStatus::Open),
    ];
    milestones[1].depends_on = vec![1];
    let tasks = vec![
        held(1, 1, TIME.read_at_ms),
        open(2, 1),
        open(3, 2),
        open(4, 1),
    ];
    let dependencies = vec![dependency(4, 2, Status::Open)];

    // Act
    let parallel = parallel_of(read(tasks, dependencies, milestones), RoadmapScope::All)?;

    // Assert
    assert_eq!(
        widths(&parallel),
        [(0, 3), (1, 1)],
        "milestones set no wave"
    );
    assert_eq!(parallel.widest_wave, Some(WaveWidth { tasks: 3, wave: 0 }));
    assert_eq!((parallel.open, parallel.ready), (4, 1));
    assert_eq!(parallel.chain_length, 2);

    Ok(())
}
