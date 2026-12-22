//! The notice that a task's time box has passed: when a store appends the
//! `time_box_passed` event, and what the writer is told. The box itself, its
//! end, is [`ag_sync_types::time_box::ends_at`].

use ag_sync_types::model::TaskKind;

use crate::domain::task::{TaskEntry, TaskStatus};

/// A time box that passed, which a write of the task's holder noticed.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Passed {
    /// When the box ended, in Unix epoch milliseconds.
    pub ends_at_ms: u64,
    /// The kind of the task, which decides how it is finished.
    pub kind: TaskKind,
    /// When the write that noticed it happened.
    pub noticed_at_ms: u64,
}

impl Passed {
    /// Returns how long the box had been over when the write noticed it.
    pub fn over_ms(self) -> u64 {
        self.noticed_at_ms.saturating_sub(self.ends_at_ms)
    }
}

/// Decides whether a write of the account `writer_id` at `now_ms` to `entry`
/// appends `time_box_passed`, given `last_passed_ms`, when the task's latest
/// `time_box_passed` event happened.
///
/// It does when the task is open and held by `writer_id`, its time box has
/// ended, and no such event happened since the box's current end: so a box
/// that was raised, and passes again, is noticed again, and a box that
/// stays passed is noticed once.
pub fn due(
    entry: &TaskEntry,
    writer_id: u64,
    last_passed_ms: Option<u64>,
    now_ms: u64,
) -> Option<Passed> {
    let holder = entry.hold.as_ref()?;
    if entry.task.status != TaskStatus::Open || holder.account.github_id != writer_id {
        return None;
    }
    let ends_at_ms = entry.time_box_ends_at_ms()?;
    let noticed = last_passed_ms.is_some_and(|at_ms| at_ms >= ends_at_ms);
    if now_ms < ends_at_ms || noticed {
        return None;
    }

    Some(Passed {
        ends_at_ms,
        kind: entry.task.kind,
        noticed_at_ms: now_ms,
    })
}

#[cfg(test)]
#[path = "time_box_test.rs"]
mod tests;
