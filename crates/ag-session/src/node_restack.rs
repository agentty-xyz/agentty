//! When a node branch moves onto a new base. Pure, so every rule is a table
//! test: which branches to rebase after their base was amended, merged, or
//! conflicts with the trunk, and how a restack a crash interrupted ends.
//!
//! The host reads Git, the store, and the forge, and maps their answers to
//! these types: `ag-session` does not depend on `ag-git`. Every comparison of
//! commits is of whole strings, never a prefix.

use std::collections::{HashMap, HashSet};

use crate::{EnvId, GraphNode, TaskWorktreeId};

/// What the host knows about one node worktree when it plans restacks.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RestackFacts {
    /// What the worktree's branch is built on.
    pub base: RestackBase,
    /// The commit the branch is built on now: the commit the worktree's
    /// commits start from, and the old base of a rebase.
    pub base_commit: String,
    /// The worktree's own branch.
    pub branch: String,
    /// Whether the worktree's branch holds changes that are not committed.
    pub is_dirty: bool,
    /// Whether a node is running in the worktree.
    pub is_node_running: bool,
    /// Whether the store holds a restack of the worktree that has not ended;
    /// [`recover_restack`] ends it before anything else.
    pub is_restacking: bool,
    /// The commit the worktree's branch holds.
    pub local_head: String,
    /// Where the worktree's pull request merged, once it did.
    pub merged_into: Option<RestackMerge>,
    /// The commit last pushed for the worktree's pull request, if any.
    pub pushed_commit: Option<String>,
    /// The worktree itself.
    pub worktree: TaskWorktreeId,
}

/// What a node worktree's branch is built on.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum RestackBase {
    /// A branch of the repository, such as the session's base branch.
    Branch {
        /// The branch's name.
        branch: String,
        /// Whether the forge reports that the worktree's pull request
        /// conflicts with the branch.
        has_conflict: bool,
        /// The branch's tip as last fetched from the remote, or `None` while
        /// the branch is not on the remote.
        remote_tip: Option<String>,
    },
    /// The branch of another node worktree, whose facts come before this
    /// one's.
    Node(TaskWorktreeId),
    /// The branch of another node worktree whose pull request merged, which
    /// may be gone itself: only its merge matters.
    MergedNode {
        /// The node worktree whose pull request merged.
        below: TaskWorktreeId,
        /// Where it merged.
        merge: RestackMerge,
    },
}

/// The branch a node's pull request merged into.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RestackMerge {
    /// The branch's name.
    pub branch: String,
    /// The branch's tip as fetched from the remote after the merge, or
    /// `None` while the host has not fetched it.
    pub remote_tip: Option<String>,
}

/// Why a node branch moves onto a new base.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RestackCause {
    /// The node below pushed a new commit: the branch moves onto it.
    BaseAmended,
    /// The pull request below merged: the branch moves onto the tip of the
    /// branch it merged into.
    BaseMerged,
    /// The forge reports a conflict with the branch the worktree is built
    /// on: the branch moves onto that branch's remote tip.
    TrunkConflict,
}

/// One node branch to rebase.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RestackPlan {
    /// The node worktree the branch was built on, when that is another
    /// node's: the one whose pull request merged or pushed again.
    pub below: Option<TaskWorktreeId>,
    /// Why the branch moves.
    pub cause: RestackCause,
    /// The commit the branch is built on now, which the rebase leaves
    /// behind with everything below it.
    pub from_base: String,
    /// The commit the branch moves onto.
    pub onto_commit: String,
    /// The branch the worktree is built on after the move.
    pub onto_ref: String,
    /// The worktree whose branch moves.
    pub worktree: TaskWorktreeId,
}

/// Plans the restacks of `facts_bottom_up`, a session's node worktrees with
/// every worktree after the one its branch is built on.
///
/// A worktree moves only while it is settled: no node runs there, nothing
/// is uncommitted, no restack of it is stored, its pull request has not
/// merged, and its branch holds exactly the commit last pushed, so a commit
/// the user added locally is never rebased. Then:
///
/// - built on a node whose pull request merged, it moves onto the remote tip of
///   the branch that pull request merged into, once fetched, whether or not
///   that node's worktree is still listed;
/// - built on a node that pushed another commit than its base commit, it moves
///   onto that pushed commit;
/// - built on a branch of the repository, it moves onto the branch's remote tip
///   only while the forge reports a conflict with it: a branch that is only
///   behind stays where it is, and so does one whose base is not on the remote.
///
/// Restacks go bottom up: a worktree built on a node that moves in this plan
/// or has a stored restack waits for a later plan, which sees that node's new
/// pushed commit, and so does everything built on a waiting worktree. A
/// worktree built on a node listed after it, or not at all, does not move.
/// Nothing moves onto the commit it is already built on, and a worktree
/// listed again counts only once. The plans come in the order of
/// `facts_bottom_up`.
#[must_use]
pub fn plan_restacks(facts_bottom_up: &[RestackFacts]) -> Vec<RestackPlan> {
    let mut seen: HashMap<&TaskWorktreeId, &RestackFacts> = HashMap::new();
    let mut held: HashSet<&TaskWorktreeId> = HashSet::new();
    let mut plans = Vec::new();

    for facts in facts_bottom_up {
        if seen.contains_key(&facts.worktree) {
            continue;
        }
        let is_held_below = matches!(&facts.base, RestackBase::Node(below) if held.contains(below));
        if facts.is_restacking || is_held_below {
            held.insert(&facts.worktree);
        } else if let Some(plan) = plan_restack(facts, &seen) {
            held.insert(&facts.worktree);
            plans.push(plan);
        }
        seen.insert(&facts.worktree, facts);
    }

    plans
}

/// What the host knows about one node worktree whose stored restack has not
/// ended, read when it starts again.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RestackRecoveryFacts {
    /// The commit the branch held when the restack began.
    pub from_commit: String,
    /// Whether the branch's history reaches the restack's onto commit: the
    /// onto commit is the branch's head or one of its ancestors.
    pub head_reaches_onto: bool,
    /// Whether a rebase is stopped or under way in the worktree.
    pub is_rebase_in_progress: bool,
    /// The commit the branch holds now.
    pub local_head: String,
}

/// How a restack a crash interrupted ends.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RestackRecovery {
    /// The rebase completed: clear the stored restack and push the branch.
    Finish,
    /// The rebase did not complete: abort any rebase under way, which
    /// restores the old head, and restore the old base.
    Abandon,
    /// The branch holds neither the old head nor a rebase onto the new base,
    /// so the host leaves it alone and reports it.
    Stuck,
}

/// Decides how the restack that `facts` describes ends.
///
/// A rebase under way is abandoned, since nothing tells how far it got. With
/// none, a branch whose history reaches the onto commit finished, also when
/// it still holds the old head because that head already reached it; a
/// branch still on the old head never started; anything else is stuck.
#[must_use]
pub fn recover_restack(facts: &RestackRecoveryFacts) -> RestackRecovery {
    if facts.is_rebase_in_progress {
        return RestackRecovery::Abandon;
    }
    if facts.head_reaches_onto {
        return RestackRecovery::Finish;
    }
    if facts.local_head == facts.from_commit {
        return RestackRecovery::Abandon;
    }

    RestackRecovery::Stuck
}

/// What every key [`restack_conflict_key`] makes starts with.
pub const RESTACK_CONFLICT_KEY_PREFIX: &str = "restack-conflict:";

/// The key a node pull request's follow-up ledger keeps once a rebase onto
/// `onto_commit` stopped for conflicts, so the host does not try the same
/// move again; another onto commit is another try.
#[must_use]
pub fn restack_conflict_key(onto_commit: &str) -> String {
    format!("{RESTACK_CONFLICT_KEY_PREFIX}{onto_commit}")
}

/// What every key [`retargeted_key`] makes starts with.
pub const RETARGETED_KEY_PREFIX: &str = "retargeted:";

/// The key a node pull request's follow-up ledger keeps once its target
/// branch was read, and changed when it was not the branch the worktree
/// moved onto, with the commit that move left the worktree built on, so the
/// host does not read it again.
#[must_use]
pub fn retargeted_key(base_commit: &str) -> String {
    format!("{RETARGETED_KEY_PREFIX}{base_commit}")
}

/// What the chat and the node's record say once the rebase of node `node`
/// onto `onto_ref` stopped for conflicts in `files` files, and the branch
/// stayed where it was.
#[must_use]
pub fn restack_conflict_wording(node: &str, onto_ref: &str, files: usize) -> String {
    let files = if files == 1 {
        "1 file".to_string()
    } else {
        format!("{files} files")
    };

    format!(
        "Could not rebase node \"{node}\" onto {onto_ref}: it conflicts in {files}. Its pull \
         request is left as it is."
    )
}

/// What the chat and the node's record say about a restack of node `node`
/// onto `onto_ref` that [`recover_restack`] found stuck: the host leaves
/// the branch and its worktree alone until the branch is back on its old
/// commit or on the new base.
#[must_use]
pub fn restack_stuck_wording(node: &str, onto_ref: &str) -> String {
    format!(
        "Could not finish rebasing node \"{node}\" onto {onto_ref}: its branch holds neither its \
         old commit nor one on the new base. Its worktree is kept until the branch is back on one \
         of them."
    )
}

/// What every key [`restack_fix_key`] makes starts with.
pub const RESTACK_FIX_KEY_PREFIX: &str = "restack-fix:";

/// The key a node pull request's follow-up ledger keeps once a fixer node was
/// asked to resolve the conflicts of the rebase onto `onto_commit`, which
/// tells a stored restack a fixer works on from one a crash interrupted.
#[must_use]
pub fn restack_fix_key(onto_commit: &str) -> String {
    format!("{RESTACK_FIX_KEY_PREFIX}{onto_commit}")
}

/// Characters of the worktree identity a fixer node's identity keeps, as the
/// worktree's branch and directory names do.
const FIXER_WORKTREE_CHARS: usize = 8;

/// The identity `fix-<worktree8>-<generation>-<attempt>` of the fixer node
/// for attempt `attempt` of `generation` of the pull request of `worktree`,
/// where `worktree8` is the first characters of the worktree's identity.
#[must_use]
pub fn fixer_node_id(worktree: &TaskWorktreeId, generation: u32, attempt: u32) -> String {
    format!("{}{generation}-{attempt}", fixer_node_prefix(worktree))
}

/// Whether `node` is a fixer of `worktree`: a child working in the worktree
/// whose identity is one [`fixer_node_id`] builds for it.
#[must_use]
pub fn is_fixer_node(worktree: &TaskWorktreeId, node: &GraphNode) -> bool {
    node.parent_id.is_some()
        && node.env_id == EnvId::TaskWorktree(worktree.clone())
        && node.id.starts_with(&fixer_node_prefix(worktree))
}

/// What every fixer identity of `worktree` starts with.
fn fixer_node_prefix(worktree: &TaskWorktreeId) -> String {
    let worktree_prefix = worktree
        .worktree_id
        .chars()
        .take(FIXER_WORKTREE_CHARS)
        .collect::<String>();

    format!("fix-{worktree_prefix}-")
}

/// What the host knows about a stored restack whose conflicts a fixer node
/// resolves, which began when the branch was moved onto the new base with the
/// old changes applied uncommitted.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct RestackFixFacts {
    /// Whether the worktree holds uncommitted changes or a Git operation is
    /// under way.
    pub is_dirty: bool,
    /// Whether a file the branch changes since the new base has a line that
    /// starts with a conflict marker.
    pub has_conflict_markers: bool,
    /// Where the fixer node stands in the graph.
    pub fixer: RestackFixer,
    /// How the worktree's branch relates to the new base.
    pub head: RestackFixHead,
}

/// Where the fixer node of a stored restack stands.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RestackFixer {
    /// The fixer is not in the node's graph: it never was, or never will be,
    /// added.
    Missing,
    /// The fixer is in the graph and still has to run, or runs.
    Working,
    /// The fixer is no longer to run: it succeeded, failed, or was canceled.
    Settled,
}

/// How the branch of a stored restack relates to its new base.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RestackFixHead {
    /// The branch's history does not reach the new base.
    Away,
    /// The branch is at the new base: nothing was committed on it.
    AtBase,
    /// The branch holds commits on top of the new base.
    Ahead,
}

/// How a restack whose conflicts a fixer node resolves goes on.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RestackFixOutcome {
    /// The fixer still works, or its graph has not run it yet.
    Wait,
    /// The fixer left a commit on the new base with no conflict markers:
    /// clear the stored restack and push the branch.
    Finish,
    /// The fixer is gone or left nothing to publish: put the branch back on
    /// its old commit and restore the old base.
    Abandon,
}

/// Decides how the restack `facts` describes goes on.
///
/// Waiting holds only while a fixer in the graph has not settled. Once it
/// has, the restack finishes only for a clean worktree whose branch holds a
/// commit on the new base and no conflict markers in what it changed,
/// however the fixer ended; anything else, as a fixer that left nothing
/// committed, or one that left markers, abandons it.
#[must_use]
pub fn settle_restack_fix(facts: &RestackFixFacts) -> RestackFixOutcome {
    match facts.fixer {
        RestackFixer::Missing => return RestackFixOutcome::Abandon,
        RestackFixer::Working => return RestackFixOutcome::Wait,
        RestackFixer::Settled => {}
    }
    let is_resolved =
        !facts.is_dirty && facts.head == RestackFixHead::Ahead && !facts.has_conflict_markers;

    if is_resolved {
        RestackFixOutcome::Finish
    } else {
        RestackFixOutcome::Abandon
    }
}

/// What the chat says once the rebase of node `node` onto `onto_ref` stopped
/// for conflicts in `files` files, and the fixer node `fixer`, attempt
/// `attempt` of `attempts`, was asked to resolve them.
#[must_use]
pub fn restack_fix_started_wording(
    node: &str,
    onto_ref: &str,
    files: usize,
    fixer: &str,
    (attempt, attempts): (u32, u32),
) -> String {
    let files = if files == 1 {
        "1 file".to_string()
    } else {
        format!("{files} files")
    };

    format!(
        "Rebasing node \"{node}\" onto {onto_ref} conflicts in {files}: node \"{fixer}\" resolves \
         them (attempt {attempt} of {attempts})"
    )
}

/// What the chat says when the graph could not run the fixer node `fixer`
/// of node `node`, for `error`.
#[must_use]
pub fn restack_fix_stalled_wording(node: &str, fixer: &str, error: &str) -> String {
    format!(
        "Node \"{fixer}\" resolves the conflicts of node \"{node}\", but its graph could not run \
         it: {error}; resume the graph to run it"
    )
}

/// What the chat says once the fixer node resolved the conflicts of the
/// rebase of node `node` onto `onto_ref`.
#[must_use]
pub fn restack_fix_finished_wording(node: &str, onto_ref: &str) -> String {
    format!(
        "Resolved the conflicts of node \"{node}\" with {onto_ref}; its pull request is updated"
    )
}

/// What the chat and the node's record say once the fixer node did not
/// resolve the conflicts of the rebase of node `node` onto `onto_ref`, and
/// the branch went back to where it was.
#[must_use]
pub fn restack_fix_failed_wording(node: &str, onto_ref: &str) -> String {
    format!(
        "Could not rebase node \"{node}\" onto {onto_ref}: its conflicts were not resolved. Its \
         pull request is left as it is."
    )
}

/// The restack of `facts`, if it moves, given `seen`, the worktrees before
/// it. The caller has already held back a worktree with a stored restack or
/// built on a held one.
fn plan_restack(
    facts: &RestackFacts,
    seen: &HashMap<&TaskWorktreeId, &RestackFacts>,
) -> Option<RestackPlan> {
    let is_settled = !facts.is_node_running
        && !facts.is_dirty
        && facts.merged_into.is_none()
        && facts.pushed_commit.as_deref() == Some(facts.local_head.as_str());
    if !is_settled {
        return None;
    }

    let (below, cause, onto_commit, onto_ref) = match &facts.base {
        RestackBase::Branch {
            branch,
            has_conflict,
            remote_tip,
        } => {
            let remote_tip = remote_tip.as_ref().filter(|_| *has_conflict)?;

            (None, RestackCause::TrunkConflict, remote_tip, branch)
        }
        RestackBase::Node(below) => {
            let below_facts = seen.get(below)?;
            // A merged node's dependents move by [`RestackBase::MergedNode`].
            if below_facts.merged_into.is_some() {
                return None;
            }

            (
                Some(below),
                RestackCause::BaseAmended,
                below_facts.pushed_commit.as_ref()?,
                &below_facts.branch,
            )
        }
        RestackBase::MergedNode { below, merge } => (
            Some(below),
            RestackCause::BaseMerged,
            merge.remote_tip.as_ref()?,
            &merge.branch,
        ),
    };
    if *onto_commit == facts.base_commit {
        return None;
    }

    Some(RestackPlan {
        below: below.cloned(),
        cause,
        from_base: facts.base_commit.clone(),
        onto_commit: onto_commit.clone(),
        onto_ref: onto_ref.clone(),
        worktree: facts.worktree.clone(),
    })
}

#[cfg(test)]
#[path = "node_restack_test.rs"]
mod tests;
