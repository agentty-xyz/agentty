use ag_sync_types::model::{DoneWork, MilestoneStatus, RoadmapScope, TaskKind, TaskState};
use ag_sync_types::roadmap::{DoneTask, LaneMilestone, ReadTime, StateCount};

use crate::clock::test_support::TEST_NOW_MS;
use crate::domain::account::Account;
use crate::domain::milestone::Milestone;
use crate::domain::refusal::Refusal;
use crate::domain::roadmap::{
    Query, done_task, lane_milestone, open_task, query, read_time, state_counts,
};
use crate::domain::task::test_support::{held, now, open_task as task, unheld};
use crate::domain::task::{Task, TaskStatus};

#[test]
fn a_query_names_the_scope_and_whether_done_work_is_answered() {
    // Arrange
    let asked = |scope, done| Ok(Query { done, scope });
    let cases = [
        (None, asked(RoadmapScope::All, None)),
        (Some(""), asked(RoadmapScope::All, None)),
        (Some("milestone=3"), asked(RoadmapScope::Milestone(3), None)),
        (
            Some("milestone=3&milestone=4"),
            asked(RoadmapScope::Milestone(4), None),
        ),
        (
            Some("done=show"),
            asked(RoadmapScope::All, Some(DoneWork::Show)),
        ),
        (
            Some("milestone=2&done=fold"),
            asked(RoadmapScope::Milestone(2), Some(DoneWork::Fold)),
        ),
        (
            Some("done=fold&done=show&milestone=5"),
            asked(RoadmapScope::Milestone(5), Some(DoneWork::Show)),
        ),
    ];

    for (text, expected) in cases {
        // Act
        let named = query(text);

        // Assert
        assert_eq!(named, expected, "{text:?}");
    }
}

#[test]
fn any_other_value_or_parameter_is_invalid() {
    // Arrange
    let cases = [
        ("milestone=M3", "milestone must be a milestone's number"),
        ("milestone=", "milestone must be a milestone's number"),
        ("done=maybe", "done must be show or fold"),
        ("done=", "done must be show or fold"),
        ("done=Show", "done must be show or fold"),
        (
            "limit=3",
            "a roadmap takes only the milestone and done parameters",
        ),
        (
            "milestone=1&order=asc",
            "a roadmap takes only the milestone and done parameters",
        ),
    ];

    for (text, message) in cases {
        // Act
        let refused = query(Some(text));

        // Assert
        assert_eq!(refused, Err(Refusal::invalid(message)), "{text}");
    }
}

#[test]
fn a_done_task_carries_its_cleaned_title_and_its_dependencies_ascending() {
    // Arrange
    let entry = unheld(Task {
        milestone: 2,
        status: TaskStatus::Done,
        kind: TaskKind::Bug,
        repository: Some("acme/app".to_owned()),
        ..task(9, "Ship\u{2028}it")
    });

    // Act
    let done = done_task(&entry, vec![7, 3, 5]);

    // Assert
    assert_eq!(
        done,
        DoneTask {
            depends_on: vec![3, 5, 7],
            kind: TaskKind::Bug,
            milestone: 2,
            number: 9,
            repository: Some("acme/app".to_owned()),
            title: "Ship it".to_owned(),
        }
    );
}

#[test]
fn rows_carry_cleaned_text() {
    // Arrange
    let octocat = Account {
        github_id: 7,
        github_login: "octo\u{202E}cat".to_owned(),
    };
    let entry = held(
        Task {
            milestone: 2,
            repository: Some("acme/web".to_owned()),
            ..task(4, "Fix\u{2028}it")
        },
        octocat,
        TEST_NOW_MS,
    );
    let milestone = Milestone {
        first_claimed_at_ms: None,
        acceptance_criteria: Vec::new(),
        criteria_confirmed: false,
        closed_at_ms: None,
        created_at_ms: 1,
        created_by: "octocat".to_owned(),
        depends_on: Vec::new(),
        goal: String::new(),
        number: 2,
        position: 2,
        status: MilestoneStatus::Open,
        title: "Road\u{200B}map".to_owned(),
        updated_at_ms: 1,
    };

    // Act
    let row = open_task(&entry, now());
    let lane = lane_milestone(&milestone);

    // Assert
    assert_eq!(row.title, "Fix it");
    assert_eq!((row.number, row.milestone), (4, 2));
    assert_eq!(row.repository.as_deref(), Some("acme/web"));
    assert_eq!(
        row.holder.map(|holder| holder.github_login).as_deref(),
        Some("octocat")
    );
    assert_eq!(
        lane,
        LaneMilestone {
            depends_on: Vec::new(),
            number: 2,
            position: 2,
            status: MilestoneStatus::Open,
            title: "Roadmap".to_owned(),
        }
    );
}

#[test]
fn states_are_counted_by_milestone_and_then_state() {
    // Arrange
    let octocat = Account {
        github_id: 7,
        github_login: "octocat".to_owned(),
    };
    let entries = [
        unheld(Task {
            status: TaskStatus::Done,
            ..task(1, "One")
        }),
        held(task(2, "Two"), octocat.clone(), TEST_NOW_MS),
        unheld(Task {
            milestone: 2,
            ..task(3, "Three")
        }),
        unheld(task(4, "Four")),
        unheld(Task {
            milestone: 2,
            ..task(5, "Five")
        }),
        held(
            Task {
                milestone: 2,
                ..task(6, "Six")
            },
            octocat,
            0,
        ),
        unheld(Task {
            milestone: 2,
            status: TaskStatus::Canceled,
            ..task(7, "Seven")
        }),
    ];

    // Act
    let counts = state_counts(&entries, now());

    // Assert
    let count = |count, milestone, state| StateCount {
        count,
        milestone,
        state,
    };
    assert_eq!(
        counts,
        [
            count(1, 1, TaskState::Unclaimed),
            count(1, 1, TaskState::InProgress),
            count(1, 1, TaskState::Done),
            count(2, 2, TaskState::Unclaimed),
            count(1, 2, TaskState::Stale),
            count(1, 2, TaskState::Canceled),
        ]
    );
    assert_eq!(
        read_time(now()),
        ReadTime {
            read_at_ms: TEST_NOW_MS,
            stale_after_ms: now().stale_after_ms,
        }
    );
}
