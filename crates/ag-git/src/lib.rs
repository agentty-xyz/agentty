//! Reusable git, worktree, sync, rebase, and squash-merge orchestration.

/// Client boundary and production adapter implementations.
mod client;
/// Pure inspection of captured unified diffs.
mod diff;
/// Typed error types for git infrastructure operations.
mod error;
/// Verified reads of a range of commits.
mod history;
/// Commit hooks run outside the host Git process.
mod hook;
/// The configuration host Git reads, listed to switch off its hooks.
mod host_config;
/// Squash-merge workflows.
mod merge;
/// Network commands with the repository's configuration ignored.
mod network;
/// Pushes of one exact commit under an explicit lease.
mod publish;
/// Rebase and conflict workflows.
mod rebase;
/// The remote addresses a session reaches, as the host records them.
mod remote;
/// Repository-level helpers and metadata operations.
mod repo;
/// Rewording the messages of a branch's own commits.
mod reword;
/// Sleep boundary for retry behavior.
mod sleeper;
/// Commit, diff, and remote synchronization workflows.
mod sync;
/// Worktree and branch-detection workflows.
mod worktree;

/// Crate-wide hook runner for tests that commit.
#[cfg(test)]
#[path = "hook_support_test.rs"]
mod hook_support;

/// Crate-wide span capture for telemetry tests.
#[cfg(test)]
#[path = "telemetry_support_test.rs"]
mod telemetry_support;

#[cfg(any(test, feature = "test-utils"))]
pub use client::MockGitClient;
pub use client::{GitClient, GitFuture, RealGitClient};
pub use diff::{DiffFile, hunk_starts};
/// Re-exported typed error for git infrastructure operations.
pub use error::GitError;
pub use history::{
    CommitIdentity, CommitMessage, CommitRange, CommitReach, MAX_COMMIT_BYTES, MAX_RANGE_COMMITS,
    MAX_REACH_COMMITS, RangeCommit,
};
pub(crate) use history::{commit_reaches, read_commit_range};
#[cfg(any(test, feature = "test-utils"))]
pub use hook::MockCommitHookRunner;
pub use hook::{CommitHookRunner, HookOutput, PRE_COMMIT_HOOK_COMMAND, PRE_COMMIT_HOOK_LABEL};
pub use merge::SquashMergeOutcome;
pub(crate) use merge::{has_merge_conflicts, squash_merge, squash_merge_diff};
pub use network::ObjectStoreRefusal;
pub use publish::{CommitPushOutcome, REMOTE_LINES_MAX_CHARS, RemoteRefusal};
pub(crate) use publish::{
    fetch_branch_tip, is_ancestor, is_shallow_repository, push_commit_with_lease,
    remote_branch_head, remote_refusal, tracks_lfs_files,
};
pub use rebase::{InProgressGitOperation, RebaseStepResult};
pub(crate) use rebase::{
    abort_rebase, apply_commit_uncommitted, has_unmerged_paths, in_progress_operation,
    is_rebase_in_progress, list_conflict_marker_files, list_conflicted_files,
    list_staged_conflict_marker_files, rebase, rebase_continue, rebase_onto_start, rebase_start,
    reset_to_commit,
};
pub(crate) use remote::origin_addresses;
pub use remote::{RemoteAddresses, SESSION_REMOTE};
pub use repo::normalize_repo_url;
pub(crate) use repo::{main_checkout_working_tree, main_repo_root, remote_url, repo_url};
pub use reword::RewordOutcome;
pub(crate) use reword::reword_commits;
pub(crate) use sleeper::{Sleeper, ThreadSleeper};
pub use sync::{
    BranchPushOutcome, BranchTrackingMap, BranchTrackingStatus, DiffStats, PullRebaseResult,
    SessionBranchPush, SessionPushExpectation, SingleCommitMessageStrategy, WorktreeFileContent,
};
pub(crate) use sync::{
    branch_tracking_statuses, check_pre_commit_hook_ready, commit_all,
    commit_all_preserving_single_commit, commit_messages_since, current_upstream_reference,
    delete_branch, delete_branch_at, diff, diff_changed_files, diff_stats, fetch_remote,
    fetch_tracking_branch, get_ahead_behind, get_ref_ahead_behind, has_commits_since,
    head_commit_message, head_hash, head_short_hash, is_worktree_clean, list_local_commit_titles,
    list_upstream_commit_titles, merge_base, pull_rebase, push_current_branch, push_session_branch,
    ref_hash, remote_branch_exists, run_pre_commit_hook, stage_all, tracked_worktree_status,
    worktree_status,
};
pub use worktree::{IgnoredClean, WorktreeLock};
pub(crate) use worktree::{
    branch_checked_out_elsewhere, clean_ignored, create_worktree, detect_git_info,
    find_git_repo_root, prune_worktrees, remove_worktree, tracked_rule_ignored_directories,
    unlock_worktree, worktree_lock,
};
