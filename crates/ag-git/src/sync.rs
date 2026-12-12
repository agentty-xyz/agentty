//! Commit, diff, worktree status, and remote synchronization workflows,
//! including pre-commit hook handling, pull-rebase, push, and branch tracking.

use std::collections::HashMap;
use std::io::Read;
use std::path::{Component, Path, PathBuf};
use std::process::Output;
use std::sync::Arc;
use std::time::Duration;

use ag_telemetry::{FutureExt, Outcome, Span};
#[cfg(unix)]
use rustix::fs::{self as rustix_fs, Access};
use tokio::time;

use super::error::GitError;
use super::hook::{CommitHookRunner, HookOutput, PRE_COMMIT_HOOK_LABEL};
use super::rebase::{
    GIT_INDEX_LOCK_RETRY_ATTEMPTS, GIT_INDEX_LOCK_RETRY_DELAY, GitCommandRunner,
    ProcessGitCommandRunner, is_git_index_lock_error, is_rebase_conflict,
    run_git_command_with_index_lock_retry, run_git_command_with_index_lock_retry_with_dependencies,
};
use super::repo::{
    AsyncGitCommand, AsyncGitCommandOutput, AsyncGitCommandRunner, ProcessAsyncGitCommandRunner,
    command_output_detail, run_git_command, run_git_command_output_sync,
    run_git_command_output_with_env_sync, run_git_command_sync, run_git_command_with_runner,
    run_history_git_command, spawn_blocking_in_context,
};
use crate::{CommitIdentity, ThreadSleeper};

/// Map of local branch names to their tip commit and tracked-upstream status.
pub type BranchTrackingMap = HashMap<String, BranchTrackingStatus>;

/// Result of pushing one explicit remote branch.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct BranchPushOutcome {
    /// Whether Git updated the destination ref rather than finding it current.
    pub updated: bool,
    /// Remote-tracking reference configured by the successful push.
    pub upstream_reference: String,
}

/// Tip commit and tracked-upstream comparison of one local branch.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct BranchTrackingStatus {
    /// Full object id of the branch tip, which callers can use to detect
    /// unchanged branches between snapshots.
    pub commit_hash: String,
    /// Ahead/behind counts relative to the tracked upstream branch, or `None`
    /// when the branch has no upstream or its upstream is gone.
    pub upstream_status: Option<(u32, u32)>,
}

/// Line totals for a worktree diff, read from `git diff --numstat`.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct DiffStats {
    /// Added text lines across all changed files; binary files add none.
    pub added_lines: u64,
    /// Deleted text lines across all changed files; binary files add none.
    pub deleted_lines: u64,
    /// Whether any file changed, including binary-only and metadata-only
    /// changes such as mode changes, pure renames, and empty new files.
    pub has_changes: bool,
}

impl DiffStats {
    /// Sums `git diff --numstat` rows, counting binary `-` columns as zero
    /// lines just as their `Binary files differ` patch contributes none.
    fn from_numstat(output: &str) -> Result<Self, GitError> {
        output
            .lines()
            .filter(|line| !line.is_empty())
            .try_fold(Self::default(), |stats, line| {
                let malformed =
                    || GitError::OutputParse(format!("Malformed `git diff --numstat` row: {line}"));
                let (added_lines, row_rest) = line.split_once('\t').ok_or_else(malformed)?;
                let (deleted_lines, _path) = row_rest.split_once('\t').ok_or_else(malformed)?;
                let added_lines = Self::numstat_count(added_lines).ok_or_else(malformed)?;
                let deleted_lines = Self::numstat_count(deleted_lines).ok_or_else(malformed)?;

                Ok(Self {
                    added_lines: stats.added_lines.saturating_add(added_lines),
                    deleted_lines: stats.deleted_lines.saturating_add(deleted_lines),
                    has_changes: true,
                })
            })
    }

    /// Parses one numstat count column, where `-` marks a binary file.
    fn numstat_count(column: &str) -> Option<u64> {
        if column == "-" {
            return Some(0);
        }

        column.parse().ok()
    }
}

const COMMIT_ALL_HOOK_RETRY_ATTEMPTS: usize = 5;
const MAX_WORKTREE_FILE_BYTE_COUNT: usize = 1024 * 1024;
const PRE_COMMIT_CONFIG_FILES: [&str; 2] = [".pre-commit-config.yaml", ".pre-commit-config.yml"];

/// Bounded content returned when reading a worktree file for presentation.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum WorktreeFileContent {
    /// The file contains valid UTF-8 text within the preview byte limit.
    Text(String),
    /// The file does not exist in the current worktree.
    Missing,
    /// The file is not valid UTF-8 text.
    Binary,
    /// The file exceeds the preview byte limit.
    TooLarge,
}

/// Controls how single-commit session branches treat the commit message when
/// amending `HEAD`.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SingleCommitMessageStrategy {
    /// Replaces the existing `HEAD` message with the newly generated message.
    Replace,
    /// Keeps the current `HEAD` message while amending file content only.
    Reuse,
}

/// Result of attempting `git pull --rebase`.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum PullRebaseResult {
    /// Pull and rebase completed successfully.
    Completed,
    /// Pull stopped because of merge conflicts.
    Conflict {
        /// Git diagnostic describing the conflict state.
        detail: String,
    },
}

/// Stages all changes and commits them with the given message, running the
/// `pre-commit` hook through `hooks` rather than in the host Git process.
///
/// # Arguments
/// * `repo_path` - Path to the git repository or worktree
/// * `commit_message` - Message for the commit
/// * `hooks` - Runner of the repository's `pre-commit` hook
/// # Returns
/// Ok(()) on success.
///
/// # Errors
/// Returns a [`GitError`] if staging, the hook, or committing changes fails.
pub(crate) async fn commit_all(
    repo_path: PathBuf,
    commit_message: String,
    hooks: Arc<dyn CommitHookRunner>,
) -> Result<(), GitError> {
    commit_all_with_retry(
        repo_path,
        commit_message,
        (SingleCommitMessageStrategy::Replace, false, None),
        hooks,
    )
    .await
}

/// Stages all changes and keeps a single commit for the provided message.
///
/// Creates a new commit when `HEAD` has no commits beyond `base_branch`.
/// Otherwise, amends `HEAD` so the branch keeps one evolving session commit.
///
/// # Arguments
/// * `repo_path` - Path to the git repository or worktree
/// * `base_branch` - Branch used to detect whether a session commit already
///   exists on `HEAD`
/// * `commit_message` - Message that identifies the session commit
/// * `message_strategy` - Whether amends replace or reuse the existing `HEAD`
///   message
/// * `hooks` - Runner of the repository's `pre-commit` hook
/// # Returns
/// Ok(()) on success.
///
/// # Errors
/// Returns a [`GitError`] if staging, commit lookup, the hook, or committing
/// changes fails.
pub(crate) async fn commit_all_preserving_single_commit(
    repo_path: PathBuf,
    base_branch: String,
    commit_message: String,
    message_strategy: SingleCommitMessageStrategy,
    hooks: Arc<dyn CommitHookRunner>,
) -> Result<(), GitError> {
    let amend_existing_commit = has_commits_since(repo_path.clone(), base_branch).await?;

    commit_all_with_retry(
        repo_path,
        commit_message,
        (message_strategy, amend_existing_commit, None),
        hooks,
    )
    .await
}

/// Commits all changes of a node worktree as its one evolving commit since
/// `base_commit`, as [`commit_all_preserving_single_commit`] does with a
/// replaced message, written and committed by `identity` alone: Git's
/// configuration names no one, and an amended commit takes `identity` as
/// its author too.
///
/// # Errors
/// Returns a [`GitError`] if staging, commit lookup, the hook, or committing
/// changes fails.
pub(crate) async fn commit_node_changes(
    repo_path: PathBuf,
    base_commit: String,
    commit_message: String,
    identity: CommitIdentity,
    hooks: Arc<dyn CommitHookRunner>,
) -> Result<(), GitError> {
    let amend_existing_commit = has_commits_since(repo_path.clone(), base_commit).await?;

    commit_all_with_retry(
        repo_path,
        commit_message,
        (
            SingleCommitMessageStrategy::Replace,
            amend_existing_commit,
            Some(identity),
        ),
        hooks,
    )
    .await
}

/// Whether Git strips `character` from the ends of a name or an email, so
/// that a value with such an end is not written as given.
fn is_git_crud(character: char) -> bool {
    character <= ' ' || ".,:;<>\"\\'".contains(character)
}

/// Returns the name and email the user's global Git configuration sets,
/// or `None` when it sets either not at all or one Git would not write as
/// given, such as a name ending in a full stop; `global_config` reads another
/// file as the global one.
///
/// # Errors
/// Returns an error when Git cannot be run.
pub(crate) async fn global_commit_identity(
    global_config: Option<PathBuf>,
) -> Result<Option<CommitIdentity>, GitError> {
    let read = |key: &str| {
        let mut command = AsyncGitCommand::new(
            std::env::temp_dir(),
            ["config", "--global", "--includes", "--get", key]
                .map(String::from)
                .to_vec(),
        );
        if let Some(global_config) = &global_config {
            command = command.with_environment(vec![(
                "GIT_CONFIG_GLOBAL".to_string(),
                global_config.to_string_lossy().into_owned(),
            )]);
        }
        ProcessAsyncGitCommandRunner.run(command)
    };
    let (name, email) = (read("user.name").await?, read("user.email").await?);
    let value = |output: &AsyncGitCommandOutput| {
        output
            .success()
            .then(|| String::from_utf8_lossy(&output.stdout).trim().to_string())
            .filter(|value| {
                !value.is_empty()
                    && !value.starts_with(is_git_crud)
                    && !value.ends_with(is_git_crud)
            })
    };

    Ok(value(&name)
        .zip(value(&email))
        .map(|(name, email)| CommitIdentity { name, email }))
}

/// Stages all changes in the repository or worktree.
///
/// # Arguments
/// * `repo_path` - Path to the git repository or worktree
///
/// # Returns
/// Ok(()) on success.
///
/// # Errors
/// Returns a [`GitError`] if `git add -A` fails.
pub(crate) async fn stage_all(repo_path: PathBuf) -> Result<(), GitError> {
    spawn_blocking_in_context(move || stage_all_sync(&repo_path)).await?
}

/// Verifies that configured pre-commit validation has an executable Git hook.
///
/// # Errors
/// Returns [`GitError::PreCommitHookMissing`] when a supported configuration
/// exists without an executable hook, or a command error when the effective
/// hook path cannot be resolved.
pub(crate) async fn check_pre_commit_hook_ready(repo_path: PathBuf) -> Result<(), GitError> {
    spawn_blocking_in_context(move || ensure_pre_commit_hook_ready(&repo_path)).await?
}

/// Runs the effective Git `pre-commit` hook against the current index
/// through `hooks`, never in the host Git process.
///
/// Missing hooks are accepted so repositories without configured validation
/// retain Git's normal commit behavior. Hook failures are returned with their
/// captured output.
///
/// # Errors
/// Returns a [`GitError`] when the hook cannot run or rejects the staged
/// changes.
pub(crate) async fn run_pre_commit_hook(
    repo_path: PathBuf,
    hooks: Arc<dyn CommitHookRunner>,
) -> Result<(), GitError> {
    let hook = run_effective_pre_commit_hook(&repo_path, hooks.as_ref()).await?;
    if hook.success {
        return Ok(());
    }

    Err(hook.rejection(PRE_COMMIT_HOOK_LABEL))
}

/// Runs the repository's `pre-commit` hook through `hooks`, or accepts the
/// changes at once when no executable hook is configured, so repositories
/// without one never start a hook runner, such as a sandbox.
///
/// # Errors
/// Returns a [`GitError`] when the hook path cannot be resolved or the
/// runner cannot run the hook.
pub(crate) async fn run_effective_pre_commit_hook(
    repo_path: &Path,
    hooks: &dyn CommitHookRunner,
) -> Result<HookOutput, GitError> {
    let path = repo_path.to_path_buf();
    let hook_path =
        spawn_blocking_in_context(move || resolve_pre_commit_hook_path(&path)).await??;
    if !is_executable_hook(&hook_path) {
        return Ok(HookOutput {
            output: String::new(),
            success: true,
        });
    }

    hooks.run_pre_commit(repo_path.to_path_buf()).await
}

/// Returns the short hash of the current `HEAD` commit.
///
/// # Arguments
/// * `repo_path` - Path to the git repository or worktree
///
/// # Returns
/// The short commit hash as a string.
///
/// # Errors
/// Returns a [`GitError`] if resolving `HEAD` fails.
pub(crate) async fn head_short_hash(repo_path: PathBuf) -> Result<String, GitError> {
    let error_context = "Failed to resolve HEAD hash";
    let output = run_git_command(
        repo_path,
        vec![
            "rev-parse".to_string(),
            "--short".to_string(),
            "HEAD".to_string(),
        ],
        error_context.to_string(),
    )
    .await?;

    parse_resolved_hash(&output, error_context)
}

/// Returns the full hash of the current `HEAD` commit.
///
/// # Arguments
/// * `repo_path` - Path to the git repository or worktree
///
/// # Returns
/// The full commit hash as a string.
///
/// # Errors
/// Returns a [`GitError`] if resolving `HEAD` fails.
pub(crate) async fn head_hash(repo_path: PathBuf) -> Result<String, GitError> {
    let error_context = "Failed to resolve HEAD hash";
    let output = run_history_git_command(
        repo_path,
        vec!["rev-parse".to_string(), "HEAD".to_string()],
        error_context.to_string(),
    )
    .await?;

    parse_resolved_hash(&output, error_context)
}

/// Returns the full commit hash for a git reference.
///
/// # Arguments
/// * `repo_path` - Path to the git repository or worktree.
/// * `reference` - Branch, tag, or commit-ish to resolve.
///
/// # Returns
/// The full commit hash as a string.
///
/// # Errors
/// Returns a [`GitError`] if the reference cannot be resolved to a commit.
pub(crate) async fn ref_hash(repo_path: PathBuf, reference: String) -> Result<String, GitError> {
    let error_context = format!("Failed to resolve `{reference}` hash");
    let output = run_history_git_command(
        repo_path,
        vec![
            "rev-parse".to_string(),
            "--verify".to_string(),
            format!("{reference}^{{commit}}"),
        ],
        error_context.clone(),
    )
    .await?;

    parse_resolved_hash(&output, &error_context)
}

/// Returns the full hash of the best common ancestor of `first` and
/// `second`, each a branch, tag, or commit-ish.
///
/// # Errors
/// Returns a [`GitError`] when either reference does not resolve or the two
/// share no history.
pub(crate) async fn merge_base(
    repo_path: PathBuf,
    first: String,
    second: String,
) -> Result<String, GitError> {
    let error_context = format!("Failed to find the merge base of `{first}` and `{second}`");
    let output = run_history_git_command(
        repo_path,
        vec![
            "merge-base".to_string(),
            "--end-of-options".to_string(),
            first,
            second,
        ],
        error_context.clone(),
    )
    .await?;

    parse_resolved_hash(&output, &error_context)
}

/// Returns the trimmed hash printed by `git rev-parse`, rejecting empty
/// output with `error_context`.
fn parse_resolved_hash(output: &str, error_context: &str) -> Result<String, GitError> {
    let hash = output.trim();
    if hash.is_empty() {
        return Err(GitError::OutputParse(format!(
            "{error_context}: empty output"
        )));
    }

    Ok(hash.to_string())
}

/// Returns the full `HEAD` commit message, or `None` when no commits exist.
///
/// # Errors
/// Returns a [`GitError`] if `HEAD` cannot be inspected.
pub(crate) async fn head_commit_message(repo_path: PathBuf) -> Result<Option<String>, GitError> {
    spawn_blocking_in_context(move || head_commit_message_sync(&repo_path)).await?
}

/// Deletes a git branch.
///
/// Uses -D to force deletion even if not merged.
///
/// # Arguments
/// * `repo_path` - Path to the git repository root
/// * `branch_name` - Name of the branch to delete
///
/// # Returns
/// Ok(()) on success.
///
/// # Errors
/// Returns a [`GitError`] if the branch delete command fails or exceeds its
/// runtime bound.
pub(crate) async fn delete_branch(repo_path: PathBuf, branch_name: String) -> Result<(), GitError> {
    run_git_command(
        repo_path,
        vec!["branch".to_string(), "-D".to_string(), branch_name],
        "Git branch deletion failed".to_string(),
    )
    .await?;

    Ok(())
}

/// Deletes branch `branch_name` in the repository at `repo_path` only while
/// it still points at `commit`, the head its caller read, and no worktree
/// is checked out on it, so a commit made since then, or a checkout still
/// using it, fails the deletion instead of losing work.
///
/// # Errors
/// Returns [`GitError::CommandFailed`] when the branch moved, is gone, is
/// checked out, or Git cannot delete it.
pub(crate) async fn delete_branch_at(
    repo_path: PathBuf,
    branch_name: String,
    commit: String,
) -> Result<(), GitError> {
    // `update-ref` does not check what `git branch -D` would: a worktree
    // still checked out on the branch.
    if !crate::worktree::branch_worktrees(repo_path.clone(), branch_name.clone())
        .await?
        .is_empty()
    {
        return Err(GitError::CommandFailed {
            command: "git update-ref -d".to_string(),
            stderr: "a worktree is still checked out on the branch".to_string(),
        });
    }
    run_git_command(
        repo_path,
        vec![
            "update-ref".to_string(),
            "-d".to_string(),
            format!("refs/heads/{branch_name}"),
            commit,
        ],
        "Git branch deletion failed".to_string(),
    )
    .await?;

    Ok(())
}

/// Returns the output of `git diff` for the given repository path, showing
/// all changes (committed and uncommitted) relative to the base branch.
///
/// Copies the repository index into a temporary index and uses
/// `git add --intent-to-add` there to make untracked files visible, then
/// finds the merge-base between `HEAD` and `base_branch` to diff against the
/// fork point. To avoid re-showing squash-merged/cherry-picked session commits
/// on non-rebased branches, this also checks `git cherry` and, when applicable,
/// diffs from the last leading commit already applied to `base_branch`.
/// The real repository index is never modified. Text conversion and external
/// diff helpers are disabled so driver output cannot replace source evidence
/// or the patch format.
///
/// # Arguments
/// * `repo_path` - Path to the git repository or worktree
/// * `base_branch` - Branch to diff against (e.g., `main`)
///
/// # Returns
/// The diff output as a string.
///
/// # Errors
/// Returns a [`GitError`] if preparing the temporary index or generating the
/// diff fails.
pub(crate) async fn diff(repo_path: PathBuf, base_branch: String) -> Result<String, GitError> {
    diff_output(repo_path, base_branch, DiffOutputFormat::Patch).await
}

/// Captures source-coordinate patches from committed trees only. Pinning the
/// source ref keeps publication evidence independent of subsequent local
/// commits, index changes, untracked files, and diff presentation drivers.
pub(crate) async fn committed_diff(
    repo_path: PathBuf,
    base_branch: String,
    source_ref: String,
) -> Result<String, GitError> {
    let source = ref_hash(repo_path.clone(), source_ref).await?;
    let base = ref_hash(repo_path.clone(), base_branch).await?;

    run_git_command(
        repo_path,
        vec![
            "-c".into(),
            "diff.suppressBlankEmpty=false".into(),
            "-c".into(),
            "diff.noprefix=false".into(),
            "diff".into(),
            "--no-color".into(),
            "--no-textconv".into(),
            "--no-ext-diff".into(),
            "--src-prefix=a/".into(),
            "--dst-prefix=b/".into(),
            format!("{base}...{source}"),
            "--".into(),
        ],
        "Git committed diff failed".into(),
    )
    .await
}

/// Acquires exact advertised remote commits without depending on, or updating,
/// tracking refs or `FETCH_HEAD`: both branch tips are resolved in one
/// advertisement at `url`, the address the host recorded for the remote,
/// then fetched by their immutable IDs into the objects of the common Git
/// directory `common_dir`, with the repository's configuration ignored (see
/// [`crate::network`]).
///
/// # Errors
/// Returns an error when the address is not one the host reaches, either
/// advertised branch is missing or malformed, or the commits cannot be
/// fetched. No error holds a user name or token the address carries.
pub(crate) async fn fetch_remote_branch_commits(
    common_dir: PathBuf,
    url: String,
    (base_branch, source_branch): (String, String),
) -> Result<(String, String), GitError> {
    crate::remote::check_recorded_address(&url)?;
    let base_ref = format!("refs/heads/{base_branch}");
    let source_ref = format!("refs/heads/{source_branch}");
    let network = crate::network::NetworkRepository::open(common_dir, &url).await?;
    let listed = network
        .run(&[
            "ls-remote",
            "--refs",
            "--",
            crate::network::NETWORK_REMOTE,
            &base_ref,
            &source_ref,
        ])
        .await?;
    if !listed.success {
        return Err(network_failure("git ls-remote", &url, &listed.stderr));
    }
    let missing_branch = |role: &str, branch: &str| {
        GitError::OutputParse(format!(
            "The remote does not advertise {role} branch `{branch}`"
        ))
    };
    let base = advertised_commit(&listed.stdout, &base_ref)
        .ok_or_else(|| missing_branch("review target", &base_branch))?;
    let source = advertised_commit(&listed.stdout, &source_ref)
        .ok_or_else(|| missing_branch("published", &source_branch))?;
    let fetched = network.fetch(&[&base, &source]).await?;
    if !fetched.success {
        return Err(network_failure("git fetch", &url, &fetched.stderr));
    }

    Ok((base, source))
}

/// The error of a network `command` to `url` that failed with `stderr`.
fn network_failure(command: &str, url: &str, stderr: &str) -> GitError {
    GitError::CommandFailed {
        command: command.to_string(),
        stderr: format!(
            "Git could not reach `{}`: {}",
            crate::network::printable(&crate::network::redacted_url(url)),
            crate::network::printable(stderr)
        ),
    }
}

/// Selects an exact ref name and accepts only full SHA-1 or SHA-256 object IDs.
fn advertised_commit(output: &str, reference: &str) -> Option<String> {
    output
        .lines()
        .filter_map(|line| line.split_once('\t'))
        .find(|(_, name)| *name == reference)
        .map(|(hash, _)| hash)
        .filter(|hash| {
            matches!(hash.len(), 40 | 64) && hash.bytes().all(|byte| byte.is_ascii_hexdigit())
        })
        .map(str::to_string)
}

/// Returns repository-relative changed paths using the same isolated index and
/// fork-point semantics as [`diff`].
pub(crate) async fn diff_changed_files(
    repo_path: PathBuf,
    base_branch: String,
) -> Result<Vec<String>, GitError> {
    let output = diff_output(repo_path, base_branch, DiffOutputFormat::NameOnly).await?;

    Ok(output
        .lines()
        .map(str::trim)
        .filter(|path| !path.is_empty())
        .map(str::to_string)
        .collect())
}

/// Returns added and deleted line totals using the same isolated index and
/// fork-point semantics as [`diff`], without generating patch text.
///
/// `git diff --numstat` counts the same body lines as the patch, including
/// renames, intent-to-add untracked files, and binary files as zero lines.
///
/// # Errors
/// Returns a [`GitError`] if preparing the temporary index or generating the
/// numstat output fails, or a numstat row cannot be parsed.
pub(crate) async fn diff_stats(
    repo_path: PathBuf,
    base_branch: String,
) -> Result<DiffStats, GitError> {
    let output = diff_output(repo_path, base_branch, DiffOutputFormat::NumStat).await?;

    DiffStats::from_numstat(&output)
}

/// Output shape requested from the shared isolated-index diff pipeline.
#[derive(Clone, Copy)]
enum DiffOutputFormat {
    /// Changed repository-relative paths only.
    NameOnly,
    /// Per-file added and deleted line counts.
    NumStat,
    /// Full unified patch text.
    Patch,
}

impl DiffOutputFormat {
    /// Returns the `git diff` flag selecting this output, if any.
    fn flag(self) -> Option<&'static str> {
        match self {
            Self::NameOnly => Some("--name-only"),
            Self::NumStat => Some("--numstat"),
            Self::Patch => None,
        }
    }
}

/// Generates patch, name-only, or numstat output without mutating the real
/// repository index.
async fn diff_output(
    repo_path: PathBuf,
    base_branch: String,
    format: DiffOutputFormat,
) -> Result<String, GitError> {
    spawn_blocking_in_context(move || -> Result<String, GitError> {
        let index_path = resolve_diff_index_path(&repo_path)?;
        let index_path = PathBuf::from(index_path.trim());
        let index_path = if index_path.is_absolute() {
            index_path
        } else {
            repo_path.join(index_path)
        };

        diff_output_after_index_resolution(&repo_path, &base_branch, format, &index_path)
    })
    .await?
}

/// Generates diff output after the real index path has been resolved.
fn diff_output_after_index_resolution(
    repo_path: &Path,
    base_branch: &str,
    format: DiffOutputFormat,
    index_path: &Path,
) -> Result<String, GitError> {
    let result = (|| -> Result<String, GitError> {
        let temporary_index = copy_git_index_to_temp(index_path)?;
        let exclusions = embedded_repository_exclusions(repo_path)?;
        let intent_to_add = ["add", "-A", "--intent-to-add", "--", "."]
            .into_iter()
            .chain(exclusions.iter().map(String::as_str))
            .collect::<Vec<_>>();

        run_git_command_with_index_sync(
            repo_path,
            &intent_to_add,
            &temporary_index,
            "Git add --intent-to-add failed",
        )?;

        let merge_base_output =
            run_git_command_output_sync(repo_path, &["merge-base", "HEAD", base_branch])?;

        let diff_target = if merge_base_output.status.success() {
            resolve_diff_target(
                repo_path,
                base_branch,
                String::from_utf8_lossy(&merge_base_output.stdout).trim(),
            )?
        } else {
            base_branch.to_string()
        };

        // Machine-parsed patches need source coordinates and Git's built-in
        // format, independent of presentation settings or diff drivers.
        let mut args = vec![
            "-c",
            "diff.suppressBlankEmpty=false",
            "-c",
            "diff.noprefix=false",
            "diff",
            "--no-color",
            "--no-textconv",
            "--no-ext-diff",
            SUBMODULE_ISOLATION,
            "--src-prefix=a/",
            "--dst-prefix=b/",
        ];
        args.extend(format.flag());
        args.push(diff_target.as_str());

        run_git_command_with_index_sync(repo_path, &args, &temporary_index, "Git diff failed")
    })();

    result.map_err(|error| classify_diff_repository_error(repo_path, error))
}

/// Resolves the real index path and classifies a reclaimed repository.
fn resolve_diff_index_path(repo_path: &Path) -> Result<String, GitError> {
    run_git_command_sync(
        repo_path,
        &["rev-parse", "--git-path", "index"],
        "Git index path resolution failed",
    )
    .map_err(|error| classify_diff_repository_error(repo_path, error))
}

/// Preserves ordinary Git failures while typing unavailable repository paths.
fn classify_diff_repository_error(repo_path: &Path, error: GitError) -> GitError {
    if !diff_repository_is_unavailable(repo_path) {
        return error;
    }

    GitError::RepositoryUnavailable {
        detail: error.to_string(),
    }
}

/// Probes repository discovery without interpreting localized Git output.
fn diff_repository_is_unavailable(repo_path: &Path) -> bool {
    if !repo_path.is_dir() {
        return true;
    }

    diff_repository_probe_is_unavailable(run_git_command_output_sync(
        repo_path,
        &["rev-parse", "--git-dir"],
    ))
}

/// Treats only a completed, unsuccessful discovery probe as unavailable.
fn diff_repository_probe_is_unavailable(probe: Result<Output, GitError>) -> bool {
    match probe {
        Ok(output) => !output.status.success(),
        Err(_) => false,
    }
}

/// Reads one repository-relative worktree file with a fixed memory bound.
///
/// The path must contain only normal relative components. Canonical path
/// validation also rejects symlinks that resolve outside `repo_path`.
///
/// # Errors
/// Returns a [`GitError`] when the path is unsafe, repository path resolution
/// fails, or the selected file cannot be read.
pub(crate) async fn read_worktree_file(
    repo_path: PathBuf,
    relative_path: String,
) -> Result<WorktreeFileContent, GitError> {
    spawn_blocking_in_context(move || read_worktree_file_sync(&repo_path, &relative_path)).await?
}

/// Performs the bounded worktree read on a blocking worker thread.
fn read_worktree_file_sync(
    repo_path: &Path,
    relative_path: &str,
) -> Result<WorktreeFileContent, GitError> {
    let relative_file_path = Path::new(relative_path);
    if relative_path.is_empty()
        || relative_file_path
            .components()
            .any(|component| !matches!(component, Component::Normal(_)))
    {
        return Err(GitError::OutputParse(format!(
            "Unsafe worktree file path: {relative_path}"
        )));
    }

    let canonical_repo_path = std::fs::canonicalize(repo_path)?;
    let candidate_path = repo_path.join(relative_file_path);
    let canonical_file_path = match std::fs::canonicalize(candidate_path) {
        Ok(path) => path,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Ok(WorktreeFileContent::Missing);
        }
        Err(error) => return Err(error.into()),
    };
    if !canonical_file_path.starts_with(canonical_repo_path) {
        return Err(GitError::OutputParse(format!(
            "Worktree file resolves outside repository: {relative_path}"
        )));
    }

    let file = std::fs::File::open(canonical_file_path)?;
    let mut bytes = Vec::with_capacity(MAX_WORKTREE_FILE_BYTE_COUNT.min(8192));
    file.take((MAX_WORKTREE_FILE_BYTE_COUNT as u64).saturating_add(1))
        .read_to_end(&mut bytes)?;

    Ok(worktree_file_content(bytes))
}

/// Classifies bytes read through the bounded worktree-file reader.
fn worktree_file_content(bytes: Vec<u8>) -> WorktreeFileContent {
    if bytes.len() > MAX_WORKTREE_FILE_BYTE_COUNT {
        return WorktreeFileContent::TooLarge;
    }

    match String::from_utf8(bytes) {
        Ok(content) => WorktreeFileContent::Text(content),
        Err(_) => WorktreeFileContent::Binary,
    }
}

/// Copies one repository index beside its source and returns the temporary
/// path used by isolated read-only diff commands. Preserving its modification
/// time retains Git's racy-clean checks for same-size edits with matching stat
/// data.
fn copy_git_index_to_temp(index_path: &Path) -> Result<tempfile::TempPath, GitError> {
    let index_parent = index_path.parent().ok_or_else(|| {
        GitError::OutputParse(format!(
            "Git index path has no parent: {}",
            index_path.display()
        ))
    })?;
    let mut temporary_index =
        tempfile::NamedTempFile::new_in(index_parent).map_err(|error| GitError::CommandFailed {
            command: "create temporary git index".to_string(),
            stderr: error.to_string(),
        })?;
    (|| -> std::io::Result<()> {
        let mut source_index = std::fs::File::open(index_path)?;
        let modified = source_index.metadata()?.modified()?;
        std::io::copy(&mut source_index, temporary_index.as_file_mut())?;
        temporary_index
            .as_file()
            .set_times(std::fs::FileTimes::new().set_modified(modified))
    })()
    .map_err(|error| GitError::CommandFailed {
        command: "copy git index".to_string(),
        stderr: error.to_string(),
    })?;

    Ok(temporary_index.into_temp_path())
}

/// Runs one git command against a temporary index without touching the real
/// index.
fn run_git_command_with_index_sync(
    repo_path: &Path,
    args: &[&str],
    index_path: &Path,
    error_context: &str,
) -> Result<String, GitError> {
    let output = run_git_command_output_with_env_sync(
        repo_path,
        args,
        &[("GIT_INDEX_FILE", index_path.as_os_str())],
    )?;
    if !output.status.success() {
        return Err(GitError::CommandFailed {
            command: format!("git {}", args.join(" ")),
            stderr: format!(
                "{error_context}: {}",
                command_output_detail(&output.stdout, &output.stderr)
            ),
        });
    }

    Ok(String::from_utf8_lossy(&output.stdout).into_owned())
}

/// Keeps status and diff from inspecting tracked submodule paths: Git would
/// otherwise run `git status` inside each one, and so the configuration of
/// whatever repository a session left there. The command-line flag
/// overrides any `ignore` setting in `.gitmodules`, which sessions can edit.
const SUBMODULE_ISOLATION: &str = "--ignore-submodules=all";

/// Returns whether a repository or worktree has no uncommitted changes.
///
/// # Arguments
/// * `repo_path` - Path to the git repository or worktree
///
/// # Returns
/// `true` when `git status --porcelain` is empty, `false` otherwise.
///
/// # Errors
/// Returns a [`GitError`] if `git status --porcelain` cannot be executed.
pub(crate) async fn is_worktree_clean(repo_path: PathBuf) -> Result<bool, GitError> {
    let status_output = worktree_status(repo_path).await?;

    Ok(status_output.trim().is_empty())
}

/// Returns a stable porcelain status snapshot for a repository or worktree.
///
/// The snapshot includes untracked files so cleanup and review workflows can
/// detect all local filesystem changes in the worktree.
///
/// # Arguments
/// * `repo_path` - Path to the git repository or worktree
///
/// # Returns
/// Raw `git status --porcelain=v1 --untracked-files=all` stdout.
///
/// # Errors
/// Returns a [`GitError`] if the status command cannot be executed.
pub(crate) async fn worktree_status(repo_path: PathBuf) -> Result<String, GitError> {
    run_history_git_command(
        repo_path,
        vec![
            "status".to_string(),
            "--porcelain=v1".to_string(),
            "--untracked-files=all".to_string(),
            SUBMODULE_ISOLATION.to_string(),
        ],
        "Git status --porcelain=v1 failed".to_string(),
    )
    .await
}

/// Returns a stable porcelain status snapshot for tracked worktree files only.
///
/// This omits untracked files so session isolation checks can ignore unrelated
/// editor or build artifacts while still catching modifications, deletions, and
/// staged changes to tracked files in the main checkout.
///
/// # Arguments
/// * `repo_path` - Path to the git repository or worktree
///
/// # Returns
/// Raw `git status --porcelain=v1 --untracked-files=no` stdout.
///
/// # Errors
/// Returns a [`GitError`] if the status command cannot be executed.
pub(crate) async fn tracked_worktree_status(repo_path: PathBuf) -> Result<String, GitError> {
    run_git_command(
        repo_path,
        vec![
            "status".to_string(),
            "--porcelain=v1".to_string(),
            "--untracked-files=no".to_string(),
            SUBMODULE_ISOLATION.to_string(),
        ],
        "Git tracked status --porcelain=v1 failed".to_string(),
    )
    .await
}

/// Rebases the checked-out branch of `repo_path` onto the branch of the
/// same name on [`crate::SESSION_REMOTE`] at `fetch_url`, the address the
/// host reaches it at, never one the repository's configuration names. The
/// branch's tip is fetched by its ID with the repository's configuration
/// ignored (see [`crate::network`]), the remote-tracking ref moves to it
/// from what it held, and the rebase goes onto that commit, so no ref an
/// agent writes meanwhile changes what the branch is rebased onto.
///
/// # Errors
/// Returns a [`GitError`] when no branch is checked out, its upstream on the
/// remote has another name (see [`push_target`]), `fetch_url` is not an
/// address the host reaches, the remote has no branch of that name or
/// cannot be fetched from, or the rebase fails for a reason other than
/// conflicts.
pub(crate) async fn pull_rebase(
    repo_path: PathBuf,
    fetch_url: String,
) -> Result<PullRebaseResult, GitError> {
    let command_runner = ProcessAsyncGitCommandRunner;
    let branch = current_branch_name(&repo_path, &command_runner).await?;
    push_target(&repo_path, &branch, &command_runner).await?;
    let common_dir = crate::network::repository_common_dir(repo_path.clone()).await?;
    let Some(tip) =
        fetch_tracking_branch(repo_path.clone(), common_dir, fetch_url, branch.clone()).await?
    else {
        return Err(GitError::OutputParse(format!(
            "`{}` has no branch `{branch}` to pull",
            crate::SESSION_REMOTE
        )));
    };

    rebase_onto_with_runner(repo_path, tip, &command_runner, GIT_INDEX_LOCK_RETRY_DELAY).await
}

/// Rebases the branch checked out at `repo_path` onto the commit `onto`
/// through an injected asynchronous command boundary, retrying transient
/// index lock contention.
async fn rebase_onto_with_runner(
    repo_path: PathBuf,
    onto: String,
    command_runner: &dyn AsyncGitCommandRunner,
    retry_delay: Duration,
) -> Result<PullRebaseResult, GitError> {
    let command = AsyncGitCommand::new(repo_path, vec!["rebase".to_string(), onto])
        .with_environment(vec![
            ("GIT_EDITOR".to_string(), ":".to_string()),
            ("GIT_SEQUENCE_EDITOR".to_string(), ":".to_string()),
        ]);
    let output =
        run_async_git_command_with_index_lock_retry(command, command_runner, retry_delay).await?;

    if output.success() {
        return Ok(PullRebaseResult::Completed);
    }

    let detail = command_output_detail(&output.stdout, &output.stderr);
    if is_rebase_conflict(&detail) {
        return Ok(PullRebaseResult::Conflict { detail });
    }

    Err(GitError::CommandFailed {
        command: "git rebase".to_string(),
        stderr: detail,
    })
}

/// Fetches the tip of `refs/heads/<branch>` at `url`, the address the host
/// reaches [`crate::SESSION_REMOTE`] at, by its ID into the objects of the
/// common Git directory `common_dir`, with the repository's configuration
/// ignored, and moves `refs/remotes/<remote>/<branch>` of `repo_path` to it
/// from the commit it held before the fetch. Returns the tip, or `None`
/// when the remote has no such branch, which leaves the ref alone.
///
/// # Errors
/// Returns an error for a branch name Git could read as an option, an
/// address the host does not reach, a remote that cannot be read or
/// fetched from, and a ref that cannot be written.
pub(crate) async fn fetch_tracking_branch(
    repo_path: PathBuf,
    common_dir: PathBuf,
    url: String,
    branch: String,
) -> Result<Option<String>, GitError> {
    crate::publish::check_name("remote branch", &branch)?;
    let tracking = TrackingRef::read(&repo_path, crate::SESSION_REMOTE, &branch).await?;
    let Some(tip) = crate::publish::fetch_branch_tip(common_dir, url, branch).await? else {
        return Ok(None);
    };
    tracking.advance(&repo_path, &tip).await?;

    Ok(Some(tip))
}

/// Returns the first upstream reference reported for `HEAD` (for example,
/// `origin/main`).
///
/// Git can return multiple lines when multiple merge targets are configured.
/// Pulling with rebase needs one concrete target, so this selects the first
/// non-empty line.
async fn primary_upstream_reference(
    repo_path: &Path,
    command_runner: &dyn AsyncGitCommandRunner,
) -> Result<String, GitError> {
    let upstream_reference = run_git_command_with_runner(
        AsyncGitCommand::new(
            repo_path.to_path_buf(),
            vec![
                "rev-parse".to_string(),
                "--abbrev-ref".to_string(),
                "--symbolic-full-name".to_string(),
                "@{u}".to_string(),
            ],
        ),
        "Failed to resolve upstream branch",
        command_runner,
    )
    .await?;
    let Some(primary_reference) = upstream_reference
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
    else {
        return Err(GitError::OutputParse(
            "Failed to resolve upstream branch: empty output".to_string(),
        ));
    };

    Ok(primary_reference.to_string())
}

/// Returns the configured remote name for the current local branch.
///
/// This is used when the upstream short name omits a remote prefix (for
/// example, `main` with `branch.<name>.remote=.`).
async fn current_branch_remote_name(
    repo_path: &Path,
    command_runner: &dyn AsyncGitCommandRunner,
) -> Result<Option<String>, GitError> {
    let current_branch_name = current_branch_name(repo_path, command_runner).await?;
    let remote_config_key = format!("branch.{current_branch_name}.remote");
    let output = command_runner
        .run(AsyncGitCommand::new(
            repo_path.to_path_buf(),
            vec![
                "config".to_string(),
                "--get".to_string(),
                remote_config_key.clone(),
            ],
        ))
        .await?;

    parse_current_branch_remote_output(&output, &remote_config_key)
}

/// Parses `git config --get` output for one current-branch remote.
fn parse_current_branch_remote_output(
    output: &AsyncGitCommandOutput,
    remote_config_key: &str,
) -> Result<Option<String>, GitError> {
    if output.exit_code == Some(1) {
        return Ok(None);
    }
    if !output.success() {
        let detail = command_output_detail(&output.stdout, &output.stderr);

        return Err(GitError::CommandFailed {
            command: format!("git config --get {remote_config_key}"),
            stderr: format!(
                "Failed to resolve current branch remote `{remote_config_key}`: {detail}"
            ),
        });
    }

    let remote_name = String::from_utf8_lossy(&output.stdout).trim().to_string();
    if remote_name.is_empty() {
        return Err(GitError::OutputParse(format!(
            "Failed to resolve current branch remote `{remote_config_key}`: empty output"
        )));
    }

    Ok(Some(remote_name))
}

/// Returns the current local branch name for `HEAD`.
///
/// Git reads the full reference and the name is its part after
/// `refs/heads/`: an abbreviated name reads `heads/main` instead of `main`
/// while a tag named `main` exists, which an agent can create.
async fn current_branch_name(
    repo_path: &Path,
    command_runner: &dyn AsyncGitCommandRunner,
) -> Result<String, GitError> {
    let reference = run_git_command_with_runner(
        AsyncGitCommand::new(
            repo_path.to_path_buf(),
            vec![
                "rev-parse".to_string(),
                "--symbolic-full-name".to_string(),
                "HEAD".to_string(),
            ],
        ),
        "Failed to resolve current branch name",
        command_runner,
    )
    .await?;
    let reference = reference.trim();
    if reference.is_empty() {
        return Err(GitError::OutputParse(
            "Failed to resolve current branch name: empty output".to_string(),
        ));
    }

    if reference == "HEAD" {
        return Err(GitError::OutputParse(
            "Failed to resolve current branch name: detached HEAD".to_string(),
        ));
    }

    let Some(branch_name) = reference.strip_prefix("refs/heads/") else {
        return Err(GitError::OutputParse(
            "Failed to resolve current branch name: HEAD is not a local branch".to_string(),
        ));
    };

    Ok(branch_name.to_string())
}

/// Runs one asynchronous git command and retries transient index lock
/// contention without blocking a Tokio worker.
async fn run_async_git_command_with_index_lock_retry(
    command: AsyncGitCommand,
    command_runner: &dyn AsyncGitCommandRunner,
    retry_delay: Duration,
) -> Result<AsyncGitCommandOutput, GitError> {
    let mut attempt_count = 0;
    loop {
        attempt_count += 1;
        let output = command_runner.run(command.clone()).await?;
        if output.success() {
            return Ok(output);
        }

        let detail = command_output_detail(&output.stdout, &output.stderr);
        let is_last_attempt = attempt_count == GIT_INDEX_LOCK_RETRY_ATTEMPTS;
        if !is_git_index_lock_error(&detail) || is_last_attempt {
            return Ok(output);
        }

        time::sleep(retry_delay).await;
    }
}

/// Pushes the current branch to the branch of the same name on
/// [`crate::SESSION_REMOTE`], never with force, to every address of
/// `push_urls`, the addresses the host reaches it at, in turn, with the
/// repository's configuration ignored (see [`crate::network`]); the objects
/// come from the checkout's own common Git directory. Neither the remote's
/// name nor its addresses come from the repository's configuration. The
/// branch then becomes tracked there unless it tracks another remote (see
/// [`push_target`]). Returns the remote-tracking branch the push moved, such
/// as `origin/main`. A remote branch holding commits the current branch does
/// not contain refuses the push, so nothing on the remote is overwritten.
///
/// # Errors
/// Returns a [`GitError`] when `push_urls` is empty or holds an address the
/// host does not reach, which sends nothing, no branch is checked out, its
/// upstream on the remote has another name, a push fails, naming the
/// address that failed and those that already took it, or the upstream
/// cannot be written or read.
pub(crate) async fn push_current_branch(
    repo_path: PathBuf,
    push_urls: Vec<String>,
) -> Result<String, GitError> {
    if push_urls.is_empty() {
        return Err(GitError::OutputParse(
            "The remote has no push address, so Agentty sent nothing".to_string(),
        ));
    }
    for url in &push_urls {
        crate::remote::check_recorded_address(url)?;
    }
    let command_runner = ProcessAsyncGitCommandRunner;
    let branch = current_branch_name(&repo_path, &command_runner).await?;
    let own_upstream = push_target(&repo_path, &branch, &command_runner).await?;
    let destination = format!("refs/heads/{branch}");
    let common_dir = crate::network::repository_common_dir(repo_path.clone()).await?;
    let commit = head_commit(&repo_path, &command_runner).await?;
    let tracking = TrackingRef::read(&repo_path, crate::SESSION_REMOTE, &branch).await?;
    let refspec = format!("{commit}:{destination}");
    let mut took = Vec::new();
    for url in &push_urls {
        let output = push_through(common_dir.clone(), url, &refspec, None).await?;
        if !landed(&output, &destination) {
            return Err(partial_push_failure(url, &took, &output));
        }
        took.push(crate::network::redacted_url(url));
    }
    write_upstream(&repo_path, &tracking, (&commit, own_upstream)).await?;

    Ok(format!("{}/{branch}", crate::SESSION_REMOTE))
}

/// Checks that the checked-out branch `local_branch` may be pulled from and
/// pushed to the branch of the same name on [`crate::SESSION_REMOTE`], as
/// Git's `simple` push does:
/// a branch whose upstream there has another name is refused, so a branch
/// started from `origin/main` never lands on `main`. The repository's
/// configuration only refuses here; it never names where the push goes.
/// Returns whether the push may set the branch's upstream: false when the
/// branch tracks another remote, whose upstream the push leaves alone.
async fn push_target(
    repo_path: &Path,
    local_branch: &str,
    command_runner: &dyn AsyncGitCommandRunner,
) -> Result<bool, GitError> {
    let remote = crate::SESSION_REMOTE;
    let upstream_remote = current_branch_remote_name(repo_path, command_runner).await?;
    if upstream_remote.as_deref() == Some(remote)
        && let Some(merge) =
            config_value(repo_path, &format!("branch.{local_branch}.merge")).await?
        && merge.strip_prefix("refs/heads/").unwrap_or(&merge) != local_branch
    {
        return Err(GitError::OutputParse(format!(
            "Branch `{local_branch}` tracks `{}` on `{remote}`, a branch of another name, so \
             Agentty neither pulls nor pushes it",
            crate::network::printable(&merge)
        )));
    }
    crate::publish::check_name("remote branch", local_branch)?;

    Ok(upstream_remote.is_none_or(|upstream| upstream == remote))
}

/// The commit `HEAD` of `repo_path` names.
async fn head_commit(
    repo_path: &Path,
    command_runner: &dyn AsyncGitCommandRunner,
) -> Result<String, GitError> {
    parse_resolved_hash(
        &run_git_command_with_runner(
            AsyncGitCommand::new(
                repo_path.to_path_buf(),
                vec![
                    "rev-parse".to_string(),
                    "--verify".to_string(),
                    "HEAD^{commit}".to_string(),
                ],
            ),
            "Failed to resolve `HEAD` hash",
            command_runner,
        )
        .await?,
        "Failed to resolve `HEAD` hash",
    )
}

/// The value of the configuration `key` in `repo_path`, `None` when unset.
pub(crate) async fn config_value(repo_path: &Path, key: &str) -> Result<Option<String>, GitError> {
    let output = ProcessAsyncGitCommandRunner
        .run(AsyncGitCommand::new(
            repo_path.to_path_buf(),
            ["config", "--get", key].map(String::from).to_vec(),
        ))
        .await?;

    parse_current_branch_remote_output(&output, key)
}

/// Pushes `refspec` to `url` with the objects of `common_dir`, expecting
/// the destination to hold `lease` when there is one.
async fn push_through(
    common_dir: PathBuf,
    url: &str,
    refspec: &str,
    lease: Option<&str>,
) -> Result<crate::network::NetworkOutput, GitError> {
    let destination = refspec
        .split_once(':')
        .map_or("", |(_, destination)| destination);
    let lease = lease.map(|lease| format!("--force-with-lease={destination}:{lease}"));
    let mut arguments = vec![
        "-c",
        "push.pushOption=",
        "push",
        "--porcelain",
        "--no-signed",
    ];
    if let Some(lease) = &lease {
        arguments.push(lease);
    }
    arguments.extend(["--", crate::network::NETWORK_REMOTE, refspec]);

    crate::network::run_at(common_dir, url, &arguments).await
}

/// Whether `output`, a push's, says `destination` holds the pushed commit.
fn landed(output: &crate::network::NetworkOutput, destination: &str) -> bool {
    output.success
        && crate::publish::push_status(&output.stdout, destination)
            .is_some_and(|(flag, _)| matches!(flag, '=' | ' ' | '+' | '*'))
}

/// The error of a push to `url` that `output` shows failed, after the
/// addresses `took` already took it.
fn partial_push_failure(
    url: &str,
    took: &[String],
    output: &crate::network::NetworkOutput,
) -> GitError {
    let after = if took.is_empty() {
        String::new()
    } else {
        format!(" after `{}` took it", took.join("`, `"))
    };
    let status = output
        .stdout
        .lines()
        .find(|line| line.starts_with('!'))
        .and_then(|line| line.split('\t').nth(2))
        .unwrap_or_default();
    let detail = crate::network::printable(format!("{status} {}", output.stderr).trim());

    GitError::CommandFailed {
        command: "git push --porcelain".to_string(),
        stderr: format!(
            "Git push failed at `{}`{after}: {detail}",
            crate::network::redacted_url(url)
        ),
    }
}

/// A remote-tracking ref, `refs/remotes/<remote>/<branch>`, with the commit
/// it held before a push, so the host moves it only from there.
struct TrackingRef {
    /// The branch on the remote.
    branch: String,
    /// The commit the ref held when read, `None` when it was absent.
    held: Option<String>,
    /// The remote's name.
    remote: String,
}

impl TrackingRef {
    /// Reads what `refs/remotes/<remote>/<branch>` holds in `repo_path`.
    ///
    /// # Errors
    /// Returns an error when Git cannot list the ref.
    async fn read(repo_path: &Path, remote: &str, branch: &str) -> Result<Self, GitError> {
        let mut tracking = Self {
            branch: branch.to_string(),
            held: None,
            remote: remote.to_string(),
        };
        tracking.held = tracking.value(repo_path).await?;

        Ok(tracking)
    }

    /// The full name of the ref.
    fn name(&self) -> String {
        format!("refs/remotes/{}/{}", self.remote, self.branch)
    }

    /// The commit the ref holds now in `repo_path`, `None` when absent. Only
    /// the ref of exactly this name counts, never one Git would find for a
    /// shorter name.
    async fn value(&self, repo_path: &Path) -> Result<Option<String>, GitError> {
        let name = self.name();
        let listed = run_git_command(
            repo_path.to_path_buf(),
            [
                "for-each-ref",
                "--format=%(objectname) %(refname)",
                name.as_str(),
            ]
            .map(String::from)
            .to_vec(),
            "Git could not read the remote-tracking branch".to_string(),
        )
        .await?;

        Ok(listed
            .lines()
            .filter_map(|line| line.split_once(' '))
            .find(|(_, refname)| *refname == name)
            .map(|(commit, _)| commit.to_string()))
    }

    /// Moves the ref in `repo_path` to `commit` only from the commit it held
    /// when read: a value written meanwhile, such as by a fetch, stands,
    /// since the next fetch corrects it.
    ///
    /// # Errors
    /// Returns an error when the ref still holds what it held when read and
    /// Git cannot move it.
    async fn advance(&self, repo_path: &Path, commit: &str) -> Result<(), GitError> {
        let name = self.name();
        let held = self.held.as_deref().unwrap_or_default();
        let moved = ProcessAsyncGitCommandRunner
            .run(AsyncGitCommand::new(
                repo_path.to_path_buf(),
                ["update-ref", "--no-deref", name.as_str(), commit, held]
                    .map(String::from)
                    .to_vec(),
            ))
            .await?;
        if moved.success() || self.value(repo_path).await? != self.held {
            return Ok(());
        }

        Err(GitError::CommandFailed {
            command: "git update-ref".to_string(),
            stderr: format!(
                "Git could not move the remote-tracking branch: {}",
                crate::network::printable(&command_output_detail(&moved.stdout, &moved.stderr))
            ),
        })
    }
}

/// Makes `refs/heads/<branch>` on the remote of `tracking` the upstream of
/// the branch checked out at `repo_path`, as `git push --set-upstream`
/// does, and moves the remote-tracking ref to `commit`, which the push put
/// there. With `set_upstream` false, the branch keeps the upstream it has
/// and only the remote-tracking ref moves, as a push to another remote
/// does. Its callers refuse a detached `HEAD` before they send anything.
///
/// The ref moves only from the commit it held before the push (see
/// [`TrackingRef::advance`]).
async fn write_upstream(
    repo_path: &Path,
    tracking: &TrackingRef,
    (commit, set_upstream): (&str, bool),
) -> Result<(), GitError> {
    let (remote, branch) = (tracking.remote.as_str(), tracking.branch.as_str());
    let local_branch = current_branch_name(repo_path, &ProcessAsyncGitCommandRunner).await?;
    let write = |arguments: Vec<String>| {
        run_git_command(
            repo_path.to_path_buf(),
            arguments,
            "Git could not record the pushed branch's upstream".to_string(),
        )
    };
    if set_upstream {
        write(
            ["config", &format!("branch.{local_branch}.remote"), remote]
                .map(String::from)
                .to_vec(),
        )
        .await?;
        write(
            [
                "config",
                &format!("branch.{local_branch}.merge"),
                &format!("refs/heads/{branch}"),
            ]
            .map(String::from)
            .to_vec(),
        )
        .await?;
    }

    tracking.advance(repo_path, commit).await
}

/// What a session's push may expect its remote branch to hold.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum SessionPushExpectation {
    /// The branch must not exist yet: a first push.
    Absent,
    /// The branch must hold this commit, the one the session last pushed
    /// there.
    Commit(String),
    /// The session has no record of the branch: it is created when absent,
    /// replaced under a lease on its head when the remote pushes to the one
    /// URL it fetches from and the checked-out branch's reflog shows that
    /// head was once its own tip, and otherwise only fast-forwarded, never
    /// forced.
    Unknown,
}

/// What a session's push did.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum SessionBranchPush {
    /// The remote branch holds `commit`, the pushed `HEAD`; `outcome` says
    /// whether it changed.
    Pushed {
        /// Whether the remote ref changed, and the upstream reference.
        outcome: BranchPushOutcome,
        /// The commit the remote branch now holds.
        commit: String,
    },
    /// The branch did not hold what the expectation named, so nothing was
    /// overwritten: it holds `remote_head`, or is missing when that is
    /// `None`.
    Moved {
        /// What the remote branch holds now.
        remote_head: Option<String>,
    },
    /// With no record, the branch holds commits the session's branch does
    /// not contain, so the push without force was refused.
    Diverged {
        /// What the remote branch holds now.
        remote_head: Option<String>,
    },
}

/// Pushes `HEAD` to `refs/heads/<remote_branch_name>` on
/// [`crate::SESSION_REMOTE`] at every address of `remote`, the push
/// addresses the host recorded for it, in turn, with the repository's
/// configuration ignored and the objects of the session's recorded common
/// Git directory `common_dir`, then makes it the upstream. Nothing the
/// repository's configuration says about the remote, its name, or its
/// addresses takes part. Every forced push names its expectation explicitly,
/// never a bare `--force-with-lease`, whose expectation is the remote-tracking
/// ref that any background `git fetch` moves: `expectation` [`Absent`] leases
/// on an absent branch, [`Commit`] on that commit, and [`Unknown`] leases on
/// an absent branch when the remote has none, on the remote's head when the
/// remote pushes to one address and the checked-out branch's reflog shows
/// it once had that commit as its tip, and otherwise pushes without force.
///
/// [`Absent`]: SessionPushExpectation::Absent
/// [`Commit`]: SessionPushExpectation::Commit
/// [`Unknown`]: SessionPushExpectation::Unknown
///
/// # Errors
/// Returns a [`GitError`] when the session folder's repository is not the
/// recorded one, `remote` has no push address or one the host does not
/// reach, which sends nothing, `HEAD` or the remote cannot be read, and
/// when a push fails for any reason other than the expectation at the first
/// address, naming the address that failed and those that already took it.
pub(crate) async fn push_session_branch(
    repo_path: PathBuf,
    common_dir: PathBuf,
    remote: crate::RemoteAddresses,
    remote_branch_name: String,
    expectation: SessionPushExpectation,
) -> Result<SessionBranchPush, GitError> {
    crate::publish::check_name("remote branch", &remote_branch_name)?;
    if let SessionPushExpectation::Commit(expected) = &expectation {
        crate::publish::check_object_id(expected)?;
    }
    let urls = remote.push_urls;
    if urls.is_empty() {
        return Err(GitError::OutputParse(
            "The session's remote has no push address, so Agentty sent nothing".to_string(),
        ));
    }
    for url in &urls {
        crate::remote::check_recorded_address(url)?;
    }
    if let Some(refusal) =
        crate::network::object_store_refusal(repo_path.clone(), common_dir.clone()).await?
    {
        return Err(GitError::OutputParse(format!(
            "The session's repository is not the one Agentty recorded: {refusal:?}"
        )));
    }
    let command_runner = ProcessAsyncGitCommandRunner;
    // The upstream is written for the checked-out branch, so a detached
    // `HEAD` is refused before anything is sent.
    current_branch_name(&repo_path, &command_runner).await?;
    let remote_name = crate::SESSION_REMOTE;
    let destination = format!("refs/heads/{remote_branch_name}");
    let commit = head_commit(&repo_path, &command_runner).await?;
    let tracking = TrackingRef::read(&repo_path, remote_name, &remote_branch_name).await?;
    let remote_head = |url: &str| {
        crate::publish::remote_branch_head(
            common_dir.clone(),
            url.to_string(),
            remote_branch_name.clone(),
        )
    };
    let lease = match (&expectation, urls.as_slice()) {
        (SessionPushExpectation::Absent, _) => Some(String::new()),
        (SessionPushExpectation::Commit(expected), _) => Some(expected.clone()),
        (SessionPushExpectation::Unknown, [url]) => match remote_head(url).await? {
            None => Some(String::new()),
            Some(head) => once_held(&repo_path, &head, &command_runner)
                .await?
                .then_some(head),
        },
        // Several addresses: no one read says what each push replaces.
        (SessionPushExpectation::Unknown, _) => None,
    };
    let refspec = format!("{commit}:{destination}");
    let mut updated = false;
    let mut took: Vec<String> = Vec::new();
    for url in &urls {
        let output = push_through(common_dir.clone(), url, &refspec, lease.as_deref()).await?;
        let status = crate::publish::push_status(&output.stdout, &destination);
        if landed(&output, &destination) {
            updated |= status.is_some_and(|(flag, _)| flag != '=');
            took.push(crate::network::redacted_url(url));
            continue;
        }
        match status {
            Some(('!', "[rejected] (stale info)")) if lease.is_some() && took.is_empty() => {
                return Ok(SessionBranchPush::Moved {
                    remote_head: remote_head(url).await?,
                });
            }
            Some(('!', "[rejected] (non-fast-forward)" | "[rejected] (fetch first)"))
                if lease.is_none() && took.is_empty() =>
            {
                return Ok(SessionBranchPush::Diverged {
                    remote_head: remote_head(url).await?,
                });
            }
            _ => return Err(partial_push_failure(url, &took, &output)),
        }
    }
    write_upstream(&repo_path, &tracking, (&commit, true)).await?;

    Ok(SessionBranchPush::Pushed {
        outcome: BranchPushOutcome {
            updated,
            upstream_reference: format!("{remote_name}/{remote_branch_name}"),
        },
        commit,
    })
}

/// Whether the reflog of the branch checked out at `repo_path` shows that
/// it once had `commit` as its tip and has moved away from it, the idea
/// behind Git's `--force-if-includes`: a push over a remote branch holding
/// it replaces only a commit this branch already had, whoever made it. A
/// detached `HEAD`, or a reflog that is missing or expired, shows nothing.
///
/// # Errors
/// Returns an error when Git cannot be started.
async fn once_held(
    repo_path: &std::path::Path,
    commit: &str,
    command_runner: &dyn AsyncGitCommandRunner,
) -> Result<bool, GitError> {
    let branch = command_runner
        .run(AsyncGitCommand::new(
            repo_path.to_path_buf(),
            vec![
                "symbolic-ref".to_string(),
                "--quiet".to_string(),
                "HEAD".to_string(),
            ],
        ))
        .await?;
    if !branch.success() {
        return Ok(false);
    }
    let branch = String::from_utf8_lossy(&branch.stdout).trim().to_string();
    let reflog = command_runner
        .run(AsyncGitCommand::new(
            repo_path.to_path_buf(),
            vec![
                "reflog".to_string(),
                "show".to_string(),
                "--format=%H".to_string(),
                branch,
                "--".to_string(),
            ],
        ))
        .await?;

    Ok(reflog.success()
        && String::from_utf8_lossy(&reflog.stdout)
            .lines()
            .any(|tip| tip == commit))
}

/// Checks whether `remote_branch_name` exists at `url`, the address the host
/// recorded for the remote to fetch from, read with the repository's
/// configuration ignored and the objects of the common Git directory
/// `common_dir`.
///
/// # Errors
/// Returns a [`GitError`] if the address is not one the host reaches or the
/// remote cannot be read.
pub(crate) async fn remote_branch_exists(
    common_dir: PathBuf,
    url: String,
    remote_branch_name: String,
) -> Result<bool, GitError> {
    crate::remote::check_recorded_address(&url)?;

    Ok(
        crate::publish::remote_branch_head(common_dir, url, remote_branch_name)
            .await?
            .is_some(),
    )
}

/// Returns the current upstream reference for `HEAD`.
///
/// # Arguments
/// * `repo_path` - Path to the git repository or worktree
///
/// # Returns
/// The configured upstream reference, for example `origin/main`.
///
/// # Errors
/// Returns a [`GitError`] when upstream tracking information cannot be
/// resolved.
pub(crate) async fn current_upstream_reference(repo_path: PathBuf) -> Result<String, GitError> {
    let command_runner = ProcessAsyncGitCommandRunner;

    primary_upstream_reference(&repo_path, &command_runner).await
}

/// Fetches the branches of [`crate::SESSION_REMOTE`] at `fetch_url`, the
/// address the host reaches it at, with the repository's configuration
/// ignored (see [`crate::network`]): the branches are listed there, the
/// tips `refs/remotes/<remote>/*` of `repo_path` do not hold yet are fetched
/// by their IDs, and each of those refs moves to its tip only from the
/// commit it held before (see [`TrackingRef::advance`]). A ref that cannot
/// move keeps the others moving, and the first such failure is returned. A
/// branch whose name Git could read as an option or a revision, or one
/// named `HEAD`, whose ref would replace `refs/remotes/<remote>/HEAD`, is
/// left out; nothing is pruned.
///
/// # Errors
/// Returns a [`GitError`] when `fetch_url` is not an address the host
/// reaches, the remote cannot be read or fetched from, naming the address
/// without its user name or token, or a ref cannot be read or written.
pub(crate) async fn fetch_remote(repo_path: PathBuf, fetch_url: String) -> Result<(), GitError> {
    let common_dir = crate::network::repository_common_dir(repo_path.clone()).await?;
    let network = crate::network::NetworkRepository::open(common_dir, &fetch_url).await?;
    let listed = network
        .run(&[
            "ls-remote",
            "--refs",
            "--",
            crate::network::NETWORK_REMOTE,
            "refs/heads/*",
        ])
        .await?;
    if !listed.success {
        return Err(network_failure("git ls-remote", &fetch_url, &listed.stderr));
    }
    let remote = crate::SESSION_REMOTE;
    let prefix = format!("refs/remotes/{remote}/");
    let held = run_git_command(
        repo_path.clone(),
        [
            "for-each-ref",
            "--format=%(objectname) %(refname)",
            prefix.as_str(),
        ]
        .map(String::from)
        .to_vec(),
        "Git could not read the remote-tracking branches".to_string(),
    )
    .await?;
    let held = held
        .lines()
        .filter_map(|line| line.split_once(' '))
        .filter_map(|(commit, name)| Some((name.strip_prefix(&prefix)?, commit)))
        .collect::<HashMap<_, _>>();
    let moved = listed
        .stdout
        .lines()
        .filter_map(|line| line.split_once('\t'))
        .filter_map(|(commit, name)| Some((commit, name.strip_prefix("refs/heads/")?)))
        .filter(|(commit, branch)| {
            crate::publish::check_object_id(commit).is_ok()
                && crate::publish::check_name("remote branch", branch).is_ok()
                && *branch != "HEAD"
                && held.get(branch) != Some(commit)
        })
        .map(|(commit, branch)| {
            let tracking = TrackingRef {
                branch: branch.to_string(),
                held: held.get(branch).map(|held| (*held).to_string()),
                remote: remote.to_string(),
            };

            (tracking, commit)
        })
        .collect::<Vec<_>>();
    if moved.is_empty() {
        return Ok(());
    }
    let mut tips = moved.iter().map(|(_, commit)| *commit).collect::<Vec<_>>();
    tips.sort_unstable();
    tips.dedup();
    let fetched = network.fetch(&tips).await?;
    if !fetched.success {
        return Err(network_failure("git fetch", &fetch_url, &fetched.stderr));
    }
    let mut first_failure = None;
    for (tracking, commit) in &moved {
        if let Err(error) = tracking.advance(&repo_path, commit).await {
            first_failure.get_or_insert(error);
        }
    }

    first_failure.map_or(Ok(()), Err)
}

/// Returns the number of commits ahead and behind the upstream branch.
///
/// # Arguments
/// * `repo_path` - Path to the git repository root
///
/// # Returns
/// Ok((ahead, behind)) on success.
///
/// # Errors
/// Returns a [`GitError`] if `git rev-list` fails or returns unexpected
/// output.
pub(crate) async fn get_ahead_behind(repo_path: PathBuf) -> Result<(u32, u32), GitError> {
    get_ref_ahead_behind(repo_path, "HEAD".to_string(), "@{u}".to_string()).await
}

/// Returns the number of commits `left_ref` is ahead of and behind `right_ref`.
///
/// The returned tuple is `(ahead, behind)`, where `ahead` counts commits
/// reachable from `left_ref` but not `right_ref`, and `behind` counts commits
/// reachable from `right_ref` but not `left_ref`.
///
/// # Errors
/// Returns a [`GitError`] if `git rev-list` fails or returns unexpected
/// output.
pub(crate) async fn get_ref_ahead_behind(
    repo_path: PathBuf,
    left_ref: String,
    right_ref: String,
) -> Result<(u32, u32), GitError> {
    let rev_list_output = run_git_command(
        repo_path,
        vec![
            "rev-list".to_string(),
            "--left-right".to_string(),
            "--count".to_string(),
            format!("{left_ref}...{right_ref}"),
        ],
        "Git rev-list failed".to_string(),
    )
    .await?;

    parse_ahead_behind_counts(&rev_list_output)
}

/// Parses one `git rev-list --left-right --count` output into `(ahead,
/// behind)`.
fn parse_ahead_behind_counts(rev_list_output: &str) -> Result<(u32, u32), GitError> {
    let parts: Vec<&str> = rev_list_output.split_whitespace().collect();
    if parts.len() >= 2 {
        let ahead = parts[0].parse().unwrap_or(0);
        let behind = parts[1].parse().unwrap_or(0);

        return Ok((ahead, behind));
    }

    Err(GitError::OutputParse(
        "Unexpected output format from git rev-list".to_string(),
    ))
}

/// Returns tip commits and upstream ahead/behind snapshots for every local
/// branch in `repo_path`.
///
/// The returned map is keyed by the unambiguous short branch name. Branches
/// without an upstream, with a gone upstream, or without ahead/behind markers
/// have no upstream status.
///
/// # Errors
/// Returns a [`GitError`] if `git for-each-ref` fails.
pub(crate) async fn branch_tracking_statuses(
    repo_path: PathBuf,
) -> Result<BranchTrackingMap, GitError> {
    let git_output = run_git_command(
        repo_path,
        vec![
            "for-each-ref".to_string(),
            "--format=%(refname:short)\t%(objectname)\t%(upstream:short)\t%(upstream:track,\
             nobracket)"
                .to_string(),
            "refs/heads".to_string(),
        ],
        "Git for-each-ref failed".to_string(),
    )
    .await?;

    Ok(parse_branch_tracking_statuses(&git_output))
}

/// Returns upstream commit subjects that are not yet in local `HEAD`.
///
/// The returned order is oldest to newest to match pull application order.
///
/// # Arguments
/// * `repo_path` - Path to the git repository root
///
/// # Errors
/// Returns a [`GitError`] when `git log` fails or upstream tracking refs are
/// unavailable.
pub(crate) async fn list_upstream_commit_titles(
    repo_path: PathBuf,
) -> Result<Vec<String>, GitError> {
    let git_output = run_git_command(
        repo_path,
        vec![
            "log".to_string(),
            "--reverse".to_string(),
            "--pretty=%s".to_string(),
            "HEAD..@{u}".to_string(),
        ],
        "Git log failed".to_string(),
    )
    .await?;

    Ok(parse_commit_titles(&git_output))
}

/// Returns local commit subjects that are not yet present in upstream.
///
/// The returned order is oldest to newest to match push application order.
///
/// # Arguments
/// * `repo_path` - Path to the git repository root
///
/// # Errors
/// Returns a [`GitError`] when `git log` fails or upstream tracking refs are
/// unavailable.
pub(crate) async fn list_local_commit_titles(repo_path: PathBuf) -> Result<Vec<String>, GitError> {
    let git_output = run_git_command(
        repo_path,
        vec![
            "log".to_string(),
            "--reverse".to_string(),
            "--pretty=%s".to_string(),
            "@{u}..HEAD".to_string(),
        ],
        "Git log failed".to_string(),
    )
    .await?;

    Ok(parse_commit_titles(&git_output))
}

/// Returns whether `HEAD` contains commits that are not reachable from
/// `base_branch`.
///
/// # Errors
/// Returns a [`GitError`] if commit ancestry cannot be queried.
pub(crate) async fn has_commits_since(
    repo_path: PathBuf,
    base_branch: String,
) -> Result<bool, GitError> {
    spawn_blocking_in_context(move || -> Result<bool, GitError> {
        let rev_list_output = run_git_command_sync(
            &repo_path,
            &["rev-list", "--count", &format!("{base_branch}..HEAD"), "--"],
            "Failed to count commits since base branch",
        )?;
        let commit_count = parse_commit_count(&rev_list_output, &base_branch)?;

        Ok(commit_count > 0)
    })
    .await?
}

/// Returns the full messages of the `HEAD` commits that are not reachable from
/// `base_branch`, oldest first.
///
/// # Errors
/// Returns a [`GitError`] if commit history cannot be read.
pub(crate) async fn commit_messages_since(
    repo_path: PathBuf,
    base_branch: String,
) -> Result<Vec<String>, GitError> {
    let git_output = run_git_command(
        repo_path,
        vec![
            "log".to_string(),
            "--reverse".to_string(),
            "--format=%B%x00".to_string(),
            format!("{base_branch}..HEAD"),
            "--".to_string(),
        ],
        "Git log failed".to_string(),
    )
    .await?;

    Ok(parse_commit_messages(&git_output))
}

/// Parses one `git rev-list --count` output counted from `base_branch`.
fn parse_commit_count(rev_list_output: &str, base_branch: &str) -> Result<u32, GitError> {
    rev_list_output.trim().parse::<u32>().map_err(|error| {
        GitError::OutputParse(format!(
            "Failed to parse commit count since base branch `{base_branch}`: {error}"
        ))
    })
}

/// Parses NUL-terminated commit messages from `git log` output.
fn parse_commit_messages(output: &str) -> Vec<String> {
    output
        .split('\0')
        .map(str::trim)
        .filter(|message| !message.is_empty())
        .map(ToString::to_string)
        .collect()
}

/// Parses newline-delimited commit subjects from `git log` output.
fn parse_commit_titles(output: &str) -> Vec<String> {
    output
        .lines()
        .map(str::trim)
        .filter(|title| !title.is_empty())
        .map(ToString::to_string)
        .collect()
}

/// Parses repo-wide branch tracking information from `git for-each-ref`.
fn parse_branch_tracking_statuses(output: &str) -> BranchTrackingMap {
    let mut branch_tracking_statuses = HashMap::new();

    for line in output
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
    {
        // The trimmed, non-empty line starts with the branch name, so the
        // first field is never empty.
        let mut parts = line.splitn(4, '\t').map(str::trim);
        let branch_name = parts.next().unwrap_or_default();
        let commit_hash = parts.next().unwrap_or_default();
        let upstream_ref = parts.next().unwrap_or_default();
        let track = parts.next().unwrap_or_default();

        let upstream_status = if upstream_ref.is_empty() {
            None
        } else {
            parse_branch_tracking_counts(track)
        };
        branch_tracking_statuses.insert(
            branch_name.to_string(),
            BranchTrackingStatus {
                commit_hash: commit_hash.to_string(),
                upstream_status,
            },
        );
    }

    branch_tracking_statuses
}

/// Parses one `%(upstream:track,nobracket)` marker into ahead/behind counts.
fn parse_branch_tracking_counts(track: &str) -> Option<(u32, u32)> {
    let normalized_track = track.trim();
    if normalized_track.is_empty() || normalized_track == "gone" {
        return None;
    }

    let mut ahead = 0;
    let mut behind = 0;

    for part in normalized_track.split(',').map(str::trim) {
        if let Some(count) = part.strip_prefix("ahead ") {
            ahead = count.parse().ok()?;
        } else if let Some(count) = part.strip_prefix("behind ") {
            behind = count.parse().ok()?;
        }
    }

    Some((ahead, behind))
}

/// Resolves the commit/tree to use as the `git diff` "before" side.
///
/// Starts from the merge-base fallback and, when `git cherry` reports leading
/// commits already applied to `base_branch`, advances the baseline to the last
/// such commit so squash-merged session changes are not shown again.
fn resolve_diff_target(
    repo_path: &Path,
    base_branch: &str,
    merge_base: &str,
) -> Result<String, GitError> {
    let cherry_output = run_git_command_output_sync(repo_path, &["cherry", base_branch, "HEAD"])?;
    if !cherry_output.status.success() {
        return Ok(merge_base.to_string());
    }

    let cherry_stdout = String::from_utf8_lossy(&cherry_output.stdout);
    let Some(last_leading_applied_commit) = last_leading_applied_commit(&cherry_stdout) else {
        return Ok(merge_base.to_string());
    };

    Ok(last_leading_applied_commit.to_string())
}

/// Returns the last leading commit from `git cherry` marked as already applied.
///
/// `git cherry` prefixes commits with `-` when an equivalent patch exists in
/// the upstream branch and `+` when it does not. This helper only consumes the
/// initial contiguous `-` block and stops at the first `+` to avoid dropping
/// non-merged changes.
fn last_leading_applied_commit(cherry_output: &str) -> Option<&str> {
    let mut last_applied_commit = None;

    for line in cherry_output.lines() {
        let trimmed_line = line.trim();
        if trimmed_line.is_empty() {
            continue;
        }

        let mut parts = trimmed_line.split_whitespace();
        let marker = parts.next()?;
        let commit_hash = parts.next()?;

        if marker == "-" {
            last_applied_commit = Some(commit_hash);

            continue;
        }

        if marker == "+" {
            break;
        }

        break;
    }

    last_applied_commit
}

/// Stages all changes and commits or amends with retry behavior for hook
/// rewrites.
///
/// If an amend would make `HEAD` empty, the staged tree has reverted the
/// session commit back to its parent. In that case the helper drops the now
/// empty session commit and reports the standard no-changes sentinel so the
/// app can skip model-assisted commit recovery.
///
/// Each attempt runs the `pre-commit` hook through `hooks` first, and only
/// once it accepts the staged changes commits on the host without hooks.
async fn commit_all_with_retry(
    repo_path: PathBuf,
    commit_message: String,
    (message_strategy, amend_existing_commit, identity): (
        SingleCommitMessageStrategy,
        bool,
        Option<CommitIdentity>,
    ),
    hooks: Arc<dyn CommitHookRunner>,
) -> Result<(), GitError> {
    stage_all(repo_path.clone()).await?;
    let mut last_hook_output = String::new();

    for attempt in 0..COMMIT_ALL_HOOK_RETRY_ATTEMPTS {
        let phase = Span::child("git.commit.attempt");
        phase.attribute(
            "agentty.retry.attempt",
            i64::try_from(attempt).unwrap_or(i64::MAX).saturating_add(1),
        );
        let result = CommitAttempt::run(
            &repo_path,
            &commit_message,
            (message_strategy, amend_existing_commit, identity.clone()),
            hooks.as_ref(),
        )
        .with_context(phase.context())
        .await;
        let attempt_result = result
            .as_ref()
            .map_or(CommitAttemptResult::Failed, |attempt| {
                attempt.result(amend_existing_commit)
            });
        phase.attribute("agentty.git.commit.result", attempt_result.label());
        phase.finish(attempt_result.outcome());
        let attempt = result?;
        let output = attempt.output();

        match attempt_result {
            CommitAttemptResult::Committed => return Ok(()),
            CommitAttemptResult::NothingToCommit => return Err(nothing_to_commit_error()),
            CommitAttemptResult::EmptyAmend => {
                let repo_path = repo_path.clone();
                spawn_blocking_in_context(move || reset_empty_amend_sync(&repo_path)).await??;

                return Err(nothing_to_commit_error());
            }
            CommitAttemptResult::HookModified => {
                last_hook_output = output;
                stage_all(repo_path.clone()).await?;
            }
            CommitAttemptResult::Failed => {
                return Err(GitError::CommandFailed {
                    command: attempt.command().to_string(),
                    stderr: output,
                });
            }
        }
    }

    Err(GitError::CommandFailed {
        command: "git commit".to_string(),
        stderr: format!(
            "Failed to commit: commit hooks kept modifying files after \
             {COMMIT_ALL_HOOK_RETRY_ATTEMPTS} attempts. Last hook output:\n{last_hook_output}"
        ),
    })
}

/// What one commit attempt ended with: the `pre-commit` hook rejecting the
/// staged changes, or the finished host `git commit` process.
enum CommitAttempt {
    /// The hook ran and rejected the staged changes; nothing was committed.
    HookRejected(HookOutput),
    /// The hook accepted the changes and `git commit` ran.
    Commit(Output),
}

impl CommitAttempt {
    /// Runs the `pre-commit` hook through `hooks`, then, when it accepts the
    /// staged changes, stages the work tree again and runs `git commit` on
    /// the host. The hook stages into a throwaway index (see
    /// [`super::hook::PRE_COMMIT_HOOK_COMMAND`]), so restaging is what keeps
    /// the fixes of a hook that stages its own rewrites in this commit. It
    /// also commits files a passing hook rewrote without staging them, which
    /// a session commit of the whole work tree would include next anyway.
    async fn run(
        repo_path: &Path,
        commit_message: &str,
        (message_strategy, amend_existing_commit, identity): (
            SingleCommitMessageStrategy,
            bool,
            Option<CommitIdentity>,
        ),
        hooks: &dyn CommitHookRunner,
    ) -> Result<Self, GitError> {
        let hook = run_effective_pre_commit_hook(repo_path, hooks).await?;
        if !hook.success {
            return Ok(Self::HookRejected(hook));
        }
        stage_all(repo_path.to_path_buf()).await?;
        let repo_path = repo_path.to_path_buf();
        let commit_message = commit_message.to_string();
        let output = spawn_blocking_in_context(move || {
            run_commit_command(
                &repo_path,
                &commit_message,
                (message_strategy, amend_existing_commit),
                identity.as_ref(),
            )
        })
        .await??;

        Ok(Self::Commit(output))
    }

    /// Classifies this attempt.
    fn result(&self, amend_existing_commit: bool) -> CommitAttemptResult {
        match self {
            Self::HookRejected(hook) if hook.modified_files() => CommitAttemptResult::HookModified,
            Self::HookRejected(_) => CommitAttemptResult::Failed,
            Self::Commit(output) => CommitAttemptResult::classify(output, amend_existing_commit),
        }
    }

    /// Returns the command a failed attempt reports: the hook that rejected
    /// the staged changes, or `git commit`.
    fn command(&self) -> &'static str {
        match self {
            Self::HookRejected(_) => PRE_COMMIT_HOOK_LABEL,
            Self::Commit(_) => "git commit",
        }
    }

    /// Returns the hook's or `git commit`'s output.
    fn output(&self) -> String {
        match self {
            Self::HookRejected(hook) => hook.output.trim().to_string(),
            Self::Commit(output) => command_output_detail(&output.stdout, &output.stderr),
        }
    }
}

/// Bounded classification of one commit attempt, exported as
/// `agentty.git.commit.result` on `git.commit.attempt`.
///
/// Expected outcomes, such as a hook rewrite that triggers a retry or a
/// commit with no changes, complete the attempt rather than failing it.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum CommitAttemptResult {
    /// The commit or amend succeeded.
    Committed,
    /// The amend would empty the session commit, which is then dropped.
    EmptyAmend,
    /// The commit failed for an unexpected reason.
    Failed,
    /// A hook modified files, so the changes are restaged and retried.
    HookModified,
    /// The worktree had no changes to commit.
    NothingToCommit,
}

impl CommitAttemptResult {
    /// Classifies one finished `git commit` process, which ran no hooks.
    fn classify(output: &Output, amend_existing_commit: bool) -> Self {
        if output.status.success() {
            return Self::Committed;
        }

        let stderr = String::from_utf8_lossy(&output.stderr);
        let stdout = String::from_utf8_lossy(&output.stdout);
        if is_nothing_to_commit_output(&stdout, &stderr) {
            return Self::NothingToCommit;
        }

        if amend_existing_commit && is_empty_amend_output(&stdout, &stderr) {
            return Self::EmptyAmend;
        }

        Self::Failed
    }

    /// Returns the exported attribute value.
    fn label(self) -> &'static str {
        match self {
            Self::Committed => "committed",
            Self::EmptyAmend | Self::NothingToCommit => "nothing_to_commit",
            Self::Failed => "failed",
            Self::HookModified => "hook_modified",
        }
    }

    /// Returns the attempt span outcome; only unexpected failures fail.
    fn outcome(self) -> Outcome {
        match self {
            Self::Failed => Outcome::Failed,
            Self::Committed | Self::EmptyAmend | Self::HookModified | Self::NothingToCommit => {
                Outcome::Completed
            }
        }
    }
}

/// Ensures repositories declaring pre-commit validation have an executable
/// hook.
fn ensure_pre_commit_hook_ready(repo_path: &Path) -> Result<(), GitError> {
    let Some(config_file) = PRE_COMMIT_CONFIG_FILES
        .iter()
        .find(|config_file| repo_path.join(config_file).is_file())
    else {
        return Ok(());
    };
    let hook_path = resolve_pre_commit_hook_path(repo_path)?;

    if is_executable_hook(&hook_path) {
        return Ok(());
    }

    Err(GitError::PreCommitHookMissing {
        config_file: (*config_file).to_string(),
    })
}

/// Resolves the pre-commit hook using `core.hooksPath` or Git's default path.
fn resolve_pre_commit_hook_path(repo_path: &Path) -> Result<PathBuf, GitError> {
    let hooks_path_output =
        run_git_command_output_sync(repo_path, &["config", "--path", "--get", "core.hooksPath"])?;
    let hooks_path = if hooks_path_output.status.success() {
        PathBuf::from(String::from_utf8_lossy(&hooks_path_output.stdout).trim())
    } else if hooks_path_output.status.code() == Some(1) {
        let default_hook_path = run_git_command_sync(
            repo_path,
            &["rev-parse", "--git-path", "hooks/pre-commit"],
            "Failed to resolve Git pre-commit hook path",
        )?;

        return Ok(resolve_repo_path(
            repo_path,
            PathBuf::from(default_hook_path.trim()),
        ));
    } else {
        return Err(GitError::CommandFailed {
            command: "git config --path --get core.hooksPath".to_string(),
            stderr: command_output_detail(&hooks_path_output.stdout, &hooks_path_output.stderr),
        });
    };

    Ok(resolve_repo_path(repo_path, hooks_path).join("pre-commit"))
}

fn resolve_repo_path(repo_path: &Path, path: PathBuf) -> PathBuf {
    if path.is_absolute() {
        return path;
    }

    repo_path.join(path)
}

#[cfg(unix)]
fn is_executable_hook(hook_path: &Path) -> bool {
    hook_path.is_file() && rustix_fs::access(hook_path, Access::EXEC_OK).is_ok()
}

#[cfg(not(unix))]
fn is_executable_hook(hook_path: &Path) -> bool {
    hook_path.is_file()
}

/// Returns the canonical git no-changes error used by app auto-commit flows.
fn nothing_to_commit_error() -> GitError {
    GitError::CommandFailed {
        command: "git commit".to_string(),
        stderr: "Nothing to commit: no changes detected".to_string(),
    }
}

/// Returns whether commit output reports that there was no staged work to
/// commit.
fn is_nothing_to_commit_output(stdout: &str, stderr: &str) -> bool {
    let combined = format!("{stdout}\n{stderr}").to_ascii_lowercase();

    combined.contains("nothing to commit")
}

/// Returns whether commit output reports that amending `HEAD` would remove the
/// session commit entirely.
fn is_empty_amend_output(stdout: &str, stderr: &str) -> bool {
    let combined = format!("{stdout}\n{stderr}").to_ascii_lowercase();
    let normalized = combined.split_whitespace().collect::<Vec<_>>().join(" ");

    normalized.contains("would make it empty") && normalized.contains("allow-empty")
}

/// Drops an amended session commit whose resulting tree would match its
/// parent, leaving the worktree at the reverted state.
fn reset_empty_amend_sync(repo_path: &Path) -> Result<(), GitError> {
    run_git_command_sync(
        repo_path,
        &["reset", "HEAD^"],
        "Git reset after empty amend failed",
    )?;

    Ok(())
}

/// Stages all changed files in the repository.
///
/// Uses shared git retry behavior for transient `index.lock` contention.
fn stage_all_sync(repo_path: &Path) -> Result<(), GitError> {
    stage_all_with_runner(repo_path, &ProcessGitCommandRunner)
}

/// Stages all changes like [`stage_all_sync`], running `git add` through
/// `command_runner`.
///
/// # Errors
/// Returns [`GitError::EmbeddedRepository`] when a repository sits at a
/// gitlink path or was staged as one, or a [`GitError`] if Git fails.
fn stage_all_with_runner(
    repo_path: &Path,
    command_runner: &dyn GitCommandRunner,
) -> Result<(), GitError> {
    refuse_embedded_gitlink_repositories(repo_path)?;
    let exclusions = embedded_repository_exclusions(repo_path)?;
    let args = ["add", "-A", "--", "."]
        .into_iter()
        .chain(exclusions.iter().map(String::as_str))
        .collect::<Vec<_>>();
    let staged_gitlinks = gitlink_paths(repo_path)?;
    let output = run_git_command_with_index_lock_retry_with_dependencies(
        repo_path,
        &args,
        &[],
        command_runner,
        &ThreadSleeper,
    )?;

    if !output.status.success() {
        let detail = command_output_detail(&output.stdout, &output.stderr);

        return Err(GitError::CommandFailed {
            command: "git add -A".to_string(),
            stderr: format!("Failed to stage changes: {detail}"),
        });
    }
    // A repository that appeared after the listing, for example one a
    // still-running command moved in, would have been staged anyway, so it
    // is unstaged again before staging stops.
    let Some(path) = gitlink_paths(repo_path)?
        .into_iter()
        .find(|path| !staged_gitlinks.contains(path))
    else {
        return Ok(());
    };
    run_git_command_sync(
        repo_path,
        &["update-index", "--force-remove", "--", &path],
        "Failed to unstage an embedded repository",
    )?;

    Err(GitError::EmbeddedRepository { path })
}

/// Returns pathspecs that keep `git add -A` away from every repository
/// embedded in the worktree at `repo_path`: untracked ones, which
/// `git ls-files --others` lists with a trailing slash instead of
/// descending into them, and tracked gitlinks other than initialized
/// submodules.
///
/// Staging an embedded repository would record it as a gitlink, and Git
/// then runs `git status` inside it, and so its configuration such as
/// `core.fsmonitor`, whenever the host stages, diffs, or reports status. An
/// agent can leave such a repository in a session worktree, so the host
/// never stages one; listing them reads only the worktree and the index.
///
/// # Errors
/// Returns a [`GitError`] if a listing fails or the Git directory cannot be
/// resolved.
fn embedded_repository_exclusions(repo_path: &Path) -> Result<Vec<String>, GitError> {
    let untracked = git_records(
        repo_path,
        &["ls-files", "-z", "--others", "--exclude-standard"],
        "Failed to list untracked files",
    )?;
    let mut repositories = untracked
        .iter()
        .filter_map(|path| path.strip_suffix(b"/"))
        .map(repository_path)
        .collect::<Result<Vec<_>, _>>()?;
    // An initialized submodule's recorded commit stays stageable, for
    // example to resolve a conflicting submodule update.
    let modules = submodule_store(repo_path)?;
    repositories.extend(
        gitlink_paths(repo_path)?
            .into_iter()
            .filter(|path| !is_initialized_submodule(repo_path, path, &modules)),
    );

    Ok(repositories
        .into_iter()
        .map(|path| format!(":(exclude,literal){path}"))
        .collect())
}

/// Refuses to let host Git work on the worktree at `repo_path` while a
/// tracked gitlink path holds a Git repository.
///
/// Git runs `git status` inside such a repository, and so whatever its
/// configuration names, when it prints a commit's status, continues a
/// rebase, or compares the worktree without `--ignore-submodules`, and
/// neither `.gitmodules` nor configuration passed to Git can turn that off
/// reliably. Agentty never initializes submodules in session worktrees, and
/// sandboxed commands cannot write the submodule stores of the shared Git
/// directory, so such a repository can only be one a session committed or
/// moved there. An initialized submodule, whose `.git` file points into
/// those stores, is the user's own and stays allowed.
///
/// # Errors
/// Returns [`GitError::EmbeddedRepository`] naming the first such path, or
/// a [`GitError`] if the index or the Git directory cannot be read.
pub(crate) fn refuse_embedded_gitlink_repositories(repo_path: &Path) -> Result<(), GitError> {
    let modules = submodule_store(repo_path)?;
    match gitlink_paths(repo_path)?.into_iter().find(|path| {
        std::fs::symlink_metadata(repo_path.join(path).join(".git")).is_ok()
            && !is_initialized_submodule(repo_path, path, &modules)
    }) {
        Some(path) => Err(GitError::EmbeddedRepository { path }),
        None => Ok(()),
    }
}

/// Returns the resolved directory where the repository at `repo_path` keeps
/// its submodules' Git directories, `modules` in its common Git directory.
///
/// # Errors
/// Returns a [`GitError`] if the common Git directory cannot be resolved.
fn submodule_store(repo_path: &Path) -> Result<PathBuf, GitError> {
    let common = run_git_command_sync(
        repo_path,
        &["rev-parse", "--path-format=absolute", "--git-common-dir"],
        "Failed to resolve the common Git directory",
    )?;
    let common = PathBuf::from(common.trim());

    Ok(std::fs::canonicalize(&common)
        .unwrap_or(common)
        .join("modules"))
}

/// Returns whether the gitlink `path` of `repo_path` holds an initialized
/// submodule: its `.git` is a file whose `gitdir:` resolves inside
/// `modules`, which sandboxed commands cannot write.
fn is_initialized_submodule(repo_path: &Path, path: &str, modules: &Path) -> bool {
    let submodule = repo_path.join(path);
    let Ok(pointer) = std::fs::read_to_string(submodule.join(".git")) else {
        return false;
    };

    pointer
        .trim()
        .strip_prefix("gitdir: ")
        .and_then(|target| std::fs::canonicalize(submodule.join(target)).ok())
        .is_some_and(|target| target.starts_with(modules))
}

/// Returns the paths the index of `repo_path` records as gitlinks.
///
/// # Errors
/// Returns a [`GitError`] if the index cannot be listed.
fn gitlink_paths(repo_path: &Path) -> Result<Vec<String>, GitError> {
    let staged = git_records(
        repo_path,
        &["ls-files", "-z", "--stage"],
        "Failed to list staged files",
    )?;

    staged
        .iter()
        .filter(|entry| entry.starts_with(GITLINK_MODE.as_bytes()))
        .filter_map(|entry| entry.splitn(2, |byte| *byte == b'\t').nth(1))
        .map(repository_path)
        .collect()
}

/// Returns the NUL-separated records `git <args>` prints in `repo_path` as
/// raw bytes, so paths that are not UTF-8 keep their exact names.
///
/// # Errors
/// Returns a [`GitError`] carrying `error_context` if Git fails.
fn git_records(
    repo_path: &Path,
    args: &[&str],
    error_context: &str,
) -> Result<Vec<Vec<u8>>, GitError> {
    let output = run_git_command_output_sync(repo_path, args)?;
    if !output.status.success() {
        return Err(GitError::CommandFailed {
            command: format!("git {}", args.join(" ")),
            stderr: format!(
                "{error_context}: {}",
                command_output_detail(&output.stdout, &output.stderr)
            ),
        });
    }

    Ok(output
        .stdout
        .split(|byte| *byte == 0)
        .filter(|record| !record.is_empty())
        .map(<[u8]>::to_vec)
        .collect())
}

/// Returns an embedded repository's worktree-relative `path` as text.
///
/// # Errors
/// Returns [`GitError::EmbeddedRepository`] for a path that is not UTF-8,
/// which no pathspec Agentty passes could exclude, so staging stops instead.
fn repository_path(path: &[u8]) -> Result<String, GitError> {
    String::from_utf8(path.to_vec()).map_err(|_| GitError::EmbeddedRepository {
        path: String::from_utf8_lossy(path).into_owned(),
    })
}

/// Index mode Git records for a gitlink, followed by the separator before
/// its object name.
const GITLINK_MODE: &str = "160000 ";

/// Returns the full `HEAD` commit message, or `None` when no commits exist.
fn head_commit_message_sync(repo_path: &Path) -> Result<Option<String>, GitError> {
    if !has_head_commit_sync(repo_path)? {
        return Ok(None);
    }

    let output = run_git_command_sync(
        repo_path,
        &["log", "-1", "--pretty=%B"],
        "Failed to read HEAD commit message",
    )?;

    Ok(Some(output.trim().to_string()))
}

/// Returns whether `HEAD` resolves to an existing commit.
fn has_head_commit_sync(repo_path: &Path) -> Result<bool, GitError> {
    let output = run_git_command_output_sync(repo_path, &["rev-parse", "--verify", "HEAD"])?;

    if output.status.success() {
        return Ok(true);
    }

    let detail = command_output_detail(&output.stdout, &output.stderr);
    let normalized_detail = detail.to_ascii_lowercase();
    if normalized_detail.contains("needed a single revision")
        || normalized_detail.contains("unknown revision")
        || normalized_detail.contains("does not have any commits yet")
    {
        return Ok(false);
    }

    Err(GitError::CommandFailed {
        command: "git rev-parse --verify HEAD".to_string(),
        stderr: detail,
    })
}

/// Runs `git commit` with optional amend, without hooks.
///
/// The `pre-commit` hook already ran, through the caller's
/// [`CommitHookRunner`], so `--no-verify` here is Agentty's own behavior,
/// not a way around a repository's checks: it keeps the host process from
/// running the hook again with the host's access. Host Git also searches no
/// hooks directory and runs no hook defined in configuration (see
/// `repo::host_configuration`), so no other commit hook runs on the host
/// either.
///
/// Uses shared git retry behavior for transient `index.lock` contention.
fn run_commit_command(
    repo_path: &Path,
    commit_message: &str,
    (message_strategy, amend_existing_commit): (SingleCommitMessageStrategy, bool),
    identity: Option<&CommitIdentity>,
) -> Result<Output, GitError> {
    let mut args = vec!["commit", "--no-verify"];
    if amend_existing_commit {
        args.push("--amend");
        if identity.is_some() {
            args.push("--reset-author");
        }
        match message_strategy {
            SingleCommitMessageStrategy::Replace => {
                args.push("-m");
                args.push(commit_message);
            }
            SingleCommitMessageStrategy::Reuse => {
                args.push("--no-edit");
            }
        }
    } else {
        args.push("-m");
        args.push(commit_message);
    }

    let environment = identity.map_or_else(Vec::new, |identity| {
        vec![
            ("GIT_AUTHOR_NAME", identity.name.as_str()),
            ("GIT_AUTHOR_EMAIL", identity.email.as_str()),
            ("GIT_COMMITTER_NAME", identity.name.as_str()),
            ("GIT_COMMITTER_EMAIL", identity.email.as_str()),
        ]
    });

    run_git_command_with_index_lock_retry(repo_path, &args, &environment)
}

#[cfg(test)]
#[path = "sync_test.rs"]
mod tests;
