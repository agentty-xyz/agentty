//! A change of a task's dependencies, decided by the rules of
//! [`ag_sync_types::dependency`], which every store
//! shares, with their refusals as Sync's, and what a task waits on.

use std::collections::{BTreeMap, BTreeSet};

use ag_sync_types::checkpoint::OpenGraph;
use ag_sync_types::dependency::{self, Change, Edge, Refused, Status};
use ag_sync_types::roadmap::{self, Unmet};

use crate::domain::refusal::Refusal;
use crate::domain::task::{Task, TaskStatus};

/// What a new dependency costs the work that can run in parallel. Sync
/// answers it to the filer after the change and never refuses the change
/// for it: it stores no reason for a dependency, so only the filer can
/// judge whether the task's idea needs it.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Cost {
    /// The dependency is a step of the project's longest open chain, which
    /// the change made longer: `was` tasks long before it, `now` after.
    Lengthens {
        /// The dependency.
        edge: Edge,
        /// How many tasks the longest open chain holds after the change.
        now: u64,
        /// How many it held before.
        was: u64,
    },
    /// Its task already reaches the task it depends on through `by`,
    /// another open task it depends on, so it adds no order.
    Implied {
        /// The lowest-numbered such open task.
        by: u64,
        /// The dependency.
        edge: Edge,
    },
}

impl Cost {
    /// Returns the dependency it is the cost of.
    pub fn edge(&self) -> Edge {
        match self {
            Self::Lengthens { edge, .. } | Self::Implied { edge, .. } => *edge,
        }
    }
}

/// Returns what each dependency a change from `before` to `after` adds
/// costs, ordered by task and then by the task it depends on. A dependency
/// between open tasks that [`OpenGraph::implied`] finds implied in `after`
/// costs [`Cost::Implied`]; one that is a step of a longest open chain of
/// `after`, when that chain holds more tasks than the longest of `before`,
/// costs [`Cost::Lengthens`]. A task `after` adds counts in `before` as a
/// chain of its own, so a project's first dependency lengthens a chain of
/// one. Any other dependency, including one on a closed task, costs nothing
/// and is left out.
pub fn costs(before: &OpenGraph, after: &OpenGraph) -> Vec<Cost> {
    let present: BTreeSet<&Edge> = before.edges.iter().collect();
    let added: BTreeSet<(u64, u64)> = after
        .edges
        .iter()
        .filter(|edge| {
            !present.contains(edge)
                && after.tasks.contains(&edge.task)
                && after.tasks.contains(&edge.depends_on)
        })
        .map(|edge| (edge.task, edge.depends_on))
        .collect();
    if added.is_empty() {
        return Vec::new();
    }
    let depths = after.depths();
    let implied = after.implied();
    let reversed: Vec<Edge> = after
        .edges
        .iter()
        .map(|edge| Edge {
            depends_on: edge.task,
            task: edge.depends_on,
        })
        .collect();
    // The longest chain of open tasks that wait on each task, above it.
    let heights = roadmap::waves(&after.tasks, &reversed);
    // Any added dependency joins two open tasks, so `after` holds a chain
    // of at least one task even when `before` holds none.
    let was = longest(&before.depths()).max(1);
    let now = longest(&depths);
    let depth = |number: u64| depths.get(&number).copied().unwrap_or_default();
    let height = |number: u64| heights.get(&number).copied().unwrap_or_default();

    added
        .into_iter()
        .filter_map(|(task, depends_on)| {
            let edge = Edge { depends_on, task };
            if implied
                .get(&edge.task)
                .is_some_and(|implied| implied.contains(&edge.depends_on))
            {
                return Some(Cost::Implied {
                    by: through(after, edge),
                    edge,
                });
            }
            let on_chain = depth(edge.depends_on) + 1 == depth(edge.task)
                && depth(edge.task) + height(edge.task) + 1 == now;

            (on_chain && now > was).then_some(Cost::Lengthens { edge, now, was })
        })
        .collect()
}

/// Returns how many tasks the longest chain of `depths` holds.
fn longest(depths: &BTreeMap<u64, u64>) -> u64 {
    depths.values().max().map_or(0, |deepest| deepest + 1)
}

/// Returns the lowest-numbered open task that `edge`'s task depends on in
/// `graph`, other than the one `edge` names, from which the open
/// dependencies reach that one; for an `edge` that is not implied, the task
/// it names.
fn through(graph: &OpenGraph, edge: Edge) -> u64 {
    let mut targets: BTreeMap<u64, Vec<u64>> = BTreeMap::new();
    let open = graph
        .edges
        .iter()
        .filter(|open| graph.tasks.contains(&open.task) && graph.tasks.contains(&open.depends_on));
    for open in open {
        targets.entry(open.task).or_default().push(open.depends_on);
    }
    let reaches = |from: u64| {
        let mut seen = BTreeSet::new();
        let mut stack = vec![from];
        while let Some(at) = stack.pop() {
            if at == edge.depends_on {
                return true;
            }
            if seen.insert(at) {
                stack.extend(targets.get(&at).into_iter().flatten());
            }
        }

        false
    };

    targets
        .get(&edge.task)
        .into_iter()
        .flatten()
        .copied()
        .filter(|other| *other != edge.depends_on && reaches(*other))
        .min()
        .unwrap_or(edge.depends_on)
}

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
