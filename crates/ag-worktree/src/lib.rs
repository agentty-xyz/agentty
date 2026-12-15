//! The worktree collector: removes the agent worktrees under
//! `.claude/worktrees/` whose work has landed, and reports the rest.
//!
//! It applies the collection rules of the `manage-worktrees` skill of
//! Agentty's standards. Agentty's own `xtask worktree-gc` and any workspace
//! that imports the standards run the same code. A workspace calls
//! [`collect`] from its own tooling, such as a maintenance binary, with this
//! crate as a git dependency of the Agentty repository. The lockfile pins
//! the commit, so move it together with the standards the workspace imports:
//!
//! ```toml
//! [dependencies]
//! ag-worktree = { git = "https://github.com/agentty-xyz/agentty" }
//! ```
//!
//! ```no_run
//! let mut collection = ag_worktree::Collection::new(".");
//! collection.dry_run = true;
//! match ag_worktree::collect(&collection) {
//!     Ok(report) => println!("{report}"),
//!     Err(error) => eprintln!("{error}"),
//! }
//! ```
//!
//! A caller's tests pass [`collect_with`] a [`Host`] of their own, so they
//! dictate the process list instead of reading the real one.
//!
//! # Scope
//!
//! A collection covers the worktrees Git has on record directly under
//! `.claude/worktrees/` of the main checkout, but for the one it runs in. It
//! never touches the main checkout or a worktree anywhere else, needs
//! `origin/main`, and never fetches. It reads the running processes once,
//! with `ps` and `lsof`, before it looks at a worktree; when either fails,
//! nothing is removed.
//!
//! # Order
//!
//! For each worktree the first rule that matches decides:
//!
//! 1. Its lock names no process as `pid <n>`, or names a running one that is
//!    neither the collector nor one of its ancestors: it stays whole.
//! 2. Its directory is gone: its record is dropped and its branch stays.
//! 3. A running process works in it or names it in its command: it stays whole.
//! 4. Git does not answer for it as a worktree, or something in it changed
//!    within [`Collection::idle`]: it stays whole. The change is the newest of
//!    its `HEAD`, index, and `HEAD` log in Git's directory for it, and of the
//!    directories down to three levels into its `target/`.
//! 5. It has uncommitted or untracked files, holds commits that are not on
//!    `origin/main`, holds an ignored file outside `target` and the entries
//!    [`Collection::restorable`] names, or its last work is not on
//!    `origin/main`: it stays. Its last work is the newest entry of the reflog
//!    of its branch, or of its detached `HEAD`, that is not a `reset`,
//!    `checkout`, or `branch` move, and `git cherry` finds whether
//!    `origin/main` holds its changes. Each such move must also leave only
//!    commits whose changes `origin/main` holds, so a commit reset away keeps
//!    its worktree, even when later work landed; one amended, squashed, or
//!    rebased before it landed does not.
//! 6. Its branch holds a commit of its own: it has landed, and goes with its
//!    branch. A commit of its own is a reflog entry of the branch that starts
//!    with `commit`, `cherry-pick`, `revert`, or `am`, or with `merge` or
//!    `pull` and does not end in `Fast-forward`.
//! 7. Otherwise it holds no work: it goes, with its branch when it is on one,
//!    once nothing in it changed for [`Collection::empty_idle`], and stays
//!    until then.
//!
//! A worktree that stays by rule 5 or 7 has the size of its `target/`
//! reported; with [`Collection::build_output`] that `target/` is removed,
//! unless Git does not ignore all of it.
//!
//! # Removal
//!
//! A worktree goes through `git worktree remove` without `--force`, then
//! `git branch -D`, which never names `main`. A lock that rule 1 passed, one
//! of a process that exited or of the collector's own harness, is released
//! first. When Git refuses the removal, the lock is restored and the
//! worktree is reported as kept. The collector never runs
//! `git worktree prune` or `--force`, and deletes nothing itself but a
//! `target/`. Every other entry of `.claude/worktrees/` is reported with its
//! size and left in place.

mod collection;
mod disk;
mod host;
mod running;
mod worktree;

pub use collection::{Collection, collect, collect_with};
pub use host::Host;

#[cfg(test)]
#[path = "support_test.rs"]
mod support;
