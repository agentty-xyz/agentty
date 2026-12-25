//! Compact summary a frontend shows beside a session's chat about its graph
//! proposal and the graph it launched. Hosts fill every label with the wording
//! their own views use, so frontends show it without restating it.

use super::ExecutionGraphStatus;

/// What a frontend shows beside a session's chat about its latest graph
/// proposal and, once approved, the graph that proposal launched.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SessionGraphSummary {
    /// Nodes whose validated output a dependent waits for the user to
    /// accept, in declaration order.
    pub awaiting_approval: Vec<SessionGraphApproval>,
    /// Nodes of the launched graph that succeeded.
    pub done: usize,
    /// Line describing `phase`, or the launched graph's status, as the host
    /// shows it.
    pub label: String,
    /// Open pull requests the session's nodes hold, in every graph of the
    /// session; zero when it has none.
    pub open_node_pull_requests: usize,
    /// Where the latest proposal stands.
    pub phase: SessionGraphProposalPhase,
    /// Live status of the approved graph, once the host reads it.
    pub status: Option<ExecutionGraphStatus>,
    /// Nodes of the resolved proposal; zero before one resolves and after
    /// cancellation.
    pub total: usize,
    /// Number of the latest proposal version.
    pub version: u32,
}

/// One node output that waits for the user's approval.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SessionGraphApproval {
    /// Node that produced the output.
    pub node_id: String,
    /// Whether a chat reply may also revise the output instead of accepting
    /// it.
    pub takes_revision: bool,
    /// Line telling the user how to act on it, as the host shows it.
    pub text: String,
}

/// Where a graph proposal version stands.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SessionGraphProposalPhase {
    /// The user approved this version and its graph launched.
    Approved,
    /// The version resolved to a graph that waits for the user's approval.
    AwaitingApproval,
    /// The proposal was discarded; no graph launched.
    Cancelled,
    /// Generation failed; a reply can revise or cancel it.
    Failed,
    /// The model is still generating this version.
    Generating,
    /// The model asked clarification questions first.
    NeedsInput,
    /// The model proposed a graph the host could not resolve.
    Unresolved,
}
