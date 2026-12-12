//! Agent backend wiring split into provider-specific submodules.
//!
//! This module feeds the curated crate-root API while keeping provider
//! command builders, parsers, and transport policy descriptors private.

pub(crate) mod activity;
mod activity_content;
mod antigravity;
pub(crate) mod app_server;
mod availability;
mod backend;
mod claude;
pub(crate) mod claude_usage;
pub(crate) mod cli;
mod codex;
pub(crate) mod execution_policy;
mod harness;
mod instruction;
pub(crate) mod model_profile;
pub(crate) mod native;
mod prompt;
mod provider;
pub(crate) mod replay;
mod response_parser;
pub(crate) mod submission;
mod submission_pool;
pub(crate) mod sync_mcp;
mod tool_trace;
pub(crate) mod trace;
pub(crate) mod usage;

pub use availability::{
    AgentAvailabilityProbe, RealAgentAvailabilityProbe, StaticAgentAvailabilityProbe,
    executable_name,
};
#[cfg(any(test, feature = "test-utils"))]
pub use backend::MockAgentBackend;
pub use backend::{AgentBackend, AgentBackendError, AgentTransport, BuildCommandRequest};
pub use instruction::instruction_bootstrap_key;
pub(crate) use instruction::{InstructionDeliveryMode, plan_instruction_delivery};
pub use native::{
    HarnessCostCap, NativeHarnessConfig, TrustedCargoCache, dispatch_sandbox_helper,
    flush_exchange_recordings,
};
pub(crate) use prompt::{
    PromptPreparationRequest, WorkspacePolicy, prepare_prompt_text, session_turn_prompt,
};
pub(crate) use provider::{
    build_command_stdin_payload, cli_turn_steering, is_app_server_thought_chunk,
    parse_execution_output, parse_stream_payload, parse_turn_response,
    protocol_schema_instruction_mode,
};
pub use provider::{
    create_app_server_client, create_backend, supports_turn_steering, transport_mode,
};
pub use replay::cleanup_session_worktree_artifacts;
pub(crate) use response_parser::{
    ParsedResponse, compact_codex_progress_message, is_codex_completion_status_message,
};
pub use submission::RealOneShotClient;
