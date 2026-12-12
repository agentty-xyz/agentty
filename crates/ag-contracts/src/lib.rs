//! Transport-independent contracts for session and isolated agent execution.
//! Implementations own provider routing and resource cleanup; hosts own
//! scheduling.

mod activity;
mod command;
mod contract;
mod cost_cap;
mod execution_policy;
mod input_size;
mod mcp;
mod notice;
mod one_shot;
mod output;
mod permission;
mod provider_call_budget;
mod reasoning;
mod sandbox_escape;
mod session;
/// Shared usage fixtures for deterministic consumer tests.
#[cfg(any(test, feature = "test-utils"))]
#[path = "test_support_test.rs"]
pub mod test_support;
mod tool_environment;
mod transcript;
mod usage;

pub use activity::{
    ActivityEvent, ActivityFacts, ActivityFailure, ActivityKind, ActivityStatus, DiffStat,
    LineRange,
};
#[cfg(any(test, feature = "test-utils"))]
pub use command::MockSessionCommandClient;
pub use command::{
    CommandScope, SessionCommandClient, SessionCommandOutput, SessionCommandRequest,
};
#[cfg(any(test, feature = "test-utils"))]
pub use contract::MockAgentChannel;
pub use contract::{
    AgentChannel, AgentDefinitionPrompt, AgentDefinitionPromptUpdate, AgentError, AgentFuture,
    AgentRequestKind, BaseCommit, ContextCompaction, HostCacheSharing, LiveTranscript, SessionRef,
    StartSessionRequest, TaskContext, TaskContextDependency, TaskContextHumanInput,
    TaskContextLink, TaskMilestone, TurnContinuation, TurnContinuationParts, TurnEvent,
    TurnRequest, TurnResult, normalize_instruction_conversation_id,
};
pub use cost_cap::CostCap;
pub use execution_policy::{ExecutionPolicy, McpPolicy, ToolPolicy};
pub use input_size::is_input_size_error;
pub use mcp::{McpBearerToken, McpJsonRpcClient, SessionMcpServer};
pub use notice::TurnNotice;
#[cfg(any(test, feature = "test-utils"))]
pub use one_shot::MockOneShotClient;
pub use one_shot::{OneShotClient, OneShotError, OneShotRequest, OneShotSubmission};
pub use output::{OutputEvent, OutputKind};
pub use permission::PermissionMode;
pub use provider_call_budget::{ProviderCallBudget, ProviderCallLedger};
pub use reasoning::ReasoningLevel;
pub use sandbox_escape::{SandboxEscapeRequest, SandboxEscapeScope, SandboxEscapes};
pub use session::{ResponseStyle, SessionDiffState, SessionStats, SpeedMode};
pub use tool_environment::{BUILD_JOB_VARIABLES, BUILD_JOBS_VARIABLE, ToolEnvironment};
#[cfg(any(test, feature = "test-utils"))]
pub use transcript::MockSessionTranscriptClient;
pub use transcript::{
    SessionTranscriptClient, TranscriptItem, TranscriptToolCall, TranscriptTurn,
    TranscriptTurnStatus, TranscriptUsage,
};
pub use usage::{
    ApiEquivalentCost, ContextFill, CostBasis, CostEstimate, ModelUsage, PlanLogin, PricedCost,
    TurnUsage, UsageCheckpoint, UsagePurpose,
};
