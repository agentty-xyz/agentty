//! A change of a task's dependencies, decided by the rules of
//! [`ag_sync_types::dependency`], which every store
//! shares, with their refusals as Sync's, and what a task waits on.

use std::collections::BTreeMap;

use ag_sync_types::dependency::{self, Change, Edge, Refused, Status};
use ag_sync_types::roadmap::Unmet;

use crate::domain::refusal::Refusal;
use crate::domain::task::{Task, TaskStatus};

/// The numbers a change of a task's dependencies names.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct DependencyChange {
    /// Numbers the task begins to depend on.
    pub add: Vec<u64>,
    /// Numbers the task stops depending on.
    pub remove: Vec<u64>,
}

/// Decides `change` of `task`, which depends on `current`, where `status`
/// answers what a number of the project is stored as, or `None` for one
/// that names no task: every rule but the cycle, which [`check_cycle`]
/// decides.
///
/// # Errors
///
/// Returns [`Refusal::TaskClosed`] for a closed task, and
/// [`Refusal::Invalid`] naming `add` or `remove` for any other rule the
/// change breaks.
pub fn plan(
    task: &Task,
    current: &[u64],
    change: &DependencyChange,
    status: impl Fn(u64) -> Option<TaskStatus>,
) -> Result<Change, Refusal> {
    dependency::plan(
        task.number,
        rule_status(task.status),
        current,
        &change.add,
        &change.remove,
        |number| status(number).map(rule_status),
    )
    .map_err(|refused| match refused {
        Refused::TaskClosed => Refusal::TaskClosed {
            number: task.number,
            status: task.status,
        },
        Refused::Invalid(invalid) => Refusal::invalid(invalid.message()),
    })
}

/// Decides the `depends_on` of the task about to be created as `number`,
/// where `status` answers what a number of the project is stored as, or
/// `None` for one that names no task, and returns the numbers it depends
/// on, ascending. A new task closes no cycle.
///
/// # Errors
///
/// Returns [`Refusal::Invalid`] naming `depends_on` for any rule the
/// numbers break.
pub fn plan_new(
    number: u64,
    depends_on: &[u64],
    status: impl Fn(u64) -> Option<TaskStatus>,
) -> Result<Vec<u64>, Refusal> {
    dependency::plan_new(number, depends_on, |other| status(other).map(rule_status))
        .map_err(|invalid| Refusal::invalid(invalid.message_for("depends_on")))
}

/// Decides the dependencies of the tasks of one `create_tasks` call, the
/// first of which is created as `first`. Each of `planned` is a task's
/// `depends_on`, numbers of tasks that exist before the call, decided by
/// [`plan_new`] where `status` answers for them, and its `depends_on_new`,
/// positions counted from 1 of earlier tasks of the call, so a call holds
/// no cycle. Returns each task's dependencies, ascending.
///
/// # Errors
///
/// Returns [`Refusal::Invalid`] naming the task's position and the field:
/// for any rule `depends_on` breaks, for a position that is not an earlier
/// task of the call, and for more than
/// [`DEPENDENCIES_MAX`](ag_sync_types::limit::DEPENDENCIES_MAX) together.
pub fn plan_call(
    first: u64,
    planned: &[(&[u64], &[u64])],
    status: impl Fn(u64) -> Option<TaskStatus>,
) -> Result<Vec<Vec<u64>>, Refusal> {
    dependency::plan_call(first, planned, |number| status(number).map(rule_status))
        .map_err(|refused| Refusal::invalid(refused.message).at(refused.position))
}

/// Refuses `change` of task `number` when one of its added dependencies
/// already depends on the task through open tasks, by
/// [`dependency::closes_cycle`] over `edges`, of which only those whose
/// dependent `is_open` are followed.
///
/// # Errors
///
/// Returns [`Refusal::DependencyCycle`] with the cycle's text, which holds
/// task numbers only.
pub fn check_cycle(
    number: u64,
    change: &Change,
    edges: &[Edge],
    is_open: impl Fn(u64) -> bool,
) -> Result<(), Refusal> {
    match dependency::closes_cycle(number, &change.added_open, edges, is_open) {
        Some(cycle) => Err(Refusal::DependencyCycle(cycle.text())),
        None => Ok(()),
    }
}

/// Returns what each task of `rows` waits on, by [`Unmet::of`]: each row is
/// a task, a task it depends on, and what that task is stored as.
pub fn unmet_by_task(
    rows: impl IntoIterator<Item = (u64, u64, TaskStatus)>,
) -> BTreeMap<u64, Unmet> {
    let mut grouped: BTreeMap<u64, Vec<(u64, Status)>> = BTreeMap::new();
    for (task, depends_on, status) in rows {
        grouped
            .entry(task)
            .or_default()
            .push((depends_on, rule_status(status)));
    }

    grouped
        .into_iter()
        .map(|(task, dependencies)| (task, Unmet::of(dependencies)))
        .collect()
}

/// Returns the body of a dependency event: the other task, as `#12`.
pub fn event_body(other: u64) -> String {
    format!("#{other}")
}

/// Returns `status` as the shared rules read it.
pub fn rule_status(status: TaskStatus) -> Status {
    match status {
        TaskStatus::Open => Status::Open,
        TaskStatus::Done => Status::Done,
        TaskStatus::Canceled => Status::Canceled,
    }
}

#[cfg(test)]
#[path = "dependency_test.rs"]
mod tests;
