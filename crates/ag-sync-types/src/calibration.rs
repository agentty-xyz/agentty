//! The calibration of the human-input forecasts: what happened to the tasks
//! that closed, by the level each was forecast, which Sync's status and a
//! front end's in-memory adapter both compute by.
//!
//! The actual side is the block, which `timing` already derives from the log;
//! nothing is stored for a comparison.

use crate::human_input::Level;
use crate::limit::STATUS_SURPRISES;
use crate::model::{EventKind, ForecastLevel, ForecastRow, StatusForecast, Surprise};
use crate::timing::{TaskTiming, median, window_start_ms};

/// A task that closed, done or canceled: what the comparison needs of it.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Closed {
    /// Whether a person recorded an input for the task.
    pub answered: bool,
    /// When the task closed.
    pub closed_at_ms: u64,
    /// When the task was created.
    pub created_at_ms: u64,
    /// The level of its forecast, or none for a task that has none.
    pub level: Option<Level>,
    /// The kind and time of the events that name it, oldest first, of which
    /// blocks count.
    pub marks: Vec<(EventKind, u64)>,
    /// The number of the milestone it is filed under, if any.
    pub milestone: Option<u64>,
    /// Its number.
    pub number: u64,
    /// Its title.
    pub title: String,
}

/// The events a comparison reads of a closed task: its blocks and the end of
/// them.
pub const FORECAST_EVENT_KINDS: [EventKind; 2] = [EventKind::TaskBlocked, EventKind::TaskUnblocked];

/// What a closed task counts as in the comparison.
struct Outcome<'a> {
    blocked: bool,
    blocked_ms: u64,
    task: &'a Closed,
}

/// Returns the forecasts of `closed` tasks against what happened to them,
/// read at `now_ms`, covering those that closed within the window that ends
/// with the day of `now_ms`: a task that closed later counts as well.
#[must_use]
pub fn status_forecast(closed: &[Closed], now_ms: u64) -> StatusForecast {
    let since_ms = window_start_ms(now_ms);
    let outcomes: Vec<Outcome<'_>> = closed
        .iter()
        .filter(|task| task.closed_at_ms >= since_ms)
        .map(|task| Outcome {
            blocked: task
                .marks
                .iter()
                .any(|(kind, _)| *kind == EventKind::TaskBlocked),
            blocked_ms: TaskTiming::of(
                task.created_at_ms,
                Some(task.closed_at_ms),
                now_ms,
                task.marks.iter().copied(),
            )
            .blocked_ms,
            task,
        })
        .collect();
    let levels = ForecastLevel::ALL
        .into_iter()
        .map(|level| {
            let of_level: Vec<&Outcome<'_>> = outcomes
                .iter()
                .filter(|outcome| ForecastLevel::of(outcome.task.level) == level)
                .collect();
            let blocked: Vec<u64> = of_level
                .iter()
                .filter(|outcome| outcome.blocked)
                .map(|outcome| outcome.blocked_ms)
                .collect();

            ForecastRow {
                answered: count(
                    of_level
                        .iter()
                        .filter(|outcome| outcome.task.answered)
                        .count(),
                ),
                blocked: count(blocked.len()),
                level,
                median_blocked_ms: median(blocked),
                tasks: count(of_level.len()),
            }
        })
        .collect();
    let mut surprising: Vec<&Outcome<'_>> = outcomes
        .iter()
        .filter(|outcome| outcome.blocked && matches!(outcome.task.level, None | Some(Level::None)))
        .collect();
    surprising
        .sort_by_key(|outcome| std::cmp::Reverse((outcome.task.closed_at_ms, outcome.task.number)));

    StatusForecast {
        levels,
        surprises: surprising
            .into_iter()
            .take(STATUS_SURPRISES)
            .map(|outcome| Surprise {
                blocked_ms: outcome.blocked_ms,
                closed_at_ms: outcome.task.closed_at_ms,
                level: ForecastLevel::of(outcome.task.level),
                milestone: outcome.task.milestone,
                number: outcome.task.number,
                title: outcome.task.title.clone(),
            })
            .collect(),
    }
}

fn count(len: usize) -> u64 {
    u64::try_from(len).unwrap_or(u64::MAX)
}

#[cfg(test)]
#[path = "calibration_test.rs"]
mod tests;
