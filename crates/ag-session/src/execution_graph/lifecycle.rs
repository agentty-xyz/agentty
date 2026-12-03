//! Execution graph control requests and read-only progress projections.

use std::num::NonZeroU64;

use ag_protocol::TurnPromptAttachment;
use serde::{Deserialize, Serialize};

use super::{GraphCompletionGate, GraphExecutionRef};

/// Revision-bound graph control; cancellation is terminal for this graph ID.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct GraphControlRequest {
    /// Owning graph identity.
    pub graph_id: String,
    /// Expected current immutable revision.
    pub revision: NonZeroU64,
}

/// Explicit restart of dispatch, never an implicit retry of an admitted node.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ResumeExecutionGraphRequest {
    /// Graph to resume. Provider-call limits were fixed at first launch;
    /// resume continues from the credit that remains after recorded spending.
    pub graph: GraphControlRequest,
}

/// A user-initiated, recorded increase of one launched budget's provider
/// calls. Launch limits stay fixed; each extension is a separate record, so
/// resuming never refills spent credit on its own.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ExtendGraphBudgetRequest {
    /// Idempotency identity: redelivering the same extension records it once.
    pub action_id: String,
    /// Provider calls to add, from one to `MAX_ADDITIONAL_CALLS`.
    pub additional_calls: usize,
    /// Named budget the graph's nodes share.
    pub budget_id: String,
    /// Graph whose budget grows, at its current revision.
    pub graph: GraphControlRequest,
}

impl ExtendGraphBudgetRequest {
    /// Largest increase one extension may record, which bounds a mistyped
    /// amount.
    pub const MAX_ADDITIONAL_CALLS: usize = 1000;
}

/// An append-only change to a launched graph. The new revision is the
/// expected current revision plus `nodes`; existing nodes, their executions,
/// and their pinned inputs never change.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ExpandExecutionGraphRequest {
    /// Graph to expand, at the revision the change was prepared against.
    pub graph: GraphControlRequest,
    /// Idempotency identity: redelivering the same expansion records it
    /// once, and reusing it for a different one is rejected.
    pub id: String,
    /// Nodes to append, in declaration order. They may depend on existing
    /// nodes and spend from the graph's existing provider-call budgets.
    pub nodes: Vec<super::GraphNode>,
}

/// Withdraws a node that never started, together with every unstarted node
/// that depends on it, since none of them could run any more. A parent takes
/// its children too, since they are one deliverable. A child takes only its
/// own dependents and leaves its parent, unless the parent depends on it: the
/// parent then goes as a dependent, and its other children with it. Like
/// cancellation, a withdrawal is recorded beside the
/// graph and changes no revision, so lineage and pinned inputs stay exact. A
/// withdrawn node is never dispatched and no longer keeps its graph from
/// completing.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct WithdrawGraphNodeRequest {
    /// Idempotency identity: redelivering the same withdrawal records it
    /// once, and reusing it for a different one is rejected.
    pub action_id: String,
    /// Who or what asked for the withdrawal, such as `user`; progress shows
    /// it on every node the withdrawal took.
    pub actor: String,
    /// Graph to withdraw from, at the revision the action was chosen from.
    pub graph: GraphControlRequest,
    /// Node to withdraw; it must have no execution.
    pub node_id: String,
}

/// Who withdrew a node, as its progress reports it.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct GraphNodeWithdrawal {
    /// Who or what asked for the withdrawal, such as `user`.
    pub actor: String,
    /// The node the withdrawal named: this node, or the parent or
    /// prerequisite it was withdrawn with.
    pub requested_node_id: String,
}

/// One node a withdrawal takes, as
/// [`super::ExecutionGraph::withdrawal_closure`] orders them.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct GraphWithdrawalStep {
    /// How the node joins, or `None` for the node the withdrawal names.
    pub link: Option<GraphWithdrawalLink>,
    /// The node taken.
    pub node_id: String,
}

/// The node through which another node joins a withdrawal.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct GraphWithdrawalLink {
    /// Whether the node goes as a child of `via`, rather than as a node that
    /// depends on it.
    pub is_child: bool,
    /// The node it goes with.
    pub via: String,
}

/// Cancels one running or queued node of a graph that keeps running. The
/// node's execution ends as canceled through its operation, as cancelling
/// the whole graph would end it; its dependents then wait on a failed
/// prerequisite, and an explicit retry may run it again.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct CancelGraphNodeRequest {
    /// Exact execution to cancel, the node's latest; a request chosen before
    /// a retry never cancels the retry.
    pub execution: GraphExecutionRef,
    /// Graph of the node, at the revision the action was chosen from.
    pub graph: GraphControlRequest,
    /// Node to cancel.
    pub node_id: String,
}

/// An explicit action against the exact latest execution of a node.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct ContinueGraphNodeRequest {
    /// New attempt/run UUID, also the idempotency identity of this action.
    pub action_id: String,
    /// Exact source execution, including its task and operation identities.
    pub execution: GraphExecutionRef,
    /// Owning graph.
    pub graph_id: String,
    /// Requested continuation.
    pub kind: GraphNodeContinuation,
    /// Node to continue.
    pub node_id: String,
    /// Expected graph revision.
    pub revision: NonZeroU64,
}

/// Provider retries stay inside an attempt; these actions create a new one.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub enum GraphNodeContinuation {
    /// Retry only a failed, canceled, or interrupted execution.
    Retry,
    /// Run only the host's follow-up steps, such as the commit, on the turn
    /// an [`GraphNodeStatus::Uncommitted`] node already saved, without
    /// running the turn again.
    RetryCommit,
    /// Answer the complete ordered question set from a settled task turn.
    Answer {
        /// Ordered answers paired with their exact question text.
        answers: Vec<GraphQuestionAnswer>,
    },
    /// Free-form user guidance for the same task conversation. It may retry
    /// failed or canceled work, answer clarification questions in prose,
    /// revise a validated output that has not been accepted, or follow up on
    /// settled work. Accepted outputs and nodes whose dependents have started
    /// are final.
    Reply {
        /// Images accompanying the guidance, delivered with later attempts.
        attachments: Vec<TurnPromptAttachment>,
        /// User-authored guidance.
        message: String,
    },
    /// An answer the session's orchestrator wrote for the node from the
    /// user's chat message, which the node reads as the orchestrator's,
    /// never as the user's. Like a reply, it continues a settled task
    /// conversation.
    OrchestratorReply {
        /// The orchestrator's answer.
        message: String,
    },
}

/// One answer to the exact question produced by the source execution.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct GraphQuestionAnswer {
    /// User-supplied response.
    pub answer: String,
    /// Exact question text, in its original position.
    pub question: String,
}

/// Read-only projection; operation/run records remain execution authorities.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ExecutionGraphProgress {
    /// Graph identity.
    pub graph_id: String,
    /// Declaration-order node progress, including all execution identities.
    pub nodes: Vec<GraphNodeProgress>,
    /// Current immutable revision.
    pub revision: NonZeroU64,
    /// Owning session.
    pub session_id: crate::SessionId,
    /// Aggregate execution state, independent of desired-outcome acceptance.
    pub status: ExecutionGraphStatus,
}

/// Graph completion means every node of the current revision that was not
/// withdrawn settled without clarification.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ExecutionGraphStatus {
    /// Dispatch is eligible or work is queued/running.
    Running,
    /// Prerequisites, acceptance, clarification, or resources prevent progress.
    Blocked,
    /// No live driver; an explicit resume is required.
    Paused,
    /// Every node the graph has now settled successfully without pending
    /// questions or was withdrawn. Completion is not final: an approved
    /// expansion appends nodes, and the graph leaves this status until they
    /// settle too.
    Completed,
    /// At least one node requires an explicit retry.
    Failed,
    /// Durable cancellation closed admission, including unstarted nodes.
    Cancelled,
}

/// One node's latest state plus immutable attempt/run history.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct GraphNodeProgress {
    /// Exact unsatisfied requirements for pending work, or the withdrawal
    /// that keeps a withdrawn node from ever dispatching.
    pub blocked: Vec<GraphBlockedReason>,
    /// Every admitted execution in order; retries append rather than replace.
    pub executions: Vec<GraphExecutionRef>,
    /// Last authoritative failure, if any.
    pub last_error: Option<String>,
    /// Node identity.
    pub node_id: String,
    /// Questions from the latest settled response only.
    pub questions: Vec<crate::QuestionItem>,
    /// Outputs produced by the latest execution, with their evidence state.
    pub results: Vec<super::GraphResult>,
    /// State projected from the latest operation/run and settled response.
    pub status: GraphNodeStatus,
}

/// Node state never overwrites authoritative operation/run status.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum GraphNodeStatus {
    /// Not admitted; inspect blocked reasons.
    Pending,
    /// Durable work is waiting for worker selection.
    Queued,
    /// Worker owns execution or ordered effects.
    Running,
    /// Settled task turn requires a complete clarification reply.
    AwaitingAnswers,
    /// Settled response has no pending questions.
    Succeeded,
    /// Failed execution or incomplete settlement requires explicit retry.
    Failed,
    /// The node's turn succeeded and is saved, but its follow-up steps, such
    /// as the commit, did not finish, so its work is done and uncommitted.
    /// Like a failed node it waits for an explicit retry, which runs only
    /// those steps ([`GraphNodeContinuation::RetryCommit`]); unlike one, it
    /// does not fail its graph.
    Uncommitted,
    /// This execution or its graph was canceled.
    Cancelled,
    /// Withdrawn before it started, so it never runs; its blocked reasons
    /// name who withdrew it.
    Withdrawn,
}

/// Stable reasons why a node cannot currently dispatch.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum GraphBlockedReason {
    /// A declared predecessor gate has not been satisfied.
    Dependency {
        /// Required gate.
        gate: GraphCompletionGate,
        /// Predecessor node.
        node_id: String,
    },
    /// Conflicting durable Env work is still settling.
    EnvironmentBusy,
    /// Host capacity or a live Env lease must become available.
    AwaitingDispatch,
    /// Named shared provider-call budget has no remaining credit.
    BudgetExhausted(String),
    /// Explicit resume is required after the driver stops or restarts.
    ResumeRequired,
    /// The node was withdrawn and never dispatches.
    Withdrawn(GraphNodeWithdrawal),
    /// A writer waits for a slot of the host's writer pool, which every
    /// session of the application shares.
    WriterCapacity {
        /// Pool size when the node last found it full.
        limit: usize,
        /// Writers holding a slot at that moment.
        running: usize,
    },
    /// A child waits for its standalone parent to create their task
    /// worktree.
    AwaitingParentWorktree,
    /// The node's task worktree is recorded for another node, or another
    /// worktree of the session shares its names; the message names both,
    /// and the node waits until that record goes.
    WorktreeConflict(String),
    /// A standalone node waits for its session to keep fewer task
    /// worktrees; only removing one frees a place.
    WorktreeLimit {
        /// Most task worktrees one session may keep.
        limit: usize,
        /// Task worktrees the session keeps, in any state.
        used: usize,
    },
    /// The node's Env waits for free disk space on its volume.
    DiskSpace {
        /// Bytes available when the node was last refused.
        free: u64,
        /// Bytes the host requires before it admits the node.
        needed: u64,
        /// Worktrees of the project being created or not measured yet that
        /// `needed` counts as large as the largest measured one.
        unmeasured: usize,
    },
}
