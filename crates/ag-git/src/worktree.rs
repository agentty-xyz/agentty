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

/// Paths one Git command takes at most, so a long list never exceeds the
/// argument limit.
const PATH_BATCH: usize = 100;

/// What [`clean_ignored`] removed.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct IgnoredClean {
    /// Whether Git went through every path; `false` when it ran out of time
    /// or failed, after removing those in `removed` and maybe others.
    pub is_complete: bool,
    /// The paths Git reported removing, as it printed them.
    pub removed: Vec<String>,
}

/// Lists the ignored directories of the worktree at `worktree_path` that a
/// `.gitignore` file the repository tracks ignores, relative to its root
/// and ending in `/`, such as `target/`. A directory that only the user's
/// global ignore file, `$GIT_COMMON_DIR/info/exclude`, or an untracked
/// `.gitignore` ignores is not listed, nor is a single ignored file.
///
/// Git lists every ignored path once, collapsing ignored directories, and
/// `git check-ignore -v` names the file whose pattern decided each one.
///
/// # Errors
/// Returns [`GitError::CommandFailed`] when Git cannot list the paths.
pub(crate) async fn tracked_rule_ignored_directories(
    worktree_path: PathBuf,
) -> Result<Vec<String>, GitError> {
    tracked_rule_ignored_directories_with(worktree_path, &ProcessAsyncGitCommandRunner).await
}

/// See [`tracked_rule_ignored_directories`]; runs Git through `runner`.
pub(crate) async fn tracked_rule_ignored_directories_with(
    worktree_path: PathBuf,
    runner: &dyn super::repo::AsyncGitCommandRunner,
) -> Result<Vec<String>, GitError> {
    let listing = |arguments: &[&str]| {
        AsyncGitCommand::new(
            worktree_path.clone(),
            arguments
                .iter()
                .map(|argument| (*argument).to_string())
                .collect(),
        )
    };
    let tracked = run_git_command_with_runner(
        listing(&["ls-files", "-z", "--", ".gitignore", ":(glob)**/.gitignore"]),
        "Git ls-files failed",
        runner,
    )
    .await?;
    let tracked = nul_separated(&tracked).collect::<std::collections::HashSet<_>>();
    let candidates = run_git_command_with_runner(
        listing(&[
            "ls-files",
            "-z",
            "--others",
            "--ignored",
            "--exclude-standard",
            "--directory",
        ]),
        "Git ls-files failed",
        runner,
    )
    .await?;
    let candidates = nul_separated(&candidates)
        .filter(|path| path.ends_with('/'))
        .collect::<Vec<_>>();
    let mut directories = Vec::new();
    for batch in candidates.chunks(PATH_BATCH) {
        let mut arguments = vec!["check-ignore", "-v", "--"];
        arguments.extend(batch.iter().copied());
        let output = runner.run(listing(&arguments)).await?;
        // Exit status 1 means none of the paths is ignored.
        if !output.success() && output.exit_code != Some(1) {
            return Err(GitError::CommandFailed {
                command: "git check-ignore".to_string(),
                stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
            });
        }
        let decisions = String::from_utf8_lossy(&output.stdout).into_owned();
        directories.extend(
            decisions
                .lines()
                .filter_map(|decision| tracked_rule_decision(decision, &tracked))
                .map(str::to_string),
        );
    }

    Ok(directories)
}

/// The path one `git check-ignore -v` line, `<source>:<line>:<pattern>`,
/// a tab, then the path, says a pattern of one of the `tracked` ignore files
/// ignores, or `None` for any other source, a negated pattern, or a path
/// Git had to quote.
fn tracked_rule_decision<'a>(
    decision: &'a str,
    tracked: &std::collections::HashSet<&str>,
) -> Option<&'a str> {
    let (rule, path) = decision.split_once('\t')?;
    let pattern = tracked.iter().find_map(|source| {
        let (line, pattern) = rule
            .strip_prefix(source)?
            .strip_prefix(':')?
            .split_once(':')?;

        line.bytes()
            .all(|byte| byte.is_ascii_digit())
            .then_some(pattern)
    })?;

    (!pattern.starts_with('!') && !path.starts_with('"')).then_some(path)
}

/// The non-empty entries of Git's NUL-separated `listing`.
fn nul_separated(listing: &str) -> impl Iterator<Item = &str> {
    listing.split('\0').filter(|entry| !entry.is_empty())
}

/// Removes the ignored `paths` of the worktree at `worktree_path`, such as
/// directories [`tracked_rule_ignored_directories`] listed, and nothing
/// else: Git treats each path literally, `-X` removes only what it ignores,
/// and a single `-f` leaves any repository nested inside alone, which Git
/// reports as skipped. Only the paths Git reports removing count. Each
/// batch runs under the long command bound; one that runs out of time or
/// fails stops the clean.
pub(crate) async fn clean_ignored(worktree_path: PathBuf, paths: Vec<String>) -> IgnoredClean {
    clean_ignored_with(worktree_path, paths, &ProcessAsyncGitCommandRunner).await
}

/// See [`clean_ignored`]; runs Git through `runner`.
pub(crate) async fn clean_ignored_with(
    worktree_path: PathBuf,
    paths: Vec<String>,
    runner: &dyn super::repo::AsyncGitCommandRunner,
) -> IgnoredClean {
    let mut clean = IgnoredClean {
        is_complete: true,
        removed: Vec::new(),
    };
    for batch in paths.chunks(PATH_BATCH) {
        let mut arguments = ["--literal-pathspecs", "clean", "-f", "-d", "-X", "--"]
            .map(str::to_string)
            .to_vec();
        arguments.extend(batch.iter().cloned());
        let command = AsyncGitCommand::new(worktree_path.clone(), arguments).with_environment(
            UNTRANSLATED
                .iter()
                .map(|(key, value)| ((*key).to_string(), (*value).to_string()))
                .collect(),
        );
        let Ok(output) = run_git_command_with_runner(command, "Git clean failed", runner).await
        else {
            clean.is_complete = false;

            break;
        };
        clean.removed.extend(
            output
                .lines()
                .filter_map(|line| line.strip_prefix("Removing "))
                .map(str::to_string),
        );
    }

    clean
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
