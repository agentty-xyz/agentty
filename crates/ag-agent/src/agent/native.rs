//! In-process `ag-harness` transport for [`ag_session::AgentKind::Harness`].

mod activity;
mod api_key;
mod cargo_cache;
mod cargo_lockfile;
mod command_exit;
mod config;
mod cost_cap;
mod exchange_recording;
mod mcp_tools;
mod output;
mod run_projector;
mod sandbox;
mod sandbox_escape;
mod sign_in;
mod tool_description;
mod transcript;
mod turn;
mod turn_error;
mod usage;

pub(crate) use activity::ActivityBridge;
pub(crate) use api_key::{save_api_key, with_stored_api_keys};
pub use cargo_cache::TrustedCargoCache;
pub use config::NativeHarnessConfig;
pub(crate) use config::{
    HarnessContext, ModelSelection, RunOptions, failure, harness_models, output_schema,
    process_environment, repository, running_model, system_prompt,
};
pub use cost_cap::HarnessCostCap;
pub use exchange_recording::flush_exchange_recordings;
pub(crate) use exchange_recording::take_notices as take_exchange_recording_notices;
pub(crate) use mcp_tools::load_mcp_tool_handlers;
pub(crate) use run_projector::RunProjector;
pub(crate) use sandbox::SESSION_SANDBOX;
pub use sandbox::dispatch_sandbox_helper;
pub(crate) use sandbox_escape::SandboxEscapeApprovals;
pub(crate) use sign_in::sign_in_chatgpt;
pub(crate) use turn::{
    NativePrompt, charge_run, cleanup_failure, parse_output, reject_attachments, run_one_shot,
};
pub(crate) use turn_error::NativeTurnError;
pub(crate) use usage::UsageMeter;
