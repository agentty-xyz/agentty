//! Repairs: the open bugs that fix work which landed and turned out broken.
//! Nothing stores that a bug is one. It is derived from the bug's evidence
//! and from the task it follows up, so a bug that is canceled or changes its
//! kind is no repair any more. A few repairs at once come before all other
//! ready work, by [`take_first`], and [`crate::domain::guard`] keeps one
//! failure from being filed twice.

use std::collections::BTreeMap;

use ag_sync_types::limit::REPAIRS_FIRST_MAX;
use ag_sync_types::model::{TaskKind, TaskLink, TaskState, TaskSummary};

use crate::domain::task::{self, Task, TaskEntry, TaskStatus};

/// A task that a bug follows up, as far as a repair depends on it.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Followed {
    /// What the followed task was for.
    pub kind: TaskKind,
    /// Where the followed task stands.
    pub status: TaskStatus,
}

impl Followed {
    /// Returns whether the task is finished work that can turn out broken: a
    /// done task or bug. A checkpoint, a research task, and a review land
    /// nothing, so what follows one up is planned work, and a canceled task
    /// landed nothing either.
    pub fn landed(self) -> bool {
        self.status == TaskStatus::Done && matches!(self.kind, TaskKind::Task | TaskKind::Bug)
    }
}

impl From<&Task> for Followed {
    fn from(task: &Task) -> Self {
        Self {
            kind: task.kind,
            status: task.status,
        }
    }
}

/// A repair as a project's context lists it.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Repair {
    /// Where the failure was found, cleaned.
    pub found_in: TaskLink,
    /// The bug, whose [`TaskSummary::follows_up`] names the finished task.
    pub task: TaskSummary,
}

/// Returns the number of the finished task whose failure a new task of `kind`
/// reports: the one it follows up, `followed`, when the new task is a bug and
/// the followed one [`Followed::landed`].
pub fn reported(kind: TaskKind, followed: Option<&TaskEntry>) -> Option<u64> {
    followed
        .map(|entry| &entry.task)
        .filter(|task| kind == TaskKind::Bug && Followed::from(*task).landed())
        .map(|task| task.number)
}

/// Returns where each repair among the open tasks `open` was found, by its
/// number. `followed` holds the tasks that open bugs follow up, by number. A
/// bug without evidence is no repair.
pub fn evidence(open: &[TaskEntry], followed: &BTreeMap<u64, Followed>) -> BTreeMap<u64, TaskLink> {
    open.iter()
        .map(|entry| &entry.task)
        .filter(|task| task.kind == TaskKind::Bug)
        .filter(|task| {
            task.follows_up
                .and_then(|number| followed.get(&number))
                .is_some_and(|followed| followed.landed())
        })
        .filter_map(|task| Some((task.number, task::clean_link(task.found_in.as_ref()?))))
        .collect()
}

/// Takes the repairs that come before all other ready work out of `ready`,
/// the tasks that are ready to take, and returns them, the oldest first.
/// `evidence` holds every repair of the project, by [`evidence`], and `held`
/// the tasks that sessions hold and nothing blocks. At most
/// [`REPAIRS_FIRST_MAX`] repairs have priority at once: those being worked on
/// count, but not one whose claim is stale or marked held until a later date.
/// The other repairs stay in `ready`.
pub fn take_first(
    evidence: &BTreeMap<u64, TaskLink>,
    held: &[TaskSummary],
    ready: &mut Vec<TaskSummary>,
) -> Vec<Repair> {
    let working = held
        .iter()
        .filter(|task| evidence.contains_key(&task.number) && is_worked_on(task))
        .count();
    let first: BTreeMap<u64, &TaskLink> = ready
        .iter()
        .filter_map(|task| evidence.get_key_value(&task.number))
        .map(|(number, found_in)| (*number, found_in))
        .collect::<BTreeMap<u64, &TaskLink>>()
        .into_iter()
        .take(REPAIRS_FIRST_MAX.saturating_sub(working))
        .collect();
    let mut repairs = Vec::new();
    ready.retain(|task| {
        let found = first.get(&task.number);
        repairs.extend(found.map(|found_in| Repair {
            found_in: (*found_in).clone(),
            task: task.clone(),
        }));

        found.is_none()
    });
    repairs.sort_by_key(|repair| repair.task.number);

    repairs
}

/// Returns whether a session works on `task` now: its claim is neither stale
/// nor marked held until a later date.
fn is_worked_on(task: &TaskSummary) -> bool {
    task.state == TaskState::InProgress
        && task
            .holder
            .as_ref()
            .is_some_and(|holder| holder.held_until_ms.is_none())
}

#[cfg(test)]
#[path = "repair_test.rs"]
mod tests;
