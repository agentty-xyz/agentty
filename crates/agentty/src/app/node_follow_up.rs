//! Follow-up planning for the checks of a node's pull request: which action
//! the host takes next, what it remembers about it, and the fixer node that
//! carries out a fix.
//!
//! The planner is pure. It reads the forge's facts about the pull request,
//! what the host did about the node's current generation so far, and what the
//! host knows about its own side, and it names at most one action together
//! with the ledger that remembers it. The caller stores the ledger only once
//! the action has started, so an action that cannot start is planned again.
//! Checks follow the same once-per-head rules as a watched review request, so
//! the planner reuses [`ReviewFollowUp::plan`] with the review threads
//! cleared: a node's pull request has no reviewer to answer.

use ag_forge::{ReviewCheckFailure, ReviewRequestAttention};
use ag_protocol::{ProtocolRequestProfile, TurnPrompt};
use ag_session::{
    AgentDefinition, EnvId, ExecutionGraphStatus, GraphCompletionGate, GraphContext,
    GraphDependency, GraphExecutionProfile, GraphNode, GraphPostProcessing, GraphWorkspaceAccess,
    MAX_UNSETTLED_SESSION_NODES, RESTACK_CONFLICT_KEY_PREFIX, TaskWorktreeId,
};
use ag_store::{NODE_FOLLOW_UP_KEY_MAX_CHARS, NODE_FOLLOW_UP_KEYS_MAX, NodeFollowUpLedger};

use crate::app::review_follow_up::{
    ReviewFollowUp, checks_key, checks_left_key, conflict_key, record_rerun_progress, rerun_key,
    retain_current_keys,
};

/// Most fixer nodes started for one generation of a node's pull request;
/// checks that still fail after them are not fixed again.
pub(crate) const MAX_FIX_ATTEMPTS: u32 = 3;

/// Characters of the worktree identity a fixer node's identity keeps, as
/// the worktree's branch and directory names do.
const FIXER_WORKTREE_CHARS: usize = 8;

/// One action the host takes about the checks or conflicts of a node's pull
/// request.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum NodeFollowUp {
    /// Asks the user, once for the head commit, to resume the node's paused
    /// graph so a fixer can be added. The failed checks stay unhandled, so
    /// the fix starts once the graph runs again.
    AwaitResume {
        /// Checks that failed for `head_commit`.
        failed_checks: Vec<ReviewCheckFailure>,
        /// Commit the checks ran against.
        head_commit: String,
    },
    /// Adds a fixer node that fixes the failed checks.
    Fix {
        /// Checks that failed for `head_commit`.
        failed_checks: Vec<ReviewCheckFailure>,
        /// Commit the checks ran against.
        head_commit: String,
    },
    /// Reports that no fixer can be added for failing checks, once for the
    /// head commit. The checks are handled afterwards as when a fix left
    /// them failing: rerun once, then left to the user.
    FixersExhausted {
        /// Checks that failed for `head_commit`.
        failed_checks: Vec<ReviewCheckFailure>,
        /// Commit the checks ran against.
        head_commit: String,
        /// Why no fixer can be added.
        reason: FixersExhaustedReason,
    },
    /// Reports checks that still fail after every automatic attempt, so the
    /// user knows the host stopped acting on them.
    Leave {
        /// Checks that still fail for `head_commit`.
        failed_checks: Vec<ReviewCheckFailure>,
        /// Commit the checks ran against.
        head_commit: String,
    },
    /// Reports that the forge shows the pull request conflicting with its
    /// base. The planner does not know whether a restack is about to resolve
    /// it, so the caller decides whether to say so.
    ReportConflict {
        /// Conflicting source-branch head commit.
        head_commit: String,
    },
    /// Asks the forge to rerun checks that still fail after a fix left the
    /// head commit unchanged, such as flaky or unrelated failures.
    Rerun {
        /// Failed checks the forge can rerun.
        failed_checks: Vec<ReviewCheckFailure>,
        /// Commit the checks ran against.
        head_commit: String,
    },
}

/// Why [`NodeFollowUp::FixersExhausted`] adds no fixer.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum FixersExhaustedReason {
    /// [`MAX_FIX_ATTEMPTS`] fixers already ran for this generation.
    AttemptsUsed,
    /// The node's graph was canceled, so it takes no more nodes.
    GraphCanceled,
    /// The session's graphs already hold [`MAX_UNSETTLED_SESSION_NODES`]
    /// nodes still to run or settle.
    SessionPoolFull,
    /// The node's worktree no longer exists, so nothing can be fixed in it.
    WorktreeGone,
}

/// Why a fix waits rather than starts or is given up.
pub(crate) enum FixerHold {
    /// No fixer can be added; the attempt is spent.
    Exhausted(FixersExhaustedReason),
    /// The graph is paused; the fix starts once it is resumed.
    Paused,
}

/// What the host knows about its own side of a node's pull request.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct NodeFollowUpFacts<'a> {
    /// Whether the node's own branch and its base branch are both on the
    /// remote. While one is missing the forge's conflict report describes a
    /// branch that is gone or not yet pushed, so it is ignored.
    pub branches_present: bool,
    /// Whether a fixer node of this owner has not settled yet. Its commit is
    /// still to come, so the checks it works on are neither rerun nor left
    /// to the user.
    pub fixer_unsettled: bool,
    /// Status of the node's graph.
    pub graph_status: ExecutionGraphStatus,
    /// Head commit of the node's worktree branch.
    pub local_head: &'a str,
    /// Head commit the host last pushed for the node.
    pub pushed_head: &'a str,
    /// Nodes of the session's graphs still to run or settle.
    pub unsettled_nodes: usize,
    /// Whether the node's worktree still exists.
    pub worktree_exists: bool,
}

impl NodeFollowUpFacts<'_> {
    /// Returns why a fixer cannot be added now, if it cannot, for a ledger
    /// that counts `fix_attempt_count` fixers so far.
    pub(crate) fn fixer_hold(&self, fix_attempt_count: u32) -> Option<FixerHold> {
        let reason = if fix_attempt_count >= MAX_FIX_ATTEMPTS {
            FixersExhaustedReason::AttemptsUsed
        } else if !self.worktree_exists {
            FixersExhaustedReason::WorktreeGone
        } else if self.graph_status == ExecutionGraphStatus::Cancelled {
            FixersExhaustedReason::GraphCanceled
        } else if self.graph_status == ExecutionGraphStatus::Paused {
            return Some(FixerHold::Paused);
        } else if self.unsettled_nodes >= MAX_UNSETTLED_SESSION_NODES {
            FixersExhaustedReason::SessionPoolFull
        } else {
            return None;
        };

        Some(FixerHold::Exhausted(reason))
    }

    /// Whether the local branch, the pushed commit, and the forge's head
    /// commit are one commit, so the forge's report describes the work the
    /// host holds.
    fn heads_agree(&self, forge_head: &str) -> bool {
        !forge_head.is_empty() && self.local_head == forge_head && self.pushed_head == forge_head
    }
}

/// The action chosen for a node's pull request, if any, and the ledger the
/// host stores once it has started it.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct NodeFollowUpPlan {
    /// The action to take now; `None` while there is nothing to do or the
    /// forge's report cannot be acted on yet.
    pub action: Option<NodeFollowUp>,
    /// What the host remembers after `action` started. Without an action it
    /// differs from the ledger read only by keys dropped for commits that
    /// were replaced and by the progress of a rerun, which the host stores
    /// whenever it changed.
    pub ledger: NodeFollowUpLedger,
}

/// Selects the next action for the pull request of a node whose forge facts
/// are `attention` and whose follow-ups so far are in `ledger`.
///
/// Nothing happens, and the ledger stays as it was, unless the node's
/// worktree branch, its pushed commit, and the forge's head commit are one
/// commit: a report of another commit is stale or ahead of the host.
/// Otherwise conflicts, checks, and reruns follow [`ReviewFollowUp::plan`]:
/// each result is attempted once per head commit.
///
/// - A conflict is reported once per head commit, and is ignored while the
///   node's branch or its base is missing from the remote, so it does not hold
///   the checks back.
/// - Finished failing checks start a fix while fewer than [`MAX_FIX_ATTEMPTS`]
///   fixers ran, the worktree exists, and the graph can take another node.
///   While the graph is paused, [`NodeFollowUp::AwaitResume`] asks once to
///   resume it and the checks wait for the fix. Otherwise
///   [`NodeFollowUp::FixersExhausted`] says once that no fixer can be added and
///   the checks go on to a rerun and then to the user.
/// - Checks still failing at a head a fix left unchanged are rerun once if the
///   forge can, and then left to the user, but not while a fixer of the node
///   has not settled.
///
/// A ledger or action whose keys the store would refuse, such as those of a
/// head commit of unusual length, is never returned: nothing happens.
///
/// Callers do not plan while rerun requests are being sent, because the
/// report applied then may predate the rerun.
pub(crate) fn plan_node_follow_up(
    attention: &ReviewRequestAttention,
    ledger: &NodeFollowUpLedger,
    facts: &NodeFollowUpFacts<'_>,
) -> NodeFollowUpPlan {
    if !facts.heads_agree(&attention.head_commit) {
        return NodeFollowUpPlan {
            action: None,
            ledger: ledger.clone(),
        };
    }

    let checks_only = ReviewRequestAttention {
        has_merge_conflict: attention.has_merge_conflict && facts.branches_present,
        review_threads: Vec::new(),
        ..attention.clone()
    };
    let mut next = NodeFollowUpLedger {
        fix_attempt_count: ledger.fix_attempt_count,
        handled_keys: retain_current_node_keys(&ledger.handled_keys, &checks_only),
    };
    record_rerun_progress(&mut next.handled_keys, &checks_only);
    let action = ReviewFollowUp::plan(&checks_only, &next.handled_keys)
        .filter(|follow_up| !(facts.fixer_unsettled && follow_up.follows_up_attempted_checks()))
        .and_then(|follow_up| start_follow_up(follow_up, facts, &mut next));
    if !fits_ledger(&next) {
        return NodeFollowUpPlan {
            action: None,
            ledger: ledger.clone(),
        };
    }

    NodeFollowUpPlan {
        action,
        ledger: next,
    }
}

/// Turns the planned review follow-up into a node action and records it in
/// `next`; `None` while a paused graph was already asked to resume.
fn start_follow_up(
    follow_up: ReviewFollowUp,
    facts: &NodeFollowUpFacts<'_>,
    next: &mut NodeFollowUpLedger,
) -> Option<NodeFollowUp> {
    match follow_up {
        ReviewFollowUp::ResolveConflicts { head_commit } => {
            next.handled_keys.push(conflict_key(&head_commit));

            Some(NodeFollowUp::ReportConflict { head_commit })
        }
        // The review threads are cleared, so only the checks remain.
        ReviewFollowUp::AddressReview {
            failed_checks,
            head_commit,
            ..
        }
        | ReviewFollowUp::FixChecks {
            failed_checks,
            head_commit,
        } => {
            match facts.fixer_hold(next.fix_attempt_count) {
                Some(FixerHold::Paused) => {
                    let key = resume_key(&head_commit);
                    if next.handled_keys.contains(&key) {
                        return None;
                    }
                    next.handled_keys.push(key);

                    return Some(NodeFollowUp::AwaitResume {
                        failed_checks,
                        head_commit,
                    });
                }
                Some(FixerHold::Exhausted(reason)) => {
                    next.handled_keys.push(checks_key(&head_commit));

                    return Some(NodeFollowUp::FixersExhausted {
                        failed_checks,
                        head_commit,
                        reason,
                    });
                }
                None => {}
            }
            next.handled_keys.push(checks_key(&head_commit));
            next.fix_attempt_count = next.fix_attempt_count.saturating_add(1);

            Some(NodeFollowUp::Fix {
                failed_checks,
                head_commit,
            })
        }
        ReviewFollowUp::RerunChecks {
            failed_checks,
            head_commit,
        } => {
            next.handled_keys.push(rerun_key(&head_commit));

            Some(NodeFollowUp::Rerun {
                failed_checks,
                head_commit,
            })
        }
        ReviewFollowUp::LeaveChecks {
            failed_checks,
            head_commit,
        } => {
            next.handled_keys.push(checks_left_key(&head_commit));

            Some(NodeFollowUp::Leave {
                failed_checks,
                head_commit,
            })
        }
    }
}

/// Key of the one request to resume a paused graph so the failed checks at
/// `head_commit` can be fixed.
pub(crate) fn resume_key(head_commit: &str) -> String {
    format!("fix-resume:{head_commit}")
}

/// Returns the keys of `handled_keys` that still describe `attention`, and
/// the restack's conflict key, which the restack owns and replaces itself.
fn retain_current_node_keys(
    handled_keys: &[String],
    attention: &ReviewRequestAttention,
) -> Vec<String> {
    let current = retain_current_keys(handled_keys, attention);
    let resume = resume_key(&attention.head_commit);

    handled_keys
        .iter()
        .filter(|key| {
            key.starts_with(RESTACK_CONFLICT_KEY_PREFIX) || current.contains(key) || **key == resume
        })
        .cloned()
        .collect()
}

/// Whether `ledger` is one the store accepts: at most
/// [`NODE_FOLLOW_UP_KEYS_MAX`] keys of at most
/// [`NODE_FOLLOW_UP_KEY_MAX_CHARS`] characters, which a forge-reported head
/// commit of an unusual length could break.
fn fits_ledger(ledger: &NodeFollowUpLedger) -> bool {
    ledger.handled_keys.len() <= NODE_FOLLOW_UP_KEYS_MAX
        && ledger
            .handled_keys
            .iter()
            .all(|key| key.chars().count() <= NODE_FOLLOW_UP_KEY_MAX_CHARS)
}

/// What a fixer node needs beyond its owner.
#[derive(Clone, Copy, Debug)]
pub(crate) struct FixerNodeSpec<'a> {
    /// Number of this fixer among the generation's fixers, from 1 to
    /// [`MAX_FIX_ATTEMPTS`]: the ledger's count after the fix started.
    pub attempt: u32,
    /// Agent definition the fixer runs with, a writer's.
    pub definition: &'a AgentDefinition,
    /// Generation of the node's pull request record the checks belong to,
    /// from 1.
    pub generation: u32,
    /// The nodes the graph holds now, so a fixer already added for this
    /// attempt, as after a crash between adding it and storing the ledger,
    /// or another node using its identity, is found.
    pub graph_nodes: &'a [GraphNode],
    /// Desired outcome of the fixer.
    pub objective: &'a str,
    /// Top-level node whose worktree and pull request the fixer works on.
    pub owner: &'a GraphNode,
    /// The fixer's first request, naming the failed checks.
    pub request: &'a TurnPrompt,
}

/// Why [`fixer_node`] builds no node.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum FixerNodeError {
    /// The graph already holds this owner's fixer for the attempt, which the
    /// host must treat as started rather than add again.
    AlreadyAdded,
    /// The attempt is zero or above [`MAX_FIX_ATTEMPTS`].
    AttemptOutOfBounds,
    /// The definition is read-only, so its fixer could not change anything.
    DefinitionReadOnly,
    /// The generation is zero.
    GenerationOutOfBounds,
    /// A node of another owner already has the identity, which happens when
    /// two worktree identities start with the same characters.
    IdentityTaken,
    /// The owner is itself a child, and a child's children are not allowed.
    OwnerIsChild,
    /// The owner does not work in a task worktree.
    OwnerWithoutWorktree,
}

impl std::fmt::Display for FixerNodeError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(match self {
            Self::AlreadyAdded => "the fixer is already in the graph",
            Self::AttemptOutOfBounds | Self::GenerationOutOfBounds => {
                "the fixer's attempt is out of bounds"
            }
            Self::DefinitionReadOnly => "the node's agent cannot change files",
            Self::IdentityTaken => "another node already has the fixer's identity",
            Self::OwnerIsChild | Self::OwnerWithoutWorktree => "the node owns no worktree",
        })
    }
}

/// Builds the child node `fix-<worktree8>-<generation>-<attempt>` of
/// `spec.owner`, where `worktree8` is the first characters of its worktree's
/// identity.
///
/// The fixer works in its owner's worktree and waits for nothing but its
/// owner, so it runs as soon as the owner's turn has settled and the host
/// has the failed checks to give it. It shares the owner's call budget, owns
/// its conversation, and is the only writer the owner's worktree gets next.
///
/// # Errors
/// Refuses an attempt or generation outside its bounds, a read-only
/// definition, an owner that is a child or has no task worktree, and an
/// identity the graph already holds, whether its fixer for this attempt or
/// another owner's node.
pub(crate) fn fixer_node(spec: &FixerNodeSpec<'_>) -> Result<GraphNode, FixerNodeError> {
    if !(1..=MAX_FIX_ATTEMPTS).contains(&spec.attempt) {
        return Err(FixerNodeError::AttemptOutOfBounds);
    }
    if spec.generation == 0 {
        return Err(FixerNodeError::GenerationOutOfBounds);
    }
    if spec.definition.read_only {
        return Err(FixerNodeError::DefinitionReadOnly);
    }
    if spec.owner.parent_id.is_some() {
        return Err(FixerNodeError::OwnerIsChild);
    }
    let EnvId::TaskWorktree(worktree) = &spec.owner.env_id else {
        return Err(FixerNodeError::OwnerWithoutWorktree);
    };
    let id = fixer_node_id(worktree, spec.generation, spec.attempt);
    if let Some(taken) = spec.graph_nodes.iter().find(|node| node.id == id) {
        return Err(
            if taken.parent_id.as_deref() == Some(spec.owner.id.as_str()) {
                FixerNodeError::AlreadyAdded
            } else {
                FixerNodeError::IdentityTaken
            },
        );
    }

    Ok(GraphNode {
        agent: spec.owner.agent,
        definition: spec.definition.clone(),
        dependencies: vec![GraphDependency {
            gate: GraphCompletionGate::ExecutionSucceeded,
            node_id: spec.owner.id.clone(),
        }],
        env_id: spec.owner.env_id.clone(),
        execution: GraphExecutionProfile {
            context: GraphContext::TaskConversation {
                task_id: id.clone(),
            },
            post_processing: GraphPostProcessing::SessionWorkflow,
            response_profile: ProtocolRequestProfile::SessionTurn,
            shared_budget_id: spec.owner.execution.shared_budget_id.clone(),
            workspace_access: GraphWorkspaceAccess::ExclusiveWrite,
        },
        id,
        inputs: Vec::new(),
        objective: spec.objective.to_string(),
        outputs: Vec::new(),
        parent_id: Some(spec.owner.id.clone()),
        request: spec.request.clone(),
    })
}

/// The identity `fix-<worktree8>-<generation>-<attempt>` of the fixer
/// [`fixer_node`] builds for attempt `attempt` of `generation` of the pull
/// request of `worktree`.
pub(crate) fn fixer_node_id(worktree: &TaskWorktreeId, generation: u32, attempt: u32) -> String {
    let worktree_prefix = worktree
        .worktree_id
        .chars()
        .take(FIXER_WORKTREE_CHARS)
        .collect::<String>();

    format!("fix-{worktree_prefix}-{generation}-{attempt}")
}

#[cfg(test)]
#[path = "node_follow_up_test.rs"]
mod tests;
