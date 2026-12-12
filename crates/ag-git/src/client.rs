//! Git client trait boundary and production adapter implementation.

use std::future::Future;
use std::path::PathBuf;
use std::pin::Pin;
use std::sync::Arc;

use super::error::GitError;
use super::hook::CommitHookRunner;
use super::merge::SquashMergeOutcome;
use super::rebase::{InProgressGitOperation, RebaseStepResult};
use super::sync::{
    BranchTrackingMap, DiffStats, PullRebaseResult, SingleCommitMessageStrategy,
    WorktreeFileContent,
};
use super::{
    abort_rebase, apply_commit_uncommitted, branch_checked_out_elsewhere, branch_tracking_statuses,
    check_pre_commit_hook_ready, clean_ignored, commit_all, commit_all_preserving_single_commit,
    commit_messages_since, commit_reaches, create_worktree, current_upstream_reference,
    delete_branch, delete_branch_at, detect_git_info, diff, diff_changed_files, diff_stats,
    fetch_branch_tip, fetch_remote, fetch_tracking_branch, find_git_repo_root, get_ahead_behind,
    get_ref_ahead_behind, has_commits_since, has_merge_conflicts, has_unmerged_paths,
    head_commit_message, head_hash, head_short_hash, in_progress_operation, is_ancestor,
    is_rebase_in_progress, is_shallow_repository, is_worktree_clean, list_conflict_marker_files,
    list_conflicted_files, list_local_commit_titles, list_staged_conflict_marker_files,
    list_upstream_commit_titles, main_checkout_working_tree, main_repo_root, merge_base,
    origin_addresses, prune_worktrees, pull_rebase, push_commit_with_lease, push_current_branch,
    push_session_branch, read_commit_range, rebase, rebase_continue, rebase_onto_start,
    rebase_start, ref_hash, remote_branch_exists, remote_branch_head, remote_refusal, remote_url,
    remove_worktree, repo_url, reset_to_commit, reword_commits, run_pre_commit_hook, squash_merge,
    squash_merge_diff, stage_all, sync, tracked_rule_ignored_directories, tracked_worktree_status,
    tracks_lfs_files, unlock_worktree, worktree_lock, worktree_status,
};

/// Boxed async result used by [`GitClient`] trait methods.
pub type GitFuture<T> = Pin<Box<dyn Future<Output = T> + Send>>;

/// Low-level async git boundary used by app orchestration code.
///
/// Production uses [`RealGitClient`], while tests can inject
/// `MockGitClient` to avoid flaky multi-command process workflows.
#[cfg_attr(any(test, feature = "test-utils"), mockall::automock)]
pub trait GitClient: Send + Sync {
    /// Detects the current branch name for the repository containing `dir`.
    ///
    /// Returns `None` when `dir` is not inside a git repository or no branch
    /// can be determined.
    fn detect_git_info(&self, dir: PathBuf) -> GitFuture<Option<String>>;

    /// Resolves the repository root directory that contains `dir`.
    ///
    /// Returns `None` when `dir` is not in a git repository.
    fn find_git_repo_root(&self, dir: PathBuf) -> GitFuture<Option<PathBuf>>;

    /// Verifies that configured pre-commit validation has an executable hook.
    ///
    /// # Errors
    /// Returns an error when a supported pre-commit configuration exists but
    /// its effective Git hook is missing or cannot be executed.
    fn check_pre_commit_hook_ready(&self, repo_path: PathBuf) -> GitFuture<Result<(), GitError>>;

    /// Runs the effective Git `pre-commit` hook against the current index
    /// through `hooks`, never in the host Git process.
    ///
    /// Missing hooks are accepted, matching normal Git commit behavior.
    ///
    /// # Errors
    /// Returns an error when the hook cannot run or rejects the staged
    /// changes.
    fn run_pre_commit_hook(
        &self,
        repo_path: PathBuf,
        hooks: Arc<dyn CommitHookRunner>,
    ) -> GitFuture<Result<(), GitError>>;

    /// Creates a new worktree at `worktree_path` on `branch_name` from
    /// `start_ref` inside `repo_path`.
    ///
    /// # Errors
    /// Returns an error when any underlying git command fails, when branches
    /// cannot be resolved, or when the target worktree path cannot be created.
    fn create_worktree(
        &self,
        repo_path: PathBuf,
        worktree_path: PathBuf,
        branch_name: String,
        start_ref: String,
    ) -> GitFuture<Result<(), GitError>>;

    /// Removes the existing worktree at `worktree_path`.
    ///
    /// # Errors
    /// Returns an error when the path is not a registered worktree or git
    /// cannot remove it.
    fn remove_worktree(&self, worktree_path: PathBuf) -> GitFuture<Result<(), GitError>>;

    /// Drops Git's records of linked worktrees whose directories no longer
    /// exist in `repo_path`, leaving every working tree on disk untouched.
    ///
    /// # Errors
    /// Returns an error when `repo_path` is not a repository or git cannot
    /// prune its worktree records.
    fn prune_worktrees(&self, repo_path: PathBuf) -> GitFuture<Result<(), GitError>>;

    /// Reads how the record of the linked worktree at `worktree_path` is
    /// locked: not at all, by an interrupted `git worktree add`, or by
    /// someone for a reason.
    ///
    /// # Errors
    /// Returns an error when Git cannot list the worktrees.
    fn worktree_lock(
        &self,
        repo_path: PathBuf,
        worktree_path: PathBuf,
    ) -> GitFuture<Result<crate::WorktreeLock, GitError>>;

    /// Lists the ignored directories of the worktree at `worktree_path` that
    /// a `.gitignore` file the repository tracks ignores, ending in `/`;
    /// nothing only global or per-clone ignore rules ignore.
    ///
    /// # Errors
    /// Returns an error when Git cannot list the paths.
    fn tracked_rule_ignored_directories(
        &self,
        worktree_path: PathBuf,
    ) -> GitFuture<Result<Vec<String>, GitError>>;

    /// Removes the ignored `paths` of the worktree at `worktree_path` and
    /// nothing else, leaving nested repositories alone, and reports what
    /// Git said it removed.
    fn clean_ignored(
        &self,
        worktree_path: PathBuf,
        paths: Vec<String>,
    ) -> GitFuture<crate::IgnoredClean>;

    /// Whether branch `branch_name` is checked out by a worktree other than
    /// the one at `worktree_path`, such as one someone moved.
    ///
    /// # Errors
    /// Returns an error when Git cannot list the worktrees.
    fn branch_checked_out_elsewhere(
        &self,
        repo_path: PathBuf,
        branch_name: String,
        worktree_path: PathBuf,
    ) -> GitFuture<Result<bool, GitError>>;

    /// Lifts the lock on the record of the linked worktree at
    /// `worktree_path`, which the caller knows is Agentty's own, so pruning
    /// can drop that record.
    ///
    /// # Errors
    /// Returns an error when Git cannot unlock it.
    fn unlock_worktree(
        &self,
        repo_path: PathBuf,
        worktree_path: PathBuf,
    ) -> GitFuture<Result<(), GitError>>;

    /// Returns the staged squash-merge preview diff from `source_branch` into
    /// `target_branch` within `repo_path`.
    ///
    /// # Errors
    /// Returns an error when either branch is missing or diff generation fails.
    fn squash_merge_diff(
        &self,
        repo_path: PathBuf,
        source_branch: String,
        target_branch: String,
    ) -> GitFuture<Result<String, GitError>>;

    /// Performs a squash merge of `source_branch` into `target_branch` inside
    /// `repo_path` using `commit_message`, running the `pre-commit` hook
    /// through `hooks` before committing without hooks.
    ///
    /// # Errors
    /// Returns an error when checkout, merge, the hook, or commit operations
    /// fail.
    fn squash_merge(
        &self,
        repo_path: PathBuf,
        source_branch: String,
        target_branch: String,
        commit_message: String,
        hooks: Arc<dyn CommitHookRunner>,
    ) -> GitFuture<Result<SquashMergeOutcome, GitError>>;

    /// Runs `git rebase <target_branch>` in `repo_path`.
    ///
    /// # Errors
    /// Returns an error when rebase setup fails or git reports a fatal error.
    fn rebase(&self, repo_path: PathBuf, target_branch: String) -> GitFuture<Result<(), GitError>>;

    /// Starts a rebase onto `target_branch` and reports whether it completed
    /// immediately or stopped for conflicts.
    ///
    /// # Errors
    /// Returns an error when rebase cannot be started.
    fn rebase_start(
        &self,
        repo_path: PathBuf,
        target_branch: String,
    ) -> GitFuture<Result<RebaseStepResult, GitError>>;

    /// Moves the commits of the current branch that `old_base` does not
    /// reach onto `new_base`, as `git rebase --onto <new_base> <old_base>`,
    /// and reports whether it completed or stopped for conflicts. Both are
    /// full object IDs, and `old_base` must be `HEAD` or one of its
    /// ancestors; hooks and the editor are off. A stopped rebase is
    /// continued, or abandoned with [`GitClient::abort_rebase`], which
    /// restores the original head.
    ///
    /// # Errors
    /// Returns an error, before any change, for a commit that is no full
    /// object ID, an `old_base` that `HEAD` does not reach, or a commit the
    /// repository does not have, and when git fails without a conflict.
    fn rebase_onto_start(
        &self,
        repo_path: PathBuf,
        new_base: String,
        old_base: String,
    ) -> GitFuture<Result<RebaseStepResult, GitError>>;

    /// Applies what `commit` changed since `from_base` to the checked-out
    /// commit, leaving it uncommitted in the clean worktree of `repo_path`,
    /// and returns the files whose changes conflict. Both are full object
    /// IDs, and every commit between them is applied at once, as a
    /// three-way merge with `from_base` as its base. A conflicting text file
    /// holds Git's conflict markers; one that changed on one side and was
    /// deleted or is binary on the other holds one side whole, with no
    /// markers. Nothing is staged, so new files are untracked.
    ///
    /// # Errors
    /// Returns an error, before any change, for a commit that is no full
    /// object ID and a worktree that is not clean, and for a commit the
    /// repository lacks.
    fn apply_commit_uncommitted(
        &self,
        repo_path: PathBuf,
        from_base: String,
        commit: String,
    ) -> GitFuture<Result<Vec<String>, GitError>>;

    /// Checks out `branch` in `repo_path` at `commit`, a full object ID,
    /// whatever the worktree has checked out now, and discards what the
    /// worktree holds beyond it: changes of tracked files and files Git does
    /// not track, but not ignored files.
    ///
    /// # Errors
    /// Returns an error, before any change, for a commit that is no full
    /// object ID and a branch name Git could read as an option, and when Git
    /// cannot check the branch out or clean the worktree.
    fn reset_to_commit(
        &self,
        repo_path: PathBuf,
        branch: String,
        commit: String,
    ) -> GitFuture<Result<(), GitError>>;

    /// Lists the files `head` changes since `base`, full object IDs, by
    /// adding or removing a line that starts with a conflict marker: the
    /// files in which a resolution left markers. No textconv or external diff
    /// program runs.
    ///
    /// # Errors
    /// Returns an error for a commit that is no full object ID and when Git
    /// cannot compare the commits.
    fn list_conflict_marker_files(
        &self,
        repo_path: PathBuf,
        base: String,
        head: String,
    ) -> GitFuture<Result<Vec<String>, GitError>>;

    /// Continues an in-progress rebase in `repo_path`.
    ///
    /// # Errors
    /// Returns an error when there is no rebase to continue or git fails.
    fn rebase_continue(&self, repo_path: PathBuf) -> GitFuture<Result<RebaseStepResult, GitError>>;

    /// Aborts an in-progress rebase in `repo_path`.
    ///
    /// # Errors
    /// Returns an error when abort fails or no rebase state exists.
    fn abort_rebase(&self, repo_path: PathBuf) -> GitFuture<Result<(), GitError>>;

    /// Returns whether rebase metadata exists in `repo_path`.
    ///
    /// # Errors
    /// Returns [`GitError::RepositoryUnavailable`] when the repository folder
    /// is missing, or another error when git state cannot be inspected.
    fn is_rebase_in_progress(&self, repo_path: PathBuf) -> GitFuture<Result<bool, GitError>>;

    /// Returns detected in-progress git operation metadata in `repo_path`.
    ///
    /// # Errors
    /// Returns an error when git state cannot be inspected.
    fn in_progress_operation(
        &self,
        repo_path: PathBuf,
    ) -> GitFuture<Result<Option<InProgressGitOperation>, GitError>>;

    /// Returns whether unmerged index entries remain in `repo_path`.
    ///
    /// # Errors
    /// Returns an error when index status cannot be read.
    fn has_unmerged_paths(&self, repo_path: PathBuf) -> GitFuture<Result<bool, GitError>>;

    /// Filters `paths` to files that are staged and still contain conflict
    /// markers in `repo_path`.
    ///
    /// # Errors
    /// Returns an error when staged content cannot be inspected.
    fn list_staged_conflict_marker_files(
        &self,
        repo_path: PathBuf,
        paths: Vec<String>,
    ) -> GitFuture<Result<Vec<String>, GitError>>;

    /// Lists files currently marked conflicted in the index for `repo_path`.
    ///
    /// # Errors
    /// Returns an error when conflict state cannot be queried.
    fn list_conflicted_files(&self, repo_path: PathBuf)
    -> GitFuture<Result<Vec<String>, GitError>>;

    /// Stages and commits all changes in `repo_path` using `message`.
    ///
    /// The `pre-commit` hook runs through `hooks`, never in the host Git
    /// process, which commits without hooks once it accepts the changes.
    /// A hook that keeps rewriting files is restaged and retried a bounded
    /// number of times.
    ///
    /// # Errors
    /// Returns an error when staging, the hook, or commit creation fails; a
    /// hook rejection carries the hook's output.
    fn commit_all(
        &self,
        repo_path: PathBuf,
        message: String,
        hooks: Arc<dyn CommitHookRunner>,
    ) -> GitFuture<Result<(), GitError>>;

    /// Commits all changes while preserving one evolving session commit in
    /// `repo_path`.
    ///
    /// Uses `commit_message` for new or amended commit content, and runs the
    /// `pre-commit` hook through `hooks` as [`Self::commit_all`] does.
    ///
    /// # Errors
    /// Returns an error when staging, the hook, amend/create, or branch
    /// inspection fails.
    fn commit_all_preserving_single_commit(
        &self,
        repo_path: PathBuf,
        base_branch: String,
        commit_message: String,
        message_strategy: SingleCommitMessageStrategy,
        hooks: Arc<dyn CommitHookRunner>,
    ) -> GitFuture<Result<(), GitError>>;

    /// Commits all changes in the node worktree `repo_path` as its one
    /// evolving commit since `base_commit`, with `message` and the
    /// `pre-commit` hook as [`Self::commit_all_preserving_single_commit`]
    /// runs them, written and committed by `identity` alone: an amend takes
    /// `identity` as its author too, whatever Git's configuration names.
    ///
    /// # Errors
    /// Returns an error when staging, the hook, or the commit fails.
    fn commit_node_changes(
        &self,
        repo_path: PathBuf,
        base_commit: String,
        message: String,
        identity: crate::CommitIdentity,
        hooks: Arc<dyn CommitHookRunner>,
    ) -> GitFuture<Result<(), GitError>>;

    /// Returns the name and email the user's global Git configuration
    /// sets, or `None` when it sets either not at all or one Git would not
    /// write as given.
    ///
    /// # Errors
    /// Returns an error when Git cannot be run.
    fn global_commit_identity(&self) -> GitFuture<Result<Option<crate::CommitIdentity>, GitError>>;

    /// Stages all tracked and untracked changes in `repo_path`, except
    /// repositories embedded in it, untracked or tracked as gitlinks: staging
    /// one would make later Git commands run its configuration.
    ///
    /// # Errors
    /// Returns an error when listing the worktree or `git add` fails.
    fn stage_all(&self, repo_path: PathBuf) -> GitFuture<Result<(), GitError>>;

    /// Returns the short `HEAD` hash for `repo_path`.
    ///
    /// # Errors
    /// Returns an error when `HEAD` cannot be resolved.
    fn head_short_hash(&self, repo_path: PathBuf) -> GitFuture<Result<String, GitError>>;

    /// Returns the full `HEAD` hash for `repo_path`.
    ///
    /// # Errors
    /// Returns an error when `HEAD` cannot be resolved.
    fn head_hash(&self, repo_path: PathBuf) -> GitFuture<Result<String, GitError>>;

    /// Returns the full commit hash for a branch, tag, or commit-ish ref.
    ///
    /// # Errors
    /// Returns an error when the reference cannot be resolved to a commit.
    fn ref_hash(
        &self,
        repo_path: PathBuf,
        reference: String,
    ) -> GitFuture<Result<String, GitError>>;

    /// Returns the full hash of the best common ancestor of `first` and
    /// `second`, each a branch, tag, or commit-ish, such as the commit a
    /// session branch forked from its base.
    ///
    /// The default body runs Git, so implementors added before this method
    /// keep compiling and resolve the fork point the way [`RealGitClient`]
    /// does.
    ///
    /// # Errors
    /// Returns an error when either reference does not resolve or the two
    /// share no history.
    fn merge_base(
        &self,
        repo_path: PathBuf,
        first: String,
        second: String,
    ) -> GitFuture<Result<String, GitError>> {
        Box::pin(async move { merge_base(repo_path, first, second).await })
    }

    /// Returns the full `HEAD` commit message for `repo_path`, or `None` when
    /// no commits exist.
    ///
    /// # Errors
    /// Returns an error when `HEAD` cannot be inspected.
    fn head_commit_message(
        &self,
        repo_path: PathBuf,
    ) -> GitFuture<Result<Option<String>, GitError>>;

    /// Deletes `branch_name` in `repo_path`.
    ///
    /// # Errors
    /// Returns an error when the branch is missing, checked out, or deletion
    /// is rejected by git.
    fn delete_branch(
        &self,
        repo_path: PathBuf,
        branch_name: String,
    ) -> GitFuture<Result<(), GitError>>;

    /// Deletes `branch_name` in `repo_path` only while it still points at
    /// `commit`, so a commit made since the caller read it survives.
    ///
    /// # Errors
    /// Returns an error when the branch moved, is gone, or Git rejects the
    /// deletion.
    fn delete_branch_at(
        &self,
        repo_path: PathBuf,
        branch_name: String,
        commit: String,
    ) -> GitFuture<Result<(), GitError>>;

    /// Returns a cumulative patch including committed, staged, unstaged, and
    /// untracked changes relative to `base_branch` in `repo_path`, without
    /// embedded repositories or submodule changes.
    ///
    /// # Errors
    /// Returns an error when refs are invalid or diff generation fails.
    fn diff(&self, repo_path: PathBuf, base_branch: String) -> GitFuture<Result<String, GitError>>;

    /// Returns only committed changes on `source_ref` since its merge base
    /// with `base_branch`. Resolves both refs to immutable commits before
    /// capturing the patch; the index and working tree are never consulted.
    ///
    /// # Errors
    /// Returns an error when either ref is invalid, no merge base exists, or
    /// Git cannot generate the patch.
    fn committed_diff(
        &self,
        repo_path: PathBuf,
        base_branch: String,
        source_ref: String,
    ) -> GitFuture<Result<String, GitError>>;

    /// Resolves remote branch tips and acquires their objects independently of
    /// configured fetch refspecs. Returns `(base_commit, source_commit)` as
    /// immutable hashes; local branches, tracking refs, index, worktree, and
    /// `FETCH_HEAD` are unchanged. The address `url`, the remote's fetch
    /// address as the host recorded it, is read with the repository's
    /// configuration ignored, into the objects of the common Git directory
    /// `common_dir` the host recorded.
    ///
    /// # Errors
    /// Returns an error when the address is not HTTPS, SSH, or an absolute
    /// local path, either advertised branch is missing or malformed, remote
    /// lookup fails, or the exact advertised commits cannot be fetched.
    fn fetch_remote_branch_commits(
        &self,
        common_dir: PathBuf,
        url: String,
        base_branch: String,
        source_branch: String,
    ) -> GitFuture<Result<(String, String), GitError>>;

    /// Returns repository-relative paths changed from `base_branch` to the
    /// current worktree, including untracked files.
    ///
    /// # Errors
    /// Returns an error when refs are invalid or name-only diff generation
    /// fails.
    fn diff_changed_files(
        &self,
        repo_path: PathBuf,
        base_branch: String,
    ) -> GitFuture<Result<Vec<String>, GitError>>;

    /// Returns added and deleted line totals for the same cumulative change
    /// set as [`GitClient::diff`] without generating patch text. Binary files
    /// count as changed with zero lines.
    ///
    /// # Errors
    /// Returns an error when refs are invalid, numstat generation fails, or
    /// its output cannot be parsed.
    fn diff_stats(
        &self,
        repo_path: PathBuf,
        base_branch: String,
    ) -> GitFuture<Result<DiffStats, GitError>>;

    /// Reads one repository-relative worktree file for a bounded text preview.
    ///
    /// # Errors
    /// Returns an error when the path is unsafe or the file cannot be read.
    fn read_worktree_file(
        &self,
        repo_path: PathBuf,
        relative_path: String,
    ) -> GitFuture<Result<WorktreeFileContent, GitError>>;

    /// Returns whether the worktree in `repo_path` has no local changes.
    ///
    /// # Errors
    /// Returns an error when status inspection fails.
    fn is_worktree_clean(&self, repo_path: PathBuf) -> GitFuture<Result<bool, GitError>>;

    /// Returns raw porcelain status for the worktree in `repo_path`, ignoring
    /// submodules.
    ///
    /// # Errors
    /// Returns an error when status inspection fails.
    fn worktree_status(&self, repo_path: PathBuf) -> GitFuture<Result<String, GitError>>;

    /// Returns raw porcelain status for tracked files in `repo_path`,
    /// ignoring submodules.
    ///
    /// # Errors
    /// Returns an error when tracked-file status inspection fails.
    fn tracked_worktree_status(&self, repo_path: PathBuf) -> GitFuture<Result<String, GitError>>;

    /// Returns whether `HEAD` contains commits not reachable from
    /// `base_branch`.
    ///
    /// # Errors
    /// Returns an error when commit ancestry cannot be queried.
    fn has_commits_since(
        &self,
        repo_path: PathBuf,
        base_branch: String,
    ) -> GitFuture<Result<bool, GitError>>;

    /// Returns the full messages of the `HEAD` commits not reachable from
    /// `base_branch`, oldest first.
    ///
    /// # Errors
    /// Returns an error when commit history cannot be read.
    fn commit_messages_since(
        &self,
        repo_path: PathBuf,
        base_branch: String,
    ) -> GitFuture<Result<Vec<String>, GitError>>;

    /// Rebases the branch checked out at `repo_path` onto the branch of the
    /// same name on [`crate::SESSION_REMOTE`] at `fetch_url`, the address
    /// the host reaches it at: its tip is fetched by ID with the repository's
    /// configuration ignored, the remote-tracking ref moves to it, and the
    /// rebase goes onto that commit.
    ///
    /// # Errors
    /// Returns an error when no branch is checked out, the address is not
    /// one the host reaches, the remote has no such branch or cannot be
    /// fetched from, or the rebase fails for a reason other than conflicts.
    fn pull_rebase(
        &self,
        repo_path: PathBuf,
        fetch_url: String,
    ) -> GitFuture<Result<PullRebaseResult, GitError>>;

    /// Pushes the currently checked out branch for `repo_path` to the branch
    /// of the same name on [`crate::SESSION_REMOTE`] without force and
    /// returns the remote-tracking branch the push moved. A remote
    /// branch holding commits the branch does not contain refuses it. Each
    /// of `push_urls`, the addresses the host reaches the remote at, takes
    /// the push in turn, with the repository's configuration ignored, and
    /// the host writes the upstream itself.
    ///
    /// # Errors
    /// Returns an error when `push_urls` is empty or holds an address the
    /// host does not reach, which sends nothing, and when a push fails,
    /// naming the address that failed and those that already took it.
    fn push_current_branch(
        &self,
        repo_path: PathBuf,
        push_urls: Vec<String>,
    ) -> GitFuture<Result<String, GitError>>;

    /// Pushes `HEAD` of `repo_path` to `refs/heads/<remote_branch_name>` on
    /// [`crate::SESSION_REMOTE`] and makes it the upstream, under
    /// `expectation`: never a bare `--force-with-lease`, whose expectation a
    /// background fetch moves. A remote branch already holding `HEAD` is a
    /// success that changed nothing. Each push address of `remote`, as the
    /// host recorded them, takes the push in turn, with the repository's
    /// configuration ignored and the objects of the session's recorded
    /// common Git directory `common_dir`. The remote-tracking ref moves only
    /// from the commit it held before the push.
    ///
    /// # Errors
    /// Returns an error when the session folder's repository is not the
    /// recorded one, `remote` has no push address or one that is not HTTPS,
    /// SSH, or an absolute local path, which sends nothing, `HEAD` or the
    /// remote cannot be read, and when the push fails for any reason other
    /// than the expectation, naming the address that failed and those that
    /// already took it.
    fn push_session_branch(
        &self,
        repo_path: PathBuf,
        common_dir: PathBuf,
        remote: crate::RemoteAddresses,
        remote_branch_name: String,
        expectation: crate::SessionPushExpectation,
    ) -> GitFuture<Result<crate::SessionBranchPush, GitError>>;

    /// Checks whether `remote_branch_name` already exists at `url`, the
    /// remote's fetch address as the host recorded it, read with the
    /// repository's configuration ignored and the objects of `common_dir`.
    ///
    /// # Errors
    /// Returns an error when the address is not one the host reaches or the
    /// remote lookup fails.
    fn remote_branch_exists(
        &self,
        common_dir: PathBuf,
        url: String,
        remote_branch_name: String,
    ) -> GitFuture<Result<bool, GitError>>;

    /// Returns the addresses of [`crate::SESSION_REMOTE`] as Git reaches
    /// them from `repo_path`, a local path made absolute, for the host to
    /// record, or `None` when the repository has no such remote.
    ///
    /// # Errors
    /// Returns an error when Git cannot read them or one is not HTTPS, SSH,
    /// or a local path.
    fn origin_addresses(
        &self,
        repo_path: PathBuf,
    ) -> GitFuture<Result<Option<crate::RemoteAddresses>, GitError>>;

    /// Pushes `commit`, by its object ID, to `refs/heads/<remote_branch>`
    /// at `url` only while that branch holds `expected`: absent when
    /// `expected` is `None`, the named commit otherwise. A background fetch
    /// never weakens the lease, since it names its expectation. The push
    /// runs with the repository's configuration ignored, from the objects
    /// of the common Git directory `common_dir` as the host recorded it, so
    /// only the user's global and system configuration take part, and
    /// speaks only HTTPS, SSH, or a local path. A store
    /// [`Self::object_store_refusal`] refuses is never pushed from.
    ///
    /// # Errors
    /// Returns an error for a commit or expectation that is no full object
    /// ID, a name Git could read as an option or a refspec, an address with
    /// a control character or a leading `-`, and a push that fails for any
    /// reason other than the lease or the remote's rejection. No error holds
    /// a user name or token the address carries.
    fn push_commit_with_lease(
        &self,
        common_dir: PathBuf,
        url: String,
        commit: String,
        remote_branch: String,
        expected: Option<String>,
    ) -> GitFuture<Result<crate::CommitPushOutcome, GitError>>;

    /// Returns the commit `refs/heads/<remote_branch>` holds at `url` as
    /// the remote answers now, or `None` when it does not exist there, read
    /// as [`Self::push_commit_with_lease`] pushes.
    ///
    /// # Errors
    /// Returns an error for a name Git could read as an option, an address
    /// the push refuses, and when the remote cannot be read. No error holds
    /// a user name or token the address carries.
    fn remote_branch_head(
        &self,
        common_dir: PathBuf,
        url: String,
        remote_branch: String,
    ) -> GitFuture<Result<Option<String>, GitError>>;

    /// Returns the commit `refs/heads/<remote_branch>` holds at `url`,
    /// fetched by its ID into the repository's objects, or `None` when the
    /// branch does not exist there, read as
    /// [`Self::push_commit_with_lease`] pushes. No ref and no `FETCH_HEAD`
    /// is written.
    ///
    /// # Errors
    /// Returns what [`Self::remote_branch_head`] returns, and an error when
    /// the fetch fails.
    fn fetch_branch_tip(
        &self,
        common_dir: PathBuf,
        url: String,
        remote_branch: String,
    ) -> GitFuture<Result<Option<String>, GitError>>;

    /// Returns why the host does not read or push the objects of the
    /// repository or worktree at `repo_path`, or `None` when it does: its
    /// common Git directory must be `common_dir`, as the host recorded it,
    /// with a real `objects` directory, no link at `objects/info`, and no
    /// alternates file, since a push could carry objects of another
    /// repository through any of them.
    ///
    /// # Errors
    /// Returns an error when Git cannot name the worktree's common
    /// directory.
    fn object_store_refusal(
        &self,
        repo_path: PathBuf,
        common_dir: PathBuf,
    ) -> GitFuture<Result<Option<crate::ObjectStoreRefusal>, GitError>>;

    /// Returns the common Git directory of the repository or worktree at
    /// `repo_path`, with every link resolved, for the host to record.
    ///
    /// # Errors
    /// Returns an error when Git cannot name it or it cannot be resolved.
    fn repository_common_dir(&self, repo_path: PathBuf) -> GitFuture<Result<PathBuf, GitError>>;

    /// Returns the address of `remote` as Git reaches it from `repo_path`,
    /// after its address rewriting, unchanged otherwise.
    ///
    /// # Errors
    /// Returns an error for a name Git could read as an option and when the
    /// remote has no address.
    fn remote_url(&self, repo_path: PathBuf, remote: String)
    -> GitFuture<Result<String, GitError>>;

    /// Returns why `remote` is not one the host pushes to, or `None` when it
    /// is: a configured remote, not a mirror, whose push URL is its fetch
    /// URL.
    ///
    /// # Errors
    /// Returns an error for a name Git could read as an option and when Git
    /// cannot read the remote's configuration.
    fn remote_refusal(
        &self,
        repo_path: PathBuf,
        remote: String,
    ) -> GitFuture<Result<Option<crate::RemoteRefusal>, GitError>>;

    /// Returns whether commit `ancestor` is `descendant` or one of its
    /// ancestors in the local repository, which must have both.
    ///
    /// # Errors
    /// Returns an error for a commit that is no full object ID and when Git
    /// cannot decide, such as for a commit the repository does not have.
    fn is_ancestor(
        &self,
        repo_path: PathBuf,
        ancestor: String,
        descendant: String,
    ) -> GitFuture<Result<bool, GitError>>;

    /// Reads the commits `head` reaches and `base` does not, as the objects
    /// a push would send, verified by the host: each object hashes to its
    /// ID and the set is closed under its parents down to `base`. See
    /// [`crate::CommitRange`] for what it can find.
    ///
    /// # Errors
    /// Returns an error for a commit that is no full object ID, when Git
    /// cannot list or read the range, and for an object whose bytes do not
    /// hash to its ID.
    fn read_commit_range(
        &self,
        repo_path: PathBuf,
        base: String,
        head: String,
    ) -> GitFuture<Result<crate::CommitRange, GitError>>;

    /// Rewords the commits from `base` to `head`, which the branch
    /// `branch_ref` (`refs/heads/<name>`) holds, so the commit at each
    /// position of the range, in the order [`GitClient::read_commit_range`]
    /// lists them, has the message at the same position of `messages`, and
    /// moves the branch to the rebuilt head only while it still holds `head`.
    ///
    /// Each rebuilt commit keeps its tree, author, and committer and loses
    /// any signature; a commit whose parent and message stay the same is
    /// kept. The index and files of a worktree that has the branch checked
    /// out are not touched, and stay clean. See [`crate::RewordOutcome`] for
    /// what it can find; a crash leaves the old head or the new one.
    ///
    /// # Errors
    /// Returns an error for a commit that is no full object ID, a branch that
    /// is not under `refs/heads/`, a list of messages that does not have one
    /// for each commit or holds a NUL byte, an object that does not hash to
    /// its ID, and when Git fails otherwise than by the branch having moved.
    fn reword_commits(
        &self,
        repo_path: PathBuf,
        branch_ref: String,
        base: String,
        head: String,
        messages: Vec<String>,
    ) -> GitFuture<Result<crate::RewordOutcome, GitError>>;

    /// Returns whether `head` reaches `base` through its parents, read from
    /// commit objects the host hashed itself. See [`crate::CommitReach`].
    ///
    /// # Errors
    /// Returns an error for a commit that is no full object ID, when Git
    /// cannot list or read the commits, and for an object whose bytes do not
    /// hash to its ID.
    fn commit_reaches(
        &self,
        repo_path: PathBuf,
        base: String,
        head: String,
    ) -> GitFuture<Result<crate::CommitReach, GitError>>;

    /// Returns whether `commit` stores a file through the Git LFS filter,
    /// whose content a push of commits does not upload, by the attributes
    /// the commit holds, whatever is checked out.
    ///
    /// # Errors
    /// Returns an error for a commit that is no full object ID and when Git
    /// cannot read the commit's files or attributes.
    fn tracks_lfs_files(
        &self,
        repo_path: PathBuf,
        commit: String,
    ) -> GitFuture<Result<bool, GitError>>;

    /// Returns whether `repo_path` is shallow, so history read there can end
    /// before the commits it names.
    ///
    /// # Errors
    /// Returns an error when Git cannot tell.
    fn is_shallow_repository(&self, repo_path: PathBuf) -> GitFuture<Result<bool, GitError>>;

    /// Resolves the current upstream reference for `repo_path`.
    ///
    /// # Errors
    /// Returns an error when upstream tracking information is unavailable.
    fn current_upstream_reference(&self, repo_path: PathBuf)
    -> GitFuture<Result<String, GitError>>;

    /// Fetches the branches of [`crate::SESSION_REMOTE`] at `fetch_url`, the
    /// address the host reaches it at, into the remote-tracking refs of
    /// `repo_path`, with the repository's configuration ignored; each ref
    /// moves only from the commit it held before.
    ///
    /// # Errors
    /// Returns an error when the address is not one the host reaches, or the
    /// fetch or a ref update fails.
    fn fetch_remote(
        &self,
        repo_path: PathBuf,
        fetch_url: String,
    ) -> GitFuture<Result<(), GitError>>;

    /// Fetches the tip of `refs/heads/<branch>` at `url`, the address the
    /// host reaches [`crate::SESSION_REMOTE`] at, by its ID into the objects
    /// of the common Git directory `common_dir`, with the repository's
    /// configuration ignored, and moves the remote-tracking ref of
    /// `repo_path` to it from the commit it held before. Returns the tip, or
    /// `None` when the remote has no such branch.
    ///
    /// # Errors
    /// Returns an error for a branch name Git could read as an option, an
    /// address the host does not reach, and a failed fetch or ref update.
    fn fetch_tracking_branch(
        &self,
        repo_path: PathBuf,
        common_dir: PathBuf,
        url: String,
        branch: String,
    ) -> GitFuture<Result<Option<String>, GitError>>;

    /// Reads ahead/behind commit counts for `repo_path`.
    ///
    /// # Errors
    /// Returns an error when upstream tracking information is unavailable.
    fn get_ahead_behind(&self, repo_path: PathBuf) -> GitFuture<Result<(u32, u32), GitError>>;

    /// Reads ahead/behind commit counts between two explicit refs.
    ///
    /// The returned tuple is `(ahead, behind)` from the perspective of
    /// `left_ref`.
    ///
    /// # Errors
    /// Returns an error when either ref cannot be resolved.
    fn get_ref_ahead_behind(
        &self,
        repo_path: PathBuf,
        left_ref: String,
        right_ref: String,
    ) -> GitFuture<Result<(u32, u32), GitError>>;

    /// Returns whether merging `source_branch` into `target_branch` would
    /// produce conflicts without changing the index or worktree.
    ///
    /// # Errors
    /// Returns an error when either ref cannot be resolved or the merge
    /// result cannot be computed.
    fn has_merge_conflicts(
        &self,
        repo_path: PathBuf,
        source_branch: String,
        target_branch: String,
    ) -> GitFuture<Result<bool, GitError>>;

    /// Reads the tip commit and upstream ahead/behind snapshot of every local
    /// branch in one query.
    ///
    /// The returned map is keyed by unambiguous short branch name. Its
    /// upstream status is `None` when a branch has no tracked upstream or its
    /// upstream is gone.
    ///
    /// # Errors
    /// Returns an error when branch tracking information cannot be queried.
    fn branch_tracking_statuses(
        &self,
        repo_path: PathBuf,
    ) -> GitFuture<Result<BranchTrackingMap, GitError>>;

    /// Returns commit subjects that exist in upstream but not in local
    /// `HEAD`.
    ///
    /// # Errors
    /// Returns an error when upstream tracking data or commit history cannot be
    /// read.
    fn list_upstream_commit_titles(
        &self,
        repo_path: PathBuf,
    ) -> GitFuture<Result<Vec<String>, GitError>>;

    /// Returns commit subjects that exist in local `HEAD` but not in upstream.
    ///
    /// # Errors
    /// Returns an error when upstream tracking data or commit history cannot be
    /// read.
    fn list_local_commit_titles(
        &self,
        repo_path: PathBuf,
    ) -> GitFuture<Result<Vec<String>, GitError>>;

    /// Reads the configured origin URL for `repo_path`.
    ///
    /// # Errors
    /// Returns an error when origin is missing or cannot be resolved.
    fn repo_url(&self, repo_path: PathBuf) -> GitFuture<Result<String, GitError>>;

    /// Resolves the main repository root for a repository or worktree path.
    ///
    /// # Errors
    /// Returns an error when the main repository cannot be resolved.
    fn main_repo_root(&self, repo_path: PathBuf) -> GitFuture<Result<PathBuf, GitError>>;

    /// Resolves the main working checkout for a repository or worktree path.
    ///
    /// Returns `None` when the shared repository is bare, because a bare
    /// repository has no main working checkout.
    ///
    /// # Errors
    /// Returns an error when the shared repository cannot be resolved.
    fn main_checkout_working_tree(
        &self,
        repo_path: PathBuf,
    ) -> GitFuture<Result<Option<PathBuf>, GitError>>;
}

/// Production [`GitClient`] implementation backed by real git commands.
pub struct RealGitClient;

impl GitClient for RealGitClient {
    fn detect_git_info(&self, dir: PathBuf) -> GitFuture<Option<String>> {
        Box::pin(async move { detect_git_info(dir).await })
    }

    fn find_git_repo_root(&self, dir: PathBuf) -> GitFuture<Option<PathBuf>> {
        Box::pin(async move { find_git_repo_root(dir).await })
    }

    fn check_pre_commit_hook_ready(&self, repo_path: PathBuf) -> GitFuture<Result<(), GitError>> {
        Box::pin(async move { check_pre_commit_hook_ready(repo_path).await })
    }

    fn run_pre_commit_hook(
        &self,
        repo_path: PathBuf,
        hooks: Arc<dyn CommitHookRunner>,
    ) -> GitFuture<Result<(), GitError>> {
        Box::pin(async move { run_pre_commit_hook(repo_path, hooks).await })
    }

    fn create_worktree(
        &self,
        repo_path: PathBuf,
        worktree_path: PathBuf,
        branch_name: String,
        start_ref: String,
    ) -> GitFuture<Result<(), GitError>> {
        Box::pin(
            async move { create_worktree(repo_path, worktree_path, branch_name, start_ref).await },
        )
    }

    fn remove_worktree(&self, worktree_path: PathBuf) -> GitFuture<Result<(), GitError>> {
        Box::pin(async move { remove_worktree(worktree_path).await })
    }

    fn prune_worktrees(&self, repo_path: PathBuf) -> GitFuture<Result<(), GitError>> {
        Box::pin(async move { prune_worktrees(repo_path).await })
    }

    fn worktree_lock(
        &self,
        repo_path: PathBuf,
        worktree_path: PathBuf,
    ) -> GitFuture<Result<crate::WorktreeLock, GitError>> {
        Box::pin(async move { worktree_lock(repo_path, worktree_path).await })
    }

    fn tracked_rule_ignored_directories(
        &self,
        worktree_path: PathBuf,
    ) -> GitFuture<Result<Vec<String>, GitError>> {
        Box::pin(async move { tracked_rule_ignored_directories(worktree_path).await })
    }

    fn clean_ignored(
        &self,
        worktree_path: PathBuf,
        paths: Vec<String>,
    ) -> GitFuture<crate::IgnoredClean> {
        Box::pin(async move { clean_ignored(worktree_path, paths).await })
    }

    fn branch_checked_out_elsewhere(
        &self,
        repo_path: PathBuf,
        branch_name: String,
        worktree_path: PathBuf,
    ) -> GitFuture<Result<bool, GitError>> {
        Box::pin(async move {
            branch_checked_out_elsewhere(repo_path, branch_name, worktree_path).await
        })
    }

    fn unlock_worktree(
        &self,
        repo_path: PathBuf,
        worktree_path: PathBuf,
    ) -> GitFuture<Result<(), GitError>> {
        Box::pin(async move { unlock_worktree(repo_path, worktree_path).await })
    }

    fn squash_merge_diff(
        &self,
        repo_path: PathBuf,
        source_branch: String,
        target_branch: String,
    ) -> GitFuture<Result<String, GitError>> {
        Box::pin(async move { squash_merge_diff(repo_path, source_branch, target_branch).await })
    }

    fn squash_merge(
        &self,
        repo_path: PathBuf,
        source_branch: String,
        target_branch: String,
        commit_message: String,
        hooks: Arc<dyn CommitHookRunner>,
    ) -> GitFuture<Result<SquashMergeOutcome, GitError>> {
        Box::pin(async move {
            squash_merge(
                repo_path,
                source_branch,
                target_branch,
                commit_message,
                hooks,
            )
            .await
        })
    }

    fn rebase(&self, repo_path: PathBuf, target_branch: String) -> GitFuture<Result<(), GitError>> {
        Box::pin(async move { rebase::rebase(repo_path, target_branch).await })
    }

    fn rebase_start(
        &self,
        repo_path: PathBuf,
        target_branch: String,
    ) -> GitFuture<Result<RebaseStepResult, GitError>> {
        Box::pin(async move { rebase_start(repo_path, target_branch).await })
    }

    fn rebase_onto_start(
        &self,
        repo_path: PathBuf,
        new_base: String,
        old_base: String,
    ) -> GitFuture<Result<RebaseStepResult, GitError>> {
        Box::pin(async move { rebase_onto_start(repo_path, new_base, old_base).await })
    }

    fn rebase_continue(&self, repo_path: PathBuf) -> GitFuture<Result<RebaseStepResult, GitError>> {
        Box::pin(async move { rebase_continue(repo_path).await })
    }

    fn apply_commit_uncommitted(
        &self,
        repo_path: PathBuf,
        from_base: String,
        commit: String,
    ) -> GitFuture<Result<Vec<String>, GitError>> {
        Box::pin(async move { apply_commit_uncommitted(repo_path, from_base, commit).await })
    }

    fn reset_to_commit(
        &self,
        repo_path: PathBuf,
        branch: String,
        commit: String,
    ) -> GitFuture<Result<(), GitError>> {
        Box::pin(async move { reset_to_commit(repo_path, branch, commit).await })
    }

    fn list_conflict_marker_files(
        &self,
        repo_path: PathBuf,
        base: String,
        head: String,
    ) -> GitFuture<Result<Vec<String>, GitError>> {
        Box::pin(async move { list_conflict_marker_files(repo_path, base, head).await })
    }

    fn abort_rebase(&self, repo_path: PathBuf) -> GitFuture<Result<(), GitError>> {
        Box::pin(async move { abort_rebase(repo_path).await })
    }

    fn is_rebase_in_progress(&self, repo_path: PathBuf) -> GitFuture<Result<bool, GitError>> {
        Box::pin(async move { is_rebase_in_progress(repo_path).await })
    }

    fn in_progress_operation(
        &self,
        repo_path: PathBuf,
    ) -> GitFuture<Result<Option<InProgressGitOperation>, GitError>> {
        Box::pin(async move { in_progress_operation(repo_path).await })
    }

    fn has_unmerged_paths(&self, repo_path: PathBuf) -> GitFuture<Result<bool, GitError>> {
        Box::pin(async move { has_unmerged_paths(repo_path).await })
    }

    fn list_staged_conflict_marker_files(
        &self,
        repo_path: PathBuf,
        paths: Vec<String>,
    ) -> GitFuture<Result<Vec<String>, GitError>> {
        Box::pin(async move { list_staged_conflict_marker_files(repo_path, paths).await })
    }

    fn list_conflicted_files(
        &self,
        repo_path: PathBuf,
    ) -> GitFuture<Result<Vec<String>, GitError>> {
        Box::pin(async move { list_conflicted_files(repo_path).await })
    }

    fn commit_all(
        &self,
        repo_path: PathBuf,
        message: String,
        hooks: Arc<dyn CommitHookRunner>,
    ) -> GitFuture<Result<(), GitError>> {
        Box::pin(async move { commit_all(repo_path, message, hooks).await })
    }

    fn commit_node_changes(
        &self,
        repo_path: PathBuf,
        base_commit: String,
        message: String,
        identity: crate::CommitIdentity,
        hooks: Arc<dyn CommitHookRunner>,
    ) -> GitFuture<Result<(), GitError>> {
        Box::pin(async move {
            crate::sync::commit_node_changes(repo_path, base_commit, message, identity, hooks).await
        })
    }

    fn global_commit_identity(&self) -> GitFuture<Result<Option<crate::CommitIdentity>, GitError>> {
        Box::pin(async move { crate::sync::global_commit_identity(None).await })
    }

    fn commit_all_preserving_single_commit(
        &self,
        repo_path: PathBuf,
        base_branch: String,
        commit_message: String,
        message_strategy: SingleCommitMessageStrategy,
        hooks: Arc<dyn CommitHookRunner>,
    ) -> GitFuture<Result<(), GitError>> {
        Box::pin(async move {
            commit_all_preserving_single_commit(
                repo_path,
                base_branch,
                commit_message,
                message_strategy,
                hooks,
            )
            .await
        })
    }

    fn stage_all(&self, repo_path: PathBuf) -> GitFuture<Result<(), GitError>> {
        Box::pin(async move { stage_all(repo_path).await })
    }

    fn head_short_hash(&self, repo_path: PathBuf) -> GitFuture<Result<String, GitError>> {
        Box::pin(async move { head_short_hash(repo_path).await })
    }

    fn head_hash(&self, repo_path: PathBuf) -> GitFuture<Result<String, GitError>> {
        Box::pin(async move { head_hash(repo_path).await })
    }

    fn ref_hash(
        &self,
        repo_path: PathBuf,
        reference: String,
    ) -> GitFuture<Result<String, GitError>> {
        Box::pin(async move { ref_hash(repo_path, reference).await })
    }

    fn head_commit_message(
        &self,
        repo_path: PathBuf,
    ) -> GitFuture<Result<Option<String>, GitError>> {
        Box::pin(async move { head_commit_message(repo_path).await })
    }

    fn delete_branch(
        &self,
        repo_path: PathBuf,
        branch_name: String,
    ) -> GitFuture<Result<(), GitError>> {
        Box::pin(async move { delete_branch(repo_path, branch_name).await })
    }

    fn delete_branch_at(
        &self,
        repo_path: PathBuf,
        branch_name: String,
        commit: String,
    ) -> GitFuture<Result<(), GitError>> {
        Box::pin(async move { delete_branch_at(repo_path, branch_name, commit).await })
    }

    fn diff(&self, repo_path: PathBuf, base_branch: String) -> GitFuture<Result<String, GitError>> {
        Box::pin(async move { diff(repo_path, base_branch).await })
    }

    fn committed_diff(
        &self,
        repo_path: PathBuf,
        base_branch: String,
        source_ref: String,
    ) -> GitFuture<Result<String, GitError>> {
        Box::pin(async move { sync::committed_diff(repo_path, base_branch, source_ref).await })
    }

    fn fetch_remote_branch_commits(
        &self,
        common_dir: PathBuf,
        url: String,
        base_branch: String,
        source_branch: String,
    ) -> GitFuture<Result<(String, String), GitError>> {
        Box::pin(async move {
            sync::fetch_remote_branch_commits(common_dir, url, (base_branch, source_branch)).await
        })
    }

    fn diff_changed_files(
        &self,
        repo_path: PathBuf,
        base_branch: String,
    ) -> GitFuture<Result<Vec<String>, GitError>> {
        Box::pin(async move { diff_changed_files(repo_path, base_branch).await })
    }

    fn diff_stats(
        &self,
        repo_path: PathBuf,
        base_branch: String,
    ) -> GitFuture<Result<DiffStats, GitError>> {
        Box::pin(async move { diff_stats(repo_path, base_branch).await })
    }

    fn read_worktree_file(
        &self,
        repo_path: PathBuf,
        relative_path: String,
    ) -> GitFuture<Result<WorktreeFileContent, GitError>> {
        Box::pin(async move { sync::read_worktree_file(repo_path, relative_path).await })
    }

    fn is_worktree_clean(&self, repo_path: PathBuf) -> GitFuture<Result<bool, GitError>> {
        Box::pin(async move { is_worktree_clean(repo_path).await })
    }

    fn worktree_status(&self, repo_path: PathBuf) -> GitFuture<Result<String, GitError>> {
        Box::pin(async move { worktree_status(repo_path).await })
    }

    fn tracked_worktree_status(&self, repo_path: PathBuf) -> GitFuture<Result<String, GitError>> {
        Box::pin(async move { tracked_worktree_status(repo_path).await })
    }

    fn has_commits_since(
        &self,
        repo_path: PathBuf,
        base_branch: String,
    ) -> GitFuture<Result<bool, GitError>> {
        Box::pin(async move { has_commits_since(repo_path, base_branch).await })
    }

    fn commit_messages_since(
        &self,
        repo_path: PathBuf,
        base_branch: String,
    ) -> GitFuture<Result<Vec<String>, GitError>> {
        Box::pin(async move { commit_messages_since(repo_path, base_branch).await })
    }

    fn pull_rebase(
        &self,
        repo_path: PathBuf,
        fetch_url: String,
    ) -> GitFuture<Result<PullRebaseResult, GitError>> {
        Box::pin(async move { pull_rebase(repo_path, fetch_url).await })
    }

    fn push_current_branch(
        &self,
        repo_path: PathBuf,
        push_urls: Vec<String>,
    ) -> GitFuture<Result<String, GitError>> {
        Box::pin(async move { push_current_branch(repo_path, push_urls).await })
    }

    fn push_session_branch(
        &self,
        repo_path: PathBuf,
        common_dir: PathBuf,
        remote: crate::RemoteAddresses,
        remote_branch_name: String,
        expectation: crate::SessionPushExpectation,
    ) -> GitFuture<Result<crate::SessionBranchPush, GitError>> {
        Box::pin(async move {
            push_session_branch(
                repo_path,
                common_dir,
                remote,
                remote_branch_name,
                expectation,
            )
            .await
        })
    }

    fn push_commit_with_lease(
        &self,
        common_dir: PathBuf,
        url: String,
        commit: String,
        remote_branch: String,
        expected: Option<String>,
    ) -> GitFuture<Result<crate::CommitPushOutcome, GitError>> {
        Box::pin(async move {
            push_commit_with_lease(common_dir, url, commit, remote_branch, expected).await
        })
    }

    fn remote_branch_head(
        &self,
        common_dir: PathBuf,
        url: String,
        remote_branch: String,
    ) -> GitFuture<Result<Option<String>, GitError>> {
        Box::pin(async move { remote_branch_head(common_dir, url, remote_branch).await })
    }

    fn fetch_branch_tip(
        &self,
        common_dir: PathBuf,
        url: String,
        remote_branch: String,
    ) -> GitFuture<Result<Option<String>, GitError>> {
        Box::pin(async move { fetch_branch_tip(common_dir, url, remote_branch).await })
    }

    fn object_store_refusal(
        &self,
        repo_path: PathBuf,
        common_dir: PathBuf,
    ) -> GitFuture<Result<Option<crate::ObjectStoreRefusal>, GitError>> {
        Box::pin(async move { crate::network::object_store_refusal(repo_path, common_dir).await })
    }

    fn repository_common_dir(&self, repo_path: PathBuf) -> GitFuture<Result<PathBuf, GitError>> {
        Box::pin(async move { crate::network::repository_common_dir(repo_path).await })
    }

    fn remote_url(
        &self,
        repo_path: PathBuf,
        remote: String,
    ) -> GitFuture<Result<String, GitError>> {
        Box::pin(async move { remote_url(repo_path, remote).await })
    }

    fn is_ancestor(
        &self,
        repo_path: PathBuf,
        ancestor: String,
        descendant: String,
    ) -> GitFuture<Result<bool, GitError>> {
        Box::pin(async move { is_ancestor(repo_path, ancestor, descendant).await })
    }

    fn read_commit_range(
        &self,
        repo_path: PathBuf,
        base: String,
        head: String,
    ) -> GitFuture<Result<crate::CommitRange, GitError>> {
        Box::pin(async move { read_commit_range(repo_path, base, head).await })
    }

    fn reword_commits(
        &self,
        repo_path: PathBuf,
        branch_ref: String,
        base: String,
        head: String,
        messages: Vec<String>,
    ) -> GitFuture<Result<crate::RewordOutcome, GitError>> {
        Box::pin(async move { reword_commits(repo_path, branch_ref, base, head, messages).await })
    }

    fn is_shallow_repository(&self, repo_path: PathBuf) -> GitFuture<Result<bool, GitError>> {
        Box::pin(async move { is_shallow_repository(repo_path).await })
    }

    fn tracks_lfs_files(
        &self,
        repo_path: PathBuf,
        commit: String,
    ) -> GitFuture<Result<bool, GitError>> {
        Box::pin(async move { tracks_lfs_files(repo_path, commit).await })
    }

    fn commit_reaches(
        &self,
        repo_path: PathBuf,
        base: String,
        head: String,
    ) -> GitFuture<Result<crate::CommitReach, GitError>> {
        Box::pin(async move { commit_reaches(repo_path, base, head).await })
    }

    fn remote_refusal(
        &self,
        repo_path: PathBuf,
        remote: String,
    ) -> GitFuture<Result<Option<crate::RemoteRefusal>, GitError>> {
        Box::pin(async move { remote_refusal(repo_path, remote).await })
    }

    fn remote_branch_exists(
        &self,
        common_dir: PathBuf,
        url: String,
        remote_branch_name: String,
    ) -> GitFuture<Result<bool, GitError>> {
        Box::pin(async move { remote_branch_exists(common_dir, url, remote_branch_name).await })
    }

    fn origin_addresses(
        &self,
        repo_path: PathBuf,
    ) -> GitFuture<Result<Option<crate::RemoteAddresses>, GitError>> {
        Box::pin(async move { origin_addresses(repo_path).await })
    }

    fn current_upstream_reference(
        &self,
        repo_path: PathBuf,
    ) -> GitFuture<Result<String, GitError>> {
        Box::pin(async move { current_upstream_reference(repo_path).await })
    }

    fn fetch_remote(
        &self,
        repo_path: PathBuf,
        fetch_url: String,
    ) -> GitFuture<Result<(), GitError>> {
        Box::pin(async move { fetch_remote(repo_path, fetch_url).await })
    }

    fn fetch_tracking_branch(
        &self,
        repo_path: PathBuf,
        common_dir: PathBuf,
        url: String,
        branch: String,
    ) -> GitFuture<Result<Option<String>, GitError>> {
        Box::pin(async move { fetch_tracking_branch(repo_path, common_dir, url, branch).await })
    }

    fn get_ahead_behind(&self, repo_path: PathBuf) -> GitFuture<Result<(u32, u32), GitError>> {
        Box::pin(async move { get_ahead_behind(repo_path).await })
    }

    fn get_ref_ahead_behind(
        &self,
        repo_path: PathBuf,
        left_ref: String,
        right_ref: String,
    ) -> GitFuture<Result<(u32, u32), GitError>> {
        Box::pin(async move { get_ref_ahead_behind(repo_path, left_ref, right_ref).await })
    }

    fn has_merge_conflicts(
        &self,
        repo_path: PathBuf,
        source_branch: String,
        target_branch: String,
    ) -> GitFuture<Result<bool, GitError>> {
        Box::pin(async move { has_merge_conflicts(repo_path, source_branch, target_branch).await })
    }

    fn branch_tracking_statuses(
        &self,
        repo_path: PathBuf,
    ) -> GitFuture<Result<BranchTrackingMap, GitError>> {
        Box::pin(async move { branch_tracking_statuses(repo_path).await })
    }

    fn list_upstream_commit_titles(
        &self,
        repo_path: PathBuf,
    ) -> GitFuture<Result<Vec<String>, GitError>> {
        Box::pin(async move { list_upstream_commit_titles(repo_path).await })
    }

    fn list_local_commit_titles(
        &self,
        repo_path: PathBuf,
    ) -> GitFuture<Result<Vec<String>, GitError>> {
        Box::pin(async move { list_local_commit_titles(repo_path).await })
    }

    fn repo_url(&self, repo_path: PathBuf) -> GitFuture<Result<String, GitError>> {
        Box::pin(async move { repo_url(repo_path).await })
    }

    fn main_repo_root(&self, repo_path: PathBuf) -> GitFuture<Result<PathBuf, GitError>> {
        Box::pin(async move { main_repo_root(repo_path).await })
    }

    fn main_checkout_working_tree(
        &self,
        repo_path: PathBuf,
    ) -> GitFuture<Result<Option<PathBuf>, GitError>> {
        Box::pin(async move { main_checkout_working_tree(repo_path).await })
    }
}

#[cfg(test)]
#[path = "client_test.rs"]
mod tests;
