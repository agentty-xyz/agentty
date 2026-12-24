//! The part of the duplicate guard that keeps one failure of finished work
//! from being filed twice.

use ag_sync_types::model::TaskKind;

use crate::domain::guard::{Blocked, CallBlocked, Guarded, OpenTask, bulk, check_reported, single};
use crate::domain::refusal::Refusal;

/// Returns open task `number` of `kind` titled `title`, which follows up
/// `follows_up`.
fn open(number: u64, title: &str, kind: TaskKind, follows_up: Option<u64>) -> OpenTask<'_> {
    OpenTask {
        number,
        title,
        milestone: 1,
        follows_up,
        kind,
    }
}

/// The open work of a project whose finished task #1 broke: #7 and #5 report
/// it, #6 is ordinary work that follows it up, and #8 reports another failure.
fn open_work() -> [OpenTask<'static>; 4] {
    [
        open(7, "Relay drops idle clients", TaskKind::Bug, Some(1)),
        open(5, "Deploy fails on start", TaskKind::Bug, Some(1)),
        open(6, "Document the relay", TaskKind::Task, Some(1)),
        open(8, "Clock runs backwards", TaskKind::Bug, Some(2)),
    ]
}

/// Returns a new bug titled `title` that reports the failure of #1 and names
/// `not_duplicates`.
fn bug<'call>(title: &'call str, not_duplicates: &'call [u64]) -> Guarded<'call> {
    Guarded {
        title,
        not_duplicates,
        follows_up: Some(1),
        depends_on: &[],
        kind: TaskKind::Bug,
        milestone: 1,
        reports: Some(1),
    }
}

#[test]
fn a_second_bug_on_the_same_finished_task_is_held_whatever_its_title() {
    // Arrange
    let open = open_work();
    let title = "Memory grows without end";
    let waiting = Guarded {
        depends_on: &[5, 7],
        ..bug(title, &[])
    };
    let unlinked = Guarded {
        reports: None,
        ..bug(title, &[])
    };
    let held = |blocking: &[u64], named: &[u64]| {
        Some(Blocked {
            blocking: blocking.to_vec(),
            named: named.to_vec(),
        })
    };

    // Act
    let refused = single(&bug(title, &[]), &open);
    let partly = single(&bug(title, &[5]), &open);
    let depending = single(&waiting, &open);
    let named = single(&bug(title, &[5, 7]), &open);
    let planned = single(&unlinked, &open);

    // Assert
    assert_eq!(refused, held(&[5, 7], &[]));
    assert_eq!(partly, held(&[7], &[5]));
    assert_eq!(depending, held(&[5, 7], &[]));
    assert_eq!(named, None);
    assert_eq!(planned, None, "it reports the failure of no finished task");
}

#[test]
fn a_bug_that_shares_the_failure_and_the_words_is_listed_once_before_similar_tasks() {
    // Arrange
    let mut open = open_work().to_vec();
    open.push(OpenTask {
        number: 9,
        title: "Relay drops idle clients at night",
        milestone: 1,
        follows_up: None,
        kind: TaskKind::Task,
    });

    // Act
    let refused = single(&bug("Relay drops idle clients again", &[]), &open);

    // Assert
    assert_eq!(refused.map(|blocked| blocked.blocking), Some(vec![5, 7, 9]));
}

#[test]
fn a_call_holds_a_bug_whose_failure_an_open_one_reports() {
    // Arrange
    let open = open_work();

    // Act
    let refused = bulk(&[bug("Deploy fails on start", &[7])], &open);

    // Assert
    assert_eq!(
        refused,
        Err(vec![CallBlocked {
            blocking: Vec::new(),
            equal: vec![5],
            named: vec![7],
            position: 1,
        }]),
        "one with its title is listed apart"
    );
}

#[test]
fn two_tasks_of_a_call_never_report_one_failure() {
    // Act
    let apart = check_reported(&[Some(1), None, Some(2), None]);
    let same = check_reported(&[Some(2), Some(1), None, Some(1)]);

    // Assert
    assert_eq!(apart, Ok(()));
    assert_eq!(
        same,
        Err(Refusal::invalid(
            "tasks @2 and @4 are bugs that both follow up #1: file one bug for one failure; when \
             the second is a separate defect, file it in a later call with the number of the \
             first in not_duplicates"
        ))
    );
}
