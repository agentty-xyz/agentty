//! Pure graph contracts; persistence, dispatch, and recovery remain host work.

mod error;
mod graph;
mod lifecycle;
mod node;
mod proposal;
mod proposal_state;
mod result;
mod selection;
mod session_graph;

#[cfg(test)]
#[path = "execution_graph/test_support_test.rs"]
mod test_support;

pub use error::GraphContractError;
pub use graph::ExecutionGraph;
pub use lifecycle::{
    CancelGraphNodeRequest, ContinueGraphNodeRequest, ExecutionGraphProgress, ExecutionGraphStatus,
    ExpandExecutionGraphRequest, ExtendGraphBudgetRequest, GraphBlockedReason, GraphControlRequest,
    GraphNodeContinuation, GraphNodeProgress, GraphNodeStatus, GraphNodeWithdrawal,
    GraphQuestionAnswer, GraphWithdrawalLink, GraphWithdrawalStep, ResumeExecutionGraphRequest,
    WithdrawGraphNodeRequest,
};
pub use node::{
    GraphCompletionGate, GraphContext, GraphDependency, GraphExecutionProfile, GraphInputBinding,
    GraphNode, GraphNodePlacement, GraphOutput, GraphPostProcessing, GraphWorkspaceAccess,
};
pub use proposal::{GraphProposalLimits, GraphProposalResolution};
pub use proposal_state::{
    GenerateGraphProposalRequest, GraphProposalAction, GraphProposalApproval,
    GraphProposalCandidate, GraphProposalChoice, GraphProposalReplyOutcome, GraphProposalState,
    GraphProposalVersion, GraphProposalVersionOutcome,
};
pub use result::{
    GraphExecutionRef, GraphOutputReplyOutcome, GraphResolvedInput, GraphResult, GraphResultRef,
    GraphResultState,
};
pub use session_graph::{
    SessionGraph, SessionGraphAction, SessionGraphActionKind, SessionGraphActionRequest,
    SessionGraphApproval, SessionGraphCalls, SessionGraphEntry, SessionGraphNode,
    SessionGraphOutput, SessionGraphProposal, SessionGraphProposalPhase, SessionGraphRequirement,
    SessionGraphResources, SessionGraphSummary, SessionGraphs, SessionGraphsRequest,
};
