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
//! dictate the process list and GitHub's answers instead of reading the real
//! ones.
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
//! 4. Git does not answer for it as a worktree: it stays whole.
//! 5. A pull request of its branch merged from its `HEAD`, which is how a
//!    squash merge shows: it has landed, and goes with its branch at once. It
//!    stays while it holds an ignored file outside `target` and the entries
//!    [`Collection::restorable`] names, or while its `HEAD` lacks the changes
//!    of its last work or of a commit it moved away from, as in rule 8.
//! 6. Something in it changed within [`Collection::idle`]: it stays whole. The
//!    change is the newest of its `HEAD`, index, and `HEAD` log in Git's
//!    directory for it, and of the directories down to three levels into its
//!    `target/`.
//! 7. It is on a `research/` branch, or a `spike/` one from before research had
//!    its name, whose `HEAD` is on `origin/<branch>`, the remote branch of the
//!    same name, which keeps its work: it goes with its local branch, and the
//!    remote branch stays. It stays under the same conditions as in rule 5,
//!    with `origin/<branch>` in the place of the pull request's head: ignored
//!    files outside the restorable ones, or a last work or a commit it moved
//!    away from that `origin/<branch>` lacks. A research task with uncommitted
//!    or untracked files, one never pushed, or one ahead of its remote branch
//!    meets rule 8.
//! 8. It has uncommitted or untracked files, holds commits that are not on
//!    `origin/main`, holds an ignored file outside `target` and the entries
//!    [`Collection::restorable`] names, or its last work is not on
//!    `origin/main`: it stays. Its last work is the newest entry of the reflog
//!    of its branch, or of its detached `HEAD`, that is not a `reset`,
//!    `checkout`, or `branch` move, and `git cherry` finds whether
//!    `origin/main` holds its changes. Each such move must also leave only
//!    commits whose changes `origin/main` holds, so a commit reset away keeps
//!    its worktree, even when later work landed; one amended, squashed, or
//!    rebased before it landed does not.
//! 9. Its branch holds a commit of its own: it has landed, and goes with its
//!    branch. A commit of its own is a reflog entry of the branch that starts
//!    with `commit`, `cherry-pick`, `revert`, or `am`, or with `merge` or
//!    `pull` and does not end in `Fast-forward`.
//! 10. Otherwise it holds no work: it goes, with its branch when it is on one,
//!     once nothing in it changed for [`Collection::empty_idle`], and stays
//!     until then.
//!
//! A worktree that stays by rule 5, 7, 8, or 10 has the size of its `target/`
//! reported; with [`Collection::build_output`] that `target/` is removed,
//! unless Git does not ignore all of it.
//!
//! # GitHub
//!
//! For rule 5 the collector runs
//! `gh pr list --head <branch> --state all --json state,headRefOid` in each
//! worktree that is on a branch and has no uncommitted or untracked file.
//! With [`Collection::offline`] it never starts `gh`. A `gh` that is missing,
//! fails, or prints anything else is no error: the worktree meets the later
//! rules, and when it stays by rule 8 because it holds commits that are not
//! on `origin/main`, its reason says what GitHub answered.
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
mod pull_request;
mod running;
mod worktree;

pub use collection::{Collection, collect, collect_with};
pub use host::Host;

#[cfg(test)]
#[path = "support_test.rs"]
mod support;
