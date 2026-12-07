//! Reusable repository contracts and `SQLite` persistence for Agentty sessions.

mod activity;
mod connection;
mod error;
mod execution_graph;
mod node_pull_request;
mod operation;
mod pending_input;
mod platform_task;
mod project;
mod remote_device;
mod repository;
mod review;
mod run;
mod sandbox_escape;
mod session;
mod session_document;
mod session_message;
mod session_orchestration;
mod session_preparation;
mod session_snapshot;
mod setting;
mod status;
mod task;
mod task_agent;
mod task_agent_turn;
mod task_plan;
mod task_worktree;
mod timestamp;
mod usage;

pub use activity::ActivityRepository;
pub use connection::{BACKGROUND_BUSY_TIMEOUT, Database, INTERACTIVE_BUSY_TIMEOUT};
pub use error::DbError;
pub(crate) use error::DbResultExt;
pub use execution_graph::{
    GRAPH_NODE_ACTIVITY_OPERATION_KIND, GraphEvidence, GraphExecutionRecord, GraphNodeHistory,
    GraphOutputReplyRecord, GraphProposalReplyRecord, GraphProposalRepository,
    GraphQuestionMessage, GraphRepository, ORCHESTRATOR_PROPOSAL_PREFIX,
    ORCHESTRATOR_TURN_OPERATION_KIND, StoredGraphEvidence, StoredGraphResult, WithdrawnGraphNodes,
};
#[cfg(any(test, feature = "test-utils"))]
pub use execution_graph::{MockGraphProposalRepository, MockGraphRepository};
#[cfg(any(test, feature = "test-utils"))]
pub use node_pull_request::MockNodePullRequestRepository;
pub use node_pull_request::{
    COMMIT_IDENTITY_MAX_CHARS, NODE_FOLLOW_UP_KEY_MAX_CHARS, NODE_FOLLOW_UP_KEYS_MAX,
    NODE_PUBLISH_PROBLEM_MAX_CHARS, NODE_PULL_REQUEST_DISPLAY_ID_MAX_CHARS,
    NODE_PULL_REQUEST_STATUS_MAX_CHARS, NODE_PULL_REQUEST_TITLE_MAX_CHARS,
    NODE_PULL_REQUEST_URL_MAX_CHARS, NodeFollowUpLedger, NodePublishIntent, NodePublishTransition,
    NodePullRequestFound, NodePullRequestRepository, NodePullRequestStatus,
};
pub use operation::{
    OperationLivenessRepository, OperationRepository, SessionOperationRow, StalledOperationRow,
};
pub use pending_input::{ComposerDraftRow, PendingInputRepository};
pub use platform_task::{
    NewPlatformTask, PlatformTaskClaim, PlatformTaskName, PlatformTaskRepository, PlatformTaskRow,
    PlatformTaskState, SettledPlatformTask,
};
pub use project::{ProjectListRow, ProjectRemote, ProjectRepository, ProjectRow};
#[cfg(any(test, feature = "test-utils"))]
pub use remote_device::MockRemoteDeviceRepository;
pub use remote_device::{RemoteDeviceRepository, RemoteDeviceRow};
pub use repository::AppRepositories;
pub use review::{
    NewSessionReviewCommentResolution, ReviewRepository, SessionReviewCommentResolutionRow,
    SessionReviewRequestRow, SessionReviewWatchRow,
};
pub use sandbox_escape::SandboxEscapeRepository;
pub use session::{
    ForkSessionSnapshot, LEGACY_SESSION_AGENT_CLEAR_MARKER, PersistedSessionCreation,
    SessionAgentModelRow, SessionDetailRow, SessionFocusedReviewRow, SessionListRow,
    SessionMessageRow, SessionRemote, SessionRepository, SessionReviewAuditRow, SessionRow,
    SessionTurnMetadata,
};
pub use session_document::SessionDocumentRepository;
#[cfg(any(test, feature = "test-utils"))]
pub use session_orchestration::MockSessionOrchestrationRepository;
pub use session_orchestration::{
    AutomaticTurnClaim, AutomaticTurnRelease, NewOrchestrationEvent, NewOrchestratorDirective,
    ORCHESTRATOR_OFF_REFUSAL, OrchestrationEventKind, OrchestrationEventRecord,
    OrchestratorDirectiveKey, OrchestratorDirectiveRecord, OrchestratorDirectiveState,
    OrchestratorTurnRecord, PoolAllotment, PoolGrant, ReportedOrchestratorDirective,
    SessionOrchestration, SessionOrchestrationRepository,
};
pub use session_preparation::{
    SessionPreparationRepository, SessionPreparationRow, SessionPreparationState,
};
pub use setting::SettingRepository;
#[cfg(any(test, feature = "test-utils"))]
pub use task::MockTaskRepository;
pub use task::TaskRepository;
pub use task_agent::TaskAgentContextRow;
pub use task_agent_turn::{TaskAgentHistoryRow, TaskAgentTurnMetadata, TaskAgentTurnRow};
#[cfg(any(test, feature = "test-utils"))]
pub use task_worktree::MockTaskWorktreeRepository;
pub use task_worktree::{
    TaskWorktreeOwner, TaskWorktreeRepository, TaskWorktreeReservation, TaskWorktreeRestack,
    TaskWorktreeRetirement, TaskWorktreeRetirementCheck, TaskWorktreeRow, TaskWorktreeSize,
    TaskWorktreeState,
};
pub use timestamp::TimestampSource;
pub use usage::{SessionUsageContextRow, SessionUsageRow, UsageRepository};

#[cfg(test)]
#[path = "test_support_test.rs"]
mod test_support;
