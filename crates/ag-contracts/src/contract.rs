//! Shared channel trait and provider turn request/result contracts.

use std::fmt;
use std::future::Future;
use std::path::PathBuf;
use std::pin::Pin;
use std::sync::Arc;

use ag_protocol::{
    AgentResponse, OrchestratorBrief, ProtocolRequestProfile, SessionTurnKind, TurnPrompt,
};
use tokio::sync::mpsc;

use crate::{PermissionMode, ReasoningLevel, ResponseStyle, SpeedMode};

/// Normalizes one provider-native conversation id for persisted bootstrap
/// reuse tracking.
pub fn normalize_instruction_conversation_id(
    provider_conversation_id: Option<&str>,
) -> Option<String> {
    provider_conversation_id
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(ToString::to_string)
}

/// Boxed async result used by [`AgentChannel`] trait methods.
pub type AgentFuture<T> = Pin<Box<dyn Future<Output = T> + Send>>;

/// Live transcript projection used when a provider runtime needs replay text.
pub trait LiveTranscript: fmt::Debug + Send + Sync {
    /// Returns the latest replayable transcript text, when it holds context
    /// the turn does not already send, such as earlier turns.
    fn replay_text(&self) -> Option<String>;
}

/// Turn initiation mode for [`TurnRequest`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AgentRequestKind {
    /// Runs one focused code review with a direct structured review response.
    FocusedReview,
    /// Proposes an initial graph or asks clarification without launching nodes.
    GraphProposal,
    /// Reconcile review-request metadata using a direct typed result.
    ReviewMetadata,
    /// Starts a fresh interactive session turn with no prior context.
    SessionStart,
    /// Resumes an interactive session turn.
    SessionResume,
    /// Runs one utility prompt with utility protocol requirements.
    ///
    /// Callers may route this through an isolated one-shot channel or through
    /// an existing session channel when the utility work needs provider
    /// conversation continuity without normal post-turn auto-commit handling.
    UtilityPrompt,
    /// Generates one short text, such as a session title or a one-word
    /// decision, from its prompt alone.
    ///
    /// The answer uses the utility response contract. The request carries no
    /// workspace policy, and adapters that assemble the provider request
    /// themselves offer it no tools and no repository instruction files.
    TextGeneration,
    /// Reads provider account metadata without creating an agent turn.
    AccountRead,
}

impl AgentRequestKind {
    /// Returns the protocol request profile derived from this request kind.
    #[must_use]
    pub fn protocol_profile(&self) -> ProtocolRequestProfile {
        match self {
            Self::SessionStart | Self::SessionResume => ProtocolRequestProfile::SessionTurn,
            Self::FocusedReview => ProtocolRequestProfile::FocusedReview,
            Self::GraphProposal => ProtocolRequestProfile::GraphProposal,
            Self::ReviewMetadata => ProtocolRequestProfile::ReviewMetadata,
            Self::UtilityPrompt | Self::TextGeneration | Self::AccountRead => {
                ProtocolRequestProfile::UtilityPrompt
            }
        }
    }

    /// Returns whether the request works in its folder, and so carries
    /// workspace policy, tools, and repository instruction files. Text
    /// generation answers from its prompt alone.
    #[must_use]
    pub fn uses_workspace(&self) -> bool {
        !matches!(self, Self::TextGeneration)
    }

    /// Returns whether this request resumes a prior interactive session turn.
    #[must_use]
    pub fn is_resume(&self) -> bool {
        matches!(self, Self::SessionResume)
    }
}

/// Agent prompt state prepared for one provider turn.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct AgentDefinitionPrompt {
    current: Option<String>,
    update: AgentDefinitionPromptUpdate,
}

impl AgentDefinitionPrompt {
    /// Creates one active agent, marking whether delta-mode providers
    /// must receive its body as an update.
    #[must_use]
    pub fn active(prompt: String, changed: bool) -> Self {
        let update = if changed {
            AgentDefinitionPromptUpdate::Set(prompt.clone())
        } else {
            AgentDefinitionPromptUpdate::Unchanged
        };

        Self {
            current: Some(prompt),
            update,
        }
    }

    /// Creates a cleared agent state.
    ///
    /// `changed` is true when retained context previously held active agent
    /// instructions and must be told to discard them, including on bootstrap.
    #[must_use]
    pub fn cleared(changed: bool) -> Self {
        Self {
            current: None,
            update: if changed {
                AgentDefinitionPromptUpdate::Clear
            } else {
                AgentDefinitionPromptUpdate::Unchanged
            },
        }
    }

    /// Returns the current agent body for a full bootstrap.
    #[must_use]
    pub fn current(&self) -> Option<&str> {
        self.current.as_deref()
    }

    /// Returns the instruction update to apply when continuing context.
    pub fn update(&self) -> &AgentDefinitionPromptUpdate {
        &self.update
    }
}

/// Agent change for a provider-managed conversation or retained native history.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub enum AgentDefinitionPromptUpdate {
    /// Clear agent behavior that was active on the previous turn.
    Clear,
    /// Apply a new or edited agent body.
    Set(String),
    /// Reuse the agent behavior already present in provider context.
    #[default]
    Unchanged,
}

/// Continuation state for one provider-agnostic agent turn.
///
/// The concrete representation keeps provider-runtime recovery details out of
/// [`TurnRequest`] while allowing CLI channels to consume only replay text.
#[derive(Clone, Debug)]
pub struct TurnContinuation {
    host_request_id: Option<String>,
    kind: TurnContinuationKind,
    usage_checkpoint: Option<String>,
}

impl TurnContinuation {
    /// Creates continuation state for a fresh turn with no prior context.
    #[must_use]
    pub fn fresh() -> Self {
        Self {
            host_request_id: None,
            kind: TurnContinuationKind::Fresh,
            usage_checkpoint: None,
        }
    }

    /// Creates continuation state for a stateless turn that replays prior text.
    #[must_use]
    pub fn replaying(replay_transcript: String) -> Self {
        Self {
            host_request_id: None,
            kind: TurnContinuationKind::Replay { replay_transcript },
            usage_checkpoint: None,
        }
    }

    /// Names this turn within the host operation that submits it, so a turn
    /// sent again under the same ID continues the first one instead of
    /// starting over.
    ///
    /// The run worker assigns the ID from the persisted operation the turn
    /// runs under; application callers leave it unset. An in-process harness
    /// turn answers a repeated ID with the outcome it recorded for the same
    /// request, without asking the model again. Other agents keep no such
    /// record and ignore it.
    #[must_use]
    pub fn with_host_request_id(mut self, host_request_id: Option<String>) -> Self {
        self.host_request_id = host_request_id;

        self
    }

    /// Returns the ID of this turn within its host operation, when the run
    /// worker assigned one.
    #[must_use]
    pub fn host_request_id(&self) -> Option<&str> {
        self.host_request_id.as_deref()
    }

    /// Carries the totals of the [`crate::TurnUsage::checkpoint`] the
    /// conversation this turn continues left, from which the agent derives
    /// this turn's own usage.
    #[must_use]
    pub fn with_usage_checkpoint(mut self, usage_checkpoint: Option<String>) -> Self {
        self.usage_checkpoint = usage_checkpoint;

        self
    }

    /// Returns the usage checkpoint totals of the conversation this turn
    /// continues, when the host stored one.
    #[must_use]
    pub fn usage_checkpoint(&self) -> Option<&str> {
        self.usage_checkpoint.as_deref()
    }

    /// Creates continuation state for a provider runtime that may resume a
    /// native conversation and reconstruct context from a live transcript.
    #[must_use]
    pub fn provider(
        live_transcript: Option<Arc<dyn LiveTranscript>>,
        persisted_instruction_conversation_id: Option<String>,
        provider_conversation_id: Option<String>,
        replay_transcript: Option<String>,
    ) -> Self {
        Self {
            host_request_id: None,
            kind: TurnContinuationKind::Provider {
                live_transcript,
                persisted_instruction_conversation_id,
                provider_conversation_id,
                replay_transcript,
            },
            usage_checkpoint: None,
        }
    }

    /// Returns replayable transcript text when this turn carries it.
    #[must_use]
    pub fn replay_transcript(&self) -> Option<&str> {
        match &self.kind {
            TurnContinuationKind::Fresh => None,
            TurnContinuationKind::Provider {
                replay_transcript, ..
            } => replay_transcript.as_deref(),
            TurnContinuationKind::Replay { replay_transcript } => Some(replay_transcript.as_str()),
        }
    }

    /// Returns the provider-native conversation identifier when available.
    #[must_use]
    pub fn provider_conversation_id(&self) -> Option<&str> {
        match &self.kind {
            TurnContinuationKind::Provider {
                provider_conversation_id,
                ..
            } => provider_conversation_id.as_deref(),
            TurnContinuationKind::Fresh | TurnContinuationKind::Replay { .. } => None,
        }
    }

    /// Returns the conversation identifier that received the instruction
    /// bootstrap when available.
    #[must_use]
    pub fn persisted_instruction_conversation_id(&self) -> Option<&str> {
        match &self.kind {
            TurnContinuationKind::Provider {
                persisted_instruction_conversation_id,
                ..
            } => persisted_instruction_conversation_id.as_deref(),
            TurnContinuationKind::Fresh | TurnContinuationKind::Replay { .. } => None,
        }
    }

    /// Consumes continuation state for a runtime adapter.
    pub fn into_parts(self) -> TurnContinuationParts {
        match self.kind {
            TurnContinuationKind::Fresh => TurnContinuationParts::default(),
            TurnContinuationKind::Replay { replay_transcript } => TurnContinuationParts {
                replay_transcript: Some(replay_transcript),
                ..TurnContinuationParts::default()
            },
            TurnContinuationKind::Provider {
                live_transcript,
                persisted_instruction_conversation_id,
                provider_conversation_id,
                replay_transcript,
            } => TurnContinuationParts {
                live_transcript,
                persisted_instruction_conversation_id,
                provider_conversation_id,
                replay_transcript,
            },
        }
    }
}

#[derive(Clone, Debug)]
enum TurnContinuationKind {
    Fresh,
    Provider {
        live_transcript: Option<Arc<dyn LiveTranscript>>,
        persisted_instruction_conversation_id: Option<String>,
        provider_conversation_id: Option<String>,
        replay_transcript: Option<String>,
    },
    Replay {
        replay_transcript: String,
    },
}

/// Owned continuation inputs consumed by a runtime adapter.
#[derive(Default)]
pub struct TurnContinuationParts {
    /// Current replay projection, when supplied by the host.
    pub live_transcript: Option<Arc<dyn LiveTranscript>>,
    /// Conversation that received the current instructions.
    pub persisted_instruction_conversation_id: Option<String>,
    /// Opaque runtime conversation identifier.
    pub provider_conversation_id: Option<String>,
    /// Durable transcript to replay after a runtime restart.
    pub replay_transcript: Option<String>,
}

/// The commit a session's diff reads compare against: the commit its
/// worktree started from, which stays fixed when the base branch moves on.
///
/// The host chooses it and the adapter validates it in the turn's
/// repository. Its fields are private so later releases can carry more
/// about the base without breaking callers.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct BaseCommit {
    oid: String,
}

impl BaseCommit {
    /// Names the commit with its full object ID.
    pub fn new(oid: impl Into<String>) -> Self {
        Self { oid: oid.into() }
    }

    /// Returns the commit's full object ID.
    pub fn oid(&self) -> &str {
        &self.oid
    }
}

/// Input payload for one provider-agnostic agent turn.
#[derive(Debug, Clone)]
pub struct TurnRequest {
    /// The commit the session's diff reads compare against, or `None` when
    /// the host pins none. Only in-process harness turns read diffs from it;
    /// other agents ignore it.
    pub base_commit: Option<BaseCommit>,
    /// Whether the turn compacts the session's earlier turns once they nearly
    /// fill the model's context window. Only in-process harness turns
    /// compact; other agents manage their own context and ignore it.
    pub context_compaction: ContextCompaction,
    /// Prior context needed to continue this turn.
    pub continuation: TurnContinuation,
    /// Whether the turn offers the experimental `delegate` tool. Only
    /// in-process harness turns delegate; other agents ignore it.
    pub delegation: Delegation,
    /// Resolved harness policy. The worker replaces this with its configured
    /// policy before dispatch; application callers supply the default value.
    pub execution_policy: crate::ExecutionPolicy,
    /// Session worktree folder where the agent runs.
    pub folder: PathBuf,
    /// Which dependency caches sandboxed commands of an in-process harness
    /// turn use. Agents that run without the native sandbox ignore it.
    pub host_caches: HostCacheSharing,
    /// Main repository checkout that must remain read-only during the turn,
    /// when Agentty can resolve it.
    pub main_checkout_root: Option<PathBuf>,
    /// Provider-specific model identifier.
    pub model: String,
    /// Status of the session's execution graphs, for a session turn that
    /// orchestrates them; `None` for every other turn.
    ///
    /// Adapters fence it as untrusted data in the turn prompt. Only a turn
    /// that carries one may have its response's `graph_directives`
    /// honoured: the run worker clears them from every other turn's
    /// response. Other request kinds ignore it. Boxed, so requests without
    /// one stay small in every future that holds them.
    pub orchestrator_brief: Option<Box<OrchestratorBrief>>,
    /// Filesystem and command permission policy for this turn.
    pub permission_mode: PermissionMode,
    /// Agent prompt state resolved from the session worktree.
    pub agent_profile: AgentDefinitionPrompt,
    /// Structured prompt payload for the turn.
    pub prompt: TurnPrompt,
    /// Shared provider-call ceiling, including retries and protocol repairs.
    pub provider_call_budget: Option<crate::ProviderCallBudget>,
    /// Reasoning effort preference for the turn.
    ///
    /// Ignored by providers/models that do not support reasoning effort.
    pub reasoning_level: ReasoningLevel,
    /// Canonical request kind that drives transport behavior and protocol
    /// semantics for this turn.
    pub request_kind: AgentRequestKind,
    /// Preferred amount of detail in user-facing session responses.
    pub response_style: ResponseStyle,
    /// Whether the model of an in-process harness turn may ask to run
    /// commands outside the native sandbox, and which exact commands the
    /// user approved. Other agents ignore it.
    pub sandbox_escapes: crate::SandboxEscapes,
    /// Kind of an interactive session turn, which selects the optional
    /// fields its answer schema offers: `Orchestrator` for a turn that
    /// orchestrates the session's graphs, `ReviewComments` for one that can
    /// be given forge thread IDs, `GraphNode` for a graph task node, and
    /// `Chat` otherwise. The host chooses it from how the turn is set up,
    /// so turns of one kind keep one schema and the provider's prompt
    /// cache; switching kind within one conversation costs the cached
    /// prefix and, on Antigravity, a runtime restart. Other request kinds
    /// ignore it.
    pub session_turn_kind: SessionTurnKind,
    /// Response-speed preference for the turn.
    pub speed_mode: SpeedMode,
    /// Optional session-scoped loopback Sync MCP server configuration.
    pub sync_mcp: Option<crate::SessionMcpServer>,
    /// Shared task context for the session's claimed Sync task, carried
    /// into every interactive session turn as fenced reference data, never as
    /// instructions. Other request kinds ignore it.
    pub task_context: Option<TaskContext>,
    /// Milestone of the shared task the session works on, carried into
    /// every interactive session turn as fenced reference data, never as
    /// instructions. Other request kinds ignore it.
    pub task_milestone: Option<TaskMilestone>,
    /// Host-chosen variables the agent's tool commands receive, such as the
    /// build job caps of a graph writer; empty for ordinary turns.
    pub tool_environment: crate::ToolEnvironment,
}

/// The full shared task context for a session's claimed Sync task. Every field
/// is untrusted text authored by people or other sessions; adapters fence and
/// neutralize it before it reaches a prompt.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct TaskContext {
    /// Declared acceptance criteria for finishing the task.
    pub acceptance_criteria: Vec<String>,
    /// Detailed description of the work.
    pub brief: String,
    /// Open or closed prerequisite tasks declared on Sync.
    pub depends_on: Vec<TaskContextDependency>,
    /// Answer recorded by an owner for this task's human-input request, if any.
    pub human_input: Option<TaskContextHumanInput>,
    /// Reference links attached to the task.
    pub links: Vec<TaskContextLink>,
    /// The task's number within its project, by which its agent reads it
    /// again; a fork, which keeps the context but not the task, has none.
    pub number: Option<u64>,
}

impl TaskContext {
    /// Maximum number of acceptance criteria lines preserved in prompts.
    pub const MAX_ACCEPTANCE_CRITERIA: usize = 10;
    /// Longest acceptance criterion line, in characters.
    pub const MAX_ACCEPTANCE_CRITERION_CHARS: usize = 200;
    /// Longest task brief, in characters.
    pub const MAX_BRIEF_CHARS: usize = 4000;
    /// Maximum number of dependencies preserved in prompts.
    pub const MAX_DEPENDS_ON: usize = 20;
    /// Longest recorded human-input answer, in characters.
    pub const MAX_HUMAN_INPUT_TEXT_CHARS: usize = 2000;
    /// Maximum number of links preserved in prompts.
    pub const MAX_LINKS: usize = 5;
    /// Longest link label, in characters.
    pub const MAX_LINK_LABEL_CHARS: usize = 40;
    /// Longest link target URL, in characters.
    pub const MAX_LINK_TARGET_CHARS: usize = 500;
    /// Longest author login string, in characters.
    pub const MAX_LOGIN_CHARS: usize = 100;
    /// Longest dependency or task title string, in characters.
    pub const MAX_TITLE_CHARS: usize = 200;

    /// Returns `true` when this task context says nothing beyond the task's
    /// number.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.brief.trim().is_empty()
            && self.acceptance_criteria.is_empty()
            && self.depends_on.is_empty()
            && self.links.is_empty()
            && self.human_input.is_none()
    }
}

/// One dependency entry included in [`TaskContext`].
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct TaskContextDependency {
    /// Dependency task number within its project.
    pub number: u64,
    /// Current state label (for example `unclaimed`, `in_progress`, or `done`).
    pub state: String,
    /// Dependency task title.
    pub title: String,
}

/// One recorded owner human-input answer included in [`TaskContext`].
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct TaskContextHumanInput {
    /// Unix timestamp in milliseconds when the owner recorded the answer.
    pub recorded_at_ms: u64,
    /// GitHub login of the owner who answered.
    pub recorded_by: String,
    /// Recorded answer text.
    pub text: String,
}

/// One reference link included in [`TaskContext`].
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct TaskContextLink {
    /// Optional human-readable label for the link.
    pub label: Option<String>,
    /// Link URL target.
    pub target: String,
}

/// The milestone a session's shared task belongs to: a higher-level goal
/// that members of its Sync project or their agents wrote, which helps the
/// agent align its work. Every field is untrusted text; adapters fence and
/// neutralize it before it reaches a prompt.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct TaskMilestone {
    /// What the milestone sets out to achieve; may be empty.
    pub goal: String,
    /// Milestone number within its project.
    pub number: u64,
    /// Milestone title.
    pub title: String,
}

impl TaskMilestone {
    /// Longest goal, in characters.
    pub const MAX_GOAL_CHARS: usize = 4000;
    /// Longest title, in characters.
    pub const MAX_TITLE_CHARS: usize = 200;
}

/// Which dependency caches (Cargo, Go, pip, npm) sandboxed harness commands
/// use.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum HostCacheSharing {
    /// Copies in the session's own temporary directory, which host tools
    /// and other sessions never read.
    #[default]
    PerSession,
    /// The host's own caches, which commands can then write, so a session
    /// could tamper with packages that other sessions and the host's own
    /// builds later use.
    Shared,
}

impl HostCacheSharing {
    /// Returns the sharing a persisted on/off toggle selects.
    #[must_use]
    pub fn from_enabled(enabled: bool) -> Self {
        if enabled {
            Self::Shared
        } else {
            Self::PerSession
        }
    }

    /// Returns whether commands use the host's own caches.
    #[must_use]
    pub fn is_shared(self) -> bool {
        self == Self::Shared
    }
}

/// How a turn handles a session context that outgrows the model's window.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub enum ContextCompaction {
    /// The turn never compacts; history that no longer fits is left out of
    /// its requests, oldest first.
    #[default]
    Off,
    /// The turn first summarizes earlier turns into a checkpoint that later
    /// requests carry in their place.
    Automatic {
        /// Model that writes the summary, such as the user's Default Fast
        /// Model, or `None` for [`TurnRequest::model`]. Harness turns also
        /// use [`TurnRequest::model`] when this model cannot serve
        /// summaries.
        summary_model: Option<String>,
    },
}

/// Whether a turn may hand questions about the repository to read-only
/// child loops through the experimental `delegate` tool.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
#[non_exhaustive]
pub enum Delegation {
    /// The turn offers no `delegate` tool.
    #[default]
    Off,
    /// The turn offers the `delegate` tool with the harness's default
    /// bounds.
    On {
        /// Model that answers the delegated questions, written as
        /// [`TurnRequest::model`] is, or `None` for that model. It must be
        /// a cataloged model of the same provider; any other fails the turn
        /// before its first request.
        model: Option<String>,
    },
}

impl Delegation {
    /// Returns whether the turn offers the `delegate` tool.
    #[must_use]
    pub fn is_on(&self) -> bool {
        matches!(self, Self::On { .. })
    }

    /// Returns the model named to answer delegated questions, when the turn
    /// delegates and names one.
    #[must_use]
    pub fn model(&self) -> Option<&str> {
        match self {
            Self::Off => None,
            Self::On { model } => model.as_deref(),
        }
    }
}

/// Incremental event emitted during one agent turn.
///
/// Events are sent through an [`mpsc::UnboundedSender`] as the turn
/// progresses, enabling transient loader updates and structured activity
/// delivery without appending partial answers into the persisted transcript.
#[derive(Clone, Debug, PartialEq)]
pub enum TurnEvent {
    /// Provider-observed tool or skill lifecycle snapshot.
    Activity(crate::ActivityEvent),
    /// A streamed thinking/planning or tool-status fragment shown in the
    /// transient loader.
    ThoughtDelta(String),
    /// Model output streamed by an in-process harness turn, shown
    /// transiently until the turn result is persisted.
    Output(crate::OutputEvent),
    /// Something about how the turn ran that the user should know, such as
    /// a compaction of the session's earlier context.
    Notice(crate::TurnNotice),
    /// Cumulative usage of the turn so far, sent after each model request
    /// whose usage the backend reports while the turn runs. The final
    /// [`TurnResult::usage`] supersedes it.
    UsageUpdated(crate::TurnUsage),
    /// Content-free JSON report of an in-process harness turn that failed, in
    /// the format of [`TurnResult::harness_report`], which carries a
    /// completed turn's; a turn sends one or returns the other, never both.
    /// Sent once, after the turn's other events. A turn stopped while it ran
    /// is dropped before its run settles, so it sends none.
    HarnessReport(String),
    /// The turn failed with an error description.
    Failed(String),
    /// A child process PID update.
    ///
    /// Announces a running or retained runtime (`Some(pid)`) or clears it
    /// when the runtime shuts down (`None`). Consumers update resource
    /// accounting. Cancellation belongs to the runtime owner; hosts must not
    /// signal a sampled accounting PID.
    PidUpdate(Option<u32>),
}

/// Normalized result returned when one agent turn completes successfully.
#[derive(Debug)]
pub struct TurnResult {
    /// Parsed agent response containing structured protocol messages.
    pub assistant_message: AgentResponse,
    /// Whether the provider reset its context to complete this turn.
    pub context_reset: bool,
    /// Content-free JSON report of an in-process harness turn: per-request
    /// usage, context fitting, corrections, and tool activity. Other agents
    /// return `None`.
    pub harness_report: Option<String>,
    /// Provider-native conversation identifier observed after the turn.
    ///
    /// App-server providers return this so the worker can persist it for
    /// future runtime restarts. CLI channels always return `None`.
    /// Opaque runtime conversation identifier.
    pub provider_conversation_id: Option<String>,
    /// Tokens and estimated charge of every model the turn used, as its
    /// backend reported them.
    pub usage: crate::TurnUsage,
}

/// Opaque reference to an active agent session.
pub struct SessionRef {
    /// Stable session identifier.
    pub session_id: String,
}

/// Input payload for initiating a new agent session.
pub struct StartSessionRequest {
    /// Session worktree folder.
    pub folder: PathBuf,
    /// Stable session identifier.
    pub session_id: String,
}

/// Typed error returned by [`AgentChannel`] operations.
///
/// Discriminates failure causes so the app layer can route errors without
/// parsing formatted messages.
#[derive(Debug, thiserror::Error)]
pub enum AgentError {
    /// An infrastructure or lifecycle failure reported by the runtime adapter.
    #[error("{0}")]
    Runtime(String),

    /// A CLI backend command or process execution failure.
    #[error("{0}")]
    Backend(String),

    /// The user explicitly interrupted the active turn.
    #[error("{0}")]
    InterruptedByUser(String),

    /// A subprocess IO error such as a spawn failure or unavailable pipe.
    #[error("{0}")]
    Io(String),
}

/// Provider-agnostic session channel for executing agent turns.
///
/// Implementations bridge a specific transport - CLI subprocess or app-server
/// RPC - to the unified [`TurnEvent`] stream consumed by session workers. The
/// trait is object-safe so it can be held as `Arc<dyn AgentChannel>`.
#[cfg_attr(any(test, feature = "test-utils"), mockall::automock)]
pub trait AgentChannel: Send + Sync {
    /// Initialises a provider session for the given session identifier.
    ///
    /// Implementations that do not maintain persistent sessions return
    /// immediately with a [`SessionRef`] wrapping the supplied identifier.
    fn start_session(
        &self,
        req: StartSessionRequest,
    ) -> AgentFuture<Result<SessionRef, AgentError>>;

    /// Executes one prompt turn and streams incremental events to `events`.
    ///
    /// Implementations may emit [`TurnEvent::ThoughtDelta`] values for
    /// transient loader updates. Final transcript output is derived from the
    /// returned [`TurnResult`] after the turn finishes.
    /// Dropping the returned future must release its owned execution resources;
    /// cancellation callers will not poll the future again to drain it.
    ///
    /// # Errors
    /// Returns [`AgentError`] when the turn cannot be executed (spawn failure,
    /// transport error) or is interrupted by a signal.
    fn run_turn(
        &self,
        session_id: String,
        req: TurnRequest,
        events: mpsc::UnboundedSender<TurnEvent>,
    ) -> AgentFuture<Result<TurnResult, AgentError>>;

    /// Delivers one user prompt to the in-flight interactive session turn for
    /// `session_id`, so the agent reads it before that turn ends.
    ///
    /// `Ok` means the provider accepted the prompt into the running turn; the
    /// caller then owns recording it in the transcript. Any error leaves the
    /// prompt undelivered so callers can submit it as a later turn. Only
    /// session-start and session-resume turns accept steering; utility and
    /// review turns reject it. The default reports that the harness cannot
    /// steer.
    ///
    /// # Errors
    /// Returns [`AgentError::Runtime`] when the harness cannot steer, no
    /// interactive turn is running, or the provider rejects the prompt.
    fn steer_turn(
        &self,
        session_id: String,
        prompt: TurnPrompt,
    ) -> AgentFuture<Result<(), AgentError>> {
        // Nothing is delivered; callers keep their own copy for a later turn.
        drop((session_id, prompt));

        Box::pin(async {
            Err(AgentError::Runtime(
                "This agent cannot receive messages during a turn".to_string(),
            ))
        })
    }

    /// Tears down the provider session associated with `session_id`.
    ///
    /// Cancellation must be idempotent and must never start an unpolled turn.
    /// Implementations release persistent resources or cancel active CLI turns.
    fn shutdown_session(&self, session_id: String) -> AgentFuture<Result<(), AgentError>>;
}

#[cfg(test)]
#[path = "contract_test.rs"]
mod tests;
