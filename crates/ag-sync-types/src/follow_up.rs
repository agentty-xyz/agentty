//! The rule of a follow-up: a task created because the work of a finished
//! one proved incomplete or wrong. A finished task never reopens, so a
//! follow-up may only name a task that is done or canceled.

use crate::model::{TaskKind, TaskState};

/// Checks that a new task may follow up task `follows_up`, whose state is
/// `state`, or `None` when the project has no such task.
///
/// # Errors
///
/// Returns the refusal's message, which names `follows_up`, for a task that
/// is still open or that does not exist.
pub fn check(follows_up: u64, state: Option<TaskState>) -> Result<(), String> {
    match state {
        Some(TaskState::Done | TaskState::Canceled) => Ok(()),
        Some(TaskState::Unclaimed | TaskState::InProgress | TaskState::Stale) => Err(format!(
            "follows_up must name a done or canceled task; #{follows_up} is still open: claim it, \
             or finish it, instead of following it up"
        )),
        None => Err(format!(
            "follows_up must name a task of this project; there is no #{follows_up}"
        )),
    }
}

/// Checks that a new task may follow up task `follows_up`, whose state is
/// `state` and kind `kind`, or `None` when the project has no such task: a
/// done or canceled task, as [`check`] says, or an open checkpoint, research
/// task, or review that the creator's account holds, `held_by_creator`, whose
/// produced task the new one is.
///
/// # Errors
///
/// Returns the refusal's message, which names `follows_up`, for a
/// checkpoint, research task, or review the creator does not hold, and as
/// [`check`] does otherwise.
pub fn check_by(
    follows_up: u64,
    state: Option<TaskState>,
    kind: TaskKind,
    held_by_creator: bool,
) -> Result<(), String> {
    match (state, kind) {
        (
            Some(TaskState::InProgress | TaskState::Stale),
            TaskKind::Checkpoint | TaskKind::Research | TaskKind::Review,
        ) if held_by_creator => Ok(()),
        (
            Some(TaskState::Unclaimed | TaskState::InProgress | TaskState::Stale),
            TaskKind::Checkpoint,
        ) => Err(format!(
            "follows_up names #{follows_up}, a checkpoint you do not hold: claim it, then file \
             the tasks it produces while you hold it"
        )),
        (
            Some(TaskState::Unclaimed | TaskState::InProgress | TaskState::Stale),
            TaskKind::Research,
        ) => Err(format!(
            "follows_up names #{follows_up}, a research task you do not hold: claim it, then file \
             the tasks its finding calls for while you hold it"
        )),
        (
            Some(TaskState::Unclaimed | TaskState::InProgress | TaskState::Stale),
            TaskKind::Review,
        ) => Err(format!(
            "follows_up names #{follows_up}, a review you do not hold: claim it, then file the \
             tasks its findings call for while you hold it"
        )),
        _ => check(follows_up, state),
    }
}

#[cfg(test)]
#[path = "follow_up_test.rs"]
mod tests;
