use ag_sync_types::limit::STARTED_MILESTONES_SHOWN;
use ag_sync_types::model::MilestoneStatus;

use crate::domain::milestone::Milestone;
use crate::domain::started::{StartedMilestone, StartedMilestones, is_first_claim, others};

/// Returns the open milestone `number`, first claimed at `first_claimed_at_ms`.
fn milestone(number: u64, first_claimed_at_ms: Option<u64>) -> Milestone {
    Milestone {
        acceptance_criteria: Vec::new(),
        closed_at_ms: None,
        created_at_ms: 1,
        created_by: "octocat".to_owned(),
        criteria_confirmed: false,
        depends_on: Vec::new(),
        first_claimed_at_ms,
        goal: String::new(),
        number,
        position: number,
        status: MilestoneStatus::Open,
        title: format!("Goal\n{number}"),
        updated_at_ms: 2,
    }
}

/// Returns the numbers of the milestones `started` lists.
fn numbers(started: &StartedMilestones) -> Vec<u64> {
    started
        .listed
        .iter()
        .map(|milestone| milestone.number)
        .collect()
}

#[test]
fn only_a_claim_in_a_milestone_read_as_not_started_is_its_first() {
    // Arrange
    let before = [milestone(1, None), milestone(2, Some(5))];

    // Act
    let first = [1, 2, 3].map(|number| is_first_claim(&before, number));

    // Assert
    assert_eq!(first, [true, false, false], "M3 was not read");
}

#[test]
fn only_other_open_started_milestones_with_a_task_that_can_start_are_named() {
    // Arrange: M1 is the one just started, M2 never started, M3 is closed,
    // and no task of M4 can start.
    let closed = Milestone {
        status: MilestoneStatus::Done,
        ..milestone(3, Some(5))
    };
    let milestones = [
        (milestone(1, Some(5)), 1, 1),
        (milestone(2, None), 1, 1),
        (closed, 1, 1),
        (milestone(4, Some(5)), 2, 0),
        (milestone(5, Some(7)), 4, 2),
    ];

    // Act
    let started = others(
        milestones
            .iter()
            .map(|(milestone, open, can_start)| (milestone, *open, *can_start)),
        1,
    );

    // Assert
    assert_eq!(
        started,
        StartedMilestones {
            listed: vec![StartedMilestone {
                can_start: 2,
                number: 5,
                open: 4,
                since_ms: 7,
                title: "Goal 5".to_owned(),
            }],
            more: 0,
        }
    );
}

#[test]
fn the_milestones_with_the_fewest_open_tasks_are_named_and_the_rest_counted() {
    // Arrange: M4 comes before M2, which has as many open tasks.
    let moved = Milestone {
        position: 0,
        ..milestone(4, Some(5))
    };
    let milestones = [
        (milestone(1, Some(5)), 9),
        (milestone(2, Some(5)), 3),
        (milestone(3, Some(5)), 1),
        (moved, 3),
        (milestone(5, Some(5)), 4),
    ];

    // Act
    let started = others(
        milestones
            .iter()
            .map(|(milestone, open)| (milestone, *open, 1)),
        8,
    );

    // Assert
    assert_eq!(numbers(&started), [3, 4, 2]);
    assert_eq!(started.listed.len(), STARTED_MILESTONES_SHOWN);
    assert_eq!(started.more, 2);
}
