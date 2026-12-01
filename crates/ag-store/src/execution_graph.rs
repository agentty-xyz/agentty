//! Durable immutable graph snapshots, execution links, and exact result
//! evidence.

mod budget;
mod dispatch;
mod execution;
mod expansion;
mod lifecycle;
mod model;
mod output_reply;
mod progress;
mod proposal;
mod proposal_reply;
mod repository;
mod result;
mod task_turn;
mod withdrawal;
mod worktree;

pub use model::{
    GRAPH_NODE_ACTIVITY_OPERATION_KIND, GraphEvidence, GraphExecutionRecord, GraphNodeHistory,
    GraphOutputReplyRecord, GraphProposalReplyRecord, GraphQuestionMessage,
    ORCHESTRATOR_TURN_OPERATION_KIND, StoredGraphEvidence, StoredGraphResult, WithdrawnGraphNodes,
};
#[cfg(any(test, feature = "test-utils"))]
pub use proposal::MockGraphProposalRepository;
pub use proposal::{GraphProposalRepository, ORCHESTRATOR_PROPOSAL_PREFIX};
pub use repository::GraphRepository;
#[cfg(any(test, feature = "test-utils"))]
pub use repository::MockGraphRepository;
pub(crate) use repository::SqliteGraphRepository;

#[cfg(test)]
#[path = "execution_graph/support_test.rs"]
mod support_test;

#[cfg(test)]
#[path = "execution_graph/store_test.rs"]
mod tests;
