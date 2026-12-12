//! Codex app-server lifecycle and turn orchestration.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::Duration;

use ag_contracts::{PermissionMode, ReasoningLevel, SpeedMode, TurnUsage};
use ag_protocol::{
    ProtocolRequestProfile, SchemaRequiredPolicy, SessionTurnKind, TurnPrompt,
    TurnPromptContentPart,
};
use ag_session::AgentKind;
use ag_telemetry::{Context, FutureExt as _};
use serde_json::Value;
use tokio::sync::mpsc;

use super::super::stdio_transport::{AppServerRuntimeTransport, AppServerStdioTransport};
use super::{offline, policy, stream_parser, usage};
use crate::agent;
use crate::agent::usage::priced_turn_usage;
use crate::app_server::{
    AppServerError, AppServerStreamEvent, AppServerTurnRequest, TurnSteer, TurnSteeringInbox,
    steering,
};
use crate::app_server_transport::{self, extract_json_error_message, response_id_matches};
use crate::model::{reasoning, session};

/// Maximum time a completed turn waits for answers to its pending
/// `turn/steer` requests.
const PENDING_STEER_SETTLE_TIMEOUT: Duration = Duration::from_secs(5);

/// Host cause attached to an explicit compaction request.
#[derive(Clone)]
struct CompactionTrigger(&'static str);

/// Mutable runtime state required while a Codex app-server process is active.
pub(super) struct CodexRuntimeState {
    /// Startup policy used by the retained process.
    pub(super) execution_policy: ag_contracts::ExecutionPolicy,
    /// Session worktree folder used as the runtime cwd.
    pub(super) folder: PathBuf,
    /// Most recent input token count reported by the app-server.
    pub(super) latest_input_tokens: u64,
    /// Selected Codex model identifier.
    pub(super) model: String,
    /// Provider permission policy enforced for this runtime.
    pub(super) permission_mode: PermissionMode,
    /// Whether startup restored provider-native context.
    pub(super) restored_context: bool,
    /// Session-scoped Sync MCP descriptor wired into the runtime, if any.
    pub(super) sync_mcp: Option<ag_contracts::SessionMcpServer>,
    /// Active provider-native thread identifier.
    pub(super) thread_id: String,
    /// Tool environment the process started with, which its commands keep.
    pub(super) tool_environment: ag_contracts::ToolEnvironment,
    pub(super) usage: usage::UsageTracker,
}

impl CodexRuntimeState {
    /// Creates runtime state for one pending session bootstrap.
    pub(super) fn new(folder: PathBuf, model: String, permission_mode: PermissionMode) -> Self {
        Self {
            execution_policy: ag_contracts::ExecutionPolicy::default(),
            folder,
            latest_input_tokens: 0,
            model,
            permission_mode,
            restored_context: false,
            sync_mcp: None,
            thread_id: String::new(),
            tool_environment: ag_contracts::ToolEnvironment::default(),
            usage: usage::UsageTracker::default(),
        }
    }
}

/// Starts `codex app-server`, initializes it, and creates or resumes a
/// thread. An offline runtime starts with what [`runtime_command`] switches
/// off, and does not start when it cannot be listed.
pub(super) async fn start_runtime(
    request: &AppServerTurnRequest,
) -> Result<
    (
        app_server_transport::AppServerRuntimeChild,
        AppServerStdioTransport,
        CodexRuntimeState,
    ),
    AppServerError,
> {
    let command = runtime_command(request, offline::Listings::of(&request.folder)).await?;

    start_runtime_with_built_command(command, request).await
}

/// Builds the `codex app-server` command for `request`: for an offline
/// runtime, with every MCP server and every feature but the kept ones that
/// `listings` name switched off.
///
/// # Errors
/// Returns why an offline runtime cannot start, or why the execution
/// policy cannot be enforced.
pub(super) async fn runtime_command(
    request: &AppServerTurnRequest,
    listings: offline::Listings,
) -> Result<std::process::Command, AppServerError> {
    let mut overrides = offline::offline_overrides(request.permission_mode, listings)
        .await
        .map_err(|reason| {
            AppServerError::Provider(format!(
                "Codex did not start an offline turn, since its MCP servers and features could \
                 not be switched off: {reason}"
            ))
        })?;
    agent::execution_policy::validate(AgentKind::Codex, &request.execution_policy).map_err(
        |error| {
            AppServerError::Provider(format!(
                "Failed to build `codex app-server` command: {error}"
            ))
        },
    )?;

    let active_mcp = agent::sync_mcp::effective_sync_mcp(
        request.sync_mcp.as_ref(),
        &request.execution_policy,
        request.permission_mode,
    );
    if let Some(server) = active_mcp {
        let name = &server.name;
        overrides.push(format!(
            "mcp_servers.{name}.url={}",
            agent::app_server::toml_basic_string(&server.url)
        ));
        overrides.push(format!(
            "mcp_servers.{name}.bearer_token_env_var={}",
            agent::app_server::toml_basic_string(agent::sync_mcp::AGENTTY_SYNC_MCP_TOKEN_ENV)
        ));
        overrides.push(format!("mcp_servers.{name}.enabled=true"));
    }

    let mut command = agent::app_server::build_codex_app_server_command(
        &request.folder,
        &request.model,
        &request.execution_policy,
        &request.tool_environment,
        &overrides,
    );
    if let Some(server) = active_mcp {
        command.env(
            agent::sync_mcp::AGENTTY_SYNC_MCP_TOKEN_ENV,
            server.bearer_token.expose(),
        );
    }

    Ok(command)
}

/// Starts one pre-built Codex app-server command and bootstraps the session
/// runtime around its stdio streams.
pub(super) async fn start_runtime_with_built_command(
    command: std::process::Command,
    request: &AppServerTurnRequest,
) -> Result<
    (
        app_server_transport::AppServerRuntimeChild,
        AppServerStdioTransport,
        CodexRuntimeState,
    ),
    AppServerError,
> {
    let (mut child, stdin, stdout) =
        app_server_transport::spawn_runtime_command(command, "codex app-server")?;
    let mut transport = AppServerStdioTransport::new(
        stdin,
        stdout,
        "Codex app-server stdin is unavailable",
        "Failed reading Codex app-server stdout",
    );
    let mut state = CodexRuntimeState::new(
        request.folder.clone(),
        request.model.clone(),
        request.permission_mode,
    );

    state.execution_policy = request.execution_policy.clone();
    state.sync_mcp = agent::sync_mcp::effective_sync_mcp(
        request.sync_mcp.as_ref(),
        &request.execution_policy,
        request.permission_mode,
    )
    .cloned();
    state.tool_environment = request.tool_environment.clone();

    let bootstrap_result = async {
        initialize_runtime(&mut transport).await?;
        start_or_resume_thread(
            &mut transport,
            &state.folder,
            &state.model,
            request.provider_conversation_id.as_deref(),
            request.permission_mode,
            request.reasoning_level,
            request.speed_mode,
        )
        .await
    }
    .await;

    match bootstrap_result {
        Ok((thread_id, restored_context)) => {
            state.thread_id = thread_id;
            state.restored_context = restored_context;
            if restored_context {
                state.usage.resumed();
            }
            // The answer arrives during the first turn, which reads it; an
            // app server that never answers leaves usage metered.
            let _ = transport
                .write_json_line(state.usage.account_request())
                .await;

            Ok((child, transport, state))
        }
        Err(error) => {
            transport.close_stdin();
            app_server_transport::shutdown_child(&mut child).await;

            Err(error)
        }
    }
}

/// Sends the initialize handshake for one app-server process.
pub(super) async fn initialize_runtime<Transport: AppServerRuntimeTransport>(
    transport: &mut Transport,
) -> Result<(), AppServerError> {
    let initialize_id = format!("init-{}", uuid::Uuid::new_v4());
    let initialize_payload = serde_json::json!({
        "method": "initialize",
        "id": initialize_id,
        "params": {
            "clientInfo": {
                "name": "agentty",
                "title": "agentty",
                "version": env!("CARGO_PKG_VERSION")
            },
            "capabilities": {
                "experimentalApi": true,
                "optOutNotificationMethods": Value::Null
            }
        }
    });
    transport.write_json_line(initialize_payload).await?;
    transport.wait_for_response_line(initialize_id).await?;

    let runtime_initialized_payload = serde_json::json!({
        "method": "initialized",
        "params": {}
    });
    transport
        .write_json_line(runtime_initialized_payload)
        .await?;

    Ok(())
}

/// Restores a known thread when possible and otherwise starts a fresh thread.
///
/// Returns the active thread id plus a flag indicating whether provider
/// context was restored.
pub(super) async fn start_or_resume_thread<Transport: AppServerRuntimeTransport>(
    transport: &mut Transport,
    folder: &Path,
    model: &str,
    provider_conversation_id: Option<&str>,
    permission_mode: PermissionMode,
    reasoning_level: ReasoningLevel,
    speed_mode: SpeedMode,
) -> Result<(String, bool), AppServerError> {
    if let Some(provider_conversation_id) = provider_conversation_id
        && let Ok(thread_id) = resume_thread(
            transport,
            folder,
            provider_conversation_id,
            model,
            permission_mode,
            reasoning_level,
            speed_mode,
        )
        .await
    {
        return Ok((thread_id, true));
    }

    let thread_id = start_thread(
        transport,
        folder,
        model,
        permission_mode,
        reasoning_level,
        speed_mode,
    )
    .await?;

    Ok((thread_id, false))
}

/// Starts one Codex thread and returns its identifier.
pub(super) async fn start_thread<Transport: AppServerRuntimeTransport>(
    transport: &mut Transport,
    folder: &Path,
    model: &str,
    permission_mode: PermissionMode,
    reasoning_level: ReasoningLevel,
    speed_mode: SpeedMode,
) -> Result<String, AppServerError> {
    let thread_start_id = format!("thread-start-{}", uuid::Uuid::new_v4());
    let thread_start_payload = build_thread_start_payload(
        folder,
        model,
        permission_mode,
        reasoning_level,
        speed_mode,
        &thread_start_id,
    );

    transport.write_json_line(thread_start_payload).await?;
    let response_line = transport.wait_for_response_line(thread_start_id).await?;
    let response_value = serde_json::from_str::<Value>(&response_line).map_err(|error| {
        AppServerError::Provider(format!(
            "Failed to parse thread/start response JSON: {error}"
        ))
    })?;

    response_value
        .get("result")
        .and_then(|result| result.get("thread"))
        .and_then(|thread| thread.get("id"))
        .and_then(Value::as_str)
        .map(ToString::to_string)
        .ok_or_else(|| {
            AppServerError::Provider(
                "Codex app-server `thread/start` response does not include a thread id".to_string(),
            )
        })
}

/// Resumes one existing Codex thread and returns the active identifier.
pub(super) async fn resume_thread<Transport: AppServerRuntimeTransport>(
    transport: &mut Transport,
    folder: &Path,
    thread_id: &str,
    model: &str,
    permission_mode: PermissionMode,
    reasoning_level: ReasoningLevel,
    speed_mode: SpeedMode,
) -> Result<String, AppServerError> {
    let thread_resume_request_id = format!("thread-resume-{}", uuid::Uuid::new_v4());
    let thread_resume_payload = build_thread_resume_payload(
        folder,
        &thread_resume_request_id,
        thread_id,
        model,
        permission_mode,
        reasoning_level,
        speed_mode,
    );

    transport.write_json_line(thread_resume_payload).await?;
    let response_line = transport
        .wait_for_response_line(thread_resume_request_id)
        .await?;
    let response_value = serde_json::from_str::<Value>(&response_line).map_err(|error| {
        AppServerError::Provider(format!(
            "Failed to parse thread/resume response JSON: {error}"
        ))
    })?;

    response_value
        .get("result")
        .and_then(|result| result.get("thread"))
        .and_then(|thread| thread.get("id"))
        .and_then(Value::as_str)
        .map(ToString::to_string)
        .ok_or_else(|| {
            AppServerError::Provider(
                "Codex app-server `thread/resume` response does not include a thread id"
                    .to_string(),
            )
        })
}

/// Builds one `thread/start` request payload for a runtime folder.
pub(super) fn build_thread_start_payload(
    folder: &Path,
    model: &str,
    permission_mode: PermissionMode,
    reasoning_level: ReasoningLevel,
    speed_mode: SpeedMode,
    thread_start_id: &str,
) -> Value {
    serde_json::json!({
        "method": "thread/start",
        "id": thread_start_id,
        "params": {
            "model": model,
            "serviceTier": session::codex_service_tier(speed_mode),
            "cwd": folder.to_string_lossy(),
            "approvalPolicy": policy::approval_policy(permission_mode),
            "sandbox": policy::thread_sandbox_mode(permission_mode),
            "config": policy::thread_config(permission_mode, reasoning_level),
            "developerInstructions": ag_protocol::workspace_instructions(folder),
            "experimentalRawEvents": false,
            "persistExtendedHistory": false
        }
    })
}

/// Builds one `thread/resume` request payload.
pub(super) fn build_thread_resume_payload(
    folder: &Path,
    thread_resume_request_id: &str,
    thread_id: &str,
    model: &str,
    permission_mode: PermissionMode,
    reasoning_level: ReasoningLevel,
    speed_mode: SpeedMode,
) -> Value {
    serde_json::json!({
        "method": "thread/resume",
        "id": thread_resume_request_id,
        "params": {
            "threadId": thread_id,
            "model": model,
            "serviceTier": session::codex_service_tier(speed_mode),
            "approvalPolicy": policy::approval_policy(permission_mode),
            "sandbox": policy::thread_sandbox_mode(permission_mode),
            "config": policy::thread_config(permission_mode, reasoning_level),
            "developerInstructions": ag_protocol::workspace_instructions(folder),
            "experimentalRawEvents": false,
            "persistExtendedHistory": false
        }
    })
}

/// Per-turn request settings for one Codex turn.
#[derive(Clone, Copy)]
pub(super) struct CodexTurnOptions<'a> {
    /// Structured response contract enforced for this turn.
    pub(super) protocol_profile: ProtocolRequestProfile,
    /// Reasoning level sent to the runtime.
    pub(super) reasoning_level: ReasoningLevel,
    /// Session-turn kind that selects the optional answer fields; `None`
    /// offers them all.
    pub(super) session_turn_kind: Option<SessionTurnKind>,
    /// Response-speed preference sent to Codex.
    pub(super) speed_mode: SpeedMode,
    /// Inbox of user prompts delivered through `turn/steer`, when the turn
    /// accepts them.
    pub(super) steering: Option<&'a TurnSteeringInbox>,
}

/// Sends one turn prompt and waits for terminal completion notification.
pub(super) async fn run_turn_with_runtime<Transport: AppServerRuntimeTransport>(
    transport: &mut Transport,
    state: &mut CodexRuntimeState,
    prompt: impl Into<TurnPrompt>,
    options: CodexTurnOptions<'_>,
    stream_tx: mpsc::UnboundedSender<AppServerStreamEvent>,
) -> Result<(String, TurnUsage), AppServerError> {
    let CodexTurnOptions {
        protocol_profile,
        reasoning_level,
        session_turn_kind,
        speed_mode,
        steering,
    } = options;
    let prompt = prompt.into();
    // An attempt that starts over resends the steering prompts earlier
    // attempts of the same request accepted.
    let attempt_prompt = || match steering {
        Some(inbox) => inbox.prompt_with_accepted(&prompt),
        None => prompt.clone(),
    };
    let auto_compact_threshold = policy::auto_compact_input_token_threshold(&state.model);

    if state.latest_input_tokens >= auto_compact_threshold {
        let _ = stream_tx.send(AppServerStreamEvent::ProgressUpdate(
            "Compacting context".to_string(),
        ));
        send_compact_request(
            transport,
            &state.thread_id,
            &mut state.latest_input_tokens,
            &mut state.usage,
        )
        .with_context(Context::current().with_value(CompactionTrigger("proactive")))
        .await?;
        state.usage.clear_context();
    }

    let result = execute_turn_event_loop(
        transport,
        CodexTurnEventLoopInput {
            folder: &state.folder,
            model: &state.model,
            permission_mode: state.permission_mode,
            prompt: attempt_prompt(),
            protocol_profile,
            reasoning_level,
            session_turn_kind,
            speed_mode,
            steering,
            stream_tx: stream_tx.clone(),
            thread_id: &state.thread_id,
            turn_timeout: app_server_transport::TURN_TIMEOUT,
            usage_state: &mut state.usage,
        },
    )
    .await;

    match result {
        Ok(completion) => {
            state.latest_input_tokens = state.usage.latest_input.unwrap_or(0);

            Ok(completion)
        }
        Err(ref error) if stream_parser::is_context_window_exceeded_error(&error.to_string()) => {
            let _ = stream_tx.send(AppServerStreamEvent::ProgressUpdate(
                "Compacting context".to_string(),
            ));
            send_compact_request(
                transport,
                &state.thread_id,
                &mut state.latest_input_tokens,
                &mut state.usage,
            )
            .with_context(Context::current().with_value(CompactionTrigger("context_overflow")))
            .await?;
            state.usage.clear_context();

            let completion = execute_turn_event_loop(
                transport,
                CodexTurnEventLoopInput {
                    folder: &state.folder,
                    model: &state.model,
                    permission_mode: state.permission_mode,
                    prompt: attempt_prompt(),
                    protocol_profile,
                    reasoning_level,
                    session_turn_kind,
                    speed_mode,
                    steering,
                    stream_tx,
                    thread_id: &state.thread_id,
                    turn_timeout: app_server_transport::TURN_TIMEOUT,
                    usage_state: &mut state.usage,
                },
            )
            .await?;
            state.latest_input_tokens = state.usage.latest_input.unwrap_or(0);

            Ok(completion)
        }
        Err(error) => Err(error),
    }
}

/// Sends `thread/compact/start` and waits for compaction to complete.
pub(super) async fn send_compact_request<Transport: AppServerRuntimeTransport>(
    transport: &mut Transport,
    thread_id: &str,
    latest_input_tokens: &mut u64,
    usage: &mut usage::UsageTracker,
) -> Result<(), AppServerError> {
    send_compact_request_with_timeout(
        transport,
        thread_id,
        latest_input_tokens,
        usage,
        app_server_transport::TURN_TIMEOUT,
    )
    .await
}

/// Records the full `thread/compact/start` request and completion wait.
/// The completion wait uses the caller-provided timeout, and reads a pending
/// `account/read` answer into `usage` when one arrives meanwhile.
pub(super) async fn send_compact_request_with_timeout<Transport: AppServerRuntimeTransport>(
    transport: &mut Transport,
    thread_id: &str,
    latest_input_tokens: &mut u64,
    usage: &mut usage::UsageTracker,
    turn_timeout: Duration,
) -> Result<(), AppServerError> {
    let span = ag_telemetry::Span::operation("agent.compaction");
    span.attribute(
        "agentty.compaction.trigger",
        Context::current()
            .get::<CompactionTrigger>()
            .map_or("explicit", |trigger| trigger.0),
    );
    span.attribute("agentty.provider.operation.type", "compaction");
    span.attribute("agentty.timing.source", "lifecycle");
    span.run(
        async {
            let compact_id = format!("compact-{}", uuid::Uuid::new_v4());
            let compact_payload = serde_json::json!({
                "method": "thread/compact/start",
                "id": compact_id,
                "params": {
                    "threadId": thread_id
                }
            });

            transport.write_json_line(compact_payload).await?;

            tokio::time::timeout(turn_timeout, async {
                let mut is_acknowledged = false;
                loop {
                    let stdout_line =
                        read_required_stdout_line(transport, " during compaction").await?;
                    let Ok(response_value) = serde_json::from_str::<Value>(&stdout_line) else {
                        continue;
                    };
                    // The `account/read` answer can arrive before or after
                    // the acknowledgment, such as when a turn ended before
                    // it did.
                    if usage.observe_account(&response_value) {
                        continue;
                    }
                    if !is_acknowledged {
                        is_acknowledged = response_id_matches(&response_value, &compact_id);

                        continue;
                    }

                    if response_value.get("method").and_then(Value::as_str)
                        == Some("turn/completed")
                    {
                        let status = response_value
                            .get("params")
                            .and_then(|params| params.get("turn"))
                            .and_then(|turn| turn.get("status"))
                            .and_then(Value::as_str)
                            .unwrap_or("");

                        if status == "completed" {
                            *latest_input_tokens = 0;

                            return Ok(());
                        }

                        let error_message =
                            stream_parser::extract_turn_completed_error_message(&response_value)
                                .unwrap_or_else(|| "Compaction failed".to_string());

                        return Err(AppServerError::Provider(format!(
                            "Codex context compaction failed: {error_message}"
                        )));
                    }
                }
            })
            .await
            .map_err(|_| compaction_timeout_error(turn_timeout))?
        },
        |_| ag_telemetry::Outcome::Failed,
    )
    .await
}

/// Borrowed inputs used to start and monitor one Codex app-server turn.
pub(super) struct CodexTurnEventLoopInput<'a> {
    /// Worktree folder where the turn should execute.
    pub(super) folder: &'a Path,
    /// Model id requested for the turn.
    pub(super) model: &'a str,
    /// Provider permission policy enforced for this turn.
    pub(super) permission_mode: PermissionMode,
    /// Prompt payload sent to the runtime.
    pub(super) prompt: TurnPrompt,
    /// Structured response contract enforced for this turn.
    pub(super) protocol_profile: ProtocolRequestProfile,
    /// Reasoning level sent to the runtime.
    pub(super) reasoning_level: ReasoningLevel,
    /// Session-turn kind that selects the optional answer fields; `None`
    /// offers them all.
    pub(super) session_turn_kind: Option<SessionTurnKind>,
    /// Response-speed preference sent to Codex.
    pub(super) speed_mode: SpeedMode,
    /// Inbox of user prompts delivered through `turn/steer`, when the turn
    /// accepts them.
    pub(super) steering: Option<&'a TurnSteeringInbox>,
    /// Stream sender that receives progress and assistant chunks.
    pub(super) stream_tx: mpsc::UnboundedSender<AppServerStreamEvent>,
    /// Runtime thread id for the active provider conversation.
    pub(super) thread_id: &'a str,
    /// Maximum time to wait for the turn completion event.
    pub(super) turn_timeout: Duration,
    /// Retained cumulative usage baseline for this provider thread.
    pub(super) usage_state: &'a mut usage::UsageTracker,
}

/// Sends one `turn/start` request and processes events until completion or
/// the caller-provided timeout.
pub(super) async fn execute_turn_event_loop<Transport: AppServerRuntimeTransport>(
    transport: &mut Transport,
    input: CodexTurnEventLoopInput<'_>,
) -> Result<(String, TurnUsage), AppServerError> {
    let turn_start_id = write_turn_start_request(transport, &input).await?;
    let folder = input.folder;
    let permission_mode = input.permission_mode;
    let turn_timeout = input.turn_timeout;
    let mut state =
        CodexTurnEventLoopState::new(input.stream_tx, input.protocol_profile, input.thread_id);
    state.model = input.model.to_string();
    state.usage = input.usage_state.clone();
    state.usage.begin_turn();

    let steering = input.steering;
    let result = tokio::time::timeout(turn_timeout, async {
        loop {
            let response = match steering {
                Some(inbox) => tokio::select! {
                    biased;
                    response = read_turn_response_value(transport) => response?,
                    steer = inbox.next() => {
                        state.deliver_steer(transport, steer).await?;

                        continue;
                    }
                },
                None => read_turn_response_value(transport).await?,
            };
            // Blank and non-JSON lines carry no event.
            let Some(response_value) = response else {
                continue;
            };

            if let Some(turn_completion) = state
                .process_response(
                    transport,
                    permission_mode,
                    folder,
                    &turn_start_id,
                    response_value,
                )
                .await?
            {
                state.settle_pending_steers(transport).await;

                return Ok(turn_completion);
            }
        }
    })
    .await;
    state.usage.finish_turn();
    *input.usage_state = state.usage.clone();

    result.map_err(|_| turn_completed_timeout_error(turn_timeout))?
}

/// Mutable state carried across Codex app-server turn events.
struct CodexTurnEventLoopState {
    activity: agent::activity::ActivityObserver,
    active_phase: Option<String>,
    active_turn_id: Option<String>,
    assistant_messages: Vec<String>,
    completed_turn_usage: Option<(u64, u64)>,
    latest_stream_usage: Option<(u64, u64)>,
    /// Model the turn runs on, under which its usage is recorded.
    model: String,
    operation_trace: agent::trace::OperationTrace,
    /// Prompts awaiting `turn/steer` responses, keyed by request id.
    pending_steers: HashMap<String, TurnSteer>,
    protocol_profile: ProtocolRequestProfile,
    stream_tx: mpsc::UnboundedSender<AppServerStreamEvent>,
    thread_id: String,
    usage: usage::UsageTracker,
    waiting_for_handoff_turn_completion: bool,
}

impl CodexTurnEventLoopState {
    /// Creates empty turn-event state for one active app-server turn.
    fn new(
        stream_tx: mpsc::UnboundedSender<AppServerStreamEvent>,
        protocol_profile: ProtocolRequestProfile,
        thread_id: &str,
    ) -> Self {
        Self {
            activity: {
                let stream_tx = stream_tx.clone();
                agent::activity::ActivityObserver::new(move |activity| {
                    let _ = stream_tx.send(AppServerStreamEvent::Activity(activity));
                })
            },
            active_phase: None,
            active_turn_id: None,
            assistant_messages: Vec::new(),
            completed_turn_usage: None,
            latest_stream_usage: None,
            model: String::new(),
            operation_trace: agent::trace::OperationTrace::new(),
            pending_steers: HashMap::new(),
            protocol_profile,
            stream_tx,
            thread_id: thread_id.to_string(),
            usage: usage::UsageTracker::default(),
            waiting_for_handoff_turn_completion: false,
        }
    }

    /// Processes one app-server response and returns a completed turn when
    /// ready.
    async fn process_response<Transport: AppServerRuntimeTransport>(
        &mut self,
        transport: &mut Transport,
        permission_mode: PermissionMode,
        folder: &Path,
        turn_start_id: &str,
        response_value: Value,
    ) -> Result<Option<(String, TurnUsage)>, AppServerError> {
        if self.usage.observe_account(&response_value) {
            return Ok(None);
        }

        if response_id_matches(&response_value, turn_start_id) {
            self.process_turn_start_response(&response_value)?;

            return Ok(None);
        }

        if let Some(steer) = self.take_pending_steer(&response_value) {
            steer.acknowledge(steer_response_result(&response_value));

            return Ok(None);
        }

        if let Some(server_request_response) =
            policy::build_server_request_response(&response_value, permission_mode, folder)
        {
            transport.write_json_line(server_request_response).await?;

            return Ok(None);
        }

        self.process_stream_response(&response_value)
    }

    /// Sends one `turn/steer` request into the active turn.
    ///
    /// Before Codex reports the turn id there is nothing to steer, so the
    /// prompt is rejected and stays with its caller.
    async fn deliver_steer<Transport: AppServerRuntimeTransport>(
        &mut self,
        transport: &mut Transport,
        steer: TurnSteer,
    ) -> Result<(), AppServerError> {
        let Some(turn_id) = self.active_turn_id.as_deref() else {
            steer.acknowledge(Err(steering::turn_not_steerable_error()));

            return Ok(());
        };
        let request_id = format!("turn-steer-{}", uuid::Uuid::new_v4());
        let payload =
            build_turn_steer_payload(&request_id, &self.thread_id, turn_id, &steer.prompt);
        transport.write_json_line(payload).await?;
        self.pending_steers.insert(request_id, steer);

        Ok(())
    }

    /// Reads the answers to `turn/steer` requests still pending when the
    /// turn completed.
    ///
    /// Codex may report `turn/completed` before answering a steer it already
    /// applied to that turn. Dropping the prompt unanswered would report it as
    /// rejected, and its caller would send it again as a new turn. Prompts
    /// still unanswered after [`PENDING_STEER_SETTLE_TIMEOUT`] stay rejected,
    /// because they cannot be confirmed as delivered.
    async fn settle_pending_steers<Transport: AppServerRuntimeTransport>(
        &mut self,
        transport: &mut Transport,
    ) {
        let _ = tokio::time::timeout(PENDING_STEER_SETTLE_TIMEOUT, async {
            while !self.pending_steers.is_empty() {
                match read_turn_response_value(transport).await {
                    Ok(Some(response_value)) => {
                        if self.usage.observe_account(&response_value) {
                            continue;
                        }
                        if let Some(steer) = self.take_pending_steer(&response_value) {
                            steer.acknowledge(steer_response_result(&response_value));
                        }
                    }
                    Ok(None) => {}
                    Err(_) => return,
                }
            }
        })
        .await;
    }

    /// Removes the prompt answered by one `turn/steer` response.
    fn take_pending_steer(&mut self, response_value: &Value) -> Option<TurnSteer> {
        if response_value.get("method").is_some() {
            return None;
        }

        let request_id = response_value.get("id").and_then(Value::as_str)?;

        self.pending_steers.remove(request_id)
    }

    /// Updates state from the original `turn/start` response.
    fn process_turn_start_response(
        &mut self,
        response_value: &Value,
    ) -> Result<(), AppServerError> {
        if response_value.get("error").is_some() {
            return Err(AppServerError::Provider(
                extract_json_error_message(response_value).unwrap_or_else(|| {
                    "Codex app-server returned an error for `turn/start`".to_string()
                }),
            ));
        }

        if self.active_turn_id.is_none() {
            self.active_turn_id =
                stream_parser::extract_turn_id_from_turn_start_response(response_value);
            if self.active_turn_id.is_some() {
                self.waiting_for_handoff_turn_completion = false;
            }
        }

        Ok(())
    }

    /// Updates state from one stream event and returns the turn result when
    /// complete.
    fn process_stream_response(
        &mut self,
        response_value: &Value,
    ) -> Result<Option<(String, TurnUsage)>, AppServerError> {
        update_active_turn_tracking_for_response(
            response_value,
            &mut self.active_turn_id,
            &mut self.waiting_for_handoff_turn_completion,
        );
        let event_turn_id = response_value
            .get("params")
            .and_then(|params| params.get("turnId").or_else(|| params.get("turn_id")))
            .and_then(Value::as_str);
        let event_thread_id = response_value
            .get("params")
            .and_then(|params| params.get("threadId").or_else(|| params.get("thread_id")))
            .and_then(Value::as_str);
        if (event_thread_id.is_none() || event_thread_id == Some(self.thread_id.as_str()))
            && (event_turn_id.is_none() || event_turn_id == self.active_turn_id.as_deref())
        {
            self.operation_trace
                .observe(AgentKind::Codex, response_value);
            self.activity.observe(AgentKind::Codex, response_value);
            let reported = self
                .usage
                .observe(response_value, self.active_turn_id.as_deref());
            usage::update_turn_usage_from_response(
                response_value,
                self.active_turn_id.as_deref(),
                &mut self.completed_turn_usage,
                &mut self.latest_stream_usage,
            );
            if reported {
                let _ = self
                    .stream_tx
                    .send(AppServerStreamEvent::UsageUpdated(self.turn_usage()));
            }
        }
        stream_turn_content_from_response(
            response_value,
            &self.stream_tx,
            &mut self.assistant_messages,
            &mut self.active_phase,
        );

        if self.record_interrupted_completion(response_value) {
            return Ok(None);
        }

        self.completed_turn(response_value)
    }

    /// Records interrupted handoff completion events that are followed by
    /// another turn.
    fn record_interrupted_completion(&mut self, response_value: &Value) -> bool {
        if !stream_parser::is_interrupted_turn_completion_without_error(
            response_value,
            self.active_turn_id.as_deref(),
        ) {
            return false;
        }

        self.active_turn_id = None;
        self.waiting_for_handoff_turn_completion = true;

        true
    }

    /// Builds the final turn result when the runtime reports completion.
    fn completed_turn(
        &mut self,
        response_value: &Value,
    ) -> Result<Option<(String, TurnUsage)>, AppServerError> {
        let Some(turn_result) =
            stream_parser::parse_turn_completed(response_value, self.active_turn_id.as_deref())
        else {
            return Ok(None);
        };
        let event_thread_id = response_value
            .get("params")
            .and_then(|params| params.get("threadId"))
            .and_then(Value::as_str);
        if turn_result.is_ok()
            && (event_thread_id.is_none() || event_thread_id == Some(self.thread_id.as_str()))
        {
            self.operation_trace
                .observe_codex_completed_turn(response_value);
            self.activity.codex_completed_turn(response_value);
        }
        let completed_assistant_message = stream_parser::extract_turn_completed_agent_message(
            response_value,
            self.active_turn_id.as_deref(),
        );
        self.usage.record();
        let usage = self.turn_usage();
        self.usage.finish_turn();

        finalize_turn_completion(
            turn_result,
            completed_assistant_message.as_ref(),
            &self.assistant_messages,
            self.protocol_profile,
            &self.stream_tx,
            usage,
        )
        .map(Some)
    }

    /// Returns the turn's usage so far, priced at the `OpenAI` list price of
    /// its model, as an API equivalent under a `ChatGPT` plan login: the
    /// cumulative counters' turn total, else the usage `turn/completed` or
    /// the latest request reported.
    fn turn_usage(&self) -> TurnUsage {
        let fallback = self.completed_turn_usage.or(self.latest_stream_usage);

        priced_turn_usage(
            self.usage.turn_usage(fallback),
            &self.model,
            AgentKind::Codex,
            self.usage.billing(),
        )
    }
}

/// Reads the next non-empty JSON response from Codex app-server stdout.
async fn read_turn_response_value<Transport: AppServerRuntimeTransport>(
    transport: &mut Transport,
) -> Result<Option<Value>, AppServerError> {
    let stdout_line =
        read_required_stdout_line(transport, " before `turn/completed` was received").await?;
    let trimmed_line = stdout_line.trim();
    if trimmed_line.is_empty() {
        return Ok(None);
    }

    Ok(serde_json::from_str::<Value>(trimmed_line).ok())
}

/// Writes the initial `turn/start` request and returns its request id.
async fn write_turn_start_request<Transport: AppServerRuntimeTransport>(
    transport: &mut Transport,
    input: &CodexTurnEventLoopInput<'_>,
) -> Result<String, AppServerError> {
    let turn_start_id = format!("turn-start-{}", uuid::Uuid::new_v4());
    let turn_start_payload = build_turn_start_payload(&CodexTurnStartPayloadInput {
        folder: input.folder,
        model: input.model,
        permission_mode: input.permission_mode,
        prompt: input.prompt.clone(),
        protocol_profile: input.protocol_profile,
        reasoning_level: input.reasoning_level,
        session_turn_kind: input.session_turn_kind,
        speed_mode: input.speed_mode,
        thread_id: input.thread_id,
        turn_start_id: &turn_start_id,
    });
    transport.write_json_line(turn_start_payload).await?;

    Ok(turn_start_id)
}

/// Inputs required to build one Codex `turn/start` payload.
pub(super) struct CodexTurnStartPayloadInput<'a> {
    /// Worktree folder where the turn executes.
    pub(super) folder: &'a Path,
    /// Provider model identifier.
    pub(super) model: &'a str,
    /// Provider permission policy enforced for the turn.
    pub(super) permission_mode: PermissionMode,
    /// Structured prompt content sent to Codex.
    pub(super) prompt: TurnPrompt,
    /// Structured response contract enforced for this turn.
    pub(super) protocol_profile: ProtocolRequestProfile,
    /// Requested Codex reasoning effort.
    pub(super) reasoning_level: ReasoningLevel,
    /// Session-turn kind that selects the optional answer fields; `None`
    /// offers them all.
    pub(super) session_turn_kind: Option<SessionTurnKind>,
    /// Requested Codex service speed.
    pub(super) speed_mode: SpeedMode,
    /// Active provider thread identifier.
    pub(super) thread_id: &'a str,
    /// Request identifier for the turn-start response.
    pub(super) turn_start_id: &'a str,
}

/// Builds one `turn/start` request payload for the active thread.
pub(super) fn build_turn_start_payload(input: &CodexTurnStartPayloadInput<'_>) -> Value {
    serde_json::json!({
        "method": "turn/start",
        "id": input.turn_start_id,
        "params": {
            "threadId": input.thread_id,
            "input": build_turn_input_items(&input.prompt),
            "cwd": input.folder.to_string_lossy(),
            "approvalPolicy": policy::approval_policy(input.permission_mode),
            "sandboxPolicy": policy::turn_sandbox_policy(input.permission_mode),
            "model": input.model,
            "serviceTier": session::codex_service_tier(input.speed_mode),
            "effort": reasoning::codex(input.reasoning_level),
            "summary": Value::Null,
            "agent_profile": Value::Null,
            "outputSchema": agent::backend::answer_schema(
                input.protocol_profile,
                input.session_turn_kind,
                SchemaRequiredPolicy::AllProperties,
            )
        }
    })
}

/// Builds one `turn/steer` request appending user input to the active turn.
///
/// `expectedTurnId` makes Codex reject the input when that turn already
/// ended, instead of starting another turn with it.
pub(super) fn build_turn_steer_payload(
    request_id: &str,
    thread_id: &str,
    turn_id: &str,
    prompt: &TurnPrompt,
) -> Value {
    serde_json::json!({
        "method": "turn/steer",
        "id": request_id,
        "params": {
            "threadId": thread_id,
            "input": build_turn_input_items(prompt),
            "expectedTurnId": turn_id
        }
    })
}

/// Maps one `turn/steer` response to the steering acknowledgement.
fn steer_response_result(response_value: &Value) -> Result<(), AppServerError> {
    if response_value.get("error").is_none() {
        return Ok(());
    }

    Err(AppServerError::Provider(
        extract_json_error_message(response_value)
            .unwrap_or_else(|| "Codex rejected the message for the running turn".to_string()),
    ))
}

/// Builds ordered Codex `turn/start` input items from one structured prompt
/// payload.
pub(super) fn build_turn_input_items(prompt: &TurnPrompt) -> Vec<Value> {
    if !prompt.has_attachments() {
        return vec![serde_json::json!({
            "type": "text",
            "text": prompt.text,
            "text_elements": []
        })];
    }

    let mut input_items = Vec::new();
    for content_part in prompt.content_parts() {
        match content_part {
            TurnPromptContentPart::Text(text) => push_text_input_item(&mut input_items, text),
            TurnPromptContentPart::Attachment(attachment)
            | TurnPromptContentPart::OrphanAttachment(attachment) => {
                input_items.push(build_local_image_input_item(&attachment.local_image_path));
            }
        }
    }

    input_items
}

/// Appends one non-empty Codex text input item.
pub(super) fn push_text_input_item(input_items: &mut Vec<Value>, text: &str) {
    if text.is_empty() {
        return;
    }

    input_items.push(serde_json::json!({
        "type": "text",
        "text": text,
        "text_elements": []
    }));
}

/// Builds one Codex `localImage` input item using a plain filesystem path
/// string.
pub(super) fn build_local_image_input_item(local_image_path: &Path) -> Value {
    serde_json::json!({
        "type": "localImage",
        "path": local_image_path.to_string_lossy().into_owned()
    })
}

/// Builds a stable timeout error for compaction completion waits.
pub(super) fn compaction_timeout_error(turn_timeout: Duration) -> AppServerError {
    AppServerError::Provider(format!(
        "Timed out waiting for Codex app-server compaction to complete after {} seconds",
        turn_timeout.as_secs()
    ))
}

/// Builds a stable timeout error for turn completion waits.
pub(super) fn turn_completed_timeout_error(turn_timeout: Duration) -> AppServerError {
    AppServerError::Provider(format!(
        "Timed out waiting for Codex app-server `turn/completed` after {} seconds",
        turn_timeout.as_secs()
    ))
}

/// Updates active turn tracking from one response notification.
fn update_active_turn_tracking_for_response(
    response_value: &Value,
    active_turn_id: &mut Option<String>,
    waiting_for_handoff_turn_completion: &mut bool,
) {
    if active_turn_id.is_some() {
        return;
    }

    if let Some(turn_id) =
        stream_parser::extract_turn_id_from_turn_started_notification(response_value)
    {
        *active_turn_id = Some(turn_id);
        *waiting_for_handoff_turn_completion = false;

        return;
    }

    if let Some(turn_id) = stream_parser::extract_handoff_turn_id_from_completion(
        response_value,
        active_turn_id.as_deref(),
        *waiting_for_handoff_turn_completion,
    ) {
        *active_turn_id = Some(turn_id);
    }
}

/// Streams progress updates plus assistant delta/completed items from one
/// response.
fn stream_turn_content_from_response(
    response_value: &Value,
    stream_tx: &mpsc::UnboundedSender<AppServerStreamEvent>,
    assistant_messages: &mut Vec<String>,
    active_phase: &mut Option<String>,
) {
    if let Some(progress) = stream_parser::extract_item_started_progress(response_value) {
        let _ = stream_tx.send(AppServerStreamEvent::ProgressUpdate(progress));
    }

    if let Some(agent_message) = stream_parser::extract_agent_message_delta(response_value) {
        emit_phase_progress_update(stream_tx, active_phase, agent_message.phase.as_deref());

        let _ = stream_tx.send(AppServerStreamEvent::AssistantMessage {
            is_delta: true,
            message: agent_message.message,
            phase: agent_message.phase,
        });
    }

    if let Some(agent_message) = stream_parser::extract_agent_message(response_value) {
        emit_phase_progress_update(stream_tx, active_phase, agent_message.phase.as_deref());

        let _ = stream_tx.send(AppServerStreamEvent::AssistantMessage {
            is_delta: false,
            message: agent_message.message.clone(),
            phase: agent_message.phase.clone(),
        });
        assistant_messages.push(agent_message.message);
    }
}

/// Emits a phase progress event when an assistant item reports a new phase.
///
/// Items without a phase label leave the active phase unchanged.
fn emit_phase_progress_update(
    stream_tx: &mpsc::UnboundedSender<AppServerStreamEvent>,
    active_phase: &mut Option<String>,
    phase: Option<&str>,
) {
    let Some(phase) = phase else {
        return;
    };
    if active_phase.as_deref() == Some(phase) {
        return;
    }

    *active_phase = Some(phase.to_string());
    let _ = stream_tx.send(AppServerStreamEvent::ProgressUpdate(format!(
        "Phase: {phase}"
    )));
}

/// Finalizes one parsed `turn/completed` result into the normalized turn
/// response tuple.
fn finalize_turn_completion(
    turn_result: Result<(), String>,
    completed_assistant_message: Option<&stream_parser::ExtractedAgentMessage>,
    assistant_messages: &[String],
    protocol_profile: ProtocolRequestProfile,
    stream_tx: &mpsc::UnboundedSender<AppServerStreamEvent>,
    usage: TurnUsage,
) -> Result<(String, TurnUsage), AppServerError> {
    match turn_result {
        Ok(()) => {
            let assistant_message = completed_assistant_message.map_or_else(
                || {
                    stream_parser::preferred_completed_assistant_message(
                        assistant_messages,
                        protocol_profile,
                    )
                },
                |message| message.message.clone(),
            );

            Ok((assistant_message, usage))
        }
        Err(error) => {
            let streamed_error = format!("[Codex app-server] {error}");
            let _ = stream_tx.send(AppServerStreamEvent::AssistantMessage {
                is_delta: false,
                message: streamed_error,
                phase: None,
            });

            Err(AppServerError::Provider(error))
        }
    }
}

/// Reads the next stdout line from the app-server runtime.
async fn read_required_stdout_line<'scope, Transport: AppServerRuntimeTransport>(
    transport: &'scope mut Transport,
    context: &'scope str,
) -> Result<String, AppServerError> {
    transport
        .next_stdout()
        .await
        .map_err(AppServerError::from)?
        .ok_or_else(|| AppServerError::Provider(format!("Codex app-server terminated{context}")))
}

#[cfg(test)]
#[path = "lifecycle_test.rs"]
mod tests;
