//! Stored graph evidence, result, history, chat-reply records, and the graph
//! node activity operation kind.

use ag_protocol::TurnPromptAttachment;
use ag_session::{
    GraphExecutionRef, GraphOutputReplyOutcome, GraphProposalReplyOutcome, GraphResult,
    GraphResultRef,
};
pub use ag_worker::GraphExecutionRecord;

/// Session operation kind that marks a session held `InProgress` by its
/// running graph nodes, for restart recovery.
///
/// The nodes' own executions already occupy the Env, so these operations
/// never block graph claims.
pub const GRAPH_NODE_ACTIVITY_OPERATION_KIND: &str = "graph_node_activity";

/// Session operation kind of an orchestrated session's chat turn, which
/// only reads the session worktree.
///
/// Graph claims treat it as a shared reader there: readers overlap it, and
/// only a writer in the session worktree waits for it.
pub const ORCHESTRATOR_TURN_OPERATION_KIND: &str = "orchestrator_turn";

/// Trusted host evidence for an exact result, supplied separately from output.
///
/// This boundary is for host adapters. Model output must never be converted
/// directly into validation or user-acceptance evidence.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct GraphEvidence {
    /// Validator identity or explicitly accepting initiator.
    pub actor: String,
    /// Validation performed or explicit acceptance action being recorded.
    pub reason: String,
}

/// Once-only evidence with an injected storage timestamp.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct StoredGraphEvidence {
    /// Original host attestation; conflicting redelivery is rejected.
    pub evidence: GraphEvidence,
    /// First successful write time, in Unix seconds.
    pub recorded_at: i64,
}

/// Consistent output snapshot; lifecycle still belongs to its execution.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct StoredGraphResult {
    /// Explicit acceptance of this validated version, when recorded.
    pub acceptance: Option<StoredGraphEvidence>,
    /// Exact immutable response body under the referenced protocol schema.
    pub body: String,
    /// Exact reference and state projected from the evidence ledger.
    pub result: GraphResult,
    /// Host validation after successful, question-free settlement.
    pub validation: Option<StoredGraphEvidence>,
}

/// Nodes one withdrawal took out of a graph.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct WithdrawnGraphNodes {
    /// Whether this call recorded the withdrawal; `false` for a redelivery.
    pub is_recorded: bool,
    /// The requested node first, then the unstarted dependents withdrawn with
    /// it in declaration order.
    pub node_ids: Vec<String>,
}

/// One node's prior conversation and current continuation, kept separate.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct GraphNodeHistory {
    /// Images from free-form replies up to the current execution, in order.
    pub attachments: Vec<TurnPromptAttachment>,
    /// Explicit retry, clarification, or reply addressed to this execution.
    /// Deliver as current task input, not as historical replay.
    pub continuation_prompt: Option<String>,
    /// Whether this execution only commits the work an earlier one saved,
    /// without running its turn again.
    pub retries_commit: bool,
    /// Replayed explicit replies and settled responses, as text data.
    pub text: String,
}

/// The session message a graph node's task turn asked its questions in.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct GraphQuestionMessage {
    /// When the message was written, in Unix seconds.
    pub created_at: i64,
    /// Message identity; a later message has a larger one.
    pub id: i64,
}

/// One chat reply to an exact proposal version and its first decision.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct GraphProposalReplyRecord {
    /// Caller delivery identity.
    pub id: String,
    /// Whether the decided action was attempted, or the reply was abandoned.
    pub is_settled: bool,
    /// User-authored reply text.
    pub message: String,
    /// Decision recorded for this reply, absent until decided.
    pub outcome: Option<GraphProposalReplyOutcome>,
    /// Owning proposal.
    pub proposal_id: String,
    /// Session that owns the proposal.
    pub session_id: String,
    /// Exact proposal version the reply answered.
    pub version: u32,
}

/// One chat reply to an exact output version awaiting acceptance and its
/// first decision.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct GraphOutputReplyRecord {
    /// Images sent with the reply, delivered with revision guidance.
    pub attachments: Vec<TurnPromptAttachment>,
    /// Producer execution that revision guidance targets.
    pub execution: GraphExecutionRef,
    /// Caller delivery identity, a UUID that is also the action identity of
    /// the reply's revision guidance.
    pub id: String,
    /// User-authored reply text.
    pub message: String,
    /// Decision recorded for this reply, absent until decided.
    pub outcome: Option<GraphOutputReplyOutcome>,
    /// Exact output version the reply answered.
    pub reference: GraphResultRef,
}
