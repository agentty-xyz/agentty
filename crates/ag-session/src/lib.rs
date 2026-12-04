//! Frontend-neutral session management, selection catalog, and session models.
//!
//! Host applications implement [`SessionBackend`] to connect the stable
//! programmatic API to their persistence, agent, Git, and forge workflows.
//! Callers such as background callers use [`SessionService`] without
//! depending on terminal UI state.

mod agent;
mod agent_profile;
mod discovery;
mod env;
mod error;
mod execution_graph;
mod forge_text;
mod harness_model;
mod message;
mod model;
mod node_publish;
mod node_pull_request;
mod node_pull_request_line;
mod node_pull_request_text;
mod node_restack;
mod node_reword;
mod node_stack;
mod orchestration;
mod project;
mod question;
mod review;
mod service;
mod session_document;
mod setting;
mod task;
mod task_execution;
mod task_plan;
mod task_role;
mod transcript_notice;

/// Shared explicit model selections for deterministic tests and demos.
#[cfg(any(test, feature = "test-utils"))]
#[path = "test_support_test.rs"]
pub mod test_support;

pub use ag_contracts::{ReasoningLevel, SessionDiffState, SessionStats};
pub use agent::{
    AgentKind, AgentModel, AgentSelection, AgentSelectionMetadata, ServedModel,
    parse_persisted_session_agent_model, resolve_agent_kind_for_model,
    resolve_agent_selection_for_model, resolve_model_for_available_agent_kinds,
    resolve_prompt_model_agent_kind,
};
pub use agent_profile::{
    AGENT_PROFILE_PROMPT_MAX_BYTES, AgentDefinition, AgentDefinitionParseError,
    AgentDefinitionSource, AgentDefinitionSummary, agent_definition_identity,
    bundled_agent_definitions, parse_agent_definition, parse_agent_summary,
};
pub use discovery::{
    AgentAvailabilityProbe, AgentCliInfo, AgentCliVersion, ChatGptSignInOutcome,
    ChatGptSignInUrlHandler, StaticAgentAvailabilityProbe,
};
pub use env::{EnvId, ResolvedEnv, TASK_WORKTREE_LIMIT, TaskWorktreeBase, TaskWorktreeId};
pub use error::SessionError;
pub use execution_graph::{
    CancelGraphNodeRequest, ContinueGraphNodeRequest, ExecutionGraph, ExecutionGraphProgress,
    ExecutionGraphStatus, ExpandExecutionGraphRequest, ExtendGraphBudgetRequest,
    GenerateGraphProposalRequest, GraphBlockedReason, GraphCompletionGate, GraphContext,
    GraphContractError, GraphControlRequest, GraphDependency, GraphExecutionProfile,
    GraphExecutionRef, GraphInputBinding, GraphNode, GraphNodeContinuation, GraphNodePlacement,
    GraphNodeProgress, GraphNodeStatus, GraphNodeWithdrawal, GraphOutput, GraphOutputReplyOutcome,
    GraphPostProcessing, GraphProposalAction, GraphProposalApproval, GraphProposalCandidate,
    GraphProposalChoice, GraphProposalLimits, GraphProposalReplyOutcome, GraphProposalResolution,
    GraphProposalState, GraphProposalVersion, GraphProposalVersionOutcome, GraphQuestionAnswer,
    GraphResolvedInput, GraphResult, GraphResultRef, GraphResultState, GraphWithdrawalLink,
    GraphWithdrawalStep, GraphWorkspaceAccess, ResumeExecutionGraphRequest, SessionGraph,
    SessionGraphAction, SessionGraphActionKind, SessionGraphActionRequest, SessionGraphApproval,
    SessionGraphCalls, SessionGraphEntry, SessionGraphNode, SessionGraphOutput,
    SessionGraphProposal, SessionGraphProposalPhase, SessionGraphRequirement,
    SessionGraphResources, SessionGraphSummary, SessionGraphs, SessionGraphsRequest,
    WithdrawGraphNodeRequest,
};
pub use forge_text::{
    FORGE_MARKDOWN_MAX_CHARS, FORGE_TITLE_MAX_CHARS, clean_forge_commit_message,
    clean_forge_markdown, clean_forge_title,
};
pub use harness_model::{
    ConfiguredContextWindow, HarnessModelOption, HarnessModelStatus,
    MINIMUM_RUNNING_CONTEXT_WINDOW, ModelCost, default_harness_model,
};
pub use message::{
    SessionMessage, SessionMessageKind, SessionMessageKindParseError, SessionTranscript,
    normalized_message_content, stored_message_content,
};
pub use model::{
    ForgeKind, PermissionMode, ResponseStyle, ReviewRequest, ReviewRequestMerge,
    ReviewRequestMergeOutcome, ReviewRequestState, ReviewRequestSummary, Session,
    SessionFocusedReview, SessionId, SessionListEntry, SessionListStats, SessionSettings,
    SessionStatus, SessionSummary, SpeedMode, activity_day_key_with_offset, session_branch,
};
pub use node_publish::{
    NodePredecessor, NodePublishProblem, NodePublishStep, NodePullRequestChoice,
    NodePullRequestNotice, NodePushNext, NodePushOutcome, NodeRemoteRead, NodeRemoteReadReason,
    NodeRemoteRefusal,
};
pub use node_pull_request::{
    CommitIdentity, NodePublishBase, NodePublishCheck, NodePublishConsent, NodePublishConsented,
    NodePublishOnForge, NodePublishOnRemote, NodePublishReadiness, NodePublishWait,
    NodePublishWorktree, NodePublishWorktreeChecked, NodePullRequest, NodePullRequestState,
    SessionNodePublish,
};
pub use node_pull_request_line::NodePullRequestLine;
pub use node_pull_request_text::{NodePullRequestBaseLine, NodePullRequestText, NodeTextCleaners};
pub use node_restack::{
    RESTACK_CONFLICT_KEY_PREFIX, RESTACK_FIX_KEY_PREFIX, RETARGETED_KEY_PREFIX, RestackBase,
    RestackCause, RestackFacts, RestackFixFacts, RestackFixHead, RestackFixOutcome, RestackFixer,
    RestackMerge, RestackPlan, RestackRecovery, RestackRecoveryFacts, fixer_node_id, is_fixer_node,
    plan_restacks, recover_restack, restack_conflict_key, restack_conflict_wording,
    restack_fix_failed_wording, restack_fix_finished_wording, restack_fix_key,
    restack_fix_stalled_wording, restack_fix_started_wording, restack_stuck_wording,
    retargeted_key, settle_restack_fix,
};
pub use node_reword::{
    RewordCommit, RewordPlan, is_clean_node_commit_message, reword_plan, reworded_wording,
};
pub use node_stack::{
    NodeStack, NodeStackPlace, STACK_LINK_KEY, STACK_UNAVAILABLE_KEY_PREFIX, StackMember,
    node_stack_places, node_stacks, records_in_graph_order, stack_unavailable_key,
    stack_unavailable_notice,
};
pub use orchestration::{
    DIRECTIVE_NODE_OUTPUT, DirectiveBaseNode, DirectiveNodeRefusal, DirectivePublication,
    DirectiveTarget, MAX_UNSETTLED_SESSION_NODES, ORCHESTRATOR_WRITERS_SHARE_SESSION_WORKTREE,
    directive_proposal,
};
pub use project::{
    Project, ProjectListItem, mru_project_order, ordered_project_items, project_name_from_path,
};
pub use question::{
    QuestionItem, default_option_index, node_question_notice, push_numbered_questions,
};
pub use review::{
    FocusedReviewStatus, build_apply_review_prompt, has_actionable_review_suggestions,
    review_suggestions,
};
pub use service::{
    AnswerQuestionsRequest, CreateSessionMode, CreateSessionRequest, DurableMessageRequest,
    DurableMessageVisibility, HostContext, HostProject, HostProjectStatus, HostProjectSync,
    HostProjectSyncPhase, HostSessionMode, MessageImage, MessageImageFormat, ProjectScope,
    ProjectSessions, QuestionAnswer, SessionBackend, SessionDiffFile, SessionDiffFileStatus,
    SessionFileEntry, SessionOperation, SessionService, SessionSettingsChange,
    StartExecutionGraphRequest,
};
pub use session_document::{
    SESSION_DOCUMENT_BODY_MAX_BYTES, SESSION_DOCUMENT_NOTE_MAX_BYTES,
    SESSION_DOCUMENT_NOTES_PER_RESPONSE, SessionDocument, SessionDocumentAppend,
    SessionDocumentAuthor, SessionDocumentEntry, SessionDocumentEntryKind, SessionDocumentReplace,
    SessionDocumentTail,
};
pub use setting::SettingName;
pub use task::{CreateTaskRequest, SubmitTaskRequest, Task, TaskAttempt, TaskAttemptStatus};
pub use task_execution::{
    AcceptedTaskPlan, SubmitAgentTaskRequest, TaskAgentAssignment, TaskAgentContext,
    TaskAgentHistory, TaskAgentInput, TaskAgentTurn,
};
pub use task_plan::AcceptTaskPlanRequest;
pub use task_role::TaskAgentRole;
pub use transcript_notice::TranscriptNotice;
