//! Unit tests for the `sync` commit, diff, hook, remote, and worktree
//! workflows, split by behavior.

#[path = "sync_test/support_test.rs"]
mod support;

#[path = "sync_test/commit_test.rs"]
mod commit;
#[path = "sync_test/diff_test.rs"]
mod diff;
#[path = "sync_test/embedded_test.rs"]
mod embedded;
#[path = "sync_test/hook_test.rs"]
mod hook;
#[path = "sync_test/remote_test.rs"]
mod remote;
#[path = "sync_test/session_push_test.rs"]
mod session_push;
#[path = "sync_test/worktree_test.rs"]
mod worktree;
