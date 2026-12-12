//! CLI subprocess [`AgentChannel`] adapter.
//!
//! Spawns a provider CLI process per turn, streams stdout line-by-line as
//! [`TurnEvent`]s, and parses the final process output when the process exits.

use std::collections::HashMap;
use std::path::Path;
use std::sync::{Arc, Mutex};

use ag_contracts::{
    AgentChannel, AgentError, AgentFuture, SessionRef, StartSessionRequest, TurnEvent, TurnRequest,
    TurnResult, UsageCheckpoint,
};
use ag_protocol::{
    AgentResponse, ProtocolRequestProfile, QuestionItem, TurnPrompt, build_protocol_repair_prompt,
};
use ag_session::AgentKind;
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

use crate::agent::claude_usage::{self, ClaudeUsageMeter};
use crate::agent::cli::error;
use crate::agent::cli::execution::{
    self, CliExecutionError, CliExecutionObserver, CliExitStatus, CliStdoutPayload,
};
use crate::agent::usage::{cli_turn_usage, priced_turn_usage};
use crate::agent::{self as agent, AgentBackend, BuildCommandRequest, ParsedResponse};
use crate::app_server::steering::{self, TurnSteeringRegistry};

/// [`AgentChannel`] adapter that spawns one CLI subprocess per agent turn.
///
/// Stdout line payloads are classified by
/// [`agent::parse_stream_payload`] and transient loader updates are
/// forwarded as [`TurnEvent::ThoughtDelta`]. A kill signal transitions the
/// turn to a failed state with a `[Stopped]` banner. A spawn failure is
/// surfaced through [`AgentError`].
pub(crate) struct CliAgentChannel {
    /// Active turns whose provider resources belong to this adapter.
    active: Arc<Mutex<HashMap<String, CancellationToken>>>,
    /// Provider-specific command builder.
    backend: Arc<dyn AgentBackend>,
    /// Provider family used for stream and response parsing.
    kind: AgentKind,
    /// Steering inboxes of running session turns for steerable providers.
    steering: TurnSteeringRegistry,
}

impl CliAgentChannel {
    /// Creates a CLI channel backed by the given pre-built backend.
    ///
    /// Channel factories use this helper so transport selection can be done
    /// once before constructing the concrete channel. Tests also use it to
    /// inject a [`MockAgentBackend`] that controls command construction and
    /// process spawning without relying on a real provider binary.
    pub(crate) fn with_backend(backend: Arc<dyn agent::AgentBackend>, kind: AgentKind) -> Self {
        Self {
            active: Arc::default(),
            backend,
            kind,
            steering: TurnSteeringRegistry::default(),
        }
    }
}

/// Retains cancellation ownership until the execution future is dropped.
struct CliTurnLease {
    active: Arc<Mutex<HashMap<String, CancellationToken>>>,
    session_id: String,
}

impl CliTurnLease {
    fn acquire(
        active: Arc<Mutex<HashMap<String, CancellationToken>>>,
        session_id: String,
        cancellation: CancellationToken,
    ) -> Result<Self, AgentError> {
        {
            let mut turns = active
                .lock()
                .map_err(|error| AgentError::Runtime(error.to_string()))?;
            if turns.contains_key(&session_id) {
                return Err(AgentError::Runtime(
                    "Session already has an active turn".to_string(),
                ));
            }
            turns.insert(session_id.clone(), cancellation);
        }
        Ok(Self { active, session_id })
    }
}

impl Drop for CliTurnLease {
    fn drop(&mut self) {
        if let Ok(mut turns) = self.active.lock() {
            turns.remove(&self.session_id);
        }
    }
}

/// Model, folder, and usage meter of a Claude Code turn whose live usage is
/// forwarded.
struct LiveClaudeUsage {
    /// Unknown checkpoint of the folder the turn runs in.
    checkpoint: UsageCheckpoint,
    /// Usage meter folding the turn's stream events.
    meter: Mutex<ClaudeUsageMeter>,
    /// Model the turn requested.
    model: String,
}

/// Bridges raw CLI execution observations into session turn events.
struct CliTurnObserver {
    activity: Mutex<agent::activity::ActivityObserver>,
    /// Session event sink receiving PID and thought updates.
    events: mpsc::UnboundedSender<TurnEvent>,
    /// Provider family used to classify streamed stdout lines.
    kind: AgentKind,
    /// Whether ordinary loader text may be forwarded for this attempt.
    show_progress: bool,
    /// Model and usage of a turn whose live usage is forwarded as
    /// [`TurnEvent::UsageUpdated`]; only Claude Code reports usage while a
    /// turn runs. Live updates carry the main-loop usage at list price, or
    /// no price while the run's billing is undetermined; the turn result
    /// replaces it with Claude Code's own per-model figures. Live updates
    /// also carry the unknown checkpoint of the turn's folder, so a failed
    /// turn that stores them does not leave a checkpoint from before it.
    usage: Option<LiveClaudeUsage>,
}

impl CliTurnObserver {
    fn new(events: mpsc::UnboundedSender<TurnEvent>, kind: AgentKind, show_progress: bool) -> Self {
        let activity_events = events.clone();

        Self {
            activity: Mutex::new(agent::activity::ActivityObserver::new(move |activity| {
                let _ = activity_events.send(TurnEvent::Activity(activity));
            })),
            events,
            kind,
            show_progress,
            usage: None,
        }
    }

    /// Forwards the live usage of a Claude Code turn on `model` run in
    /// `folder`.
    fn with_usage(mut self, model: &str, folder: &Path) -> Self {
        if self.kind == AgentKind::Claude {
            self.usage = Some(LiveClaudeUsage {
                checkpoint: claude_usage::unknown_checkpoint(folder),
                meter: Mutex::default(),
                model: model.to_string(),
            });
        }

        self
    }

    /// Folds one stdout event into the turn's usage and forwards the usage
    /// when the event reported some.
    fn forward_usage(&self, event: &serde_json::Value) {
        let Some(live) = &self.usage else {
            return;
        };
        let mut meter = live
            .meter
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if meter.observe(event) {
            let mut usage = priced_turn_usage(
                meter.usage(),
                &live.model,
                self.kind,
                meter.known_billing().unwrap_or_default(),
            );
            usage.checkpoint = Some(live.checkpoint.clone());
            // A run without an API key may still turn out plan-billed once
            // its result names the provider, so until then its live usage
            // carries tokens without a figure that could flip from a charge
            // to an API equivalent.
            if meter.known_billing().is_none() {
                for model_usage in &mut usage.models {
                    model_usage.cost = None;
                }
            }
            let _ = self.events.send(TurnEvent::UsageUpdated(usage));
        }
    }
}

impl CliExecutionObserver for CliTurnObserver {
    fn pid_updated(&self, child_pid: Option<u32>) {
        let _ = self.events.send(TurnEvent::PidUpdate(child_pid));
    }

    fn credentials_resolved(&self, uses_alternate_credentials: bool) {
        if let Some(live) = &self.usage {
            live.meter
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .set_alternate_credentials(uses_alternate_credentials);
        }
    }

    fn stdout_line(&self, _line: &str, payload: &CliStdoutPayload) {
        if let Some(value) = payload.exact() {
            self.activity
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .observe(self.kind, value);
            self.forward_usage(value);
        }
        if !self.show_progress {
            return;
        }
        let Some((text, is_response_content)) = payload
            .trimmed()
            .and_then(|value| agent::parse_stream_payload(self.kind, value))
        else {
            return;
        };
        if is_response_content {
            return;
        }

        let trimmed_text = text.trim();
        if trimmed_text.is_empty() {
            return;
        }

        let _ = self
            .events
            .send(TurnEvent::ThoughtDelta(trimmed_text.to_string()));
    }
}

/// Builds the provider backend command request for one CLI turn.
fn build_command_request<'a>(
    request: &'a TurnRequest,
    prompt_text: &'a str,
) -> BuildCommandRequest<'a> {
    BuildCommandRequest {
        execution_policy: &request.execution_policy,
        attachments: &request.prompt.attachments,
        folder: &request.folder,
        main_checkout_root: request.main_checkout_root.as_deref(),
        replay_transcript: request.continuation.replay_transcript(),
        model: &request.model,
        permission_mode: request.permission_mode,
        agent_profile_prompt: request.agent_profile.current(),
        agent_profile_update: request.agent_profile.update(),
        prompt: prompt_text,
        reasoning_level: request.reasoning_level,
        request_kind: &request.request_kind,
        session_turn_kind: Some(request.session_turn_kind),
        speed_mode: request.speed_mode,
        sync_mcp_config_path: None,
        sync_mcp_name: None,
        tool_environment: &request.tool_environment,
    }
}

impl AgentChannel for CliAgentChannel {
    /// Returns a [`SessionRef`] immediately; CLI turns are stateless.
    fn start_session(
        &self,
        req: StartSessionRequest,
    ) -> AgentFuture<Result<SessionRef, AgentError>> {
        let session_id = req.session_id;

        Box::pin(async move { Ok(SessionRef { session_id }) })
    }

    /// Spawns a CLI process for the turn and streams its output as events.
    ///
    /// Stdout lines are parsed with the provider-specific stream parser and
    /// loader-oriented interim text is forwarded as
    /// [`TurnEvent::ThoughtDelta`]. After the process exits, usage
    /// statistics are extracted from the raw stdout/stderr and the final
    /// parsed response is returned in [`TurnResult`].
    ///
    /// # Errors
    /// Returns [`AgentError`] when command construction fails, the process
    /// cannot be spawned, or the process is killed by a signal.
    fn run_turn(
        &self,
        session_id: String,
        req: TurnRequest,
        events: mpsc::UnboundedSender<TurnEvent>,
    ) -> AgentFuture<Result<TurnResult, AgentError>> {
        let kind = self.kind;
        let backend = Arc::clone(&self.backend);
        let active = Arc::clone(&self.active);
        let steering_registry = self.steering.clone();

        Box::pin(async move {
            let cancellation = CancellationToken::new();
            let lease = CliTurnLease::acquire(active, session_id.clone(), cancellation.clone())?;
            // Register steering only once this turn owns the session, so a
            // rejected concurrent turn cannot replace the running turn's inbox.
            let steering = (agent::supports_turn_steering(kind)
                && req.request_kind.protocol_profile() == ProtocolRequestProfile::SessionTurn)
                .then(|| steering_registry.register(&session_id));
            let execution = async {
                let mut req = req;
                req.prompt = agent::session_turn_prompt(&req).map_err(AgentError::from)?;
                let prompt_text = req.prompt.agent_text();
                let replay = agent::replay::ReplayContext::prepare(
                    req.folder.clone(),
                    req.continuation.replay_transcript().map(str::to_owned),
                )
                .await
                .map_err(|error| AgentError::Backend(error.to_string()))?;
                let sync_mcp_config = if kind == AgentKind::Claude {
                    agent::sync_mcp::effective_sync_mcp(
                        req.sync_mcp.as_ref(),
                        &req.execution_policy,
                        req.permission_mode,
                    )
                    .map(agent::sync_mcp::write_claude_mcp_config)
                    .transpose()?
                } else {
                    None
                };
                let mut build_request = build_command_request(&req, &prompt_text);
                build_request.replay_transcript = replay.text.as_deref();
                build_request.sync_mcp_config_path =
                    sync_mcp_config.as_ref().map(tempfile::NamedTempFile::path);
                build_request.sync_mcp_name =
                    req.sync_mcp.as_ref().map(|server| server.name.as_str());
                let observer = CliTurnObserver::new(events.clone(), kind, true)
                    .with_usage(&req.model, &req.folder);
                if let Some(budget) = &req.provider_call_budget {
                    budget
                        .consume()
                        .map_err(|error| AgentError::Backend(error.to_string()))?;
                }
                let output = execution::execute_cli_command(
                    backend.as_ref(),
                    kind,
                    build_request,
                    &observer,
                    None,
                    steering
                        .as_ref()
                        .and_then(|steering| agent::cli_turn_steering(kind, steering.inbox())),
                )
                .await
                .map_err(map_cli_turn_execution_error)?;

                match output.exit_status {
                    CliExitStatus::Signaled(_) => {
                        return Err(AgentError::Backend(
                            "[Stopped] Agent interrupted by user.".to_string(),
                        ));
                    }
                    CliExitStatus::NonZero(exit_code) => {
                        return Err(format_cli_turn_exit_error(
                            kind,
                            exit_code,
                            &output.stdout,
                            &output.stderr,
                        ));
                    }
                    CliExitStatus::Success => {}
                }

                let parsed = agent::parse_execution_output(kind, &output);
                let delivered_steers = steering
                    .as_ref()
                    .map_or(0, |steering| steering.inbox().accepted_count());

                complete_cli_turn(kind, parsed, delivered_steers, &req, &backend, &events).await
            };
            let result = tokio::select! {
                result = execution => result,
                () = cancellation.cancelled() => Err(AgentError::InterruptedByUser("[Stopped] Session interrupted by user.".to_string())),
            };
            drop(steering);
            drop(lease);
            result
        })
    }

    /// Writes one prompt into the session's running CLI turn through stdin.
    fn steer_turn(
        &self,
        session_id: String,
        prompt: TurnPrompt,
    ) -> AgentFuture<Result<(), AgentError>> {
        let acknowledgement = self.steering.submit(&session_id, prompt);

        Box::pin(async move {
            steering::await_acknowledgement(acknowledgement)
                .await
                .map_err(|error| AgentError::Runtime(error.to_string()))
        })
    }

    /// Cancels the owned execution; subprocess cleanup follows future drop.
    fn shutdown_session(&self, session_id: String) -> AgentFuture<Result<(), AgentError>> {
        let active = Arc::clone(&self.active);
        Box::pin(async move {
            let turns = active
                .lock()
                .map_err(|error| AgentError::Runtime(error.to_string()))?;
            if let Some(cancellation) = turns.get(&session_id) {
                cancellation.cancel();
            }
            Ok(())
        })
    }
}

/// Returns the position, among `contents`, of the result that is the turn's
/// primary answer: the one that must follow the protocol, repaired when it
/// does not, for the turn to succeed. Every other result is a follow-up,
/// kept as plain text when it cannot be repaired.
///
/// A run that read steering prompts answers with its first result, as each
/// later one may answer a prompt. A run that read only the turn's prompt
/// answers with its newest result that follows the protocol, or its newest
/// when none does, so prose after a valid answer cannot fail the turn.
/// Results of turns Claude Code started for a notification are passed over
/// there, as they answer no prompt, unless the run has no other result.
fn primary_result_index(
    kind: AgentKind,
    parsed: &ParsedResponse,
    contents: &[&str],
    delivered_steers: usize,
    protocol_profile: ProtocolRequestProfile,
) -> usize {
    if delivered_steers > 0 || contents.len() == 1 {
        return 0;
    }

    let is_notification_turn = |index: usize| {
        parsed
            .notification_turns
            .get(index)
            .copied()
            .unwrap_or(false)
    };
    let only_notification_turns = (0..contents.len()).all(is_notification_turn);
    let candidates = contents
        .iter()
        .enumerate()
        .filter(|(index, _)| only_notification_turns || !is_notification_turn(*index))
        .collect::<Vec<_>>();

    candidates
        .iter()
        .rev()
        .find(|(_, content)| agent::parse_turn_response(kind, content, protocol_profile).is_ok())
        .or(candidates.last())
        .map_or(0, |(index, _)| *index)
}

/// Turns the parsed output of a successful CLI turn into its result: every
/// result of the run joined in order by [`join_turn_responses`], with the
/// one [`primary_result_index`] picks repaired when it misses the protocol,
/// and the usage of the turn's process and its repairs. No result is
/// dropped: a later one may answer a steering prompt or carry the outcome of
/// a background task, so only repeated answers and questions are left out.
///
/// # Errors
/// Returns an error when the primary answer fails protocol parsing and
/// repair.
async fn complete_cli_turn(
    kind: AgentKind,
    parsed: ParsedResponse,
    delivered_steers: usize,
    req: &TurnRequest,
    backend: &Arc<dyn AgentBackend>,
    events: &mpsc::UnboundedSender<TurnEvent>,
) -> Result<TurnResult, AgentError> {
    let mut repairs = Vec::new();
    let contents = std::iter::once(&parsed.content)
        .chain(&parsed.follow_up_contents)
        .map(String::as_str)
        .collect::<Vec<_>>();
    let primary = primary_result_index(
        kind,
        &parsed,
        &contents,
        delivered_steers,
        req.request_kind.protocol_profile(),
    );
    let primary_content = contents.get(primary).copied().unwrap_or_default();
    let primary_response =
        parse_or_repair_cli_response(kind, primary_content, req, backend, events, &mut repairs)
            .await?;
    let mut responses = vec![(primary, primary_response)];
    for (index, follow_up_content) in contents.iter().enumerate() {
        if index == primary {
            continue;
        }
        let follow_up = parse_or_keep_follow_up_response(
            kind,
            follow_up_content,
            req,
            backend,
            events,
            &mut repairs,
        )
        .await;
        responses.push((index, follow_up));
    }
    responses.sort_by_key(|(index, _)| *index);
    let assistant_message =
        join_turn_responses(responses.into_iter().map(|(_, response)| response));
    let runs = std::iter::once(&parsed).chain(&repairs).collect::<Vec<_>>();

    Ok(TurnResult {
        assistant_message,
        context_reset: false,
        harness_report: None,
        provider_conversation_id: None,
        usage: cli_turn_usage(
            kind,
            &req.model,
            &req.request_kind,
            &req.folder,
            req.continuation.usage_checkpoint(),
            &runs,
        ),
    })
}

/// Parses one follow-up reply, keeping its raw text when neither the strict
/// parse nor the repair retry produces a protocol response.
///
/// The primary answer is already valid and the steer that caused the
/// follow-up was already accepted, so a malformed follow-up must not fail
/// the turn and discard both replies.
async fn parse_or_keep_follow_up_response(
    kind: AgentKind,
    content: &str,
    req: &TurnRequest,
    backend: &Arc<dyn AgentBackend>,
    events: &mpsc::UnboundedSender<TurnEvent>,
    repairs: &mut Vec<ParsedResponse>,
) -> AgentResponse {
    match parse_or_repair_cli_response(kind, content, req, backend, events, repairs).await {
        Ok(follow_up) => follow_up,
        Err(error) => {
            let _ = events.send(TurnEvent::ThoughtDelta(format!(
                "Kept a follow-up reply as plain text: {error}"
            )));

            AgentResponse::plain(content.trim())
        }
    }
}

/// Joins the replies of one run, oldest first, into the turn's response.
///
/// An answer that repeats an earlier one, compared after trimming, is left
/// out: Claude Code restates its reply when a background task notifies it
/// after the turn ended. The rest of each reply is appended as
/// [`append_follow_up_response`] describes.
fn join_turn_responses(responses: impl IntoIterator<Item = AgentResponse>) -> AgentResponse {
    let mut joined = AgentResponse::plain("");
    let mut kept_answers: Vec<String> = Vec::new();
    for mut response in responses {
        let answer = response.answer.trim().to_string();
        if kept_answers.contains(&answer) {
            response.answer.clear();
        } else {
            kept_answers.push(answer);
        }
        append_follow_up_response(&mut joined, response);
    }

    joined
}

/// Appends the reply of a follow-up turn the same run answered, such as a
/// steering prompt Claude read after its turn ended, so neither reply is lost.
/// The follow-up's graph directives come after the primary's, and the host
/// bounds the joined list as one response's. A question the response already
/// asks, with the same text and options once trimmed, is not asked again.
fn append_follow_up_response(response: &mut AgentResponse, follow_up: AgentResponse) {
    let AgentResponse {
        answer,
        graph_directives,
        notes,
        questions,
        review_comment_outcomes,
    } = follow_up;
    if !answer.trim().is_empty() {
        if !response.answer.trim().is_empty() {
            response.answer.push_str("\n\n");
        }
        response.answer.push_str(&answer);
    }
    response.graph_directives.extend(graph_directives);
    response.notes.extend(notes);
    for question in questions {
        if !response
            .questions
            .iter()
            .any(|asked| is_same_question(asked, &question))
        {
            response.questions.push(question);
        }
    }
    response
        .review_comment_outcomes
        .extend(review_comment_outcomes);
}

/// Returns whether two questions ask the same thing: the same text and the
/// same options in the same order, compared after trimming.
fn is_same_question(first: &QuestionItem, second: &QuestionItem) -> bool {
    first.text.trim() == second.text.trim()
        && first
            .options
            .iter()
            .map(|option| option.trim())
            .eq(second.options.iter().map(|option| option.trim()))
}

/// Parses one CLI turn response strictly, falling back to a single
/// protocol-repair retry when the initial parse fails.
///
/// When repair is attempted, a concise [`TurnEvent::ThoughtDelta`] is emitted
/// so the user can see that schema repair is in progress without flooding the
/// session output with parser diagnostics unless the turn ultimately fails.
/// A repair process that ran is pushed to `repairs`, so the turn counts its
/// usage.
async fn parse_or_repair_cli_response(
    kind: AgentKind,
    content: &str,
    req: &TurnRequest,
    backend: &Arc<dyn AgentBackend>,
    events: &mpsc::UnboundedSender<TurnEvent>,
    repairs: &mut Vec<ParsedResponse>,
) -> Result<AgentResponse, AgentError> {
    let span = ag_telemetry::Span::child("response.validate");
    span.run(
        async {
            let protocol_profile = req.request_kind.protocol_profile();

            let parse_error = match agent::parse_turn_response(kind, content, protocol_profile) {
                Ok(response) => return Ok(response),
                Err(error) => error,
            };

            let _ = events.send(TurnEvent::ThoughtDelta(format!(
                "Protocol parse error; retrying schema repair for {kind}."
            )));

            ag_telemetry::milestone("schema_repair");
            let repair_prompt =
                build_protocol_repair_prompt(&parse_error, content).map_err(AgentError::Backend)?;

            let repair =
                execute_cli_repair_turn(backend.as_ref(), kind, req, &repair_prompt, events)
                    .await
                    .map_err(|error| {
                        AgentError::Backend(format!(
                            "{parse_error}\nprotocol repair transport failed: {error}"
                        ))
                    })?;
            let repair_content = repair.content.clone();
            repairs.push(repair);

            agent::parse_turn_response(kind, &repair_content, protocol_profile).map_err(
                |repair_error| {
                    AgentError::Backend(format!(
                        "{parse_error}\nprotocol repair retry also failed: {repair_error}"
                    ))
                },
            )
        },
        |_| ag_telemetry::Outcome::Failed,
    )
    .await
}

/// Maximum wall-clock time for one protocol-repair CLI subprocess.
///
/// Repair turns ask the agent to re-emit a single JSON object, so they
/// should complete quickly. The timeout prevents a hung subprocess from
/// blocking the parent turn indefinitely. `kill_on_drop(true)` on the
/// child ensures the process is terminated when the future is dropped.
const REPAIR_TURN_TIMEOUT: std::time::Duration = std::time::Duration::from_mins(1);

/// Spawns a fresh CLI process for one protocol-repair retry and returns
/// its parsed provider content and usage.
///
/// This helper strips down the full turn-execution pipeline to the minimum
/// needed for repair: command build, spawn, stdout/stderr collection, and
/// provider response parsing. Activity and PID updates remain in the parent
/// turn stream. A [`REPAIR_TURN_TIMEOUT`] guard ensures a stuck process does
/// not block the parent turn indefinitely.
async fn execute_cli_repair_turn(
    backend: &dyn AgentBackend,
    kind: AgentKind,
    request: &TurnRequest,
    repair_prompt: &str,
    events: &mpsc::UnboundedSender<TurnEvent>,
) -> Result<ParsedResponse, String> {
    let prompt_payload = TurnPrompt::from_agent_data(repair_prompt.to_string());
    if let Some(budget) = &request.provider_call_budget {
        budget.consume().map_err(|error| error.to_string())?;
    }
    let build_request = BuildCommandRequest {
        execution_policy: &request.execution_policy,
        attachments: &prompt_payload.attachments,
        folder: &request.folder,
        main_checkout_root: None,
        replay_transcript: None,
        model: &request.model,
        permission_mode: request.permission_mode.for_repair(),
        agent_profile_prompt: None,
        agent_profile_update: request.agent_profile.update(),
        prompt: repair_prompt,
        reasoning_level: request.reasoning_level,
        request_kind: &request.request_kind,
        session_turn_kind: Some(request.session_turn_kind),
        speed_mode: request.speed_mode,
        sync_mcp_config_path: None,
        sync_mcp_name: None,
        tool_environment: &request.tool_environment,
    };
    execute_cli_repair_command(backend, kind, build_request, REPAIR_TURN_TIMEOUT, events).await
}

/// Executes one prepared repair command with an explicit deadline.
async fn execute_cli_repair_command(
    backend: &dyn AgentBackend,
    kind: AgentKind,
    build_request: BuildCommandRequest<'_>,
    timeout: std::time::Duration,
    events: &mpsc::UnboundedSender<TurnEvent>,
) -> Result<ParsedResponse, String> {
    let observer = CliTurnObserver::new(events.clone(), kind, false);
    let output = execution::execute_cli_command(
        backend,
        kind,
        build_request,
        &observer,
        Some(timeout),
        None,
    )
    .await
    .map_err(|error| format!("repair {error}"))?;

    match output.exit_status {
        CliExitStatus::NonZero(exit_code) => {
            return Err(format!(
                "repair process exited with code {}",
                error::format_exit_code(exit_code)
            ));
        }
        CliExitStatus::Signaled(signal) => {
            return Err(format!("repair process was interrupted by signal {signal}"));
        }
        CliExitStatus::Success => {}
    }

    Ok(agent::parse_execution_output(kind, &output))
}

/// Maps shared execution failures into the existing channel error categories.
fn map_cli_turn_execution_error(error: CliExecutionError) -> AgentError {
    match error {
        CliExecutionError::CommandBuild(error) => {
            AgentError::Backend(format!("Failed to build command: {error}"))
        }
        CliExecutionError::Spawn(error) => {
            AgentError::Io(format!("Failed to spawn process: {error}"))
        }
        CliExecutionError::StdinBuild(error) => {
            AgentError::Backend(format!("Failed to build command stdin payload: {error}"))
        }
        error => AgentError::Io(error.to_string()),
    }
}

/// Formats one failed CLI turn into a user-facing error.
fn format_cli_turn_exit_error(
    kind: AgentKind,
    exit_code: Option<i32>,
    stdout: &str,
    stderr: &str,
) -> AgentError {
    AgentError::Backend(error::format_agent_cli_exit_error(
        kind,
        "Agent command",
        exit_code,
        stdout,
        stderr,
    ))
}

#[cfg(test)]
#[path = "cli_test.rs"]
mod tests;
