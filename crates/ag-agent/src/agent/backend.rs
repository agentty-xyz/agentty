//! Agent backend trait for provider setup and command construction, with its
//! request, error, and transport types.

use std::error::Error;
use std::fmt;
use std::path::Path;
use std::process::Command;

use ag_contracts::{AgentRequestKind, PermissionMode, ReasoningLevel, SpeedMode, ToolEnvironment};
use ag_protocol::{
    ProtocolRequestProfile, SchemaRequiredPolicy, SessionTurnKind, TurnPromptAttachment,
    protocol_output_schema, turn_output_schema,
};
use serde_json::Value;

/// Returns the transport schema for `profile`: a session turn of
/// `session_turn` kind is offered only the optional fields that kind uses,
/// and `None`, as for a one-shot prompt, offers them all.
pub(crate) fn answer_schema(
    profile: ProtocolRequestProfile,
    session_turn: Option<SessionTurnKind>,
    required_policy: SchemaRequiredPolicy,
) -> Value {
    match session_turn {
        Some(kind) => turn_output_schema(profile, kind, required_policy),
        None => protocol_output_schema(profile, required_policy),
    }
}

/// Transport runtime used to execute turns for one backend.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AgentTransport {
    /// Provider runs through a managed session runtime.
    AppServer,
    /// Provider runs as direct CLI subprocess commands.
    Cli,
    /// Provider runs in process through `ag-harness`, when the host configures
    /// it.
    Native,
}

impl AgentTransport {
    /// Returns whether this transport uses managed runtime sessions.
    pub fn uses_app_server(self) -> bool {
        matches!(self, Self::AppServer)
    }
}

/// Prompt delivery mode used by one provider backend.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum AgentPromptTransport {
    /// Prompt is passed inline through argv.
    Argv,
    /// Prompt is streamed through stdin as `stream-json` user messages, which
    /// the provider also reads while a turn runs.
    StreamJsonStdin,
}

/// Managed-runtime thought-stream classification policy for one provider.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum AppServerThoughtPolicy {
    /// Provider does not expose dedicated thought phases.
    None,
    /// Provider uses phase labels to distinguish thought chunks.
    PhaseLabel,
}

/// Request payload used to build provider transport commands.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BuildCommandRequest<'a> {
    /// Ordered local image attachments referenced from the prompt body.
    pub attachments: &'a [TurnPromptAttachment],
    /// Worker-selected policy translated into provider startup settings.
    pub execution_policy: &'a ag_contracts::ExecutionPolicy,
    /// Working directory where the command will run.
    pub folder: &'a Path,
    /// Main repository checkout that must remain read-only during the turn,
    /// when Agentty can resolve it.
    pub main_checkout_root: Option<&'a Path>,
    /// Provider-specific model identifier.
    pub model: &'a str,
    /// Filesystem and command permission policy for this turn.
    pub permission_mode: PermissionMode,
    /// Current agent body included during a full prompt bootstrap.
    pub agent_profile_prompt: Option<&'a str>,
    /// Agent change that must reach prompt rendering, including withdrawal
    /// guidance when continuing a previously configured session.
    pub agent_profile_update: &'a ag_contracts::AgentDefinitionPromptUpdate,
    /// User prompt to send.
    pub prompt: &'a str,
    /// Reasoning effort preference for this turn.
    ///
    /// Ignored by backends/models that do not support reasoning effort.
    pub reasoning_level: ReasoningLevel,
    /// Replayable transcript text captured when the turn was queued.
    pub replay_transcript: Option<&'a str>,
    /// Canonical request kind that drives execution and protocol semantics.
    pub request_kind: &'a AgentRequestKind,
    /// Kind of a session turn, which selects the optional fields of its
    /// answer schema, or `None`, as for a one-shot prompt, to offer them
    /// all.
    pub session_turn_kind: Option<SessionTurnKind>,
    /// Response-speed preference for this turn.
    pub speed_mode: SpeedMode,
    /// Temporary MCP config file (Claude) or directory (Antigravity) path.
    pub sync_mcp_config_path: Option<&'a Path>,
    /// Sync MCP server name when Sync MCP is enabled for this turn.
    pub sync_mcp_name: Option<&'a str>,
    /// Host-chosen variables the provider's tool commands receive, set in
    /// the environment of the provider process.
    pub tool_environment: &'a ToolEnvironment,
}

impl BuildCommandRequest<'_> {
    /// Sets the turn's tool environment on the provider `command`, whose
    /// tool commands inherit it.
    pub(crate) fn apply_tool_environment(&self, command: &mut Command) {
        command.envs(self.tool_environment.iter());
    }
}

/// Error type for backend setup and command construction failures.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AgentBackendError {
    /// One-time backend setup failure.
    Setup(String),
    /// Per-command build failure.
    CommandBuild(String),
}

impl AgentBackendError {
    /// Wraps one command-construction failure, such as an unrepresentable
    /// prompt image path or a prompt template rendering error, as
    /// [`AgentBackendError::CommandBuild`].
    pub(crate) fn command_build(error: impl fmt::Display) -> Self {
        Self::CommandBuild(error.to_string())
    }
}

impl fmt::Display for AgentBackendError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Setup(message) | Self::CommandBuild(message) => {
                write!(formatter, "{message}")
            }
        }
    }
}

impl Error for AgentBackendError {}

impl From<AgentBackendError> for ag_contracts::AgentError {
    fn from(error: AgentBackendError) -> Self {
        Self::Backend(error.to_string())
    }
}

/// Builds and configures external agent CLI commands.
#[cfg_attr(any(test, feature = "test-utils"), mockall::automock)]
pub trait AgentBackend: Send + Sync {
    /// Performs one-time setup in an agent folder before first run.
    ///
    /// # Errors
    /// Returns an error when one-time backend setup cannot be completed.
    fn setup(&self, folder: &Path) -> Result<(), AgentBackendError>;

    /// Builds one provider transport command.
    ///
    /// CLI-backed providers return the per-turn subprocess command. Managed
    /// providers return the long-lived runtime command that owns later turn
    /// execution over its native protocol.
    ///
    /// # Errors
    /// Returns an error when prompt rendering or provider argument
    /// construction fails.
    fn build_command<'request>(
        &'request self,
        request: BuildCommandRequest<'request>,
    ) -> Result<Command, AgentBackendError>;
}

#[cfg(test)]
#[path = "backend_test.rs"]
mod tests;
