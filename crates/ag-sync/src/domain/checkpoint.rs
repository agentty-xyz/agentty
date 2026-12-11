//! A checkpoint's rules, decided by [`ag_sync_types::checkpoint`], which
//! every store shares, with their refusals as Sync's: the
//! planning horizon, what a checkpoint's finish needs, and the dependencies
//! that finish adds.

use std::collections::BTreeSet;

use ag_sync_types::checkpoint::{self, OpenGraph, RewireRefused};
use ag_sync_types::dependency::{Change, Edge};
use ag_sync_types::model::TaskKind;

use crate::domain::refusal::Refusal;
use crate::domain::task::{Finish, Task, TaskStatus};

/// Returns `graph` with the new open tasks of `created`, each a number and
/// the numbers it depends on.
pub fn with_created<'task>(
    graph: &OpenGraph,
    created: impl IntoIterator<Item = (u64, &'task [u64])>,
) -> OpenGraph {
    graph.with_created(created)
}

/// Refuses a change from `before` to `after` that takes a task that
/// `is_checkpoint` denies past the planning horizon, by
/// [`checkpoint::check_horizon`]; `field` names the argument and `position`
/// the place of a task in its `create_tasks` call.
///
/// # Errors
///
/// Returns [`Refusal::Invalid`] naming `field`, the task, its depth, and
/// where its longest chain starts.
pub fn check_horizon(
    before: &OpenGraph,
    after: &OpenGraph,
    is_checkpoint: impl Fn(u64) -> bool,
    field: &str,
    position: impl Fn(u64) -> Option<usize>,
) -> Result<(), Refusal> {
    checkpoint::check_horizon(before, after, is_checkpoint).map_err(|past| {
        let refusal = Refusal::Invalid(past.message_for(field));
        match position(past.task) {
            Some(position) => refusal.at(position),
            None => refusal,
        }
    })
}

/// Refuses `change` of task `number`'s dependencies when, from `before`,
/// it would take the task, or an open task that depends on it, past the
/// planning horizon though `is_checkpoint` denies it is a checkpoint, by
/// [`checkpoint::check_change`].
///
/// # Errors
///
/// Returns [`Refusal::Invalid`] naming `add` and the first such task.
pub fn check_change(
    before: &OpenGraph,
    number: u64,
    change: &Change,
    is_checkpoint: impl Fn(u64) -> bool,
) -> Result<(), Refusal> {
    checkpoint::check_change(before, number, change, is_checkpoint)
        .map_err(|past| Refusal::Invalid(past.message_for("add")))
}

/// Refuses making `task`, a checkpoint deeper than the planning horizon in
/// `graph`, another kind than `kind`.
///
/// # Errors
///
/// Returns [`Refusal::Invalid`] naming `kind`.
pub fn check_kind(graph: &OpenGraph, task: &Task, kind: TaskKind) -> Result<(), Refusal> {
    if task.kind != TaskKind::Checkpoint || kind == TaskKind::Checkpoint {
        return Ok(());
    }

    match checkpoint::past_horizon(graph, task.number) {
        Some(past) => Err(Refusal::Invalid(past.message_for_kind())),
        None => Ok(()),
    }
}

/// Checks the finish of `task`, which the tasks of `produced` follow up,
/// each a number and what it is stored as, with `finish`, by
/// [`checkpoint::check_finish`].
///
/// # Errors
///
/// Returns [`Refusal::Invalid`] naming `nothing_needed` or `result_url`.
pub fn check_finish(
    task: &Task,
    produced: &[(u64, TaskStatus)],
    finish: &Finish,
) -> Result<(), Refusal> {
    checkpoint::check_finish(
        task.number,
        task.kind,
        (produced.len(), open_numbers(produced).len()),
        finish.nothing_needed,
        finish.result_url.as_deref(),
    )
    .map_err(Refusal::Invalid)
}

/// Returns the dependencies the finish of checkpoint `number` adds to its
/// open dependents, by [`checkpoint::rewire`], from `produced`, its open
/// produced tasks, and `edges`, every dependency whose dependent is open.
///
/// # Errors
///
/// Returns [`Refusal::DependencyCycle`] for a cycle, and
/// [`Refusal::Invalid`] for a dependent that would pass its limit.
pub fn rewire(number: u64, produced: &BTreeSet<u64>, edges: &[Edge]) -> Result<Vec<Edge>, Refusal> {
    checkpoint::rewire(number, produced, edges).map_err(|refused| match &refused {
        RewireRefused::Cycle(_) => Refusal::DependencyCycle(refused.message(number)),
        RewireRefused::TooManyDependencies { .. } => Refusal::Invalid(refused.message(number)),
    })
}

/// Returns the open ones of `tasks`, each a number and what it is stored
/// as.
pub fn open_numbers(tasks: &[(u64, TaskStatus)]) -> BTreeSet<u64> {
    tasks
        .iter()
        .filter(|(_, status)| *status == TaskStatus::Open)
        .map(|(number, _)| *number)
        .collect()
}

#[cfg(test)]
#[path = "checkpoint_test.rs"]
mod tests;
