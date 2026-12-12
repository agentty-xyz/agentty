//! A scripted snapshot adapter for tests and local runs: it serves only the
//! trees and reasons it is given and reads nothing else.

use std::collections::HashMap;
use std::path::PathBuf;

use async_trait::async_trait;

use super::port::{RepositorySnapshots, Snapshot, Unavailable};

/// An adapter that answers each repository from a script, matched without
/// regard to case. A repository it was not given is not served.
#[derive(Default)]
pub struct FakeSnapshots {
    answers: HashMap<String, Result<(PathBuf, String), Unavailable>>,
}

impl FakeSnapshots {
    /// Returns an adapter that serves nothing.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Serves the tree at `root`, which holds `commit`, as `repository`.
    #[must_use]
    pub fn serving(
        mut self,
        repository: &str,
        root: impl Into<PathBuf>,
        commit: impl Into<String>,
    ) -> Self {
        self.answers.insert(
            repository.to_ascii_lowercase(),
            Ok((root.into(), commit.into())),
        );

        self
    }

    /// Answers `reason` for `repository`.
    #[must_use]
    pub fn refusing(mut self, repository: &str, reason: Unavailable) -> Self {
        self.answers
            .insert(repository.to_ascii_lowercase(), Err(reason));

        self
    }
}

#[async_trait]
impl RepositorySnapshots for FakeSnapshots {
    async fn snapshot(&self, repository: &str) -> Result<Snapshot, Unavailable> {
        match self.answers.get(&repository.to_ascii_lowercase()) {
            Some(Ok((root, commit))) => Ok(Snapshot::new(root, commit)),
            Some(Err(reason)) => Err(*reason),
            None => Err(Unavailable::NotServed),
        }
    }
}

#[cfg(test)]
#[path = "fake_test.rs"]
mod tests;
