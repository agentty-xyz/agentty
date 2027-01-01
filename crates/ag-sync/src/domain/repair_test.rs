use std::collections::BTreeMap;

use ag_sync_types::model::{TaskKind, TaskLink, TaskSummary};

use crate::clock::test_support::TEST_NOW_MS;
use crate::domain::repair::{Followed, evidence, reported, take_first};
use crate::domain::task::test_support::{held, now, open_task, unheld};
use crate::domain::task::{Task, TaskEntry, TaskStatus};
use crate::service::test_support::{STALE_AFTER_MS, octocat};

/// Returns where the suite's failures were found.
fn run() -> TaskLink {
    TaskLink {
        label: Some("run".to_owned()),
        target: "https://ci.example/runs/7".to_owned(),
    }
}

/// Returns the open bug `number`, found in [`run`], that follows up #1.
fn bug(number: u64) -> Task {
    Task {
        follows_up: Some(1),
        found_in: Some(run()),
        kind: TaskKind::Bug,
        ..open_task(number, "Relay drops clients")
    }
}

/// Returns #1 of `kind`, in `status`.
fn first(kind: TaskKind, status: TaskStatus) -> Task {
    Task {
        kind,
        status,
        ..open_task(1, "Reconnect the relay")
    }
}

/// Returns `entries` as list rows.
fn rows(entries: &[TaskEntry]) -> Vec<TaskSummary> {
    entries
        .iter()
        .map(|entry| entry.to_summary(now()))
        .collect()
}

/// Returns the numbers of the repairs that come first while sessions hold
/// `held`, and of the tasks left in `ready`; every task of both is a repair but
/// #50.
fn taken(held: &[TaskEntry], ready: &[u64]) -> (Vec<u64>, Vec<u64>) {
    let numbers = held.iter().map(|entry| entry.task.number);
    let evidence: BTreeMap<u64, TaskLink> = numbers
        .chain(ready.iter().copied())
        .filter(|number| *number != 50)
        .map(|number| (number, run()))
        .collect();
    let entries: Vec<TaskEntry> = ready.iter().map(|number| unheld(bug(*number))).collect();
    let mut left = rows(&entries);
    let first = take_first(&evidence, &rows(held), &mut left);
    assert!(first.iter().all(|repair| repair.found_in == run()));

    (
        first.iter().map(|repair| repair.task.number).collect(),
        left.iter().map(|task| task.number).collect(),
    )
}

#[test]
fn only_a_bug_with_evidence_that_follows_up_landed_work_is_a_repair() {
    // Arrange
    let open = [
        unheld(bug(2)),
        unheld(Task {
            found_in: None,
            ..bug(3)
        }),
        unheld(Task {
            kind: TaskKind::Task,
            ..bug(4)
        }),
        unheld(Task {
            follows_up: None,
            ..bug(5)
        }),
        unheld(Task {
            follows_up: Some(9),
            ..bug(6)
        }),
    ];
    let cases = [
        (TaskKind::Task, TaskStatus::Done, true),
        (TaskKind::Bug, TaskStatus::Done, true),
        (TaskKind::Checkpoint, TaskStatus::Done, false),
        (TaskKind::Research, TaskStatus::Done, false),
        (TaskKind::Review, TaskStatus::Done, false),
        (TaskKind::Task, TaskStatus::Canceled, false),
        (TaskKind::Review, TaskStatus::Open, false),
    ];

    for (kind, status, landed) in cases {
        let followed = first(kind, status);

        // Act
        let repairs = evidence(&open, &BTreeMap::from([(1, Followed::from(&followed))]));
        let failure = reported(TaskKind::Bug, Some(&unheld(followed.clone())));
        let work = reported(TaskKind::Task, Some(&unheld(followed)));

        // Assert
        let expected = if landed {
            BTreeMap::from([(2, run())])
        } else {
            BTreeMap::new()
        };
        assert_eq!(repairs, expected, "{kind:?} {status:?}");
        assert_eq!(failure, landed.then_some(1), "{kind:?} {status:?}");
        assert_eq!(work, None);
    }
    assert_eq!(reported(TaskKind::Bug, None), None);
}

#[test]
fn the_three_oldest_repairs_come_first_and_the_others_keep_their_place() {
    // Act
    let few = taken(&[], &[50, 8, 4]);
    let many = taken(&[], &[9, 50, 8, 4, 6, 7]);

    // Assert
    assert_eq!(few, (vec![4, 8], vec![50]));
    assert_eq!(many, (vec![4, 6, 7], vec![9, 50, 8]));
}

#[test]
fn repairs_being_worked_on_count_but_stale_and_held_ones_do_not() {
    // Arrange
    let working = |number| held(bug(number), octocat(), TEST_NOW_MS);
    let stale = held(bug(12), octocat(), TEST_NOW_MS - STALE_AFTER_MS - 1);
    let mut marked = working(13);
    if let Some(hold) = &mut marked.hold {
        hold.held_until_ms = Some(TEST_NOW_MS + 1);
    }

    // Act
    let one = taken(&[working(10), stale, marked, working(50)], &[4, 5, 6]);
    let all = taken(&[working(10), working(11), working(12), working(14)], &[4]);

    // Assert
    assert_eq!(one, (vec![4, 5], vec![6]));
    assert_eq!(all, (Vec::new(), vec![4]));
}
