//! Commit hooks run outside the host Git process.
//!
//! Host Git runs no hooks (see `repo::host_configuration`): a hook, or the
//! configuration a hook manager reads, can come from the session worktree,
//! which commands the host does not trust can write. Commit workflows
//! instead run the `pre-commit` hook through a [`CommitHookRunner`] that
//! the host chooses, such as one that runs it inside the session's sandbox,
//! and then commit with hooks disabled.

use std::path::PathBuf;

use super::client::GitFuture;
use super::error::GitError;

/// POSIX shell command that runs the repository's effective `pre-commit`
/// hook against the current index, succeeding when none is configured, as
/// `git commit` would run it.
///
/// The hook gets throwaway Git write targets in a fresh directory under
/// `TMPDIR`, removed when the command ends: `GIT_INDEX_FILE` names a copy of
/// the current index, and `GIT_OBJECT_DIRECTORY` an empty object directory
/// whose `info/alternates` file names the repository's objects, so they stay
/// readable. Hooks, such as hook managers that set unstaged changes aside
/// with `git write-tree`, `git checkout`, and `git apply`, then work inside a
/// sandbox that keeps the repository's Git metadata read-only, and nothing
/// they do changes it. Index changes a hook makes, such as staging its own
/// fixes, are discarded with the copy; the files it rewrote stay in the work
/// tree for the caller to stage. Processes the hook starts inherit both
/// variables, so a tool that runs Git in another repository, such as one
/// cloning hook repositories, must clear them first, as pre-commit and prek
/// do.
///
/// The index is a copy because the sandbox keeps the repository's Git metadata
/// read-only, and a hook manager must still write an index to set unstaged
/// changes aside and restore them; a copy lets it, and keeps whatever the
/// hook stages from reaching the repository. The object directory is empty
/// for the same reason: the objects such a hook writes land in the throwaway
/// directory. Tools the hook starts keep their caches in the sandbox's
/// temporary directory, which the sandbox resets when it is prepared again, so
/// a hook manager sets its environments up again after a reset.
pub const PRE_COMMIT_HOOK_COMMAND: &str = r#"unset GIT_INDEX_FILE GIT_OBJECT_DIRECTORY GIT_ALTERNATE_OBJECT_DIRECTORIES
quarantine=$(mktemp -d "${TMPDIR:-/tmp}/agentty-hook.XXXXXX") || exit 1
trap 'rm -rf "$quarantine"' EXIT
index=$(git rev-parse --path-format=absolute --git-path index) || exit 1
objects=$(git rev-parse --path-format=absolute --git-path objects) || exit 1
mkdir -p "$quarantine/objects/info" || exit 1
printf '%s\n' "$objects" > "$quarantine/objects/info/alternates" || exit 1
if [ -f "$index" ]; then cp "$index" "$quarantine/index" || exit 1; fi
GIT_INDEX_FILE="$quarantine/index" GIT_OBJECT_DIRECTORY="$quarantine/objects" \
git hook run --ignore-missing pre-commit"#;

/// Command label of errors from running the `pre-commit` hook.
pub const PRE_COMMIT_HOOK_LABEL: &str = "git hook run pre-commit";

/// Runs a repository's commit hooks with the access the host chooses.
#[cfg_attr(any(test, feature = "test-utils"), mockall::automock)]
pub trait CommitHookRunner: Send + Sync {
    /// Runs [`PRE_COMMIT_HOOK_COMMAND`] in `repo_path` and returns what the
    /// hook did.
    ///
    /// # Errors
    /// Returns an error when the hook cannot be run at all; a hook that runs
    /// and rejects the changes is reported through [`HookOutput`] instead.
    fn run_pre_commit(&self, repo_path: PathBuf) -> GitFuture<Result<HookOutput, GitError>>;
}

/// What one hook run did.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct HookOutput {
    /// Captured output of the hook, for the user and for commit assistance.
    pub output: String,
    /// Whether the hook accepted the changes.
    pub success: bool,
}

impl HookOutput {
    /// Returns whether the hook rejected the changes only because it
    /// rewrote files, such as a formatter, so restaging and running it again
    /// can succeed.
    pub(crate) fn modified_files(&self) -> bool {
        !self.success
            && self
                .output
                .to_ascii_lowercase()
                .contains("files were modified by this hook")
    }

    /// Returns the error a rejected commit reports, carrying the hook's
    /// output as `git commit` would.
    pub(crate) fn rejection(&self, command: &str) -> GitError {
        GitError::CommandFailed {
            command: command.to_string(),
            stderr: self.output.trim().to_string(),
        }
    }
}

#[cfg(test)]
#[path = "hook_test.rs"]
mod tests;
