//! The rules of a checkpoint, a task that stands for work not planned yet,
//! which Sync's stores and its readers both decide by:
//! how deep a task may be before it must be a checkpoint, what finishing a
//! checkpoint needs, and which dependencies its finish adds to the tasks
//! that waited on it.

use std::collections::{BTreeMap, BTreeSet};

use crate::dependency::{Change, Cycle, Edge, Subject, closes_cycle};
use crate::limit::{DEPENDENCIES_MAX, PLANNING_HORIZON};
use crate::link::is_pull_request;
use crate::model::TaskKind;
use crate::roadmap::{implied, waves};

/// A project's open tasks and the dependencies between them, as the
/// planning horizon reads them; an edge to a task outside `tasks` counts
/// for nothing.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct OpenGraph {
    /// The dependencies; each is followed only when both its tasks are open.
    pub edges: Vec<Edge>,
    /// The open tasks.
    pub tasks: BTreeSet<u64>,
}

impl OpenGraph {
    /// Returns the graph with the new open tasks of `created`, each a number
    /// and the numbers it depends on.
    #[must_use]
    pub fn with_created<'task>(
        &self,
        created: impl IntoIterator<Item = (u64, &'task [u64])>,
    ) -> Self {
        let mut after = self.clone();
        for (number, depends_on) in created {
            after.tasks.insert(number);
            after.edges.extend(depends_on.iter().map(|target| Edge {
                depends_on: *target,
                task: number,
            }));
        }

        after
    }

    /// Returns the graph after `change` of task `number`'s dependencies:
    /// without the ones it removes and with the ones it adds.
    #[must_use]
    pub fn with_change(&self, number: u64, change: &Change) -> Self {
        let mut after = self.clone();
        after
            .edges
            .retain(|edge| edge.task != number || !change.removed.contains(&edge.depends_on));
        after.edges.extend(change.added.iter().map(|added| Edge {
            depends_on: *added,
            task: number,
        }));

        after
    }

    /// Returns the depth of every open task: the longest chain of open tasks
    /// it waits on, which is its wave.
    pub fn depths(&self) -> BTreeMap<u64, u64> {
        waves(&self.tasks, &self.edges)
    }

    /// Returns the implied dependencies of each open task that has one, by
    /// [`implied`]: the open tasks it depends on directly that it already
    /// reaches through another open task it depends on.
    pub fn implied(&self) -> BTreeMap<u64, Vec<u64>> {
        implied(&self.tasks, &self.edges, &self.depths())
    }

    /// Returns whether `edge`, between two open tasks, is implied once this
    /// graph holds it, as it may already: whether its dependent reaches the
    /// task it depends on through another open task it depends on, so the
    /// edge orders nothing that path does not. An edge whose dependent is
    /// in a cycle or waits on one, or that would close a cycle, counts for
    /// nothing, so it is not.
    pub fn implies(&self, edge: Edge) -> bool {
        let mut with = self.clone();
        if !with.edges.contains(&edge) {
            with.edges.push(edge);
        }

        with.implied()
            .get(&edge.task)
            .is_some_and(|implied| implied.contains(&edge.depends_on))
    }
}

/// A task that is no checkpoint and that a change would take past the
/// planning horizon.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PastHorizon {
    /// How many open tasks its longest chain holds before it.
    pub depth: u64,
    /// The open task its longest chain starts from.
    pub from: u64,
    /// The task.
    pub task: u64,
}

impl PastHorizon {
    /// Returns the refusal's text, which names `field`, the argument that
    /// would take the task past the horizon, first.
    pub fn message_for(&self, field: &str) -> String {
        format!(
            "{field} would put #{task} after a chain of {depth} open tasks from #{from}, past the \
             planning horizon of {PLANNING_HORIZON}: make #{task} a checkpoint with \
             kind=checkpoint, or plan only up to a checkpoint and leave the rest to it",
            task = self.task,
            depth = self.depth,
            from = self.from,
        )
    }
}

impl PastHorizon {
    /// Returns the refusal's text of making this task, a checkpoint, another
    /// kind, which names `kind` first.
    pub fn message_for_kind(&self) -> String {
        format!(
            "kind must stay checkpoint: #{task} comes after a chain of {depth} open tasks from \
             #{from}, past the planning horizon of {PLANNING_HORIZON}; keep #{task} a checkpoint, \
             or first remove the dependencies that put it past {PLANNING_HORIZON}",
            task = self.task,
            depth = self.depth,
            from = self.from,
        )
    }
}

/// Checks a change from `before` to `after` against the planning horizon:
/// no open task of `after` that `is_checkpoint` denies may be deeper than
/// [`PLANNING_HORIZON`] and deeper than it was in `before`, where a task
/// `before` lacks was at depth 0. A task already deeper stays allowed.
///
/// # Errors
///
/// Returns the shallowest such task, the lowest-numbered among equals.
pub fn check_horizon(
    before: &OpenGraph,
    after: &OpenGraph,
    is_checkpoint: impl Fn(u64) -> bool,
) -> Result<(), PastHorizon> {
    let old = before.depths();
    let new = after.depths();
    let past = new
        .iter()
        .filter(|(task, depth)| {
            **depth > PLANNING_HORIZON
                && **depth > old.get(task).copied().unwrap_or_default()
                && !is_checkpoint(**task)
        })
        .min_by_key(|(task, depth)| (**depth, **task));

    match past {
        Some((task, depth)) => Err(PastHorizon {
            depth: *depth,
            from: chain_start(*task, &new, after),
            task: *task,
        }),
        None => Ok(()),
    }
}

/// Checks `change` of task `number`'s dependencies, from `before`, against
/// the planning horizon by [`check_horizon`]: it may take neither the task
/// nor an open task that depends on it past the horizon, unless
/// `is_checkpoint` says that task is a checkpoint. Only an added dependency
/// on an open task can deepen one, so a change without one is not checked.
///
/// # Errors
///
/// Returns the first task [`check_horizon`] finds past the horizon.
pub fn check_change(
    before: &OpenGraph,
    number: u64,
    change: &Change,
    is_checkpoint: impl Fn(u64) -> bool,
) -> Result<(), PastHorizon> {
    if change.added_open.is_empty() {
        return Ok(());
    }
    check_horizon(before, &before.with_change(number, change), is_checkpoint)
}

/// Returns task `task` of `graph` when it is deeper than
/// [`PLANNING_HORIZON`], so it must stay a checkpoint.
pub fn past_horizon(graph: &OpenGraph, task: u64) -> Option<PastHorizon> {
    let depths = graph.depths();
    let depth = depths.get(&task).copied().unwrap_or_default();

    (depth > PLANNING_HORIZON).then(|| PastHorizon {
        depth,
        from: chain_start(task, &depths, graph),
        task,
    })
}

/// Returns the open task the longest chain before `task` starts from: from
/// `task`, the lowest-numbered open task it depends on whose depth is one
/// less, until a task of depth 0, or one a cycle left over.
fn chain_start(task: u64, depths: &BTreeMap<u64, u64>, graph: &OpenGraph) -> u64 {
    let mut at = task;
    while let Some(depth) = depths.get(&at).copied().filter(|depth| *depth > 0) {
        let earlier = graph
            .edges
            .iter()
            .filter(|edge| edge.task == at && depths.get(&edge.depends_on) == Some(&(depth - 1)))
            .map(|edge| edge.depends_on)
            .min();
        match earlier {
            Some(earlier) => at = earlier,
            None => break,
        }
    }

    at
}

/// Checks that a start of work may take over task `number` of kind `kind`:
/// a checkpoint is planned through the MCP tools, never taken over by a start
/// of work.
///
/// # Errors
///
/// Returns the refusal's text, which names `takeover`, for a checkpoint.
pub fn check_takeover(number: u64, kind: TaskKind) -> Result<(), String> {
    if kind == TaskKind::Checkpoint {
        return Err(format!(
            "takeover names #{number}, a checkpoint, which is planned through the MCP tools: \
             claim it with claim_task from an agent"
        ));
    }

    Ok(())
}

/// Checks the finish of task `number` of kind `kind`, which `produced`
/// tasks follow up, `open` of them open, with `nothing_needed` and
/// `result_url`: a checkpoint needs a produced task or `nothing_needed`,
/// which no open produced task may contradict, and leads to no pull
/// request; `nothing_needed` is for a checkpoint only.
///
/// # Errors
///
/// Returns the refusal's text, which names the field first.
pub fn check_finish(
    number: u64,
    kind: TaskKind,
    (produced, open): (usize, usize),
    nothing_needed: bool,
    result_url: Option<&str>,
) -> Result<(), String> {
    if kind != TaskKind::Checkpoint {
        return if nothing_needed {
            Err(format!(
                "nothing_needed is for a checkpoint only, and #{number} is a {}: finish it \
                 without nothing_needed",
                kind.as_str()
            ))
        } else {
            Ok(())
        };
    }
    if result_url.is_some_and(is_pull_request) {
        return Err(format!(
            "result_url names a pull request, and checkpoint #{number} leads to none: give the \
             plan or no result_url"
        ));
    }
    if nothing_needed && open > 0 {
        let follow = if open == 1 {
            "open task follows"
        } else {
            "open tasks follow"
        };
        return Err(format!(
            "nothing_needed is true but {open} {follow} #{number} up: finish it without \
             nothing_needed"
        ));
    }
    if produced == 0 && !nothing_needed {
        return Err(format!(
            "nothing_needed must be true to finish checkpoint #{number}, which produced no task: \
             file its tasks with follows_up={number} while you hold it, or say in the summary why \
             none is needed"
        ));
    }

    Ok(())
}

/// Why a checkpoint's finish cannot add its dependents' dependencies.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum RewireRefused {
    /// The dependent would depend on `count` tasks, more than
    /// [`DEPENDENCIES_MAX`].
    TooManyDependencies {
        /// How many tasks it would depend on.
        count: usize,
        /// The dependent.
        task: u64,
    },
    /// An added dependency would close this cycle.
    Cycle(Cycle),
}

impl RewireRefused {
    /// Returns the refusal's text of the finish of checkpoint `checkpoint`;
    /// a cycle's holds task numbers only.
    pub fn message(&self, checkpoint: u64) -> String {
        match self {
            Self::TooManyDependencies { count, task } => format!(
                "finishing #{checkpoint} would make #{task} depend on {count} tasks, and a task \
                 depends on at most {DEPENDENCIES_MAX}: remove the dependencies of #{task} that \
                 no longer hold first"
            ),
            Self::Cycle(cycle) => {
                let mut text = format!(
                    "finishing #{checkpoint} would make #{task} depend on #{target}, which \
                     reaches #{task}",
                    task = cycle.task,
                    target = cycle.depends_on,
                );
                if !cycle.between.is_empty() {
                    text.push_str(" through ");
                    text.push_str(&Cycle::between_text(Subject::Task, &cycle.between));
                }
                text.push_str(
                    ": remove one of the dependencies on that path, or refile the produced tasks \
                     without it, then finish",
                );

                text
            }
        }
    }
}

/// Returns the dependencies the finish of checkpoint `checkpoint` adds: each
/// open task that depends on it comes to depend on its last produced tasks,
/// those of `produced`, the open tasks that follow it up, that no other of
/// them depends on, unless it depends on one already or is a produced task
/// itself. `edges` are
/// every dependency whose dependent is open, the checkpoint's own included,
/// which the checkpoint's finish leaves out of the cycle search.
///
/// # Errors
///
/// Returns the first dependent that would pass [`DEPENDENCIES_MAX`], by
/// number, and otherwise a cycle that the added dependencies, all of them
/// added, would close.
pub fn rewire(
    checkpoint: u64,
    produced: &BTreeSet<u64>,
    edges: &[Edge],
) -> Result<Vec<Edge>, RewireRefused> {
    let last: Vec<u64> = produced
        .iter()
        .filter(|candidate| {
            !edges
                .iter()
                .any(|edge| edge.depends_on == **candidate && produced.contains(&edge.task))
        })
        .copied()
        .collect();
    let dependents: BTreeSet<u64> = edges
        .iter()
        .filter(|edge| edge.depends_on == checkpoint && !produced.contains(&edge.task))
        .map(|edge| edge.task)
        .collect();
    let mut added = Vec::new();
    for dependent in &dependents {
        let current: BTreeSet<u64> = edges
            .iter()
            .filter(|edge| edge.task == *dependent)
            .map(|edge| edge.depends_on)
            .collect();
        let new: Vec<u64> = last
            .iter()
            .filter(|last| !current.contains(last))
            .copied()
            .collect();
        let count = current.len() + new.len();
        if count > DEPENDENCIES_MAX {
            return Err(RewireRefused::TooManyDependencies {
                count,
                task: *dependent,
            });
        }
        added.extend(new.into_iter().map(|depends_on| Edge {
            depends_on,
            task: *dependent,
        }));
    }
    let graph: Vec<Edge> = edges
        .iter()
        .filter(|edge| edge.task != checkpoint)
        .chain(&added)
        .copied()
        .collect();
    for dependent in &dependents {
        let targets: Vec<u64> = added
            .iter()
            .filter(|edge| edge.task == *dependent)
            .map(|edge| edge.depends_on)
            .collect();
        if let Some(cycle) = closes_cycle(*dependent, &targets, &graph, |_| true) {
            return Err(RewireRefused::Cycle(cycle));
        }
    }

    Ok(added)
}

#[cfg(test)]
#[path = "checkpoint_test.rs"]
mod tests;
