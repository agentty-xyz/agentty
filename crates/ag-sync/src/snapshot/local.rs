//! The local checkout adapter, for a host whose repositories are directories
//! on its own machine: it maps each configured `owner/name` to a directory
//! and serves that directory's working tree. It runs no program and reads no
//! file outside the tree it serves; the tools skip `.git`, and this adapter
//! reads only `HEAD`, a loose ref, and `packed-refs` there, to name the
//! commit.
//!
//! The adapter serves a live directory it trusts: every file below it except
//! `.git`, ignored and untracked files included, so a host points it only at
//! checkouts whose files a model may read, and no program untrusted by the
//! host writes to.

use std::collections::HashMap;
use std::fs::File;
use std::io::Read;
use std::path::{Path, PathBuf};

use async_trait::async_trait;

use super::port::{RepositorySnapshots, Snapshot, Unavailable};

/// The commit of a checkout whose commit could not be read: its `.git` is a
/// file, as in a linked worktree, or its `HEAD` is missing, is not a plain ref
/// or commit, or names a ref that holds none.
pub const UNKNOWN_COMMIT: &str = "unknown";

/// Bytes of a file in `.git` that is read at most.
const MAX_GIT_FILE_BYTES: u64 = 4 * 1024 * 1024;

/// Hex digits of a SHA-1 and of a SHA-256 object name.
const OBJECT_NAME_LENGTHS: [usize; 2] = [40, 64];

/// An adapter that serves the working trees of configured directories. It
/// refuses every repository it was not configured with. A tree is the
/// directory as it is when read, with any change not committed, and its
/// commit is the one the checkout has checked out.
#[derive(Default)]
pub struct LocalCheckouts {
    directories: HashMap<String, PathBuf>,
}

impl LocalCheckouts {
    /// Returns an adapter that serves no repository.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Serves the directory `directory` as `repository`, written as
    /// `owner/name` and matched without regard to case.
    #[must_use]
    pub fn with_checkout(mut self, repository: &str, directory: impl Into<PathBuf>) -> Self {
        self.directories
            .insert(repository.to_ascii_lowercase(), directory.into());

        self
    }
}

#[async_trait]
impl RepositorySnapshots for LocalCheckouts {
    async fn snapshot(&self, repository: &str) -> Result<Snapshot, Unavailable> {
        let directory = self
            .directories
            .get(&repository.to_ascii_lowercase())
            .ok_or(Unavailable::NotServed)?
            .clone();

        // The reads are small, but they are blocking.
        tokio::task::spawn_blocking(move || {
            directory
                .is_dir()
                .then(|| Snapshot::new(&directory, head_commit(&directory)))
        })
        .await
        .ok()
        .flatten()
        .ok_or(Unavailable::Unreadable)
    }
}

/// Returns the commit `directory`'s `.git` has checked out, or
/// [`UNKNOWN_COMMIT`].
fn head_commit(directory: &Path) -> String {
    let git = directory.join(".git");
    let head = read_git_file(&git.join("HEAD"));
    let commit = head.as_deref().map(str::trim).and_then(|head| {
        head.strip_prefix("ref: ")
            .map_or_else(|| Some(head.to_owned()), |name| read_ref(&git, name))
    });

    commit
        .filter(|commit| is_object_name(commit))
        .unwrap_or_else(|| UNKNOWN_COMMIT.to_owned())
}

/// Returns what the ref `name` holds, from its loose file or `packed-refs`.
/// A name that is not plainly `refs/` and plain components reads nothing.
fn read_ref(git: &Path, name: &str) -> Option<String> {
    let plain = name.starts_with("refs/")
        && name
            .split('/')
            .all(|part| !matches!(part, "" | "." | "..") && !part.contains('\\'));
    if !plain {
        return None;
    }
    if let Some(loose) = read_git_file(&git.join(name)) {
        return Some(loose.trim().to_owned());
    }

    read_git_file(&git.join("packed-refs"))?
        .lines()
        .find_map(|line| {
            let (commit, packed) = line.split_once(' ')?;

            (packed == name).then(|| commit.to_owned())
        })
}

/// Returns the first [`MAX_GIT_FILE_BYTES`] of the file at `path` if they are
/// text.
fn read_git_file(path: &Path) -> Option<String> {
    let mut text = String::new();
    File::open(path)
        .ok()?
        .take(MAX_GIT_FILE_BYTES)
        .read_to_string(&mut text)
        .ok()?;

    Some(text)
}

/// Returns whether `text` is a full hexadecimal object name.
fn is_object_name(text: &str) -> bool {
    OBJECT_NAME_LENGTHS.contains(&text.len()) && text.bytes().all(|byte| byte.is_ascii_hexdigit())
}

#[cfg(test)]
#[path = "local_test.rs"]
mod tests;
