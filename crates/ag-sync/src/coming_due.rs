//! When something of each project comes due that no write marks, kept in
//! memory: a restart reads it from the store again.

use std::collections::BTreeMap;
use std::sync::{Mutex, MutexGuard, PoisonError};

use crate::domain::project::ProjectId;

/// When the next notice of one kind comes due in each project, by key, for the
/// projects where one does. The worker reads a project again then.
#[derive(Debug, Default)]
pub(crate) struct ComingDue(Mutex<BTreeMap<String, u64>>);

impl ComingDue {
    /// Keeps `due_at_ms` as when the next notice of `project` comes due, or
    /// that none does.
    pub(crate) fn note(&self, project: &ProjectId, due_at_ms: Option<u64>) {
        let mut coming = self.coming();
        match due_at_ms {
            Some(at_ms) => coming.insert(project.key.as_str().to_owned(), at_ms),
            None => coming.remove(project.key.as_str()),
        };
    }

    /// Returns whether the next notice of `project` came due by `now_ms`.
    pub(crate) fn is_due(&self, project: &ProjectId, now_ms: u64) -> bool {
        self.coming()
            .get(project.key.as_str())
            .is_some_and(|at_ms| *at_ms <= now_ms)
    }

    /// Returns when the next notice of any project comes due, if one does.
    pub(crate) fn earliest_ms(&self) -> Option<u64> {
        self.coming().values().min().copied()
    }

    /// Returns the times, locked.
    fn coming(&self) -> MutexGuard<'_, BTreeMap<String, u64>> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }
}
