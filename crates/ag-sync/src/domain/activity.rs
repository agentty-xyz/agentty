//! A project's history: how many tasks were created, done, and canceled
//! before a window of UTC days and on each day of it. A task never reopens
//! and keeps its creation and closing times, so the history follows from
//! those times exactly, and every store buckets them here.

use std::collections::BTreeMap;

use ag_sync_types::limit::STATUS_ACTIVITY_DAYS;
use ag_sync_types::model::{Activity, ActivityCounts, DayActivity};

use crate::domain::task::TaskStatus;

/// Milliseconds in one UTC day.
pub const DAY_MS: u64 = 24 * 60 * 60 * 1_000;

/// When a task was created and, once closed, when and how.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct TaskTimes {
    /// When it closed, in Unix epoch milliseconds, once it has.
    pub closed_at_ms: Option<u64>,
    /// When it was created, in Unix epoch milliseconds.
    pub created_at_ms: u64,
    /// Where it stands.
    pub status: TaskStatus,
}

/// Returns the UTC day of `at_ms` as the times it spans: its first
/// millisecond and the first of the next day.
pub fn day_of(at_ms: u64) -> (u64, u64) {
    let start = at_ms - at_ms % DAY_MS;

    (start, start.saturating_add(DAY_MS))
}

/// Returns the history of `tasks` over the [`STATUS_ACTIVITY_DAYS`] UTC
/// days that end with the day of `now_ms`. A time before the window counts
/// in `before`, and one after it on the window's last day, so the totals
/// always add up to every task.
pub fn history(tasks: impl IntoIterator<Item = TaskTimes>, now_ms: u64) -> Activity {
    let last_ms = now_ms - now_ms % DAY_MS;
    let since_ms = last_ms.saturating_sub((STATUS_ACTIVITY_DAYS - 1) * DAY_MS);
    let mut before = ActivityCounts::default();
    let mut days: BTreeMap<u64, ActivityCounts> = BTreeMap::new();
    let mut count = |at_ms: u64, add: fn(&mut ActivityCounts)| {
        if at_ms < since_ms {
            add(&mut before);
        } else {
            let day_ms = (at_ms - at_ms % DAY_MS).min(last_ms);
            add(days.entry(day_ms).or_default());
        }
    };
    for task in tasks {
        count(task.created_at_ms, |counts| counts.created += 1);
        let closed_at_ms = task.closed_at_ms.unwrap_or(task.created_at_ms);
        match task.status {
            TaskStatus::Open => {}
            TaskStatus::Done => count(closed_at_ms, |counts| counts.done += 1),
            TaskStatus::Canceled => count(closed_at_ms, |counts| counts.canceled += 1),
        }
    }

    Activity {
        before,
        days: days
            .into_iter()
            .map(|(day_ms, counts)| DayActivity { counts, day_ms })
            .collect(),
        since_ms,
    }
}

#[cfg(test)]
#[path = "activity_test.rs"]
mod tests;
