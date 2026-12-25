use ag_sync_types::limit::STATUS_ACTIVITY_DAYS;
use ag_sync_types::model::{ActivityCounts, DayActivity};

use super::{DAY_MS, TaskTimes, day_of, history};
use crate::domain::task::TaskStatus;

/// The 1,000th UTC day after the epoch, at noon.
const NOW_MS: u64 = 1_000 * DAY_MS + DAY_MS / 2;

/// The start of the window: the day 83 days before [`NOW_MS`]'s.
const SINCE_MS: u64 = (1_000 - (STATUS_ACTIVITY_DAYS - 1)) * DAY_MS;

fn task(created_at_ms: u64, closed: Option<(u64, TaskStatus)>) -> TaskTimes {
    TaskTimes {
        closed_at_ms: closed.map(|(at_ms, _)| at_ms),
        created_at_ms,
        status: closed.map_or(TaskStatus::Open, |(_, status)| status),
    }
}

fn counts(created: u64, done: u64, canceled: u64) -> ActivityCounts {
    ActivityCounts {
        canceled,
        created,
        done,
    }
}

fn day(day_ms: u64, created: u64, done: u64, canceled: u64) -> DayActivity {
    DayActivity {
        counts: counts(created, done, canceled),
        day_ms,
    }
}

#[test]
fn a_day_runs_from_midnight_to_midnight_utc() {
    // Arrange
    let start = 1_000 * DAY_MS;
    let end = 1_001 * DAY_MS;

    // Act
    let noon = day_of(NOW_MS);
    let first = day_of(start);
    let last = day_of(end - 1);

    // Assert
    assert_eq!(noon, (start, end));
    assert_eq!(first, (start, end));
    assert_eq!(last, (start, end));
}

#[test]
fn buckets_each_change_on_its_utc_day_of_the_window() {
    // Arrange
    let last_ms = 1_000 * DAY_MS;
    let cases = [
        (vec![], counts(0, 0, 0), vec![]),
        (
            vec![task(SINCE_MS - 1, Some((SINCE_MS, TaskStatus::Done)))],
            counts(1, 0, 0),
            vec![day(SINCE_MS, 0, 1, 0)],
        ),
        (
            vec![task(last_ms + 5, Some((last_ms + 9, TaskStatus::Canceled)))],
            counts(0, 0, 0),
            vec![day(last_ms, 1, 0, 1)],
        ),
        (
            vec![
                task(SINCE_MS + DAY_MS - 1, None),
                task(
                    SINCE_MS + DAY_MS,
                    Some((last_ms + DAY_MS, TaskStatus::Done)),
                ),
            ],
            counts(0, 0, 0),
            vec![
                day(SINCE_MS, 1, 0, 0),
                day(SINCE_MS + DAY_MS, 1, 0, 0),
                day(last_ms, 0, 1, 0),
            ],
        ),
        (
            vec![
                task(0, Some((1, TaskStatus::Canceled))),
                task(0, Some((SINCE_MS - 1, TaskStatus::Done))),
                task(0, None),
            ],
            counts(3, 1, 1),
            vec![],
        ),
        (
            vec![task(SINCE_MS, Some((SINCE_MS, TaskStatus::Open)))],
            counts(0, 0, 0),
            vec![day(SINCE_MS, 1, 0, 0)],
        ),
    ];

    for (tasks, expected_before, expected_days) in cases {
        // Act
        let activity = history(tasks.clone(), NOW_MS);

        // Assert
        assert_eq!(activity.since_ms, SINCE_MS);
        assert_eq!(activity.before, expected_before, "{tasks:?}");
        assert_eq!(activity.days, expected_days, "{tasks:?}");
    }
}

#[test]
fn adds_up_to_every_task_and_keeps_a_closed_task_without_a_time_on_its_creation() {
    // Arrange: a closed task without its closing time cannot be stored, but
    // the history still counts it once.
    let tasks = [
        TaskTimes {
            closed_at_ms: None,
            created_at_ms: NOW_MS,
            status: TaskStatus::Done,
        },
        task(NOW_MS - 3 * DAY_MS, Some((NOW_MS, TaskStatus::Canceled))),
        task(1, None),
    ];

    // Act
    let activity = history(tasks, NOW_MS);
    let early = history([task(5, None)], DAY_MS);

    // Assert
    let mut total = activity.before;
    for day in &activity.days {
        total.created += day.counts.created;
        total.done += day.counts.done;
        total.canceled += day.counts.canceled;
    }
    assert_eq!(total, counts(3, 1, 1));
    assert_eq!(early.since_ms, 0, "a window before the epoch starts at it");
    assert_eq!(early.days, [day(0, 1, 0, 0)]);
}
