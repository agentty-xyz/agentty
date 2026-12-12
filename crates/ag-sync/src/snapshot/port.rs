//! The snapshot port: what answers a read-only tree of one repository and the
//! commit it holds, or says why it cannot. The port names no forge, host, or
//! visibility rule; each adapter owns its own policy and may refuse any
//! repository.

use std::any::Any;
use std::error::Error;
use std::fmt::{self, Debug, Display, Formatter};
use std::path::{Path, PathBuf};

use async_trait::async_trait;

/// A read-only directory tree of one repository and the commit it holds.
///
/// The tree stays in place for as long as the value lives: an adapter that
/// extracts files somewhere temporary hands over what removes them with
/// [`Snapshot::keeping`], which is dropped with the snapshot. An adapter that
/// serves a directory that other programs change, such as a working tree,
/// says so: its files may then differ from `commit` and between two reads.
pub struct Snapshot {
    commit: String,
    keep: Option<Box<dyn Any + Send + Sync>>,
    root: PathBuf,
}

impl Snapshot {
    /// Returns the snapshot of the tree at `root` that holds `commit`.
    #[must_use]
    pub fn new(root: impl Into<PathBuf>, commit: impl Into<String>) -> Self {
        Self {
            commit: commit.into(),
            keep: None,
            root: root.into(),
        }
    }

    /// Returns the snapshot that drops `guard` when it is dropped itself, such
    /// as the handle of a temporary directory that holds the tree.
    #[must_use]
    pub fn keeping(mut self, guard: impl Any + Send + Sync) -> Self {
        self.keep = Some(Box::new(guard));

        self
    }

    /// Returns the commit the tree holds.
    #[must_use]
    pub fn commit(&self) -> &str {
        &self.commit
    }

    /// Returns the directory the tree is rooted at.
    #[must_use]
    pub fn root(&self) -> &Path {
        &self.root
    }
}

impl Debug for Snapshot {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("Snapshot")
            .field("commit", &self.commit)
            .field("root", &self.root)
            .field("keeps_a_guard", &self.keep.is_some())
            .finish()
    }
}

/// Why no snapshot is available. Each reason is one fixed line that names no
/// repository, path, or host, so it is safe to show a model and to log.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Unavailable {
    /// The adapter does not serve the repository: it is not configured, or
    /// the adapter's own policy refuses it.
    NotServed,
    /// The adapter serves the repository, but its files could not be read.
    Unreadable,
}

impl Display for Unavailable {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> fmt::Result {
        formatter.write_str(match self {
            Self::NotServed => "the repository is not available for reading",
            Self::Unreadable => "the repository's files could not be read",
        })
    }
}

impl Error for Unavailable {}

/// A port that gives the snapshot of a repository.
#[async_trait]
pub trait RepositorySnapshots: Send + Sync {
    /// Returns the snapshot of `repository`, written as `owner/name`, which a
    /// project lists.
    ///
    /// # Errors
    ///
    /// Returns [`Unavailable`] when the adapter does not serve the repository
    /// or cannot read its files.
    async fn snapshot(&self, repository: &str) -> Result<Snapshot, Unavailable>;
}

#[cfg(test)]
#[path = "port_test.rs"]
mod tests;
