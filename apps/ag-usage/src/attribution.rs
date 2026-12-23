//! Which task a run worked on, from the tasks that its claim-bearing calls
//! name, or else its brief.

use std::collections::BTreeSet;

use crate::record::Run;

/// What a run worked on, as far as its records tell.
#[derive(Debug, Eq, PartialEq)]
pub(crate) enum Attribution {
    /// Only tasks of another project.
    Elsewhere,
    /// Several tasks. Those of the reported project are listed.
    Several(BTreeSet<u64>),
    /// This task of the reported project.
    Task(u64),
    /// Nothing names a task.
    Unnamed,
}

impl Attribution {
    /// Returns what `run` worked on, for reports to the project with the key
    /// `project`. A call that gives no project counts as one of it.
    ///
    /// The brief counts only for a run without a claim-bearing call.
    pub(crate) fn of(run: &Run, project: &str) -> Self {
        if run.claims.is_empty() {
            return Self::among(run.brief.iter().copied().collect());
        }
        let named: BTreeSet<(Option<&str>, u64)> = run
            .claims
            .iter()
            .map(|claim| {
                let elsewhere = claim.project.as_deref().filter(|key| *key != project);

                (elsewhere, claim.number)
            })
            .collect();
        let here: BTreeSet<u64> = named
            .iter()
            .filter(|(elsewhere, _)| elsewhere.is_none())
            .map(|(_, number)| *number)
            .collect();
        if here.is_empty() {
            return Self::Elsewhere;
        }
        if named.len() > here.len() {
            return Self::Several(here);
        }

        Self::among(here)
    }

    /// Returns the attribution to `tasks`, the only ones named.
    fn among(tasks: BTreeSet<u64>) -> Self {
        match (tasks.first(), tasks.len()) {
            (None, _) => Self::Unnamed,
            (Some(task), 1) => Self::Task(*task),
            _ => Self::Several(tasks),
        }
    }

    /// Returns the tasks that an earlier report of `run` may be on, though it
    /// no longer belongs there: a run is on one task at first, by its brief or
    /// its first claim, and may name another later. A call that was to take
    /// its first claim counted while it had no answer, also if Sync then
    /// refused it.
    pub(crate) fn outgrown(&self, run: &Run, project: &str) -> BTreeSet<u64> {
        let first = run
            .claims
            .first()
            .into_iter()
            .chain(&run.refused)
            .filter(|claim| claim.project.as_deref().is_none_or(|key| key == project))
            .map(|claim| claim.number);
        let briefed = match Self::among(run.brief.iter().copied().collect()) {
            Self::Task(task) => Some(task),
            _ => None,
        };

        first
            .chain(briefed)
            .filter(|task| *self != Self::Task(*task))
            .collect()
    }
}

#[cfg(test)]
#[path = "attribution_test.rs"]
mod tests;
