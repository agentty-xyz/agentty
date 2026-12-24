use crate::health::{
    BoardHealth, HealthLevel, MilestoneActivity, Observed, Signal, block_ages_from_ms, board_health,
};
use crate::limit::{
    HEALTH_BLOCK_ACT_MS, HEALTH_BLOCK_WATCH_MS, HEALTH_CHAIN_ACT, HEALTH_CHAIN_WATCH,
    HEALTH_DRIFT_ACT, HEALTH_MILESTONE_QUIET_MS, HEALTH_QUESTION_ACT_MS, HEALTH_QUESTION_WATCH_MS,
    HEALTH_STALE_CLAIMS_ACT, HEALTH_STALE_CLAIMS_WATCH, HEALTH_UNDELIVERED_NOTICES_ACT,
    HEALTH_UNHELD_TASKS_ACT, HEALTH_UNHELD_TASKS_WATCH,
};
use crate::model::{Blocked, Wait};

/// The test clock: far enough from the epoch for every age to subtract.
const NOW: u64 = 100 * 24 * 60 * 60 * 1_000;

fn level_of(observed: &Observed<'_>) -> HealthLevel {
    board_health(observed, NOW).level
}

#[test]
fn a_quiet_board_reads_ok_with_nothing_raised() {
    // Arrange
    let observed = Observed::default();

    // Act
    let health = board_health(&observed, NOW);

    // Assert
    assert_eq!(health, BoardHealth::default());
    assert_eq!(health.level, HealthLevel::Ok);
    assert_eq!(health.raised(), Vec::new());
    assert_eq!(health.oldest_block_age_ms, None);
    assert_eq!(health.oldest_question_age_ms, None);
}

#[test]
fn stale_claims_change_the_level_at_their_thresholds() {
    // Arrange
    let at = |stale_claims| Observed {
        stale_claims,
        ..Observed::default()
    };

    // Act
    let levels = [
        level_of(&at(HEALTH_STALE_CLAIMS_WATCH - 1)),
        level_of(&at(HEALTH_STALE_CLAIMS_WATCH)),
        level_of(&at(HEALTH_STALE_CLAIMS_ACT - 1)),
        level_of(&at(HEALTH_STALE_CLAIMS_ACT)),
    ];

    // Assert
    assert_eq!(
        levels,
        [
            HealthLevel::Ok,
            HealthLevel::Watch,
            HealthLevel::Watch,
            HealthLevel::Act
        ]
    );
}

#[test]
fn a_block_ages_from_its_check_date_once_it_passed_or_from_its_start_without_one() {
    // Arrange
    let blocked = |check_at_ms| Blocked {
        check_at_ms,
        reason: "the vendor".to_owned(),
        since_ms: 5,
        waits_on: Wait::Outside,
    };

    // Act
    let ages_from = [None, Some(NOW - 1), Some(NOW), Some(NOW + 1)]
        .map(|check_at_ms| block_ages_from_ms(&blocked(check_at_ms), NOW));

    // Assert
    assert_eq!(ages_from, [Some(5), Some(NOW - 1), Some(NOW), None]);
}

#[test]
fn a_long_block_changes_the_level_by_the_oldest_block() {
    // Arrange
    let level = |blocked: &[u64]| {
        level_of(&Observed {
            blocked_since_ms: blocked,
            ..Observed::default()
        })
    };

    // Act
    let fresh = level(&[NOW - (HEALTH_BLOCK_WATCH_MS - 1)]);
    let watch = level(&[NOW - HEALTH_BLOCK_WATCH_MS]);
    let act = level(&[NOW - HEALTH_BLOCK_ACT_MS]);
    let oldest_decides = board_health(
        &Observed {
            blocked_since_ms: &[NOW - 1, NOW - HEALTH_BLOCK_ACT_MS, NOW - 5],
            ..Observed::default()
        },
        NOW,
    );

    // Assert
    assert_eq!(fresh, HealthLevel::Ok);
    assert_eq!(watch, HealthLevel::Watch);
    assert_eq!(act, HealthLevel::Act);
    assert_eq!(oldest_decides.level, HealthLevel::Act);
    assert_eq!(
        oldest_decides.oldest_block_age_ms,
        Some(HEALTH_BLOCK_ACT_MS)
    );
}

#[test]
fn an_old_question_changes_the_level_and_the_count_does_not() {
    // Arrange
    let health = |asked: &[u64]| {
        board_health(
            &Observed {
                questions_since_ms: asked,
                ..Observed::default()
            },
            NOW,
        )
    };

    // Act
    let many_fresh = health(&[NOW; 40]);
    let watch = health(&[NOW - HEALTH_QUESTION_WATCH_MS, NOW]);
    let act = health(&[NOW - HEALTH_QUESTION_ACT_MS]);

    // Assert
    assert_eq!(many_fresh.level, HealthLevel::Ok);
    assert_eq!(many_fresh.unanswered_questions, 40);
    assert_eq!(watch.level, HealthLevel::Watch);
    assert_eq!(watch.unanswered_questions, 2);
    assert_eq!(watch.oldest_question_age_ms, Some(HEALTH_QUESTION_WATCH_MS));
    assert_eq!(act.level, HealthLevel::Act);
}

#[test]
fn quiet_milestones_drift_at_their_threshold_and_are_counted_once() {
    // Arrange
    let quiet = |number| MilestoneActivity {
        last_activity_ms: NOW - HEALTH_MILESTONE_QUIET_MS,
        number,
    };
    let moving = MilestoneActivity {
        last_activity_ms: NOW - HEALTH_MILESTONE_QUIET_MS + 1,
        number: 9,
    };
    let health = |milestones: &[MilestoneActivity]| {
        board_health(
            &Observed {
                milestones,
                ..Observed::default()
            },
            NOW,
        )
    };

    // Act
    let none = health(&[moving]);
    let one = health(&[moving, quiet(4)]);
    let repeated = health(&[quiet(7), quiet(2), quiet(4), quiet(2)]);
    let enough = health(&(1..=HEALTH_DRIFT_ACT).map(quiet).collect::<Vec<_>>());

    // Assert
    assert_eq!(none.level, HealthLevel::Ok);
    assert_eq!(none.drifting_milestones, Vec::<u64>::new());
    assert_eq!(one.level, HealthLevel::Watch);
    assert_eq!(one.drifting_milestones, [4]);
    assert_eq!(repeated.drifting_milestones, [2, 4, 7]);
    assert_eq!(repeated.level, HealthLevel::Act);
    assert_eq!(enough.level, HealthLevel::Act);
}

#[test]
fn a_long_chain_changes_the_level_at_its_thresholds() {
    // Arrange
    let at = |longest_chain| Observed {
        longest_chain,
        chain_passes_checkpoint: true,
        ..Observed::default()
    };

    // Act
    let short = board_health(&at(HEALTH_CHAIN_WATCH - 1), NOW);
    let watch = board_health(&at(HEALTH_CHAIN_WATCH), NOW);
    let act = board_health(&at(HEALTH_CHAIN_ACT), NOW);

    // Assert
    assert_eq!(short.level, HealthLevel::Ok);
    assert_eq!(watch.level, HealthLevel::Watch);
    assert_eq!(act.level, HealthLevel::Act);
    assert_eq!(act.longest_chain, HEALTH_CHAIN_ACT);
    assert!(act.chain_passes_checkpoint);
}

#[test]
fn the_level_is_the_highest_signal_and_raised_lists_each_in_order() {
    // Arrange
    let observed = Observed {
        blocked_since_ms: &[NOW - HEALTH_BLOCK_ACT_MS],
        longest_chain: HEALTH_CHAIN_WATCH,
        stale_claims: HEALTH_STALE_CLAIMS_WATCH,
        ..Observed::default()
    };

    // Act
    let health = board_health(&observed, NOW);

    // Assert
    assert_eq!(health.level, HealthLevel::Act);
    assert_eq!(
        health.raised(),
        [
            (Signal::StaleClaims, HealthLevel::Watch),
            (Signal::Block, HealthLevel::Act),
            (Signal::Chain, HealthLevel::Watch),
        ]
    );
    assert_eq!(health.signal_level(Signal::Question), HealthLevel::Ok);
    assert_eq!(health.signal_level(Signal::Drift), HealthLevel::Ok);
}

#[test]
fn a_time_later_than_now_is_an_age_of_zero() {
    // Arrange
    let observed = Observed {
        blocked_since_ms: &[NOW + 5],
        milestones: &[MilestoneActivity {
            last_activity_ms: NOW + 5,
            number: 1,
        }],
        questions_since_ms: &[NOW + 5],
        ..Observed::default()
    };

    // Act
    let health = board_health(&observed, NOW);

    // Assert
    assert_eq!(health.level, HealthLevel::Ok);
    assert_eq!(health.oldest_block_age_ms, Some(0));
    assert_eq!(health.oldest_question_age_ms, Some(0));
}

#[test]
fn health_serializes_by_name_and_leaves_out_what_is_empty() {
    // Arrange
    let quiet = BoardHealth::default();
    let busy = BoardHealth {
        chain_passes_checkpoint: true,
        drifting_milestones: vec![2],
        level: HealthLevel::Act,
        longest_chain: 21,
        milestones_without_open_tasks: 1,
        oldest_block_age_ms: Some(5),
        oldest_question_age_ms: Some(6),
        oldest_started_milestone_age_ms: Some(8),
        oldest_started_task_age_ms: Some(7),
        stale_claims: 3,
        started_milestones: 2,
        started_tasks: 5,
        unanswered_questions: 2,
        undelivered_notices: 6,
        unheld_started_tasks: 4,
    };

    // Act
    let quiet_json = serde_json::to_value(&quiet).expect("serializes");
    let busy_json = serde_json::to_value(&busy).expect("serializes");
    let read: BoardHealth = serde_json::from_value(busy_json.clone()).expect("reads back");
    let minimal: BoardHealth =
        serde_json::from_str(r#"{"level":"watch"}"#).expect("an older record reads");

    // Assert
    assert_eq!(
        quiet_json,
        serde_json::json!({"level": "ok", "longest_chain": 0,
            "milestones_without_open_tasks": 0, "stale_claims": 0, "started_milestones": 0,
            "started_tasks": 0, "unanswered_questions": 0, "unheld_started_tasks": 0})
    );
    assert_eq!(busy_json["level"], "act");
    assert_eq!(busy_json["drifting_milestones"], serde_json::json!([2]));
    assert_eq!(read, busy);
    assert_eq!(minimal.level, HealthLevel::Watch);
    assert_eq!(minimal.stale_claims, 0);
}

#[test]
fn levels_order_from_ok_to_act_and_name_themselves() {
    // Arrange
    let mut levels = [HealthLevel::Act, HealthLevel::Ok, HealthLevel::Watch];

    // Act
    levels.sort();
    let names = levels.map(HealthLevel::as_str);

    // Assert
    assert_eq!(names, ["ok", "watch", "act"]);
}

#[test]
fn unheld_started_tasks_change_the_level_at_their_thresholds() {
    // Arrange
    let at = |unheld_started_tasks| Observed {
        unheld_started_tasks,
        ..Observed::default()
    };

    // Act
    let levels = [
        level_of(&at(HEALTH_UNHELD_TASKS_WATCH - 1)),
        level_of(&at(HEALTH_UNHELD_TASKS_WATCH)),
        level_of(&at(HEALTH_UNHELD_TASKS_ACT - 1)),
        level_of(&at(HEALTH_UNHELD_TASKS_ACT)),
    ];
    let raised = board_health(&at(HEALTH_UNHELD_TASKS_ACT), NOW).raised();

    // Assert
    assert_eq!(
        levels,
        [
            HealthLevel::Ok,
            HealthLevel::Watch,
            HealthLevel::Watch,
            HealthLevel::Act
        ]
    );
    assert_eq!(raised, [(Signal::UnheldTasks, HealthLevel::Act)]);
}

#[test]
fn started_work_is_counted_with_the_age_of_the_oldest_and_raises_no_level() {
    // Arrange
    let observed = Observed {
        milestones_without_open_tasks: 4,
        started_milestones_since_ms: &[NOW - 9, NOW - 40],
        started_tasks_since_ms: &[NOW - 5, NOW - 18, NOW + 1],
        ..Observed::default()
    };

    // Act
    let health = board_health(&observed, NOW);

    // Assert
    assert_eq!(health.started_tasks, 3);
    assert_eq!(health.oldest_started_task_age_ms, Some(18));
    assert_eq!(health.started_milestones, 2);
    assert_eq!(health.oldest_started_milestone_age_ms, Some(40));
    assert_eq!(health.milestones_without_open_tasks, 4);
    assert_eq!(health.level, HealthLevel::Ok);
}

#[test]
fn a_record_stored_without_the_started_work_reads_as_none() {
    // Arrange
    let stored = r#"{"chain_passes_checkpoint":true,"drifting_milestones":[2],"level":"act",
        "longest_chain":21,"oldest_block_age_ms":5,"oldest_question_age_ms":6,"stale_claims":3,
        "unanswered_questions":2}"#;

    // Act
    let read: BoardHealth = serde_json::from_str(stored).expect("a stored record reads");

    // Assert
    assert_eq!(
        read,
        BoardHealth {
            chain_passes_checkpoint: true,
            drifting_milestones: vec![2],
            level: HealthLevel::Act,
            longest_chain: 21,
            oldest_block_age_ms: Some(5),
            oldest_question_age_ms: Some(6),
            stale_claims: 3,
            unanswered_questions: 2,
            ..BoardHealth::default()
        }
    );
}

#[test]
fn one_undelivered_notice_reads_act_and_none_is_left_out() {
    // Arrange
    let at = |undelivered_notices| Observed {
        undelivered_notices,
        ..Observed::default()
    };

    // Act
    let none = board_health(&at(0), NOW);
    let one = board_health(&at(HEALTH_UNDELIVERED_NOTICES_ACT), NOW);
    let none_json = serde_json::to_value(&none).expect("serializes");
    let one_json = serde_json::to_value(&one).expect("serializes");
    let read: BoardHealth = serde_json::from_value(one_json.clone()).expect("reads back");

    // Assert
    assert_eq!(none.level, HealthLevel::Ok);
    assert_eq!(none_json.get("undelivered_notices"), None);
    assert_eq!(
        one.raised(),
        [(Signal::UndeliveredNotices, HealthLevel::Act)]
    );
    assert_eq!(one.level, HealthLevel::Act);
    assert_eq!(one_json["undelivered_notices"], 1);
    assert_eq!(read, one);
}
