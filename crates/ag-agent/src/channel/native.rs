//! In-process [`AgentChannel`] adapter backed by durable `ag-harness`
//! sessions.
//!
//! The harness session shares the Agentty session id and is canonical for
//! model context. A session without harness history restarts from Agentty's
//! replay transcript. Session turns return a versioned instruction key and
//! the digest of the turn input that carried the full contract as their
//! provider conversation id. A follow-up session turn sends only the refresh
//! reminder while the host passes that current id back and the harness still
//! replays that input; history eviction re-sends the full contract.
//!
//! A turn its host named with a host request ID runs under that ID, so the
//! same turn sent again gets the answer the harness recorded for it.

use std::collections::{BTreeMap, HashMap};
use std::future::poll_fn;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::path::Path;
use std::pin::Pin;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use ag_contracts::{
    AgentChannel, AgentError, AgentFuture, ContextCompaction, LiveTranscript, ReasoningLevel,
    SandboxEscapes, SessionRef, StartSessionRequest, TurnEvent, TurnNotice, TurnRequest,
    TurnResult, TurnUsage,
};
use ag_harness::provider::{RunningModel, chatgpt_is_signed_in};
use ag_harness::recovery::HostTurnStatus;
use ag_harness::transcript::TranscriptInput;
use ag_harness::{
    ApprovalHandler, CancelToken, ComparisonBase, ErrorKind, EventStream, Harness, HarnessError,
    Repository, Run, RunError, RunEventKind, RunOutcome, RunOutput, RunRequest, Session,
    SessionError, TurnRange, TurnRecord, TurnReport, Unsettled,
};
use ag_protocol::{AgentResponse, ProtocolRequestProfile, SessionTurnKind};
use ag_session::AgentKind;
use ag_telemetry::{Context, FutureExt as _};
use futures_core::Stream as _;
use tokio::sync::{mpsc, oneshot};

use crate::agent::native::{
    ActivityBridge, HarnessContext, ModelSelection, NativeHarnessConfig, NativePrompt,
    NativeTurnError, RunOptions, RunProjector, SESSION_SANDBOX, SandboxEscapeApprovals, UsageMeter,
    charge_run, cleanup_failure, failure, output_schema, parse_output, reject_attachments,
    repository, running_model, system_prompt, take_exchange_recording_notices,
    with_stored_api_keys,
};
use crate::agent::{
    InstructionDeliveryMode, execution_policy, instruction_bootstrap_key,
    plan_instruction_delivery, session_turn_prompt,
};

/// Progress of a turn whose retried model request has been sent again.
const RETRY_SENT_PROGRESS: &str = "Waiting for the model";

/// Longest host request ID the harness accepts, in bytes.
const HOST_ID_MAX_BYTES: usize = 256;

/// Started runs whose settlement a shutdown or the session's next turn must
/// still observe, by session.
type ActiveTurns = Arc<Mutex<HashMap<String, ActiveRun>>>;

/// [`AgentChannel`] adapter that runs harness turns in process.
pub(crate) struct NativeAgentChannel {
    active: ActiveTurns,
    config: NativeHarnessConfig,
}

impl NativeAgentChannel {
    /// Creates a channel storing session history under `config`.
    pub(crate) fn new(config: NativeHarnessConfig) -> Self {
        Self {
            active: Arc::default(),
            config,
        }
    }
}

impl AgentChannel for NativeAgentChannel {
    /// Returns immediately; the harness session opens on the first turn.
    fn start_session(
        &self,
        req: StartSessionRequest,
    ) -> AgentFuture<Result<SessionRef, AgentError>> {
        let session_id = req.session_id;

        Box::pin(async move { Ok(SessionRef { session_id }) })
    }

    /// Runs one durable harness turn.
    ///
    /// Dropping the future cancels the turn; [`Self::shutdown_session`] then
    /// waits for its cleanup.
    ///
    /// # Errors
    /// Returns [`AgentError::InterruptedByUser`] when the harness cancelled
    /// the turn, or [`AgentError::Backend`] for unsupported controls,
    /// configuration, provider, settlement, or protocol failures.
    fn run_turn(
        &self,
        session_id: String,
        req: TurnRequest,
        events: mpsc::UnboundedSender<TurnEvent>,
    ) -> AgentFuture<Result<TurnResult, AgentError>> {
        let active = Arc::clone(&self.active);
        let config = self.config.clone();

        Box::pin(async move {
            run_session_turn(&config, &active, session_id, req, events)
                .await
                .map_err(AgentError::from)
        })
    }

    /// Cancels the session's started turn and waits for its cleanup.
    ///
    /// A failed or abandoned cleanup keeps the turn registered so the
    /// session's next turn retries it.
    fn shutdown_session(&self, session_id: String) -> AgentFuture<Result<(), AgentError>> {
        let active = Arc::clone(&self.active);

        Box::pin(async move {
            let run = lock(&active).get(&session_id).cloned();
            if let Some(run) = run {
                run.cancel.cancel();
            }

            settle_previous_turn(&active, &session_id)
                .await
                .map_err(AgentError::Runtime)
        })
    }
}

/// Opens the durable session, runs one turn, and waits for it to settle.
async fn run_session_turn(
    config: &NativeHarnessConfig,
    active: &ActiveTurns,
    session_id: String,
    req: TurnRequest,
    events: mpsc::UnboundedSender<TurnEvent>,
) -> Result<TurnResult, NativeTurnError> {
    execution_policy::validate(AgentKind::Harness, &req.execution_policy)
        .map_err(|error| error.to_string())?;
    let environment = config.environment_in(&req.folder).await;
    report_exchange_recording(&events);
    let selection = ModelSelection::resolve(&req.model, &environment)?;
    let environment = with_stored_api_keys(environment).await;
    let auxiliary = AuxiliaryModels::resolve(&req, &selection, &environment)?;
    let profile = req.request_kind.protocol_profile();
    let repository = repository(&req.folder, &environment)?;
    reject_attachments(&req.prompt.attachments)?;
    let (options, escape_approvals) =
        session_run_options(config, &session_id, &req, &environment, &events).await?;
    let options = options.with_comparison_base(comparison_base(&repository, &req).await);
    let prompt_text = session_turn_prompt(&req)
        .map_err(failure("Failed to apply the session turn context"))?
        .agent_text();
    let host_request_id = req.continuation.host_request_id().map(str::to_string);
    let continuation = req.continuation.into_parts();
    let replay_transcript =
        replay_text(continuation.replay_transcript, continuation.live_transcript);
    let bootstrap = BootstrapMarker::parse(continuation.provider_conversation_id.as_deref());
    settle_previous_turn(active, &session_id).await?;
    let running_model = running_model(&selection, &environment).await?;
    let database = config.session_database(&session_id).await?;
    let opener = SessionOpener {
        approval: escape_approvals.clone(),
        auxiliary: &auxiliary,
        database: &database,
        environment: &environment,
        events: &events,
        profile,
        reasoning_level: req.reasoning_level,
        repository: &repository,
        running_model,
        session_id: &session_id,
        session_turn_kind: req.session_turn_kind,
    };
    let (session, history) = opener.open(&selection).await?;
    // Turns since the last full contract, counting its own turn; `None` once
    // the harness no longer loads it.
    let bootstrap_age = bootstrap
        .as_ref()
        .and_then(|bootstrap| history.age_of(bootstrap.input_digest));
    let delivery = plan_instruction_delivery(
        &req.request_kind,
        bootstrap_age.is_some().then_some(session_id.as_str()),
        bootstrap.as_ref().map(|bootstrap| bootstrap.key.as_str()),
        !history.has_finished_turn && replay_transcript.is_some(),
    );
    let input = NativePrompt {
        delivery,
        agent_profile_prompt: req.agent_profile.current(),
        agent_profile_update: req.agent_profile.update(),
        prompt: &prompt_text,
        protocol_profile: profile,
        replay_transcript: replay_transcript.as_deref(),
        workspace_root: Some(&req.folder),
    }
    .render()?;
    let input_digest = input_digest(&input);
    let offers_bash = options.offers_bash();
    charge_run(req.provider_call_budget.as_ref())?;
    let (usage, outcome, recorded) = NamedRun {
        active,
        events: &events,
        host_request_id: host_request_id.as_deref(),
        request: options.request(input),
        session: &session,
        session_id: &session_id,
    }
    .settle(|| UsageMeter::new(&selection, &environment, running_model))
    .await?;
    // The harness checks the sandbox before admitting a turn offering
    // `bash`, so a successful turn without a warning ran in it.
    if offers_bash && outcome.result.is_ok() && outcome.report.sandbox_warning().is_none() {
        let _ = events.send(TurnEvent::Notice(TurnNotice::SandboxAvailable));
    }
    let mut assistant_message =
        finished_response(&events, &outcome.report, outcome.result, profile)?;
    // The user approves commands that leave the sandbox by answering these.
    if let Some(approvals) = &escape_approvals {
        approvals.prepend_questions(&mut assistant_message.questions);
    }
    // An unversioned id makes the next session turn re-send the session
    // contract: a utility or review turn bootstrapped its own, or the
    // context budget dropped the turn that carried it from this request.
    let bootstrap_replayed =
        bootstrap_age.is_some_and(|age| outcome.report.history().replayed_turns() >= age);
    let provider_conversation_id = if profile != ProtocolRequestProfile::SessionTurn {
        Some(session_id)
    } else if delivery != InstructionDeliveryMode::DeltaOnly {
        BootstrapMarker::encode(&session_id, input_digest)
    } else if bootstrap_replayed {
        continuation.provider_conversation_id
    } else {
        Some(session_id)
    };

    // The host stored the report of a recorded turn when that turn ran, so
    // a turn answered from its record carries none to store again.
    Ok(TurnResult {
        assistant_message,
        context_reset: false,
        harness_report: unstored_report(recorded, &outcome.report),
        provider_conversation_id,
        usage,
    })
}

/// Returns the serialized `report` of a turn this call ran, or `None` for a
/// turn answered from its record, when `recorded`.
fn unstored_report(recorded: bool, report: &TurnReport) -> Option<String> {
    (!recorded)
        .then(|| serde_json::to_string(report).ok())
        .flatten()
}

/// One session turn's run request, with the name its host gave the turn.
struct NamedRun<'a> {
    active: &'a ActiveTurns,
    events: &'a mpsc::UnboundedSender<TurnEvent>,
    host_request_id: Option<&'a str>,
    request: RunRequest,
    session: &'a Session,
    session_id: &'a str,
}

impl NamedRun<'_> {
    /// Runs the request under the turn's host request ID, registers the run
    /// as its session's started turn, and returns its usage, on a meter
    /// from `meter`, with its settled outcome and whether that outcome is
    /// one the session recorded earlier instead of one this call ran.
    ///
    /// An ID answers from its record only while the recorded turn is the
    /// session's newest: once the session moved on, the old answer would
    /// follow a conversation its model never saw. Such an ID, and one the
    /// harness refuses before it runs anything because it names an earlier
    /// attempt, makes the request run under the next attempt's ID.
    ///
    /// # Errors
    /// Returns the cleanup that failed, or [`NativeTurnError::Stopped`]
    /// when a concurrent shutdown observed the outcome.
    async fn settle(
        self,
        meter: impl Fn() -> UsageMeter,
    ) -> Result<(TurnUsage, RunOutcome, bool), NativeTurnError> {
        let mut attempt = 0;
        loop {
            let host_id = attempt_host_id(self.host_request_id, attempt);
            let named = host_id.is_some();
            let recorded = match &host_id {
                Some(host_id) => self.recorded(host_id).await,
                None => Recorded::Unfinished,
            };
            if recorded == Recorded::Superseded {
                attempt += 1;

                continue;
            }
            let request = match host_id {
                Some(host_id) => self.request.clone().host_id(host_id),
                None => self.request.clone(),
            };
            let (run, stream) = ActiveRun::start(self.session.run(request));
            // Dropping this turn cancels the run, which keeps settling on
            // its task.
            let _cancel_on_drop = CancelOnDrop(run.cancel.clone());
            lock(self.active).insert(self.session_id.to_string(), run.clone());
            let (usage, settled) =
                tokio::join!(forward_output(stream, self.events, meter()), run.settle());
            // A failed settlement stays registered so the next turn retries
            // it.
            let outcome = settled?;
            lock(self.active).remove(self.session_id);
            // Only a concurrent shutdown, which cancelled the run, observes
            // its outcome first.
            let outcome = outcome.ok_or(NativeTurnError::Stopped)?;
            if !(named && names_an_earlier_attempt(&outcome.result)) {
                return Ok((usage, outcome, recorded == Recorded::Newest));
            }
            attempt += 1;
        }
    }

    /// Returns what the session recorded under `host_id`. A record or a
    /// transcript that cannot be read counts as no answer to give, so the
    /// request runs.
    async fn recorded(&self, host_id: &str) -> Recorded {
        let Ok(Some(record)) = self.session.recover(host_id).await else {
            return Recorded::Unfinished;
        };
        if !matches!(record.status, HostTurnStatus::Completed(_)) {
            return Recorded::Unfinished;
        }
        let newest = self.session.transcript(TurnRange::Last(1)).await;
        let newest = newest
            .ok()
            .and_then(|turns| turns.last().map(|turn| turn.turn.get()));

        if newest == u64::try_from(record.turn_position).ok() {
            Recorded::Newest
        } else {
            Recorded::Superseded
        }
    }
}

/// What a session recorded under one host request ID.
#[derive(Clone, Copy, Eq, PartialEq)]
enum Recorded {
    /// A finished turn that is still the session's newest, whose outcome
    /// answers the same request sent again.
    Newest,
    /// A finished turn the session has run other turns since.
    Superseded,
    /// No finished turn: nothing, or a turn that is running or stopped,
    /// which the harness judges when the request runs.
    Unfinished,
}

/// Returns the harness host request ID under which `attempt` runs the turn
/// its host named `host_request_id`: the ID itself first, then the ID with
/// the attempt's number.
///
/// The harness answers an ID it holds a finished turn for with that turn's
/// recorded outcome, so a turn sent again after its reply was lost does not
/// ask the model again. Returns `None`, for a run the harness records under
/// no ID, when the host named the turn nothing or something the harness
/// rejects as an ID: blank, or longer than [`HOST_ID_MAX_BYTES`].
fn attempt_host_id(host_request_id: Option<&str>, attempt: u32) -> Option<String> {
    let host_id = match (host_request_id?, attempt) {
        (host_request_id, 0) => host_request_id.to_string(),
        (host_request_id, attempt) => format!("{host_request_id}~{attempt}"),
    };

    (!host_id.trim().is_empty() && host_id.len() <= HOST_ID_MAX_BYTES).then_some(host_id)
}

/// Returns whether the harness refused a run because its host request ID
/// names an earlier attempt that cannot answer it: a turn that failed or was
/// interrupted, which the harness never runs again under the same ID, or a
/// turn recorded for a different request, as after the prompt, the model, or
/// the command environment changed. The harness refuses before it admits the
/// run, so nothing ran.
fn names_an_earlier_attempt(result: &Result<RunOutput, RunError>) -> bool {
    result
        .as_ref()
        .err()
        .and_then(|error| error.get_ref().downcast_ref::<SessionError>())
        .is_some_and(|error| {
            matches!(
                error,
                SessionError::HostTurnConflict | SessionError::HostTurnStopped(_)
            )
        })
}

/// Prepares the session's command sandbox for `req`, sharing the host's
/// dependency caches when the turn asks for it, reports the caches it keeps
/// per session instead on `events`, and returns the turn's run options with
/// the approvals of the commands its model asks to run outside the sandbox
/// when [`TurnRequest::sandbox_escapes`] lets it ask.
///
/// # Errors
/// Returns an error when the sandbox cannot be prepared or the options are
/// rejected.
async fn session_run_options(
    config: &NativeHarnessConfig,
    session_id: &str,
    req: &TurnRequest,
    environment: &BTreeMap<String, String>,
    events: &mpsc::UnboundedSender<TurnEvent>,
) -> Result<(RunOptions, Option<Arc<SandboxEscapeApprovals>>), String> {
    let escape_approvals = match &req.sandbox_escapes {
        SandboxEscapes::Unavailable => None,
        SandboxEscapes::Ask { approved } => {
            Some(Arc::new(SandboxEscapeApprovals::new(approved.clone())))
        }
    };
    let sandbox = config
        .session_sandbox(
            session_id,
            &req.folder,
            req.main_checkout_root.as_deref(),
            req.host_caches,
            environment,
        )
        .await?;
    if let Some(notice) = sandbox.notice() {
        let _ = events.send(TurnEvent::Notice(notice));
    }
    let schema = output_schema(
        req.request_kind.protocol_profile(),
        Some(req.session_turn_kind),
    )?;

    let mut options = RunOptions::new(
        schema,
        req.permission_mode,
        environment,
        &req.tool_environment,
        &sandbox,
        escape_approvals.is_some(),
    )?
    .with_delegation(req.delegation.is_on());
    if let Some(server) = crate::agent::sync_mcp::effective_sync_mcp(
        req.sync_mcp.as_ref(),
        &req.execution_policy,
        req.permission_mode,
    ) {
        let handlers = crate::agent::native::load_mcp_tool_handlers(
            server,
            req.permission_mode == ag_contracts::PermissionMode::ReadOnly,
        )
        .await;
        options = options.extend_tools(handlers)?;
    }

    Ok((options.with_cost_cap(config.cost_cap()), escape_approvals))
}

/// Validates `req`'s [`TurnRequest::base_commit`] as the commit the turn's
/// `read` diffs compare against in `repository`, so they stay pinned to the
/// session's base however its branch moves.
///
/// A base that names no commit there leaves the turn without diffs rather
/// than failing it: the turn's other tools still work, and the session's
/// next turn carries the base again.
async fn comparison_base(repository: &Repository, req: &TurnRequest) -> Option<ComparisonBase> {
    let base_commit = req.base_commit.as_ref()?;

    ComparisonBase::validate(repository, base_commit.oid())
        .await
        .inspect_err(|error| tracing::warn!(%error, "harness turn runs without its base commit"))
        .ok()
}

/// Returns the transcript a session without harness history restarts from:
/// the host's stored `replay_transcript`, or else the text of its
/// `live_transcript`.
fn replay_text(
    replay_transcript: Option<String>,
    live_transcript: Option<Arc<dyn LiveTranscript>>,
) -> Option<String> {
    replay_transcript.or_else(|| live_transcript.and_then(|transcript| transcript.replay_text()))
}

/// Models that answer some of a turn's requests in its model's place, as
/// its request asks.
struct AuxiliaryModels {
    /// Whether the session compacts its earlier turns automatically.
    compacts: bool,
    /// Model that answers delegated questions, when the request names one
    /// other than the turn's.
    delegate: Option<ModelSelection>,
    /// Model that writes compaction summaries, when the request names a
    /// usable one.
    summary: Option<ModelSelection>,
}

impl AuxiliaryModels {
    /// Resolves the models `req` names for a turn on `selection`. A summary
    /// model that cannot serve summaries is passed over, since the turn's
    /// own model can write them.
    ///
    /// # Errors
    /// Returns why the model named for delegated questions cannot answer
    /// them: the user asked for it, so the turn does not run without it.
    fn resolve(
        req: &TurnRequest,
        selection: &ModelSelection,
        environment: &BTreeMap<String, String>,
    ) -> Result<Self, String> {
        let (compacts, summary) = match &req.context_compaction {
            ContextCompaction::Off => (false, None),
            ContextCompaction::Automatic { summary_model } => (
                true,
                selection.summary_model(
                    summary_model.as_deref(),
                    environment,
                    chatgpt_is_signed_in,
                ),
            ),
        };
        let delegate = match req.delegation.model() {
            Some(requested) => selection.delegate_model(requested, environment)?,
            None => None,
        };

        Ok(Self {
            compacts,
            delegate,
            summary,
        })
    }
}

/// Forwards, in stream order, the output a run streams as
/// [`TurnEvent::Output`] events, its tool calls as [`TurnEvent::Activity`]
/// rows, its compaction attempts and what it reports about the sandbox as
/// [`TurnEvent::Notice`] events, and the turn's usage after each completed
/// model request as [`TurnEvent::UsageUpdated`], until the run's stream
/// ends, and then the notice of a recording of provider exchanges that
/// ended. Returns the usage of every request.
///
/// The harness reports a model request it sends again only before it waits,
/// as progress such as `Rate limited · retrying in 23s`. Once that wait is
/// over the request is in flight again, so the progress turns back to
/// [`RETRY_SENT_PROGRESS`] instead of naming a wait that has ended.
async fn forward_output(
    mut stream: EventStream,
    events: &mpsc::UnboundedSender<TurnEvent>,
    mut meter: UsageMeter,
) -> TurnUsage {
    let mut projector = RunProjector::new();
    let mut retry_sent_at = None;
    loop {
        let next_event = poll_fn(|context| Pin::new(&mut stream).poll_next(context));
        let event = match retry_sent_at {
            Some(sent_at) => tokio::select! {
                event = next_event => event,
                () = tokio::time::sleep_until(sent_at) => {
                    retry_sent_at = None;
                    let _ = events.send(TurnEvent::ThoughtDelta(RETRY_SENT_PROGRESS.to_string()));

                    continue;
                }
            },
            None => next_event.await,
        };
        let Some(event) = event else {
            break;
        };
        if let RunEventKind::Retrying { after, .. } = &event.kind {
            retry_sent_at = tokio::time::Instant::now().checked_add(*after);
        }
        if let Some(usage) = meter.observe(&event.kind) {
            let _ = events.send(TurnEvent::UsageUpdated(usage.clone()));
        }
        for turn_event in projector.project(event.kind) {
            let _ = events.send(turn_event);
        }
    }
    // A recording that ended while the run's requests were sent.
    report_exchange_recording(events);

    meter.finish()
}

/// Returns the response of a turn whose run ended with `result`, telling the
/// host when its output was cut off. A turn that returns no response, because
/// its run failed or its output is not a `profile` response, first sends its
/// `report` as [`TurnEvent::HarnessReport`], since no turn result carries its
/// requests; a turn that returns one never sends it. A turn stopped while it
/// ran is dropped before its run settles, so it never gets here.
///
/// # Errors
/// Returns the classified error of the run, or why its output is not a
/// response.
fn finished_response(
    events: &mpsc::UnboundedSender<TurnEvent>,
    report: &TurnReport,
    result: Result<RunOutput, RunError>,
    profile: ProtocolRequestProfile,
) -> Result<AgentResponse, NativeTurnError> {
    let response = result
        .map_err(NativeTurnError::from_run)
        .and_then(|output| {
            if matches!(output, RunOutput::Incomplete(_)) {
                let _ = events.send(TurnEvent::Notice(TurnNotice::OutputIncomplete));
            }

            parse_output(&output, profile).map_err(NativeTurnError::from)
        });

    response.inspect_err(|_| {
        // A closed event channel has no host left to keep the report.
        let _ = serde_json::to_string(report)
            .map(|report| events.send(TurnEvent::HarnessReport(report)).is_ok());
    })
}

/// Sends the notices that provider exchanges are not recorded, which this
/// process has not shown yet: a refused directory, or a recording that
/// ended since the last turn looked.
fn report_exchange_recording(events: &mpsc::UnboundedSender<TurnEvent>) {
    for notice in take_exchange_recording_notices() {
        let _ = events.send(TurnEvent::Notice(notice));
    }
}

/// One session's started run, shared by its turn and a concurrent shutdown.
#[derive(Clone)]
struct ActiveRun {
    cancel: CancelToken,
    settlement: Arc<tokio::sync::Mutex<Settlement>>,
}

impl ActiveRun {
    /// Diagnostic for a settlement task that panicked before reporting.
    const TASK_PANICKED: &str = "Harness run stopped without reporting its outcome";

    /// Starts `run` on its own task, so a dropped turn still settles it, and
    /// returns it with its event stream.
    fn start(run: Run) -> (Self, EventStream) {
        let (stream, handle) = run.into_parts();
        let cancel = handle.cancel_token();
        let mut settlement = Settlement::default();
        settlement.spawn(async move { Attempt::Finished(Box::new(handle.outcome().await)) });

        (
            Self {
                cancel,
                settlement: Arc::new(tokio::sync::Mutex::new(settlement)),
            },
            stream,
        )
    }

    /// Waits until the run settles, or until a retry of cleanup that failed
    /// finishes, and returns the outcome to the first caller that observes
    /// it. The run and each retry execute on their own tasks, so a dropped
    /// caller loses neither.
    ///
    /// # Errors
    /// Returns the cleanup that still failed, which the next call retries,
    /// or a failure when a settlement task panicked.
    async fn settle(&self) -> Result<Option<RunOutcome>, String> {
        let mut settlement = self.settlement.lock().await;
        if settlement.pending.is_none()
            && let Some(unsettled) = settlement.unsettled.take()
        {
            settlement.spawn(async move { Attempt::Retried(unsettled.retry().await) });
        }
        let Some(receiver) = settlement.pending.as_mut() else {
            return Ok(None);
        };
        let attempt = receiver.await;
        settlement.pending = None;
        let (outcome, cleanup) = match attempt.ok().ok_or(Self::TASK_PANICKED)? {
            Attempt::Finished(mut outcome) => {
                let cleanup = std::mem::replace(&mut outcome.settlement, Ok(()));

                (Some(*outcome), cleanup)
            }
            Attempt::Retried(cleanup) => (None, cleanup),
        };
        cleanup.map_err(|unsettled| settlement.keep(unsettled))?;

        Ok(outcome)
    }
}

/// What an [`ActiveRun`] still needs to settle.
#[derive(Default)]
struct Settlement {
    /// Report of the run's task, or of the latest cleanup retry, until
    /// observed.
    pending: Option<oneshot::Receiver<Attempt>>,
    /// Cleanup that failed, retried by the next settlement.
    unsettled: Option<Unsettled>,
}

impl Settlement {
    /// Runs `attempt` on its own task in the current trace context and waits
    /// for its report next.
    fn spawn(&mut self, attempt: impl Future<Output = Attempt> + Send + 'static) {
        let (sender, receiver) = oneshot::channel();
        tokio::spawn(
            async move {
                let _ = sender.send(attempt.await);
            }
            .with_context(Context::current()),
        );
        self.pending = Some(receiver);
    }

    /// Keeps failed cleanup for the next settlement and describes it.
    fn keep(&mut self, unsettled: Unsettled) -> String {
        let error = cleanup_failure(unsettled.error());
        self.unsettled = Some(unsettled);

        error
    }
}

/// What a settlement task reports.
enum Attempt {
    /// The run finished with its outcome.
    Finished(Box<RunOutcome>),
    /// A cleanup retry finished.
    Retried(Result<(), Unsettled>),
}

/// Cancels a run when the turn waiting for it is dropped; cancelling a
/// finished run has no effect.
struct CancelOnDrop(CancelToken);

impl Drop for CancelOnDrop {
    fn drop(&mut self) {
        self.0.cancel();
    }
}

/// Versioned instruction key and input digest of the session turn that last
/// carried the full contract, encoded in its provider conversation id.
struct BootstrapMarker {
    input_digest: u64,
    key: String,
}

impl BootstrapMarker {
    /// Separates the instruction key from the hexadecimal input digest.
    const DIGEST_SEPARATOR: char = '#';

    /// Parses a stored provider conversation id; ids without a digest, such
    /// as unversioned or earlier keys, yield `None`.
    fn parse(provider_conversation_id: Option<&str>) -> Option<Self> {
        let (key, digest) = provider_conversation_id?.rsplit_once(Self::DIGEST_SEPARATOR)?;

        Some(Self {
            input_digest: u64::from_str_radix(digest, 16).ok()?,
            key: key.to_string(),
        })
    }

    /// Encodes the provider conversation id for a turn whose input digest is
    /// `input_digest` and which carried the full contract.
    fn encode(session_id: &str, input_digest: u64) -> Option<String> {
        instruction_bootstrap_key(Some(session_id))
            .map(|key| format!("{key}{}{input_digest:016x}", Self::DIGEST_SEPARATOR))
    }
}

/// Settles the session's previous turn when its cleanup failed or its future
/// was dropped, so unresolved commands stop blocking admission.
///
/// # Errors
/// Returns an error when that cleanup still cannot be acknowledged.
async fn settle_previous_turn(active: &ActiveTurns, session_id: &str) -> Result<(), String> {
    let run = lock(active).get(session_id).cloned();
    if let Some(run) = run {
        run.settle().await?;
        lock(active).remove(session_id);
    }

    Ok(())
}

/// Locks the started-run registry; its map stays valid after a panic.
fn lock(active: &ActiveTurns) -> MutexGuard<'_, HashMap<String, ActiveRun>> {
    active.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Inputs needed to create, resume, or switch one durable harness session.
struct SessionOpener<'a> {
    approval: Option<Arc<SandboxEscapeApprovals>>,
    auxiliary: &'a AuxiliaryModels,
    database: &'a Path,
    environment: &'a BTreeMap<String, String>,
    events: &'a mpsc::UnboundedSender<TurnEvent>,
    profile: ProtocolRequestProfile,
    reasoning_level: ReasoningLevel,
    repository: &'a Repository,
    running_model: Option<RunningModel>,
    session_id: &'a str,
    /// Kind whose answer schema a newly created session stores; each turn
    /// still sends its own.
    session_turn_kind: SessionTurnKind,
}

impl SessionOpener<'_> {
    /// Resumes the stored session on its recorded model and switches to
    /// `selection` when it differs, or creates the session when it does not
    /// exist. Returns the session with the history the harness loads for it.
    async fn open(
        &self,
        selection: &ModelSelection,
    ) -> Result<(Session, LoadedHistory), NativeTurnError> {
        let harness = self.harness(selection)?;
        let session = match harness.resume(self.session_id).await {
            Ok(session) => session,
            Err(SessionError::RegistrationMismatch {
                stored: Some(identity),
                ..
            }) if let Some(stored_selection) =
                ModelSelection::from_recorded_key(identity.key())
                && stored_selection != *selection =>
            {
                self.switch(&stored_selection, selection).await?
            }
            Err(error) => {
                let error = HarnessError::from(error);
                if error.kind() != ErrorKind::NotFound {
                    return Err(NativeTurnError::session_operation(
                        "Failed to resume the harness session",
                    )(error));
                }
                let session = harness
                    .session(
                        self.session_id,
                        output_schema(self.profile, Some(self.session_turn_kind))?,
                    )
                    .system_prompt(system_prompt())
                    .create()
                    .await
                    .map_err(NativeTurnError::session_operation(
                        "Failed to create the harness session",
                    ))?;

                return Ok((session, LoadedHistory::default()));
            }
        };
        let history = LoadedHistory::read(&session).await;

        Ok((session, history))
    }

    /// Resumes the session recorded on `stored_selection` and switches it to
    /// `selection`, needing only the target provider's credentials.
    async fn switch(
        &self,
        stored_selection: &ModelSelection,
        selection: &ModelSelection,
    ) -> Result<Session, NativeTurnError> {
        let registry = selection.registry(self.environment, self.running_model)?;
        let harness = self.build_harness(|context, observer| {
            stored_selection.resume_only_harness(context, observer)
        })?;
        let mut session = self.resume(harness).await?;
        session
            .switch_model(&registry, &selection.key())
            .await
            .map_err(NativeTurnError::session_operation(
                "Failed to switch the harness model",
            ))?;
        // The switch drops the summary model the stored model had, so the
        // new model gets its own for this turn, and the harness that
        // resumed the session named no model for delegated questions.
        let context = self.context();
        context.apply_summary_model(|summary| session.set_summary_model(summary));
        context.apply_delegate_model(|delegate| session.set_delegate_model(delegate))?;

        Ok(session)
    }

    /// Resumes the session with `harness`.
    async fn resume(&self, harness: Harness) -> Result<Session, NativeTurnError> {
        harness
            .resume(self.session_id)
            .await
            .map_err(NativeTurnError::session_operation(
                "Failed to resume the harness session",
            ))
    }

    /// Builds a harness for `selection` storing history in the session
    /// database.
    fn harness(&self, selection: &ModelSelection) -> Result<Harness, String> {
        self.build_harness(|context, observer| selection.harness(context, observer))
    }

    /// Builds a harness with this turn's context and model-wait forwarding,
    /// storing history in the session database. Tool rows come from the
    /// run's event stream instead, ordered with its output.
    fn build_harness(
        &self,
        build: impl FnOnce(&HarnessContext<'_>, ActivityBridge) -> Result<Harness, String>,
    ) -> Result<Harness, String> {
        let events = self.events.clone();
        let harness = build(
            &self.context(),
            ActivityBridge::model_waits(move |event| {
                let _ = events.send(event);
            }),
        )?;

        Ok(harness.database(self.database))
    }

    /// Returns this turn's harness context.
    fn context(&self) -> HarnessContext<'_> {
        HarnessContext {
            approval: self
                .approval
                .clone()
                .map(|approvals| approvals as Arc<dyn ApprovalHandler>),
            compacts: self.auxiliary.compacts,
            delegate_model: self.auxiliary.delegate.as_ref(),
            environment: self.environment,
            instruction_files: true,
            reasoning_level: self.reasoning_level,
            repository: self.repository,
            running_model: self.running_model,
            sandbox: SESSION_SANDBOX,
            summary_model: self.auxiliary.summary.as_ref(),
        }
    }
}

/// Finished-turn state of the history the harness loads for a turn.
#[derive(Default)]
struct LoadedHistory {
    /// Whether the session holds any finished turn, loaded or not.
    has_finished_turn: bool,
    /// Input digests of the loaded turns, oldest first.
    input_digests: Vec<Option<u64>>,
}

impl LoadedHistory {
    /// Reads the turns `session` replays from its transcript, and whether
    /// it holds any finished turn when it replays none.
    ///
    /// The transcript decodes every stored field of those turns, which
    /// replay does not need. When it cannot, the resumed session is assumed
    /// to hold history whose bootstrap turn is not replayed, so the turn
    /// re-sends the full contract rather than failing on every later turn.
    async fn read(session: &Session) -> Self {
        let newest = match session.transcript(session.replayed_range()).await {
            Ok(turns) if !turns.is_empty() => return Self::new(true, &turns),
            Ok(_) => session.transcript(TurnRange::Last(1)).await,
            Err(error) => Err(error),
        };

        Self::new(!newest.is_ok_and(|newest| newest.is_empty()), &[])
    }

    /// Summarizes the replayed `turns`, oldest first.
    fn new(has_finished_turn: bool, turns: &[TurnRecord]) -> Self {
        let input_digests = turns
            .iter()
            .map(|turn| match turn.input.as_slice() {
                [TranscriptInput::Text { text }] => Some(input_digest(text)),
                _ => None,
            })
            .collect();

        Self {
            has_finished_turn,
            input_digests,
        }
    }

    /// Returns how many loaded turns, counted from the newest, reach the
    /// newest turn whose input has `digest`.
    fn age_of(&self, digest: u64) -> Option<usize> {
        self.input_digests
            .iter()
            .rev()
            .position(|input_digest| *input_digest == Some(digest))
            .map(|position| position + 1)
    }
}

/// Fingerprints one turn's rendered input text.
fn input_digest(input: &str) -> u64 {
    let mut hasher = DefaultHasher::new();
    input.hash(&mut hasher);

    hasher.finish()
}

#[cfg(test)]
#[path = "native_test.rs"]
mod tests;
