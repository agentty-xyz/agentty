use crate::model::{EventKind, Spread, StatusTiming};
use crate::timing::{
    DAY_MS, DoneTiming, TaskTiming, WEEK_MS, blocked_ms, median, spread, status_timing, summarize,
    window_start_ms,
};

const HOUR_MS: u64 = 60 * 60 * 1_000;

fn blocked(at_ms: u64) -> (EventKind, u64) {
    (EventKind::TaskBlocked, at_ms)
}

fn unblocked(at_ms: u64) -> (EventKind, u64) {
    (EventKind::TaskUnblocked, at_ms)
}

fn claimed(at_ms: u64) -> (EventKind, u64) {
    (EventKind::TaskClaimed, at_ms)
}

fn task_times(lead_ms: u64, cycle_ms: Option<u64>) -> TaskTiming {
    TaskTiming {
        blocked_ms: 0,
        churn: 0,
        cycle_ms,
        lead_ms,
        waiting_ms: cycle_ms.map(|cycle| lead_ms - cycle),
    }
}

#[test]
fn the_window_starts_on_the_first_of_its_utc_days() {
    // Arrange
    let now_ms = 100 * DAY_MS + 5 * HOUR_MS;

    // Act
    let since_ms = window_start_ms(now_ms);

    // Assert
    assert_eq!(since_ms, 17 * DAY_MS);
    assert_eq!(window_start_ms(3 * DAY_MS), 0);
}

#[test]
fn blocked_time_sums_the_blocks_in_its_span() {
    // Arrange
    let marks = [
        blocked(10),
        unblocked(30),
        blocked(40),
        blocked(50),
        unblocked(70),
        unblocked(80),
        blocked(90),
    ];

    // Act
    let all = blocked_ms(marks, 0, 100);
    let clipped = blocked_ms(marks, 20, 60);
    let closed_early = blocked_ms(marks, 0, 95);

    // Assert
    assert_eq!(all, 20 + 30 + 10);
    assert_eq!(clipped, 10 + 20);
    assert_eq!(closed_early, 20 + 30 + 5);
    assert_eq!(blocked_ms([], 0, 100), 0);
}

#[test]
fn a_done_task_has_its_lead_waiting_cycle_blocked_and_churn() {
    // Arrange
    let marks = [
        (EventKind::TaskCreated, 100),
        claimed(300),
        blocked(400),
        unblocked(450),
        (EventKind::ClaimReleased, 500),
        claimed(600),
        (EventKind::ClaimTakenOver, 700),
        (EventKind::NoteAdded, 710),
        (EventKind::TaskFinished, 1_000),
    ];

    // Act
    let times = TaskTiming::of(100, Some(1_000), 9_999, marks);

    // Assert
    assert_eq!(
        times,
        TaskTiming {
            blocked_ms: 50,
            churn: 2,
            cycle_ms: Some(700),
            lead_ms: 900,
            waiting_ms: Some(200),
        }
    );
}

#[test]
fn an_open_task_runs_to_now_and_a_block_before_the_first_claim_counts() {
    // Arrange
    let marks = [blocked(150), unblocked(250), claimed(300), blocked(900)];

    // Act
    let times = TaskTiming::of(100, None, 1_000, marks);

    // Assert
    assert_eq!(times.blocked_ms, 100 + 100);
    assert_eq!(times.lead_ms, 900);
    assert_eq!(times.waiting_ms, Some(200));
    assert_eq!(times.cycle_ms, Some(700));
}

#[test]
fn a_task_never_claimed_has_waiting_and_cycle_of_none() {
    // Arrange
    let marks = [(EventKind::NoteAdded, 150)];

    // Act
    let times = TaskTiming::of(100, Some(400), 1_000, marks);

    // Assert
    assert_eq!(times.lead_ms, 300);
    assert_eq!(times.waiting_ms, None);
    assert_eq!(times.cycle_ms, None);
}

#[test]
fn a_claim_outside_the_task_span_is_held_inside_it() {
    // Arrange
    let before = [claimed(10)];
    let after = [claimed(5_000)];

    // Act
    let early = TaskTiming::of(100, Some(400), 1_000, before);
    let late = TaskTiming::of(100, Some(400), 1_000, after);
    let reversed = TaskTiming::of(500, Some(400), 1_000, []);

    // Assert
    assert_eq!((early.waiting_ms, early.cycle_ms), (Some(0), Some(300)));
    assert_eq!((late.waiting_ms, late.cycle_ms), (Some(300), Some(0)));
    assert_eq!(reversed.lead_ms, 0);
}

#[test]
fn a_spread_is_the_nearest_rank_of_the_sorted_values() {
    // Arrange
    let ten: Vec<u64> = (1..=10).rev().collect();
    let eleven: Vec<u64> = (1..=11).collect();

    // Act
    let one = spread(vec![7]);
    let two = spread(vec![9, 3]);
    let ten = spread(ten);
    let eleven = spread(eleven);

    // Assert
    assert_eq!(one, Some(Spread { median: 7, p90: 7 }));
    assert_eq!(two, Some(Spread { median: 3, p90: 9 }));
    assert_eq!(ten, Some(Spread { median: 5, p90: 9 }));
    assert_eq!(eleven, Some(Spread { median: 6, p90: 10 }));
    assert_eq!(spread(Vec::new()), None);
}

#[test]
fn a_median_is_the_value_at_rank_half_the_count_rounded_up() {
    // Assert
    assert_eq!(median(vec![7]), Some(7));
    assert_eq!(median(vec![9, 3]), Some(3));
    assert_eq!(median(vec![5, 1, 3]), Some(3));
    assert_eq!(median(Vec::new()), None);
}

#[test]
fn a_summary_spreads_each_figure_over_the_tasks_that_have_it() {
    // Arrange
    let mut blocked_once = task_times(100, Some(60));
    blocked_once.blocked_ms = 30;
    blocked_once.churn = 3;
    let times = [task_times(10, Some(4)), blocked_once, task_times(50, None)];

    // Act
    let timing = summarize(&times);

    // Assert
    let timing = timing.expect("three tasks");
    assert_eq!(timing.tasks, 3);
    assert_eq!(timing.blocked_tasks, 1);
    assert_eq!(
        timing.lead_ms,
        Spread {
            median: 50,
            p90: 100
        }
    );
    assert_eq!(timing.cycle_ms, Some(Spread { median: 4, p90: 60 }));
    assert_eq!(timing.waiting_ms, Some(Spread { median: 6, p90: 40 }));
    assert_eq!(timing.blocked_ms, Spread { median: 0, p90: 30 });
    assert_eq!(timing.churn, Spread { median: 0, p90: 3 });
    assert_eq!(summarize(&[]), None);
    let unclaimed = summarize(&[task_times(5, None)]).expect("one task");
    assert_eq!((unclaimed.cycle_ms, unclaimed.waiting_ms), (None, None));
}

#[test]
fn a_status_groups_the_tasks_of_its_window_by_project_milestone_and_week() {
    // Arrange
    let now_ms = 100 * DAY_MS + HOUR_MS;
    let since_ms = window_start_ms(now_ms);
    let done = |closed_at_ms, milestone, lead_ms| DoneTiming {
        closed_at_ms,
        milestone,
        timing: task_times(lead_ms, Some(lead_ms / 2)),
    };
    let tasks = [
        done(since_ms - 1, 1, 1_000),
        done(since_ms, 1, 10),
        done(since_ms + WEEK_MS - 1, 2, 20),
        done(since_ms + 3 * WEEK_MS, 1, 30),
        done(now_ms + 5 * DAY_MS, 9, 40),
    ];

    // Act
    let timing = status_timing(&tasks, now_ms, &[1, 2]);

    // Assert
    let project = timing.project.expect("four tasks in the window");
    assert_eq!(project.tasks, 4);
    let milestones: Vec<(u64, u64)> = timing
        .milestones
        .iter()
        .map(|row| (row.milestone, row.timing.tasks))
        .collect();
    assert_eq!(milestones, [(1, 2), (2, 1)]);
    let weeks: Vec<(u64, u64)> = timing
        .weeks
        .iter()
        .map(|row| (row.week_ms, row.timing.tasks))
        .collect();
    assert_eq!(
        weeks,
        [
            (since_ms, 2),
            (since_ms + 3 * WEEK_MS, 1),
            (since_ms + 11 * WEEK_MS, 1),
        ]
    );
}

#[test]
fn a_status_with_no_task_in_its_window_has_no_figures() {
    // Arrange
    let now_ms = 100 * DAY_MS;

    // Act
    let timing = status_timing(&[], now_ms, &[1]);

    // Assert
    assert_eq!(timing, StatusTiming::default());
}
