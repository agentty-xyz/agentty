//! The times of a task, derived from its history alone, which Sync's status and
//! a front end's task page and in-memory adapter all compute by: lead,
//! waiting, cycle, and blocked time, and claim churn.
//!
//! A task's history is the kind and time of the events that name it. Nothing
//! is stored for a time, so a figure is exact for as long as the log is.

use std::collections::BTreeMap;

use crate::limit::STATUS_ACTIVITY_DAYS;
use crate::model::{EventKind, MilestoneTiming, Spread, StatusTiming, Timing, WeekTiming};

/// Milliseconds in one UTC day.
const DAY_MS: u64 = 24 * 60 * 60 * 1_000;

/// Milliseconds in one span of a status's window, seven UTC days.
const WEEK_MS: u64 = 7 * DAY_MS;

/// Returns the start of the window of a status read at `now_ms`: the first of
/// the [`STATUS_ACTIVITY_DAYS`] UTC days that end with the day of `now_ms`.
#[must_use]
pub fn window_start_ms(now_ms: u64) -> u64 {
    (now_ms - now_ms % DAY_MS).saturating_sub((STATUS_ACTIVITY_DAYS - 1) * DAY_MS)
}

/// Returns how long a task was blocked between `from_ms` and `to_ms`, from the
/// kind and time of its events, oldest first. A block lasts until the next
/// `task_unblocked`, or until `to_ms`, which is when the task closed or the
/// reader's now, because closing clears a block without an event of its own;
/// a `task_blocked` that gives a new reason keeps the block it replaces.
#[must_use]
pub fn blocked_ms(
    marks: impl IntoIterator<Item = (EventKind, u64)>,
    from_ms: u64,
    to_ms: u64,
) -> u64 {
    let overlap =
        |start_ms: u64, end_ms: u64| end_ms.min(to_ms).saturating_sub(start_ms.max(from_ms));
    let mut total = 0;
    let mut since_ms = None;
    for (kind, at_ms) in marks {
        match (kind, since_ms) {
            (EventKind::TaskBlocked, None) => since_ms = Some(at_ms),
            (EventKind::TaskUnblocked, Some(start_ms)) => {
                total += overlap(start_ms, at_ms);
                since_ms = None;
            }
            _ => {}
        }
    }

    total + since_ms.map_or(0, |start_ms| overlap(start_ms, to_ms))
}

/// The times of one task.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct TaskTiming {
    /// Time blocked, counting a block before the first claim.
    pub blocked_ms: u64,
    /// Releases and takeovers.
    pub churn: u64,
    /// First claim to closing, or none for a task never claimed.
    pub cycle_ms: Option<u64>,
    /// Creation to closing.
    pub lead_ms: u64,
    /// Creation to first claim, or none for a task never claimed.
    pub waiting_ms: Option<u64>,
}

impl TaskTiming {
    /// Returns the times of a task created at `created_at_ms` and closed at
    /// `closed_at_ms`, read at `now_ms`, from its events `marks`, oldest
    /// first. An open task's times run to `now_ms`.
    #[must_use]
    pub fn of(
        created_at_ms: u64,
        closed_at_ms: Option<u64>,
        now_ms: u64,
        marks: impl IntoIterator<Item = (EventKind, u64)>,
    ) -> Self {
        let marks: Vec<(EventKind, u64)> = marks.into_iter().collect();
        let end_ms = closed_at_ms.unwrap_or(now_ms).max(created_at_ms);
        let first_claim_ms = marks
            .iter()
            .filter(|(kind, _)| *kind == EventKind::TaskClaimed)
            .map(|(_, at_ms)| *at_ms)
            .min()
            .map(|at_ms| at_ms.clamp(created_at_ms, end_ms));
        let churn = marks
            .iter()
            .filter(|(kind, _)| {
                matches!(kind, EventKind::ClaimReleased | EventKind::ClaimTakenOver)
            })
            .count();

        Self {
            blocked_ms: blocked_ms(marks, created_at_ms, end_ms),
            churn: u64::try_from(churn).unwrap_or(u64::MAX),
            cycle_ms: first_claim_ms.map(|claim_ms| end_ms - claim_ms),
            lead_ms: end_ms - created_at_ms,
            waiting_ms: first_claim_ms.map(|claim_ms| claim_ms - created_at_ms),
        }
    }
}

/// A done task a status covers: when it closed, the milestone it is filed
/// under, and its times.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct DoneTiming {
    /// When the task was finished.
    pub closed_at_ms: u64,
    /// The number of the milestone it is filed under.
    pub milestone: u64,
    /// Its times.
    pub timing: TaskTiming,
}

/// Returns the times of `done` tasks read at `now_ms`, over the project, per
/// milestone of `shown`, and per week, covering those that closed within the
/// window that ends with the day of `now_ms`: a task that closed later counts
/// in its last week.
#[must_use]
pub fn status_timing(done: &[DoneTiming], now_ms: u64, shown: &[u64]) -> StatusTiming {
    let since_ms = window_start_ms(now_ms);
    let covered: Vec<&DoneTiming> = done
        .iter()
        .filter(|task| task.closed_at_ms >= since_ms)
        .collect();
    let mut milestones: BTreeMap<u64, Vec<TaskTiming>> = BTreeMap::new();
    let mut weeks: BTreeMap<u64, Vec<TaskTiming>> = BTreeMap::new();
    for task in &covered {
        if shown.contains(&task.milestone) {
            milestones
                .entry(task.milestone)
                .or_default()
                .push(task.timing);
        }
        let week = ((task.closed_at_ms - since_ms) / WEEK_MS).min(STATUS_ACTIVITY_DAYS / 7 - 1);
        weeks.entry(week).or_default().push(task.timing);
    }
    let times: Vec<TaskTiming> = covered.iter().map(|task| task.timing).collect();

    StatusTiming {
        milestones: milestones
            .into_iter()
            .filter_map(|(milestone, times)| {
                summarize(&times).map(|timing| MilestoneTiming { milestone, timing })
            })
            .collect(),
        project: summarize(&times),
        weeks: weeks
            .into_iter()
            .filter_map(|(week, times)| {
                summarize(&times).map(|timing| WeekTiming {
                    timing,
                    week_ms: since_ms + week * WEEK_MS,
                })
            })
            .collect(),
    }
}

/// Returns the spreads of `times`, or none for no task.
#[must_use]
pub fn summarize(times: &[TaskTiming]) -> Option<Timing> {
    let spread_of =
        |value: fn(&TaskTiming) -> Option<u64>| spread(times.iter().filter_map(value).collect());
    let blocked_tasks = times.iter().filter(|time| time.blocked_ms > 0).count();

    Some(Timing {
        blocked_ms: spread_of(|time| Some(time.blocked_ms))?,
        blocked_tasks: u64::try_from(blocked_tasks).unwrap_or(u64::MAX),
        churn: spread_of(|time| Some(time.churn))?,
        cycle_ms: spread_of(|time| time.cycle_ms),
        lead_ms: spread_of(|time| Some(time.lead_ms))?,
        tasks: u64::try_from(times.len()).unwrap_or(u64::MAX),
        waiting_ms: spread_of(|time| time.waiting_ms),
    })
}

/// Returns the median of `values`, the value at rank `ceil(n / 2)` of the `n`
/// sorted ones, or none for no value.
#[must_use]
pub fn median(mut values: Vec<u64>) -> Option<u64> {
    values.sort_unstable();

    at_rank(&values, values.len().div_ceil(2))
}

/// Returns the value at the 1-based `rank` of the sorted `values`, or none
/// for no value.
fn at_rank(sorted: &[u64], rank: usize) -> Option<u64> {
    sorted.get(rank.max(1) - 1).copied()
}

/// Returns the median and the 90th percentile of `values`, by nearest rank, or
/// none for no value.
fn spread(mut values: Vec<u64>) -> Option<Spread> {
    values.sort_unstable();
    let count = values.len();

    Some(Spread {
        median: at_rank(&values, count.div_ceil(2))?,
        p90: at_rank(&values, (count * 9).div_ceil(10))?,
    })
}

#[cfg(test)]
#[path = "timing_test.rs"]
mod tests;
