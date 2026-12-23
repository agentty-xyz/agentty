use std::collections::BTreeMap;

use crate::milestone::{
    MilestoneRank, MovePlan, MoveRefused, Placement, Reach, check_filing, effective_positions,
    plan_creation_position, plan_move, ranks, waits_on, work_order,
};
use crate::model::MilestoneStatus;
use crate::roadmap::LaneMilestone;

/// Returns milestone `number` in `status` at `position`, depending on
/// `depends_on`.
fn milestone(
    number: u64,
    status: MilestoneStatus,
    position: u64,
    depends_on: &[u64],
) -> LaneMilestone {
    LaneMilestone {
        depends_on: depends_on.to_vec(),
        number,
        position,
        status,
        title: format!("Milestone {number}"),
    }
}

#[test]
fn a_milestone_waits_on_its_open_dependencies_only() {
    // Arrange
    let milestones = vec![
        milestone(1, MilestoneStatus::Open, 1, &[]),
        milestone(2, MilestoneStatus::Done, 2, &[]),
        milestone(3, MilestoneStatus::Canceled, 3, &[]),
        milestone(4, MilestoneStatus::Open, 4, &[3, 2, 1]),
        milestone(5, MilestoneStatus::Open, 5, &[2, 3]),
        milestone(6, MilestoneStatus::Done, 6, &[4, 1]),
        milestone(7, MilestoneStatus::Open, 7, &[7, 9]),
    ];

    // Act
    let waits = waits_on(&milestones);

    // Assert
    assert_eq!(
        waits,
        BTreeMap::from([(4, vec![1]), (6, vec![1, 4])]),
        "a met, broken, unknown, or own dependency is no wait"
    );
}

#[test]
fn a_milestone_takes_the_lowest_effective_position_of_what_waits_on_it() {
    // Arrange: M5 (pos 1) waits on M3 (pos 5), which waits on M1 (pos 7); M4
    // (pos 2) is done, so M2 (pos 6) that it depends on keeps its own position,
    // and so does M6 behind the done M7.
    let milestones = vec![
        milestone(1, MilestoneStatus::Open, 7, &[]),
        milestone(2, MilestoneStatus::Open, 6, &[]),
        milestone(3, MilestoneStatus::Open, 5, &[1]),
        milestone(4, MilestoneStatus::Done, 2, &[2]),
        milestone(5, MilestoneStatus::Open, 1, &[3, 1]),
        milestone(6, MilestoneStatus::Open, 8, &[]),
        milestone(7, MilestoneStatus::Done, 3, &[6]),
        milestone(8, MilestoneStatus::Open, 4, &[7]),
    ];

    // Act
    let positions = effective_positions(&milestones);

    // Assert
    assert_eq!(
        positions,
        BTreeMap::from([(1, 1), (2, 6), (3, 1), (5, 1), (6, 8), (8, 4)])
    );
}

#[test]
fn milestones_that_block_the_same_one_rank_by_their_own_position() {
    // Arrange: M3 and M2, in this order, both block M1; M4 blocks nothing,
    // and M5 is closed.
    let milestones = vec![
        milestone(1, MilestoneStatus::Open, 1, &[2, 3, 5]),
        milestone(2, MilestoneStatus::Open, 4, &[]),
        milestone(3, MilestoneStatus::Open, 3, &[]),
        milestone(4, MilestoneStatus::Open, 2, &[]),
        milestone(5, MilestoneStatus::Done, 5, &[]),
    ];

    // Act
    let ranks = ranks(&milestones);

    // Assert
    let mut order: Vec<(MilestoneRank, u64)> = ranks
        .iter()
        .map(|(number, rank)| (*rank, *number))
        .collect();
    order.sort_unstable();
    let order: Vec<(u64, u64, u64)> = order
        .into_iter()
        .map(|(rank, number)| (number, rank.effective, rank.position))
        .collect();
    assert_eq!(
        order,
        [(1, 1, 1), (3, 1, 3), (2, 1, 4), (4, 2, 2), (5, 5, 5)]
    );
    assert!(ranks.values().all(|rank| *rank < MilestoneRank::LAST));
}

#[test]
fn work_order_puts_a_milestone_after_its_open_dependencies() {
    // Arrange: M4 (pos 1) waits on M3 (pos 6), lifting M3 before M1 (pos 2);
    // M2 (pos 5) waits on the closed M6, which holds nothing back; M7 is closed
    // and waits on an open milestone, which orders nothing; M8 waits on both
    // M1 and M3.
    let milestones = vec![
        milestone(1, MilestoneStatus::Open, 2, &[]),
        milestone(2, MilestoneStatus::Open, 5, &[6]),
        milestone(3, MilestoneStatus::Open, 6, &[]),
        milestone(4, MilestoneStatus::Open, 1, &[3]),
        milestone(5, MilestoneStatus::Open, 3, &[1]),
        milestone(6, MilestoneStatus::Done, 4, &[]),
        milestone(7, MilestoneStatus::Canceled, 7, &[2]),
        milestone(8, MilestoneStatus::Open, 8, &[1, 3]),
    ];

    // Act
    let order = work_order(&milestones);

    // Assert
    assert_eq!(order, vec![3, 4, 1, 5, 2, 8]);
}

#[test]
fn work_order_lists_what_a_cycle_leaves_over_by_effective_position_and_position() {
    // Arrange: the write rules refuse a cycle; a stored one still ends.
    let milestones = vec![
        milestone(1, MilestoneStatus::Open, 5, &[2]),
        milestone(2, MilestoneStatus::Open, 4, &[1]),
        milestone(3, MilestoneStatus::Open, 2, &[4]),
        milestone(4, MilestoneStatus::Open, 1, &[3]),
        milestone(5, MilestoneStatus::Open, 3, &[]),
    ];

    // Act
    let order = work_order(&milestones);

    // Assert
    assert_eq!(order, vec![5, 4, 3, 2, 1]);
}

#[test]
fn an_edge_runs_against_the_milestones_through_any_milestone() {
    // Arrange: M4 depends on M3, which depends on the done M2, which
    // depends on M1; M5 depends on a milestone the read lacks, and M6 on
    // both M3 and M4.
    let milestones = vec![
        milestone(1, MilestoneStatus::Open, 1, &[]),
        milestone(2, MilestoneStatus::Done, 2, &[1]),
        milestone(3, MilestoneStatus::Open, 3, &[2]),
        milestone(4, MilestoneStatus::Open, 4, &[3]),
        milestone(5, MilestoneStatus::Open, 5, &[9]),
        milestone(6, MilestoneStatus::Open, 6, &[3, 4]),
    ];

    // Act
    let reach = Reach::of(&milestones);

    // Assert
    assert!(reach.against(1, 4), "M4 depends on M1 through M3 and M2");
    assert!(reach.against(3, 4));
    assert!(!reach.against(4, 1), "M1 depends on nothing");
    assert!(!reach.against(4, 4), "an edge inside one milestone");
    assert!(!reach.against(1, 9), "no such milestone");
    assert!(
        reach.against(9, 5),
        "M5 depends on M9 though the read lacks it"
    );
    assert!(reach.against(1, 6), "M6 reaches M1 along both of its paths");
}

#[test]
fn placement_options_accept_either_or_neither_and_refuse_both() {
    // Act & Assert
    assert_eq!(Placement::from_options(None, None), Ok(None));
    assert_eq!(
        Placement::from_options(Some(2), None),
        Ok(Some(Placement::Before(2)))
    );
    assert_eq!(
        Placement::from_options(None, Some(3)),
        Ok(Some(Placement::After(3)))
    );
    assert_eq!(Placement::Before(2).created_event_body(), "before M2");
    assert_eq!(Placement::After(3).created_event_body(), "after M3");
    assert!(
        Placement::from_options(Some(2), Some(3))
            .is_err_and(|message| message.contains("before") && message.contains("after"))
    );
}

#[test]
fn plan_creation_position_places_last_or_relative_to_open_target() {
    // Arrange
    let empty: Vec<(u64, MilestoneStatus, u64)> = Vec::new();
    let milestones = vec![
        (1, MilestoneStatus::Done, 1),
        (2, MilestoneStatus::Open, 3),
        (3, MilestoneStatus::Open, 2),
        (4, MilestoneStatus::Canceled, 4),
    ];

    // Act
    let into_empty = plan_creation_position(None, &empty);
    let last = plan_creation_position(None, &milestones);
    let before_three = plan_creation_position(Some(Placement::Before(3)), &milestones);
    let after_three = plan_creation_position(Some(Placement::After(3)), &milestones);
    let before_two = plan_creation_position(Some(Placement::Before(2)), &milestones);
    let missing = plan_creation_position(Some(Placement::Before(9)), &milestones);
    let done = plan_creation_position(Some(Placement::After(1)), &milestones);
    let canceled = plan_creation_position(Some(Placement::Before(4)), &milestones);

    // Assert
    assert_eq!(into_empty, Ok(1));
    assert_eq!(last, Ok(5));
    assert_eq!(before_three, Ok(2));
    assert_eq!(after_three, Ok(3));
    assert_eq!(before_two, Ok(3));
    assert!(missing.is_err_and(|message| message.contains("before") && message.contains("M9")));
    assert!(done.is_err_and(|message| message.contains("after") && message.contains("done")));
    assert!(
        canceled.is_err_and(|message| message.contains("before") && message.contains("canceled"))
    );
}

#[test]
fn placement_require_one_requires_exactly_one_target() {
    // Act & Assert
    assert_eq!(
        Placement::require_one(Some(1), None),
        Ok(Placement::Before(1))
    );
    assert_eq!(
        Placement::require_one(None, Some(2)),
        Ok(Placement::After(2))
    );
    assert!(
        Placement::require_one(None, None)
            .is_err_and(|message| message.contains("before") && message.contains("after"))
    );
    assert!(
        Placement::require_one(Some(1), Some(2))
            .is_err_and(|message| message.contains("before") && message.contains("after"))
    );
}

#[test]
fn plan_move_computes_target_position_and_noops() {
    // Arrange: M1 (open, 1), M2 (done, 2), M3 (open, 3), M4 (open, 4)
    let milestones = vec![
        (1, MilestoneStatus::Open, 1),
        (2, MilestoneStatus::Done, 2),
        (3, MilestoneStatus::Open, 3),
        (4, MilestoneStatus::Open, 4),
    ];

    // Act & Assert
    assert_eq!(
        plan_move(4, Placement::Before(3), &milestones),
        Ok(Some(MovePlan {
            from: 4,
            to: 3,
            was_open_rank: 3,
        }))
    );
    assert_eq!(
        plan_move(1, Placement::Before(4), &milestones),
        Ok(Some(MovePlan {
            from: 1,
            to: 3,
            was_open_rank: 1,
        }))
    );
    assert_eq!(
        plan_move(4, Placement::After(1), &milestones),
        Ok(Some(MovePlan {
            from: 4,
            to: 2,
            was_open_rank: 3,
        }))
    );
    assert_eq!(
        plan_move(1, Placement::After(3), &milestones),
        Ok(Some(MovePlan {
            from: 1,
            to: 3,
            was_open_rank: 1,
        }))
    );
    assert_eq!(plan_move(1, Placement::Before(3), &milestones), Ok(None));
    assert_eq!(plan_move(3, Placement::After(1), &milestones), Ok(None));
}

#[test]
fn plan_move_refuses_closed_self_and_missing() {
    // Arrange
    let milestones = vec![
        (1, MilestoneStatus::Open, 1),
        (2, MilestoneStatus::Done, 2),
        (3, MilestoneStatus::Open, 3),
        (4, MilestoneStatus::Open, 4),
    ];

    // Act & Assert
    assert_eq!(
        plan_move(9, Placement::Before(1), &milestones),
        Err(MoveRefused::NotFound)
    );
    assert_eq!(
        plan_move(2, Placement::Before(1), &milestones),
        Err(MoveRefused::Closed(MilestoneStatus::Done))
    );
    assert!(matches!(
        plan_move(3, Placement::Before(3), &milestones),
        Err(MoveRefused::Invalid(message)) if message.contains("before") && message.contains("M3")
    ));
    assert!(matches!(
        plan_move(3, Placement::After(2), &milestones),
        Err(MoveRefused::Invalid(message)) if message.contains("after") && message.contains("done")
    ));
}

#[test]
fn move_plan_event_body_formats_ordinals() {
    // Arrange
    let body = |placement: Placement, was_open_rank: usize| {
        MovePlan {
            from: 4,
            to: 1,
            was_open_rank,
        }
        .event_body(placement)
    };

    // Act & Assert
    assert_eq!(body(Placement::Before(1), 1), "before M1, was 1st");
    assert_eq!(body(Placement::After(2), 2), "after M2, was 2nd");
    assert_eq!(body(Placement::Before(3), 3), "before M3, was 3rd");
    assert_eq!(body(Placement::Before(3), 4), "before M3, was 4th");
    assert_eq!(body(Placement::Before(1), 11), "before M1, was 11th");
    assert_eq!(body(Placement::Before(1), 12), "before M1, was 12th");
    assert_eq!(body(Placement::Before(1), 13), "before M1, was 13th");
    assert_eq!(body(Placement::Before(1), 21), "before M1, was 21st");
}

#[test]
fn only_an_open_milestone_takes_tasks() {
    // Act
    let open = check_filing(2, Some(MilestoneStatus::Open));
    let done = check_filing(2, Some(MilestoneStatus::Done));
    let canceled = check_filing(3, Some(MilestoneStatus::Canceled));
    let none = check_filing(9, None);

    // Assert
    assert_eq!(open, Ok(()));
    assert_eq!(
        done,
        Err(
            "milestone must be the number of an open milestone of this project; M2 is done"
                .to_owned()
        )
    );
    assert_eq!(
        canceled,
        Err(
            "milestone must be the number of an open milestone of this project; M3 is canceled"
                .to_owned()
        )
    );
    assert_eq!(
        none,
        Err(
            "milestone must be the number of an open milestone of this project; there is no M9"
                .to_owned()
        )
    );
}
