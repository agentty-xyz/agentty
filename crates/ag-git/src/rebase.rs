//! Rebase and conflict workflows, including in-progress operation detection
//! and index-lock retries.

use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::process::Output;
use std::time::Duration;

use super::error::GitError;
use super::publish::{check_object_id, is_ancestor};
use super::repo::{
    command_output_detail, resolve_git_dir, run_git_command_output_sync,
    run_git_command_output_with_env_sync, run_git_command_sync, spawn_blocking_in_context,
};
use super::sync::{head_hash, is_worktree_clean, refuse_embedded_gitlink_repositories};
use crate::{Sleeper, ThreadSleeper};

/// Allow five seconds of waiting for an in-flight index writer to finish.
pub(super) const GIT_INDEX_LOCK_RETRY_ATTEMPTS: usize = 21;
pub(super) const GIT_INDEX_LOCK_RETRY_DELAY: Duration = Duration::from_millis(250);

/// Executes git commands for rebase operations.
#[cfg_attr(test, mockall::automock)]
pub(super) trait GitCommandRunner: Send + Sync {
    /// Runs a git command in `repo_path` with environment overrides.
    fn run_git_command_output_with_env(
        &self,
        repo_path: &Path,
        args: &[String],
        environment: &[(String, String)],
    ) -> Result<Output, GitError>;
}

/// Removes stale rebase metadata through an injectable filesystem boundary.
#[cfg_attr(test, mockall::automock)]
trait RebaseMetadataCleaner: Send + Sync {
    /// Removes exact rebase metadata entries under the resolved git directory.
    fn clean_stale_metadata(&self, repo_path: &Path) -> Result<bool, GitError>;
}

/// Rebase metadata cleaner backed by the local filesystem.
struct FilesystemRebaseMetadataCleaner;

impl RebaseMetadataCleaner for FilesystemRebaseMetadataCleaner {
    fn clean_stale_metadata(&self, repo_path: &Path) -> Result<bool, GitError> {
        clean_stale_rebase_metadata(repo_path)
    }
}

/// Git command runner backed by process execution.
pub(super) struct ProcessGitCommandRunner;

impl GitCommandRunner for ProcessGitCommandRunner {
    fn run_git_command_output_with_env(
        &self,
        repo_path: &Path,
        args: &[String],
        environment: &[(String, String)],
    ) -> Result<Output, GitError> {
        let args = args.iter().map(String::as_str).collect::<Vec<_>>();
        let environment = environment
            .iter()
            .map(|(key, value)| (key.as_str(), value.as_str()))
            .collect::<Vec<_>>();

        run_git_command_output_with_env_sync(repo_path, &args, &environment)
    }
}

/// Result of attempting a rebase step.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum RebaseStepResult {
    /// Rebase step completed successfully.
    Completed,
    /// Rebase step stopped because of merge conflicts.
    Conflict {
        /// Git diagnostic describing the conflict state.
        detail: String,
    },
}

/// Git operation metadata that marks a worktree as unsafe for branch pushes.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum InProgressGitOperation {
    /// A cherry-pick is in progress.
    CherryPick,
    /// A merge is in progress.
    Merge,
    /// A rebase is in progress.
    Rebase,
    /// A revert is in progress.
    Revert,
}

impl InProgressGitOperation {
    /// Returns an indefinite article plus the operation name for user-facing
    /// status text.
    pub fn article_name(self) -> &'static str {
        match self {
            Self::CherryPick => "a cherry-pick",
            Self::Merge => "a merge",
            Self::Rebase => "a rebase",
            Self::Revert => "a revert",
        }
    }

    /// Returns the operation name for user-facing status text.
    pub fn name(self) -> &'static str {
        match self {
            Self::CherryPick => "cherry-pick",
            Self::Merge => "merge",
            Self::Rebase => "rebase",
            Self::Revert => "revert",
        }
    }
}

/// Rebases the current branch onto `target_branch`.
///
/// If the rebase fails due to conflict, this function aborts it immediately so
/// the repository does not remain in an in-progress rebase state.
///
/// # Arguments
/// * `repo_path` - Path to the git repository or worktree
/// * `target_branch` - Branch to rebase onto (e.g., `main`)
///
/// # Returns
/// Ok(()) on success.
///
/// # Errors
/// Returns a [`GitError`] if rebase fails, or aborting a conflicted rebase
/// also fails.
pub(crate) async fn rebase(repo_path: PathBuf, target_branch: String) -> Result<(), GitError> {
    match rebase_start(repo_path.clone(), target_branch.clone()).await? {
        RebaseStepResult::Completed => Ok(()),
        RebaseStepResult::Conflict { detail } => {
            let abort_result = abort_rebase(repo_path).await;

            Err(rebase_conflict_error(&target_branch, &detail, abort_result))
        }
    }
}

/// Rebases the current branch onto `target_branch`.
///
/// Returns a conflict outcome when the rebase stops for manual resolution.
///
/// # Arguments
/// * `repo_path` - Path to the git repository or worktree
/// * `target_branch` - Branch to rebase onto (e.g., `main`)
///
/// # Returns
/// A [`RebaseStepResult`] describing whether the rebase completed or
/// encountered conflicts.
///
/// # Errors
/// Returns a [`GitError`] for non-conflict git failures.
pub(crate) async fn rebase_start(
    repo_path: PathBuf,
    target_branch: String,
) -> Result<RebaseStepResult, GitError> {
    spawn_blocking_in_context(move || {
        let rebase_args = ["rebase", target_branch.as_str()];
        run_rebase_step(&repo_path, &rebase_args, "git rebase", |detail| {
            format!("Failed to rebase onto {target_branch}: {detail}.")
        })
    })
    .await?
}

/// Moves the commits of the current branch that `old_base` does not reach
/// onto `new_base`, as `git rebase --onto <new_base> <old_base>`.
///
/// This is for a branch whose base commit moved, such as a base that was
/// amended or squash-merged: replaying `new_base..HEAD` would carry the old
/// base's commits along, so the caller names the base the branch was built on.
/// Both commits are full object IDs, so neither can be read as an option or a
/// branch name. Hooks and the editor are off, as for [`rebase_start`], and
/// Git keeps the other branches that point into the rebased range where they
/// are, whatever `rebase.updateRefs` says. Merge commits in the range are
/// flattened, whatever `rebase.rebaseMerges` says.
///
/// `old_base` must be `HEAD` or one of its ancestors; otherwise the branch was
/// not built on it and nothing is changed. A conflict stops the rebase with its
/// metadata in place, as for [`rebase_start`], so the caller continues it, or
/// restores the original head with [`abort_rebase`].
///
/// # Arguments
/// * `repo_path` - Path to the git repository or worktree
/// * `new_base` - Full object ID of the commit to move the branch onto
/// * `old_base` - Full object ID of the commit the branch is built on now
///
/// # Returns
/// A [`RebaseStepResult`] describing whether the rebase completed or
/// stopped for conflicts.
///
/// # Errors
/// Returns a [`GitError`] before any change for a commit that is no full
/// object ID, an `old_base` that is not `HEAD` or one of its ancestors, or a
/// commit the repository does not have, and for non-conflict git failures.
pub(crate) async fn rebase_onto_start(
    repo_path: PathBuf,
    new_base: String,
    old_base: String,
) -> Result<RebaseStepResult, GitError> {
    check_object_id(&new_base)?;
    check_object_id(&old_base)?;
    let head = head_hash(repo_path.clone()).await?;
    if !is_ancestor(repo_path.clone(), old_base.clone(), head).await? {
        return Err(GitError::CommandFailed {
            command: "git rebase --onto".to_string(),
            stderr: format!("Failed to rebase onto {new_base}: {old_base} is not a base of HEAD."),
        });
    }

    spawn_blocking_in_context(move || {
        let rebase_args = [
            "-c",
            "rebase.updateRefs=false",
            "-c",
            "rebase.rebaseMerges=false",
            "rebase",
            "--onto",
            new_base.as_str(),
            old_base.as_str(),
        ];
        run_rebase_step(&repo_path, &rebase_args, "git rebase --onto", |detail| {
            format!("Failed to rebase onto {new_base}: {detail}.")
        })
    })
    .await?
}

/// Applies what `commit` changed since `from_base` to the checked-out commit,
/// leaving it uncommitted in the worktree, and returns the files whose
/// changes conflict with it.
///
/// The three-way merge has `from_base` as its base, the checked-out commit as
/// one side and `commit` as the other, as for `git merge-tree`, so every
/// commit between `from_base` and `commit` is applied at once. A file that
/// conflicts holds Git's conflict markers in its worktree content; a file
/// that merges cleanly holds the merged content. Nothing is staged, so
/// the index is the checked-out commit's and the new files are untracked.
///
/// # Arguments
/// * `repo_path` - Path to the git repository or worktree, which is clean
/// * `from_base` - Full object ID of the commit the changes are measured from
/// * `commit` - Full object ID of the commit whose changes are applied
///
/// # Returns
/// The paths that conflict, empty when the changes applied cleanly.
///
/// # Errors
/// Returns a [`GitError`] before any change for a commit that is no full
/// object ID and a worktree that is not clean, and when Git cannot merge, such
/// as for a commit the repository does not have or a Git that lacks
/// `merge-tree --merge-base`.
pub(crate) async fn apply_commit_uncommitted(
    repo_path: PathBuf,
    from_base: String,
    commit: String,
) -> Result<Vec<String>, GitError> {
    check_object_id(&from_base)?;
    check_object_id(&commit)?;
    if !is_worktree_clean(repo_path.clone()).await? {
        return Err(GitError::CommandFailed {
            command: "git status".to_string(),
            stderr: format!("The worktree is not clean: applying {commit} would mix its changes."),
        });
    }

    spawn_blocking_in_context(move || {
        refuse_embedded_gitlink_repositories(&repo_path)?;
        let merge_base = format!("--merge-base={from_base}");
        let output = run_git_command_output_sync(
            &repo_path,
            &[
                "merge-tree",
                "--write-tree",
                "--name-only",
                "-z",
                merge_base.as_str(),
                "HEAD",
                commit.as_str(),
            ],
        )?;
        if !matches!(output.status.code(), Some(0 | 1)) {
            let detail = command_output_detail(&output.stdout, &output.stderr);

            return Err(GitError::CommandFailed {
                command: "git merge-tree".to_string(),
                stderr: format!("Failed to apply {commit}: {detail}."),
            });
        }
        let (tree, conflicted) = merge_tree_result(&output.stdout)?;
        run_git_command_sync(
            &repo_path,
            &["read-tree", "--reset", "-u", tree.as_str()],
            "Failed to write the applied changes",
        )?;
        run_git_command_sync(
            &repo_path,
            &["reset", "--quiet"],
            "Failed to leave the applied changes uncommitted",
        )?;

        Ok(conflicted)
    })
    .await?
}

/// Reads the tree and the conflicted paths from the output of
/// `git merge-tree --write-tree --name-only -z`: the tree's ID, then each
/// conflicted path, each ended by a NUL, and an empty entry before the
/// messages.
fn merge_tree_result(stdout: &[u8]) -> Result<(String, Vec<String>), GitError> {
    let mut entries = stdout.split(|byte| *byte == 0);
    let tree = String::from_utf8_lossy(entries.next().unwrap_or_default()).into_owned();
    check_object_id(&tree)?;
    let conflicted = entries
        .take_while(|path| !path.is_empty())
        .map(|path| String::from_utf8_lossy(path).into_owned())
        .collect();

    Ok((tree, conflicted))
}

/// Moves the checked-out branch to `commit` and discards everything in the
/// worktree that is not in it: the changes of tracked files and the files
/// Git does not track, though not those it ignores.
///
/// # Errors
/// Returns a [`GitError`] before any change for a commit that is no full
/// object ID, and when Git cannot reset or clean the worktree.
pub(crate) async fn reset_to_commit(repo_path: PathBuf, commit: String) -> Result<(), GitError> {
    check_object_id(&commit)?;

    spawn_blocking_in_context(move || {
        run_git_command_sync(
            &repo_path,
            &["reset", "--hard", "--quiet", commit.as_str()],
            "Failed to reset the worktree",
        )?;
        run_git_command_sync(
            &repo_path,
            &["clean", "-f", "-d", "--quiet"],
            "Failed to remove the untracked files",
        )?;

        Ok(())
    })
    .await?
}

/// Lists the files that `head` changes since `base` by adding or removing a
/// line that starts with a conflict marker, `<<<<<<<` or `>>>>>>>`: the
/// files in which a resolution left markers, or that legitimately hold them.
/// No textconv or external diff program runs.
///
/// # Errors
/// Returns a [`GitError`] for a commit that is no full object ID and when
/// Git cannot compare the commits.
pub(crate) async fn list_conflict_marker_files(
    repo_path: PathBuf,
    base: String,
    head: String,
) -> Result<Vec<String>, GitError> {
    check_object_id(&base)?;
    check_object_id(&head)?;

    spawn_blocking_in_context(move || {
        let names = run_git_command_sync(
            &repo_path,
            &[
                "diff",
                "--no-ext-diff",
                "--no-textconv",
                "--text",
                "--name-only",
                "-z",
                "-G^(<{7,}|>{7,})([[:space:]]|$)",
                base.as_str(),
                head.as_str(),
            ],
            "Failed to search for conflict markers",
        )?;

        Ok(names
            .split('\0')
            .filter(|name| !name.is_empty())
            .map(ToString::to_string)
            .collect())
    })
    .await?
}

/// Continues an in-progress rebase.
///
/// # Arguments
/// * `repo_path` - Path to the git repository or worktree
///
/// # Returns
/// A [`RebaseStepResult`] describing whether the rebase completed or
/// encountered conflicts.
///
/// # Errors
/// Returns a [`GitError`] for non-conflict git failures.
pub(crate) async fn rebase_continue(repo_path: PathBuf) -> Result<RebaseStepResult, GitError> {
    spawn_blocking_in_context(move || {
        refuse_embedded_gitlink_repositories(&repo_path)?;
        let output = run_git_command_with_index_lock_retry(
            &repo_path,
            &["rebase", "--continue"],
            &[("GIT_EDITOR", ":"), ("GIT_SEQUENCE_EDITOR", ":")],
        )?;

        if output.status.success() {
            return Ok(RebaseStepResult::Completed);
        }

        let detail = command_output_detail(&output.stdout, &output.stderr);
        if is_rebase_conflict(&detail) {
            return Ok(RebaseStepResult::Conflict { detail });
        }

        Err(GitError::CommandFailed {
            command: "git rebase --continue".to_string(),
            stderr: format!("Failed to continue rebase: {detail}."),
        })
    })
    .await?
}

/// Aborts an in-progress rebase.
///
/// When Git reports a known stale or inactive rebase state, this removes only
/// `rebase-merge` and `rebase-apply` under the resolved git directory. Other
/// failures are returned unchanged with their command output.
///
/// # Arguments
/// * `repo_path` - Path to the git repository or worktree
///
/// # Returns
/// Ok(()) on success.
///
/// # Errors
/// Returns a [`GitError`] when `git rebase --abort` cannot be executed.
pub(crate) async fn abort_rebase(repo_path: PathBuf) -> Result<(), GitError> {
    spawn_blocking_in_context(move || {
        let command_runner = ProcessGitCommandRunner;
        let metadata_cleaner = FilesystemRebaseMetadataCleaner;
        let sleeper = ThreadSleeper;

        abort_rebase_with_dependencies(&repo_path, &command_runner, &sleeper, &metadata_cleaner)
    })
    .await?
}

/// Returns whether a rebase is currently in progress in the repository or
/// worktree.
///
/// # Arguments
/// * `repo_path` - Path to the git repository or worktree
///
/// # Returns
/// `true` when `.git/rebase-merge` or `.git/rebase-apply` exists, `false`
/// otherwise.
///
/// # Errors
/// Returns [`GitError::RepositoryUnavailable`] when the repository folder is
/// missing, or another [`GitError`] when its git directory cannot be resolved.
pub(crate) async fn is_rebase_in_progress(repo_path: PathBuf) -> Result<bool, GitError> {
    spawn_blocking_in_context(move || is_rebase_in_progress_sync(&repo_path)).await?
}

fn is_rebase_in_progress_sync(repo_path: &Path) -> Result<bool, GitError> {
    match fs::metadata(repo_path) {
        Ok(_) => {}
        Err(error) if error.kind() == ErrorKind::NotFound => {
            return Err(GitError::RepositoryUnavailable {
                detail: format!("Repository folder is missing: {}", repo_path.display()),
            });
        }
        Err(error) => return Err(error.into()),
    }
    let git_dir = resolve_git_dir(repo_path).ok_or_else(|| {
        GitError::OutputParse(format!(
            "Failed to resolve git directory for `{}`",
            repo_path.display()
        ))
    })?;

    Ok(has_rebase_metadata(&git_dir))
}

/// Returns the first detected in-progress git operation in `repo_path`.
///
/// # Arguments
/// * `repo_path` - Path to the git repository or worktree
///
/// # Returns
/// An operation when rebase, merge, cherry-pick, or revert metadata exists.
///
/// # Errors
/// Returns a [`GitError`] when the git directory cannot be resolved.
pub(crate) async fn in_progress_operation(
    repo_path: PathBuf,
) -> Result<Option<InProgressGitOperation>, GitError> {
    spawn_blocking_in_context(move || in_progress_operation_sync(&repo_path)).await?
}

fn in_progress_operation_sync(
    repo_path: &Path,
) -> Result<Option<InProgressGitOperation>, GitError> {
    let git_dir = resolve_git_dir(repo_path)
        .ok_or_else(|| GitError::OutputParse("Failed to resolve git directory".to_string()))?;
    if has_rebase_metadata(&git_dir) {
        return Ok(Some(InProgressGitOperation::Rebase));
    }
    if git_dir.join("MERGE_HEAD").exists() {
        return Ok(Some(InProgressGitOperation::Merge));
    }
    if git_dir.join("CHERRY_PICK_HEAD").exists() {
        return Ok(Some(InProgressGitOperation::CherryPick));
    }
    if git_dir.join("REVERT_HEAD").exists() {
        return Ok(Some(InProgressGitOperation::Revert));
    }

    Ok(None)
}

fn has_rebase_metadata(git_dir: &Path) -> bool {
    let rebase_merge = git_dir.join("rebase-merge");
    let rebase_apply = git_dir.join("rebase-apply");

    rebase_merge.exists() || rebase_apply.exists()
}

/// Returns whether unresolved paths still exist in the index.
///
/// # Arguments
/// * `repo_path` - Path to the git repository or worktree
///
/// # Returns
/// `true` when unresolved paths exist, `false` otherwise.
///
/// # Errors
/// Returns a [`GitError`] when conflicted files cannot be queried.
pub(crate) async fn has_unmerged_paths(repo_path: PathBuf) -> Result<bool, GitError> {
    let conflicted_files = list_conflicted_files(repo_path).await?;

    Ok(!conflicted_files.is_empty())
}

/// Returns which of the given `paths` still contain git conflict markers
/// (`<<<<<<<`) in their staged content.
///
/// Uses `git grep --cached -l` to search indexed content directly, so it
/// detects files that were staged via `git add` while still containing
/// unresolved conflict markers. The search is scoped to `paths` to avoid
/// false positives from files that legitimately contain `<<<<<<<` (e.g.
/// test fixtures or documentation).
///
/// # Arguments
/// * `repo_path` - Path to the git repository or worktree
/// * `paths` - Relative file paths to inspect (typically the files that were
///   involved in the current conflict)
///
/// # Returns
/// The subset of `paths` whose staged content contains lines starting with
/// `<<<<<<<`. Returns an empty list when no matches are found or when
/// `paths` is empty.
///
/// # Errors
/// Returns a [`GitError`] if `git grep` cannot be executed or exits with an
/// unexpected error code. An exit code of `1` (no matches) is treated as
/// success with an empty result.
pub(crate) async fn list_staged_conflict_marker_files(
    repo_path: PathBuf,
    paths: Vec<String>,
) -> Result<Vec<String>, GitError> {
    if paths.is_empty() {
        return Ok(vec![]);
    }

    spawn_blocking_in_context(move || -> Result<Vec<String>, GitError> {
        let mut grep_arguments = vec!["grep", "--cached", "-l", "^<<<<<<<", "--"];
        let path_arguments: Vec<&str> = paths.iter().map(String::as_str).collect();
        grep_arguments.extend(path_arguments);
        let output = run_git_command_output_sync(&repo_path, &grep_arguments)?;

        // git grep exits with 1 when no matches are found.
        let exit_code = output.status.code().unwrap_or(2);
        if !output.status.success() && exit_code != 1 {
            let detail = command_output_detail(&output.stdout, &output.stderr);

            return Err(GitError::CommandFailed {
                command: "git grep".to_string(),
                stderr: format!("Failed to check for staged conflict markers: {detail}"),
            });
        }

        let files = String::from_utf8_lossy(&output.stdout)
            .lines()
            .map(str::trim)
            .filter(|line| !line.is_empty())
            .map(ToString::to_string)
            .collect();

        Ok(files)
    })
    .await?
}

/// Returns conflicted file paths for the current index.
///
/// # Arguments
/// * `repo_path` - Path to the git repository or worktree
///
/// # Returns
/// A list of relative file paths with unresolved conflicts.
///
/// # Errors
/// Returns a [`GitError`] if invoking `git ls-files --unmerged` fails.
pub(crate) async fn list_conflicted_files(repo_path: PathBuf) -> Result<Vec<String>, GitError> {
    spawn_blocking_in_context(move || -> Result<Vec<String>, GitError> {
        // The index alone records conflicts; comparing the worktree would
        // run `git status` inside tracked submodule paths.
        let output = run_git_command_sync(
            &repo_path,
            &["ls-files", "-z", "--unmerged"],
            "Failed to read conflicted files",
        )?;
        let mut files = Vec::<String>::new();
        for path in output
            .split('\0')
            .filter_map(|entry| entry.split_once('\t').map(|(_, path)| path))
        {
            if files.last().is_none_or(|last| last != path) {
                files.push(path.to_string());
            }
        }

        Ok(files)
    })
    .await?
}

/// Builds the error for a conflicted rebase, appending the abort failure when
/// the conflicted rebase could not be aborted.
fn rebase_conflict_error(
    target_branch: &str,
    detail: &str,
    abort_result: Result<(), GitError>,
) -> GitError {
    let abort_suffix = match abort_result {
        Ok(()) => String::new(),
        Err(error) => format!(" {error}"),
    };

    GitError::CommandFailed {
        command: "git rebase".to_string(),
        stderr: format!("Failed to rebase onto {target_branch}: {detail}.{abort_suffix}"),
    }
}

/// Runs one rebase command and maps git output to a step result.
fn run_rebase_step(
    repo_path: &Path,
    args: &[&str],
    command: &str,
    failure_message: impl FnOnce(&str) -> String,
) -> Result<RebaseStepResult, GitError> {
    refuse_embedded_gitlink_repositories(repo_path)?;
    let output = run_git_command_with_index_lock_retry(repo_path, args, &[])?;

    if output.status.success() {
        return Ok(RebaseStepResult::Completed);
    }

    let detail = command_output_detail(&output.stdout, &output.stderr);
    if is_rebase_conflict(&detail) {
        return Ok(RebaseStepResult::Conflict { detail });
    }

    Err(GitError::CommandFailed {
        command: command.to_string(),
        stderr: failure_message(&detail),
    })
}

/// Aborts one rebase through injected process and retry boundaries.
fn abort_rebase_with_dependencies(
    repo_path: &Path,
    command_runner: &dyn GitCommandRunner,
    sleeper: &dyn Sleeper,
    metadata_cleaner: &dyn RebaseMetadataCleaner,
) -> Result<(), GitError> {
    let output = run_git_command_with_index_lock_retry_with_dependencies(
        repo_path,
        &["rebase", "--abort"],
        &[],
        command_runner,
        sleeper,
    )?;
    if !output.status.success() {
        let detail = command_output_detail(&output.stdout, &output.stderr);
        if is_stale_or_inactive_rebase_error(&detail) {
            match metadata_cleaner.clean_stale_metadata(repo_path) {
                Ok(true) => return Ok(()),
                Ok(false) => {}
                Err(cleanup_error) => {
                    return Err(GitError::CommandFailed {
                        command: "git rebase --abort".to_string(),
                        stderr: format!(
                            "Failed to abort rebase: {detail}. Stale rebase metadata cleanup \
                             failed: {cleanup_error}."
                        ),
                    });
                }
            }
        }

        return Err(GitError::CommandFailed {
            command: "git rebase --abort".to_string(),
            stderr: format!("Failed to abort rebase: {detail}."),
        });
    }

    Ok(())
}

/// Returns whether abort output identifies a known stale or inactive rebase.
fn is_stale_or_inactive_rebase_error(detail: &str) -> bool {
    let normalized_detail = detail.to_ascii_lowercase();

    normalized_detail.contains("no rebase in progress")
        || normalized_detail.contains("already a rebase-merge directory")
        || normalized_detail.contains("already a rebase-apply directory")
        || normalized_detail.contains("middle of another rebase")
}

/// Removes exact stale rebase metadata entries from the resolved git directory.
fn clean_stale_rebase_metadata(repo_path: &Path) -> Result<bool, GitError> {
    let git_dir = resolve_git_dir(repo_path)
        .ok_or_else(|| GitError::OutputParse("Failed to resolve git directory".to_string()))?;
    let removed_rebase_merge = remove_stale_rebase_metadata_path(&git_dir.join("rebase-merge"))?;
    let removed_rebase_apply = remove_stale_rebase_metadata_path(&git_dir.join("rebase-apply"))?;

    Ok(removed_rebase_merge || removed_rebase_apply)
}

/// Removes one exact metadata path without following directory symlinks.
fn remove_stale_rebase_metadata_path(path: &Path) -> Result<bool, GitError> {
    let metadata = match fs::symlink_metadata(path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(false),
        Err(error) => return Err(error.into()),
    };

    if metadata.file_type().is_dir() {
        fs::remove_dir_all(path)?;
    } else {
        fs::remove_file(path)?;
    }

    Ok(true)
}

/// Runs a git command and retries when `index.lock` contention occurs.
pub(super) fn run_git_command_with_index_lock_retry(
    repo_path: &Path,
    args: &[&str],
    environment: &[(&str, &str)],
) -> Result<Output, GitError> {
    let command_runner = ProcessGitCommandRunner;
    let sleeper = ThreadSleeper;

    run_git_command_with_index_lock_retry_with_dependencies(
        repo_path,
        args,
        environment,
        &command_runner,
        &sleeper,
    )
}

/// Runs a git command with retries using injected command and sleep
/// dependencies.
pub(super) fn run_git_command_with_index_lock_retry_with_dependencies(
    repo_path: &Path,
    args: &[&str],
    environment: &[(&str, &str)],
    command_runner: &dyn GitCommandRunner,
    sleeper: &dyn Sleeper,
) -> Result<Output, GitError> {
    let args = args
        .iter()
        .map(|arg| String::from(*arg))
        .collect::<Vec<_>>();
    let environment = environment
        .iter()
        .map(|(key, value)| (String::from(*key), String::from(*value)))
        .collect::<Vec<_>>();

    let mut attempt_count = 0;
    loop {
        attempt_count += 1;
        let output =
            command_runner.run_git_command_output_with_env(repo_path, &args, &environment)?;
        if output.status.success() {
            return Ok(output);
        }

        let detail = command_output_detail(&output.stdout, &output.stderr);
        let is_last_attempt = attempt_count == GIT_INDEX_LOCK_RETRY_ATTEMPTS;
        if !is_git_index_lock_error(&detail) || is_last_attempt {
            return Ok(output);
        }

        sleeper.sleep(GIT_INDEX_LOCK_RETRY_DELAY);
    }
}

/// Returns whether git output detail indicates a rebase conflict state.
///
/// Matches all known git messages that signal a conflict requiring manual
/// resolution, including messages emitted when staging partially-resolved
/// files and attempting `git rebase --continue` prematurely.
pub(super) fn is_rebase_conflict(detail: &str) -> bool {
    detail.contains("CONFLICT")
        || detail.contains("Resolve all conflicts manually")
        || detail.contains("could not apply")
        || detail.contains("mark them as resolved")
        || detail.contains("unresolved conflict")
        || detail.contains("Committing is not possible")
}

/// Returns whether git output indicates transient index lock contention.
pub(super) fn is_git_index_lock_error(detail: &str) -> bool {
    let normalized_detail = detail.to_ascii_lowercase();

    normalized_detail.contains("index.lock")
        && (normalized_detail.contains("file exists")
            || normalized_detail.contains("another git process"))
}

#[cfg(test)]
#[path = "rebase_test.rs"]
mod tests;
