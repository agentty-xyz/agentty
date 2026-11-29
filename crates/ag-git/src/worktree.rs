//! Git worktree creation and removal, repository root discovery, and current
//! branch detection.

use std::fs;
use std::path::{Path, PathBuf};

use super::error::GitError;
use super::repo::{
    AsyncGitCommand, ProcessAsyncGitCommandRunner, UNTRANSLATED, main_repo_root, resolve_git_dir,
    run_git_command, run_git_command_sync, run_git_command_with_runner, spawn_blocking_in_context,
};

/// Detects git repository information for the given directory.
/// Returns the current branch name if in a git repository, None otherwise.
pub(crate) async fn detect_git_info(dir: PathBuf) -> Option<String> {
    spawn_blocking_in_context(move || detect_git_info_sync(&dir))
        .await
        .ok()
        .flatten()
}

/// Walks upward to find a `.git` directory or a file pointing to one.
/// Invalid `.git` files stop discovery without selecting a parent checkout.
pub(crate) async fn find_git_repo_root(dir: PathBuf) -> Option<PathBuf> {
    spawn_blocking_in_context(move || find_git_repo_root_sync(&dir))
        .await
        .ok()
        .flatten()
}

/// Creates a git worktree at the specified path with a new branch.
///
/// # Arguments
/// * `repo_path` - Path to the git repository root
/// * `worktree_path` - Path where the worktree should be created
/// * `branch_name` - Name of the new branch to create
/// * `start_ref` - Git ref used as the new worktree branch starting point
///
/// # Returns
/// Ok(()) on success, Err([`GitError`]) on failure.
///
/// # Errors
/// Returns [`GitError::CommandFailed`] if spawning fails or the worktree
/// command exits with a non-zero status.
pub(crate) async fn create_worktree(
    repo_path: PathBuf,
    worktree_path: PathBuf,
    branch_name: String,
    start_ref: String,
) -> Result<(), GitError> {
    spawn_blocking_in_context(move || {
        let worktree_path = worktree_path.to_string_lossy().to_string();
        run_git_command_sync(
            &repo_path,
            &[
                "worktree",
                "add",
                "-b",
                branch_name.as_str(),
                worktree_path.as_str(),
                start_ref.as_str(),
            ],
            "Git worktree command failed",
        )?;

        Ok(())
    })
    .await?
}

/// Removes a git worktree at the specified path.
///
/// Uses --force to remove even with uncommitted changes.
/// Finds the main repository by comparing git-dir and git-common-dir.
///
/// # Arguments
/// * `worktree_path` - Path to the worktree to remove
///
/// # Returns
/// Ok(()) on success, Err([`GitError`]) on failure.
///
/// # Errors
/// Returns [`GitError::CommandTimedOut`] when repository inspection or
/// worktree removal exceeds its runtime bound, or [`GitError::CommandFailed`]
/// if spawning fails or the command exits with a non-zero status.
pub(crate) async fn remove_worktree(worktree_path: PathBuf) -> Result<(), GitError> {
    let repo_root = main_repo_root(worktree_path.clone()).await?;
    let worktree_path = worktree_path.to_string_lossy().to_string();
    run_git_command(
        repo_root,
        vec![
            "worktree".to_string(),
            "remove".to_string(),
            "--force".to_string(),
            worktree_path,
        ],
        "Git worktree command failed".to_string(),
    )
    .await?;

    Ok(())
}

/// Drops the administrative records of linked worktrees whose directories
/// no longer exist in the repository at `repo_path`.
///
/// Runs `git worktree prune`, which never touches a working tree on disk and
/// keeps locked worktrees, so callers can delete a worktree directory
/// without a Git time bound and then reconcile Git's records.
///
/// # Errors
/// Returns [`GitError::CommandTimedOut`] when pruning exceeds its runtime
/// bound, or [`GitError::CommandFailed`] if spawning fails or the command
/// exits with a non-zero status.
pub(crate) async fn prune_worktrees(repo_path: PathBuf) -> Result<(), GitError> {
    run_git_command(
        repo_path,
        vec!["worktree".to_string(), "prune".to_string()],
        "Git worktree prune failed".to_string(),
    )
    .await?;

    Ok(())
}

/// How the record of a linked worktree is locked.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum WorktreeLock {
    /// No record, or an unlocked one.
    Unlocked,
    /// Locked for this reason, empty when none was given. `git worktree
    /// add` locks its record while it works, so a crash leaves this; whose
    /// lock it is follows from what left the worktree, not from the text.
    Locked(String),
}

/// Builds the untranslated `git worktree list --porcelain` that
/// [`worktree_lock`] parses; it runs no hooks or filters.
pub(crate) fn worktree_list_command(repo_path: PathBuf) -> AsyncGitCommand {
    AsyncGitCommand::new(
        repo_path,
        vec![
            "worktree".to_string(),
            "list".to_string(),
            "--porcelain".to_string(),
        ],
    )
    .with_environment(
        UNTRANSLATED
            .iter()
            .map(|(key, value)| ((*key).to_string(), (*value).to_string()))
            .collect(),
    )
}

/// Reads how the record of the linked worktree at `worktree_path` in the
/// repository at `repo_path` is locked.
///
/// # Errors
/// Returns [`GitError::CommandFailed`] when Git cannot list the worktrees.
pub(crate) async fn worktree_lock(
    repo_path: PathBuf,
    worktree_path: PathBuf,
) -> Result<WorktreeLock, GitError> {
    let listing = run_git_command_with_runner(
        worktree_list_command(repo_path),
        "Git worktree list failed",
        &ProcessAsyncGitCommandRunner,
    )
    .await?;
    let spellings = worktree_path_spellings(worktree_path).await;

    Ok(
        worktree_lock_reason(&listing, &spellings).map_or(WorktreeLock::Unlocked, |reason| {
            WorktreeLock::Locked(reason.to_string())
        }),
    )
}

/// Returns the paths of the worktrees whose checkout is on branch
/// `branch_name` in the repository at `repo_path`, as Git records them,
/// including a worktree someone moved and a record a prune kept.
///
/// # Errors
/// Returns [`GitError::CommandFailed`] when Git cannot list the worktrees.
pub(crate) async fn branch_worktrees(
    repo_path: PathBuf,
    branch_name: String,
) -> Result<Vec<String>, GitError> {
    let listing = run_git_command_with_runner(
        worktree_list_command(repo_path),
        "Git worktree list failed",
        &ProcessAsyncGitCommandRunner,
    )
    .await?;
    let branch_line = format!("branch refs/heads/{branch_name}");

    Ok(listing
        .split("\n\n")
        .filter(|record| record.lines().any(|line| line == branch_line))
        .filter_map(|record| record.lines().next()?.strip_prefix("worktree "))
        .map(str::to_string)
        .collect())
}

/// Whether branch `branch_name` is checked out by a worktree other than the
/// one at `worktree_path`, such as one someone moved with `git worktree
/// move`.
///
/// # Errors
/// Returns [`GitError::CommandFailed`] when Git cannot list the worktrees.
pub(crate) async fn branch_checked_out_elsewhere(
    repo_path: PathBuf,
    branch_name: String,
    worktree_path: PathBuf,
) -> Result<bool, GitError> {
    let checkouts = branch_worktrees(repo_path, branch_name).await?;
    let spellings = worktree_path_spellings(worktree_path).await;

    Ok(checkouts
        .iter()
        .any(|checkout| !spellings.contains(checkout)))
}

/// Lifts the lock on the record of the linked worktree at `worktree_path`
/// in the repository at `repo_path`, so `git worktree prune` can drop it.
/// Callers lift only a lock they know is Agentty's, such as the one a
/// crash in `git worktree add` leaves on a worktree still being created.
///
/// # Errors
/// Returns [`GitError::CommandFailed`] when Git cannot unlock it.
pub(crate) async fn unlock_worktree(
    repo_path: PathBuf,
    worktree_path: PathBuf,
) -> Result<(), GitError> {
    run_git_command(
        repo_path,
        vec![
            "worktree".to_string(),
            "unlock".to_string(),
            worktree_path.to_string_lossy().to_string(),
        ],
        "Git worktree unlock failed".to_string(),
    )
    .await?;

    Ok(())
}

/// The ways `git worktree list` may spell `worktree_path`: as given, and
/// with its existing parent resolved, since Git records resolved paths and
/// the worktree directory itself may be gone.
async fn worktree_path_spellings(worktree_path: PathBuf) -> Vec<String> {
    spawn_blocking_in_context(move || worktree_path_spellings_sync(&worktree_path))
        .await
        .unwrap_or_default()
}

/// See [`worktree_path_spellings`]; resolves the parent on the calling
/// thread, so callers run it on a blocking one.
fn worktree_path_spellings_sync(worktree_path: &Path) -> Vec<String> {
    let resolved = worktree_path
        .parent()
        .and_then(|parent| fs::canonicalize(parent).ok())
        .zip(worktree_path.file_name())
        .map(|(parent, name)| parent.join(name));

    std::iter::once(worktree_path.to_path_buf())
        .chain(resolved)
        .map(|path| path.to_string_lossy().to_string())
        .collect()
}

/// Returns the lock reason, empty when none was given, of the worktree
/// whose path is one of `spellings` in `git worktree list --porcelain`
/// output, or `None` when it has no record or no lock.
fn worktree_lock_reason<'a>(listing: &'a str, spellings: &[String]) -> Option<&'a str> {
    listing
        .split("\n\n")
        .find(|record| {
            record.lines().next().is_some_and(|line| {
                line.strip_prefix("worktree ")
                    .is_some_and(|path| spellings.iter().any(|spelling| spelling == path))
            })
        })?
        .lines()
        .find_map(|line| {
            line.strip_prefix("locked")
                .filter(|rest| rest.is_empty() || rest.starts_with(' '))
                .map(str::trim_start)
        })
}

/// Returns branch information for a repository directory in synchronous code.
pub(super) fn detect_git_info_sync(dir: &Path) -> Option<String> {
    let repo_dir = find_git_repo(dir)?;

    get_git_branch(&repo_dir)
}

/// Legacy alias for `find_git_repo_root`, kept for internal use.
fn find_git_repo(dir: &Path) -> Option<PathBuf> {
    find_git_repo_root_sync(dir)
}

/// Returns the repository root by searching upward for resolvable `.git`
/// metadata, stopping at invalid entries instead of selecting a parent repo.
fn find_git_repo_root_sync(dir: &Path) -> Option<PathBuf> {
    let mut current = dir.to_path_buf();
    loop {
        let git_dir = current.join(".git");
        if git_dir.exists() {
            let resolved_git_dir = resolve_git_dir(&current)?;

            return resolved_git_dir.is_dir().then_some(current);
        }

        if !current.pop() {
            return None;
        }
    }
}

/// Reads `.git/HEAD` and extracts the current branch identifier.
fn get_git_branch(repo_dir: &Path) -> Option<String> {
    let git_dir = resolve_git_dir(repo_dir)?;
    let head_path = git_dir.join("HEAD");
    let content = fs::read_to_string(head_path).ok()?;
    let content = content.trim();

    if let Some(branch_ref) = content.strip_prefix("ref: refs/heads/") {
        return Some(branch_ref.to_string());
    }

    if content.len() >= 7
        && content
            .chars()
            .all(|character| character.is_ascii_hexdigit())
    {
        return Some(format!("HEAD@{}", &content[..7]));
    }

    None
}

#[cfg(test)]
#[path = "worktree_test.rs"]
mod tests;
