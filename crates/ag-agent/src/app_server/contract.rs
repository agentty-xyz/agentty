//! Shared app-server contracts and request/response types.

use std::future::Future;
use std::path::PathBuf;
use std::pin::Pin;
use std::sync::Arc;

use ag_contracts::{
    AgentDefinitionPrompt, AgentRequestKind, LiveTranscript, PermissionMode, ReasoningLevel,
    SpeedMode, TurnUsage,
};
use ag_protocol::{SessionTurnKind, TurnPrompt};
use tokio::sync::mpsc;

use crate::app_server::AppServerError;

/// Boxed async result used by [`AppServerClient`] trait methods.
pub type AppServerFuture<T> = Pin<Box<dyn Future<Output = T> + Send>>;

/// Boxed async result that can borrow values from the current call frame.
pub(crate) type BorrowedAppServerFuture<'scope, T> =
    Pin<Box<dyn Future<Output = T> + Send + 'scope>>;

/// Incremental event emitted during one app-server turn.
///
/// The caller receives these events through an [`mpsc::UnboundedSender`]
/// channel while the turn is in progress, enabling real-time streaming of
/// agent output and progress updates to the UI.
#[derive(Clone, Debug, PartialEq)]
pub enum AppServerStreamEvent {
    /// Provider-observed tool or skill lifecycle snapshot.
    Activity(ag_contracts::ActivityEvent),
    /// Runtime process available before executing a turn or retry.
    PidUpdate(Option<u32>),
    /// Assistant text received while a turn is running.
    AssistantMessage {
        /// Text payload emitted by the provider.
        message: String,
        /// Optional provider phase label for this assistant item.
        ///
        /// Codex `item/completed` agent messages may include `phase` values
        /// (for example, from multi-phase prompting flows). Providers that do
        /// not expose phases set this to `None`.
        phase: Option<String>,
        /// Whether `message` is a partial delta chunk that should be appended
        /// inline without paragraph spacing.
        is_delta: bool,
    },
    /// An `item/started` event produced a progress description.
    ProgressUpdate(String),
    /// Cumulative usage of the running turn after a provider usage report.
    UsageUpdated(TurnUsage),
}

/// Input payload for one app-server turn execution.
#[derive(Clone)]
pub struct AppServerTurnRequest {
    /// Worker-selected policy, preserved across runtime restarts and repairs.
    pub execution_policy: ag_contracts::ExecutionPolicy,
    /// Session worktree folder where the provider runtime executes.
    pub folder: PathBuf,
    /// Live in-memory transcript source updated by the streaming consumer.
    ///
    /// When set, restart-and-retry reads the latest accumulated transcript
    /// from this source instead of the queued snapshot, ensuring content
    /// streamed before the crash is included in the replay prompt.
    pub live_transcript: Option<Arc<dyn LiveTranscript>>,
    /// Main repository checkout that must remain read-only during the turn,
    /// when Agentty can resolve it.
    pub main_checkout_root: Option<PathBuf>,
    /// Provider-specific model identifier.
    pub model: String,
    /// Filesystem and command permission policy for this turn.
    pub permission_mode: PermissionMode,
    /// Persisted provider-native conversation id that already received the
    /// full instruction bootstrap, when available.
    pub persisted_instruction_conversation_id: Option<String>,
    /// Agent prompt state resolved for this turn.
    pub agent_profile: AgentDefinitionPrompt,
    /// Structured prompt payload for this turn.
    pub prompt: TurnPrompt,
    /// Optional shared limit, charged for every underlying attempt and retry.
    pub provider_call_budget: Option<ag_contracts::ProviderCallBudget>,
    /// Provider-native thread/session id used to resume context in a newly
    /// started runtime.
    pub provider_conversation_id: Option<String>,
    /// Reasoning effort preference for this turn.
    ///
    /// Ignored by providers/models that do not support reasoning effort.
    pub reasoning_level: ReasoningLevel,
    /// Replayable transcript text captured when the turn was queued.
    pub replay_transcript: Option<String>,
    /// Canonical request kind that drives transport behavior and protocol
    /// semantics for this turn.
    pub request_kind: AgentRequestKind,
    /// Stable agentty session id.
    pub session_id: String,
    /// Kind of a session turn, which selects the optional fields of its
    /// answer schema, or `None`, as for a one-shot prompt, to offer them
    /// all.
    pub session_turn_kind: Option<SessionTurnKind>,
    /// Response-speed preference for this turn.
    pub speed_mode: SpeedMode,
    /// Optional session-scoped loopback Sync MCP server configuration.
    pub sync_mcp: Option<ag_contracts::SessionMcpServer>,
    /// Host-chosen variables the runtime's tool commands receive, set when
    /// the runtime process starts.
    pub tool_environment: ag_contracts::ToolEnvironment,
}

/// Normalized result for one app-server turn.
#[derive(Debug)]
pub struct AppServerTurnResponse {
    /// Final assistant payload returned by the provider runtime.
    pub assistant_message: String,
    /// Whether the provider reset its native context during the turn.
    pub context_reset: bool,
    /// Provider runtime process identifier when retained after the turn.
    /// Cleared once a non-retained runtime has shut down.
    pub pid: Option<u32>,
    /// Provider-native thread/session id observed after the turn.
    pub provider_conversation_id: Option<String>,
    /// Usage of the completed turn.
    pub usage: TurnUsage,
}

/// Persistent app-server session boundary used by session workers.
#[cfg_attr(any(test, feature = "test-utils"), mockall::automock)]
pub trait AppServerClient: Send + Sync {
    /// Executes one prompt turn for a session and returns normalized output.
    /// Implementations must charge `provider_call_budget` before each
    /// underlying provider attempt, including restart retries.
    ///
    /// Intermediate events (agent messages, progress updates) are sent through
    /// `stream_tx` as they arrive, enabling the caller to display streaming
    /// output before the turn completes.
    fn run_turn(
        &self,
        request: AppServerTurnRequest,
        stream_tx: mpsc::UnboundedSender<AppServerStreamEvent>,
    ) -> AppServerFuture<Result<AppServerTurnResponse, AppServerError>>;

    /// Runs with fresh conversation context, reusing the process when the
    /// provider supports resetting context. The fallback restarts the runtime.
    /// It waits for shutdown to finish before invoking `run_turn`, borrowing
    /// the client until the returned future completes or is dropped.
    /// Callers must omit provider conversation IDs and replay context.
    fn run_isolated_turn<'client>(
        &'client self,
        request: AppServerTurnRequest,
        stream_tx: mpsc::UnboundedSender<AppServerStreamEvent>,
    ) -> Pin<Box<dyn Future<Output = Result<AppServerTurnResponse, AppServerError>> + Send + 'client>>
    {
        Box::pin(async move {
            self.shutdown_session(request.session_id.clone()).await;
            self.run_turn(request, stream_tx).await
        })
    }

    /// Continues the current conversation and retains a successful runtime
    /// for later pooled submissions. Clients without pooling support fall
    /// back to their ordinary turn lifecycle.
    fn run_retained_turn(
        &self,
        request: AppServerTurnRequest,
        stream_tx: mpsc::UnboundedSender<AppServerStreamEvent>,
    ) -> AppServerFuture<Result<AppServerTurnResponse, AppServerError>> {
        self.run_turn(request, stream_tx)
    }

    /// Delivers one user prompt into the session's in-flight interactive turn
    /// and resolves once the provider accepts or rejects it. Clients without
    /// mid-turn input reject every prompt.
    fn steer_turn(
        &self,
        session_id: String,
        prompt: TurnPrompt,
    ) -> AppServerFuture<Result<(), AppServerError>> {
        // Nothing is delivered; callers keep their own copy for a later turn.
        drop((session_id, prompt));

        Box::pin(async { Err(crate::app_server::steering::turn_not_steerable_error()) })
    }

    /// Stops and forgets a session runtime, if one exists.
    fn shutdown_session(&self, session_id: String) -> AppServerFuture<()>;
}
