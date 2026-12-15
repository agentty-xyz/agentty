//! Channel turn execution for session workers.

use std::collections::BTreeSet;
use std::future::Future;
use std::path::PathBuf;
use std::pin::Pin;
use std::sync::{Arc, Mutex};

use ag_contracts::{
    AgentDefinitionPrompt, AgentError, AgentRequestKind, HostCacheSharing, LiveTranscript,
    SandboxEscapes, TaskContext, TaskMilestone, TurnContinuation, TurnEvent, TurnRequest,
    TurnResult, UsagePurpose,
};
use ag_protocol::ProtocolRequestProfile;
use ag_session::ResolvedEnv;
use ag_telemetry::{Outcome, Span};
use ag_worker::RunClient;
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;
use tracing::{debug, warn};

use super::base_branch::{BaseBranchScope, BaseBranchSnapshot};
use super::lifecycle::SessionTitleGenerationTaskInput;
use super::live_diff_stats::LiveDiffStats;
use super::post_turn::PostTurnContext;
use super::sandbox::SandboxNoticeTarget;
use super::worker::{SessionWorkerContext, SessionWorkerService, TurnMetadata};
use super::{SessionTaskService, StatusTransition, isolation, post_turn};
use crate::app::automatic_turn::release_automatic_turn;
use crate::app::cargo_cache::Announcement;
use crate::app::orchestrator_brief::{ForwardableMessage, OrchestratorTurn};
use crate::app::service::HarnessModels;
use crate::app::session::SessionError;
use crate::app::{AppEvent, SessionManager, platform_sync, setting, spawn};
use crate::domain::agent::{AgentKind, AgentSelection, ReasoningLevel, ResponseStyle, SpeedMode};
use crate::domain::permission::PermissionMode;
use crate::domain::session::{SessionId, Status};
use crate::domain::session_message::SessionTranscript;
use crate::domain::session_usage::{LiveUsageKey, LiveUsageRun};
use crate::domain::setting::SettingName;
use crate::domain::transcript_notice::TranscriptNotice;
use crate::domain::turn_prompt::TurnPrompt;
use crate::infra::clock::{self, Clock};
use crate::infra::db::{
    AppRepositories, AutomaticTurnRelease, LEGACY_SESSION_AGENT_CLEAR_MARKER, SessionOrchestration,
};

/// Maximum ready turn events folded into one progress app-event emission.
///
/// The cap prevents a chatty provider stream from turning coalescing itself
/// into an unbounded drain. Events beyond this budget remain queued for the
/// consumer's next await/try-receive cycle.
const TURN_EVENT_PROGRESS_COALESCE_BUDGET: usize = 64;

/// Host-owned inputs shared by ordinary turns and graph proposal title
/// generation.
pub(super) struct RequestTitleInput {
    pub(super) app_event_tx: mpsc::UnboundedSender<AppEvent>,
    pub(super) available_agent_kinds: Arc<[AgentKind]>,
    pub(super) db: AppRepositories,
    pub(super) folder: PathBuf,
    pub(super) harness_models: HarnessModels,
    pub(super) prompt: String,
    pub(super) run_client: Arc<dyn RunClient>,
    pub(super) session_agent: AgentSelection,
    pub(super) session_id: SessionId,
}

impl RequestTitleInput {
    /// Captures ordinary-turn ownership before detached title work starts.
    fn from_worker(
        context: &SessionWorkerContext,
        run_client: Arc<dyn RunClient>,
        prompt: &str,
        session_agent: AgentSelection,
    ) -> Self {
        Self {
            app_event_tx: context.app_event_tx.clone(),
            available_agent_kinds: Arc::clone(&context.available_agent_kinds),
            db: context.db.clone(),
            folder: context.folder.clone(),
            harness_models: context.harness_models.clone(),
            prompt: prompt.to_string(),
            run_client,
            session_agent,
            session_id: context.session_id.clone(),
        }
    }
}

/// What a live transcript source replays for the turn it serves.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) enum LiveReplay {
    /// Replays nothing when the transcript's only conversation message is
    /// this pending prompt, in its transcript text, which the turn sends
    /// anyway; any other content replays in full.
    ExcludesPendingPrompt(String),
    /// Replays every earlier message, as for an assist turn whose prompt
    /// stays out of the transcript.
    Full,
}

/// Live transcript source exposed to provider transports for replay.
#[derive(Debug)]
struct LiveSessionTranscript {
    mode: LiveReplay,
    transcript: Arc<Mutex<SessionTranscript>>,
}

impl LiveTranscript for LiveSessionTranscript {
    fn replay_text(&self) -> Option<String> {
        let transcript = self.transcript.lock().ok()?;

        match &self.mode {
            LiveReplay::ExcludesPendingPrompt(pending) => transcript.provider_resume_text(pending),
            LiveReplay::Full => transcript.provider_replay_text(),
        }
    }
}

impl LiveReplay {
    /// Builds a replay source in this mode backed by the session's typed
    /// transcript handle.
    pub(super) fn source(
        self,
        transcript: &Arc<Mutex<SessionTranscript>>,
    ) -> Arc<dyn LiveTranscript> {
        Arc::new(LiveSessionTranscript {
            mode: self,
            transcript: Arc::clone(transcript),
        })
    }
}

/// Main-checkout tracked-file status captured before one provider turn.
struct MainCheckoutSnapshot {
    main_repo_root: PathBuf,
    tracked_status_output: String,
}

impl MainCheckoutSnapshot {
    /// Captures the main repository checkout status before a provider turn.
    ///
    /// Returns `None` when the shared repository is bare and therefore has no
    /// main working checkout to snapshot. The supplied Env has already passed
    /// session worktree validation, including for bare repositories.
    ///
    /// # Errors
    /// Returns a workflow error when main-checkout tracked status cannot be
    /// read.
    async fn capture(
        context: &SessionWorkerContext,
        env: &ResolvedEnv,
    ) -> Result<Option<Self>, SessionError> {
        let Some(main_repo_root) = env.main_checkout.clone() else {
            return Ok(None);
        };
        let tracked_status_output = context
            .git_client
            .tracked_worktree_status(main_repo_root.clone())
            .await
            .map_err(|error| Self::status_error(&error))?;

        Ok(Some(Self {
            main_repo_root,
            tracked_status_output,
        }))
    }

    /// Builds a warning when the main checkout tracked-file status changed and
    /// remains dirty after a provider turn.
    ///
    /// # Errors
    /// Returns a workflow error when main-checkout status cannot be read after
    /// the provider turn.
    async fn dirty_warning(
        &self,
        context: &SessionWorkerContext,
    ) -> Result<Option<String>, SessionError> {
        let current_status = context
            .git_client
            .tracked_worktree_status(self.main_repo_root.clone())
            .await
            .map_err(|error| Self::status_error(&error))?;
        if current_status != self.tracked_status_output && !current_status.trim().is_empty() {
            return Ok(Some(TranscriptNotice::MainCheckoutWarning.format(
                "The main checkout's tracked-file status changed during this turn. Continuing \
                 this session; merge and sync actions still require a clean main checkout.",
            )));
        }

        Ok(None)
    }

    /// Converts main-checkout tracked status failures into workflow errors.
    fn status_error(error: &ag_git::GitError) -> SessionError {
        SessionError::Workflow(format!(
            "Session isolation violation: failed to inspect main checkout tracked status: {error}"
        ))
    }
}

/// Executes one agent turn through the session channel and applies all
/// post-turn effects (stats, auto-commit, size refresh, status update).
///
/// Start and resume turns transition to `InProgress` before provider work.
/// Saved preparation prompts first record a durable execution marker. They
/// schedule detached title generation while the current title remains
/// provisional. Finished tool calls refresh the session's diff stats while the
/// turn runs. Progress events update the UI indicator; `PidUpdate` events
/// update the shared PID slot used for accounting and CLI cancellation. If the
/// turn fails, the error is appended to session output before transitioning to
/// `Review`; user-stopped turns skip that fallback so the UI cancellation path
/// can finalize `Canceled`.
///
/// A fresh [`CancellationToken`] is swapped into the shared mutex at
/// the top of this function so stale cancellations from previous
/// turns cannot affect new work. A `Ctrl+c` arriving during setup
/// cancels the new token, which is detected by the early-exit check
/// in [`run_turn_with_cancellation`].
pub(super) async fn run_channel_turn(
    context: &SessionWorkerContext,
    run_client: Arc<dyn RunClient>,
    mut turn_metadata: TurnMetadata,
    request_kind: AgentRequestKind,
    replay_transcript: Option<String>,
    mut prompt: TurnPrompt,
) -> Result<(), SessionError> {
    let Some(automatic) = start_automatic_turn(context, &turn_metadata).await else {
        return Ok(());
    };
    // Discard stale cancellations, then keep the new token for this turn.
    let turn_cancel_token = fresh_turn_cancel_token(context)?;
    let run_scope = ag_worker::RunScope {
        cancellation: Some(turn_cancel_token.clone()),
        ..ag_worker::RunScope::default()
    };
    let run_client = ag_worker::scoped_client(run_client, run_scope);

    prepare_session_turn(context, &request_kind).await;

    let post_turn_context =
        PostTurnContext::from_worker(context, Arc::clone(&run_client), turn_cancel_token.clone());
    let workspace =
        match prepare_turn_workspace(context, &mut turn_metadata, &mut prompt, &turn_cancel_token)
            .await
        {
            Ok(snapshot) => snapshot,
            Err(error) => {
                return finalize_turn_setup_failure(
                    context,
                    &post_turn_context,
                    turn_metadata,
                    &prompt,
                    &error,
                )
                .await;
            }
        };

    let _cargo_cache_refresh = warm_cargo_cache(context, &turn_metadata, &workspace.env);
    let mut prepared = prepare_turn_request(
        context,
        &turn_metadata,
        request_kind,
        replay_transcript,
        &prompt,
        &workspace.env,
    )
    .await;
    attach_orchestrator_brief(
        context,
        &mut turn_metadata,
        &mut prepared.request,
        automatic,
    )
    .await;
    let (event_tx, relayed_rx) = mpsc::unbounded_channel::<TurnEvent>();
    let (relay_tx, event_rx) = mpsc::unbounded_channel::<TurnEvent>();
    let (live_usage, consume_events) =
        turn_event_consumer(context, event_rx, LiveUsageRun::SessionTurn);
    let consumer = spawn::spawn_traced(consume_events);

    title_request(
        context,
        &run_client,
        &prompt,
        &turn_metadata,
        prepared.session_project_id,
    )
    .await;

    let edits = !prepared.request.permission_mode.is_read_only();
    let (turn_result, _) = tokio::join!(
        run_turn_with_cancellation(context, turn_cancel_token, prepared.request, event_tx),
        relay_turn_events(context, edits, relayed_rx, relay_tx),
    );
    SessionManager::cleanup_prompt_attachment_paths(
        context.fs_client.clone(),
        &context.agentty_root,
        prompt.local_image_paths().cloned().collect(),
    )
    .await;

    let activity = consumer.await.unwrap_or_default();
    // Notices describe how the turn ran, so they precede its answer.
    for notice in activity.notices() {
        append_transcript_notice(context, notice).await;
    }

    let (turn_result, branch_effects) = workspace
        .verify_after_turn(context, &turn_metadata, &activity, turn_result)
        .await;
    let finalizer = post_turn::TurnFinalizerContext::from_worker(context);
    let result = Span::child("postprocess")
        .run(
            // Boxed, so the turn's future stays small enough to hold.
            Box::pin(post_turn::apply_turn_result(
                &post_turn_context,
                turn_metadata,
                turn_result,
                &activity,
                branch_effects,
            )),
            |error| match error {
                SessionError::StoppedByUser(_) => Outcome::Canceled,
                _ => Outcome::Failed,
            },
        )
        .await;
    // The result's usage is stored now, or the turn ended without it.
    drop(live_usage);
    activity.clear_live(&context.app_event_tx, &context.session_id);
    Span::child("session.finalize")
        .scope(post_turn::finalize_channel_turn(&finalizer, &result))
        .await;

    result.map(|_| ())
}

/// Validated execution location plus the existing main-checkout warning state.
struct PreparedTurnWorkspace {
    /// Base branch commit a Harness turn must leave in place.
    base_branch: Option<BaseBranchSnapshot>,
    env: ResolvedEnv,
    snapshot: Option<MainCheckoutSnapshot>,
}

impl PreparedTurnWorkspace {
    /// Warns about main-checkout changes after a turn and returns whether its
    /// commit and publish effects may run, given the base it recorded.
    ///
    /// A turn that fails here stores its usage, as only a successful turn
    /// stores its result's usage later: what its backend reported while it
    /// ran in `activity` when the backend failed, or the result's usage and
    /// harness report, under the model of `turn_metadata`, when the
    /// main-checkout check failed after the backend succeeded.
    async fn verify_after_turn(
        &self,
        context: &SessionWorkerContext,
        turn_metadata: &TurnMetadata,
        activity: &super::activity::TurnActivity,
        turn_result: Result<TurnResult, AgentError>,
    ) -> (Result<TurnResult, AgentError>, post_turn::BranchEffects) {
        post_turn::persist_failed_turn_usage(
            &context.db,
            &context.session_id,
            activity,
            &turn_result,
        )
        .await;
        let session_model = turn_metadata.session_agent.model();
        let turn_result = add_main_checkout_warning(
            context,
            session_model.as_str(),
            self.snapshot.as_ref(),
            turn_result,
        )
        .await;
        let branch_effects =
            withhold_branch_effects_on_moved_base(context, self.base_branch.as_ref(), &turn_result)
                .await;

        (turn_result, branch_effects)
    }
}

/// Waits for earlier branch effects, resolves the Env, and restores
/// unfinished review targets before constructing the next agent request.
async fn prepare_turn_workspace(
    context: &SessionWorkerContext,
    turn_metadata: &mut TurnMetadata,
    prompt: &mut TurnPrompt,
    cancel_token: &CancellationToken,
) -> Result<PreparedTurnWorkspace, SessionError> {
    tokio::select! {
        biased;
        () = cancel_token.cancelled() => Err(SessionError::StoppedByUser(
            "[Stopped] Turn canceled before workspace preparation completed.".to_string(),
        )),
        result = async {
            drop(context.branch_operation_lock.lock().await);
            let workspace = Span::child("workspace.prepare")
                .run(async {
                    let env = isolation::validate_session_worktree(
                        context.fs_client.as_ref(),
                        context.git_client.as_ref(),
                        &context.folder,
                        &context.session_id,
                    ).await?;
                    let snapshot = MainCheckoutSnapshot::capture(context, &env).await?;
                    let base_branch = BaseBranchSnapshot::capture(
                        &base_branch_scope(context),
                        context.session_agent.kind(),
                    )
                    .await?;

                    Ok(PreparedTurnWorkspace { base_branch, env, snapshot })
                }, |_: &SessionError| Outcome::Failed)
                .await?;
            SessionWorkerService::prepare_review_comment_turn(context, turn_metadata, prompt)
                .await?;

            Ok(workspace)
        } => result,
    }
}

/// Settings resolved at execution time, after workspace preparation.
///
/// The queued model selection and worker-owned execution policy have different
/// lifetimes and deliberately remain outside this value.
struct ResolvedTurnSettings {
    agent_profile: AgentDefinitionPrompt,
    host_caches: HostCacheSharing,
    reasoning_level: ReasoningLevel,
    response_style: ResponseStyle,
    speed_mode: SpeedMode,
    task_context: Option<TaskContext>,
    task_milestone: Option<TaskMilestone>,
}

/// Settings plus continuation and host bookkeeping read for one request.
struct ResolvedTurnContext {
    continuation: TurnContinuation,
    session_project_id: Option<i64>,
    settings: ResolvedTurnSettings,
}

impl ResolvedTurnContext {
    /// Reads the existing sources in order without persisting a configuration
    /// snapshot. Loaders that fail retain their existing defaults.
    async fn load(
        context: &SessionWorkerContext,
        replay_transcript: Option<String>,
        prompt: &TurnPrompt,
    ) -> Self {
        let session_project_id = load_session_project_id(&context.db, &context.session_id).await;
        let reasoning_level = load_session_reasoning_level(&context.db, &context.session_id).await;
        let response_style = load_session_response_style(&context.db, &context.session_id).await;
        let speed_mode = load_session_speed_mode(&context.db, &context.session_id).await;
        let host_caches =
            SessionTaskService::load_host_cache_sharing(&context.db, &context.session_id).await;
        let (task_milestone, task_context) =
            platform_sync::load_task_context(&context.db, &context.session_id).await;
        let continuation = load_turn_continuation(context, replay_transcript, prompt).await;
        let agent_profile = AgentDefinitionPrompt::cleared(
            continuation.persisted_instruction_conversation_id()
                == Some(LEGACY_SESSION_AGENT_CLEAR_MARKER),
        );

        Self {
            continuation,
            session_project_id,
            settings: ResolvedTurnSettings {
                agent_profile,
                host_caches,
                reasoning_level,
                response_style,
                speed_mode,
                task_context,
                task_milestone,
            },
        }
    }
}

/// Request and host bookkeeping resolved together during context preparation.
struct PreparedTurnRequest {
    request: TurnRequest,
    session_project_id: Option<i64>,
}

/// Measures configuration and prompt preparation for one editing chat turn.
async fn prepare_turn_request(
    context: &SessionWorkerContext,
    turn_metadata: &TurnMetadata,
    request_kind: AgentRequestKind,
    replay_transcript: Option<String>,
    prompt: &TurnPrompt,
    env: &ResolvedEnv,
) -> PreparedTurnRequest {
    Span::child("context.prepare")
        .scope(async {
            let ResolvedTurnContext {
                continuation,
                session_project_id,
                settings,
            } = ResolvedTurnContext::load(context, replay_transcript, prompt).await;
            let model = turn_metadata.session_agent.model().provider_model_str();
            let context_compaction = setting::load_session_context_compaction(
                &context.db,
                session_project_id,
                turn_metadata.session_agent,
            )
            .await;
            let sandbox_escapes = take_sandbox_escapes(
                &context.db,
                &context.session_id,
                turn_metadata,
                &request_kind,
            )
            .await;
            let permission_mode = if turn_metadata.automatic_batch().is_some() {
                PermissionMode::ReadOnlyOffline
            } else if turn_metadata.reads_only && turn_metadata.is_user_chat_turn() {
                PermissionMode::ReadOnly
            } else {
                PermissionMode::AutoEdit
            };
            let sync_mcp = context
                .session_sync_mcp(session_project_id, permission_mode)
                .await;
            let base_commit = base_branch_scope(context)
                .fork_point(turn_metadata.session_agent.kind())
                .await;
            // A failed load offers no review outcomes, as a session without
            // a review request; a turn that targets threads still gets them.
            let has_review_request = matches!(
                context
                    .db
                    .reviews()
                    .load_session_review_request(&context.session_id)
                    .await,
                Ok(Some(_))
            );

            PreparedTurnRequest {
                request: TurnRequest {
                    base_commit,
                    context_compaction,
                    delegation: context.delegation.clone(),
                    provider_call_budget: None,
                    execution_policy: ag_contracts::ExecutionPolicy::default(),
                    continuation,
                    folder: env.folder.clone(),
                    host_caches: settings.host_caches,
                    main_checkout_root: env.main_checkout.clone(),
                    model: model.to_string(),
                    orchestrator_brief: None,
                    permission_mode,
                    agent_profile: settings.agent_profile,
                    prompt: prompt.clone(),
                    reasoning_level: settings.reasoning_level,
                    request_kind,
                    response_style: settings.response_style,
                    sandbox_escapes,
                    session_turn_kind: turn_metadata.session_turn_kind(has_review_request),
                    speed_mode: settings.speed_mode,
                    sync_mcp,
                    task_context: settings.task_context,
                    task_milestone: settings.task_milestone,
                    tool_environment: ag_contracts::ToolEnvironment::default(),
                },
                session_project_id,
            }
        })
        .await
}

/// How a turn starts as far as automatic turns go: the brief an automatic
/// turn runs on, `None` inside for any other turn, or `None` for an
/// automatic turn that was released instead.
type AutomaticStart = Option<Option<Box<OrchestratorTurn>>>;

/// Builds the brief an automatic turn of `turn_metadata` runs on, before
/// the turn changes anything about its session: `Some(Some(brief))` for an
/// automatic turn that runs, and `Some(None)` for every other turn. An
/// automatic turn runs only on its brief and never over the user's
/// questions: when the session asks the user, or the brief cannot be built,
/// as when its store cannot be read or the session stopped orchestrating
/// since the turn was queued, the turn is released, so its events go to the
/// user's next turn, and this returns `None`. The work is boxed, so the
/// brief's reads add nothing to the state of every turn's future.
fn start_automatic_turn<'a>(
    context: &'a SessionWorkerContext,
    turn_metadata: &'a TurnMetadata,
) -> Pin<Box<dyn Future<Output = AutomaticStart> + Send + 'a>> {
    Box::pin(async move {
        let Some(batch_id) = turn_metadata.automatic_batch() else {
            return Some(None);
        };
        let asks_the_user = *context
            .status
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            == Status::Question;
        let turn = if asks_the_user {
            None
        } else {
            context
                .orchestration
                .briefs
                .automatic_turn(&context.session_id, &context.folder, batch_id)
                .await
        };
        if let Some(turn) = turn {
            return Some(Some(Box::new(turn)));
        }
        release_automatic_turn(
            &context.db,
            &context.transcript,
            &context.app_event_tx,
            &context.session_update_versions,
            (&context.session_id, batch_id),
            AutomaticTurnRelease::Abandoned,
        )
        .await;

        None
    })
}

/// Gives a user chat turn of a session that orchestrates its graphs the
/// session's status brief, built now so it shows the graphs as they are
/// when the turn starts, and keeps the scope of what the brief lists for
/// the turn's directives. An automatic turn gets `automatic`, the brief of
/// the events it holds, runs restricted, and stays marked as automatic
/// whatever scope its brief gives. Other generated turns, review-thread
/// turns, and turns of other sessions run without one. The work is boxed,
/// so the brief's reads add nothing to the state of every turn's future.
fn attach_orchestrator_brief<'a>(
    context: &'a SessionWorkerContext,
    turn_metadata: &'a mut TurnMetadata,
    request: &'a mut TurnRequest,
    automatic: Option<Box<OrchestratorTurn>>,
) -> Pin<Box<dyn Future<Output = ()> + Send + 'a>> {
    Box::pin(async move {
        // `start_automatic_turn` gives every automatic turn that runs its
        // brief, and releases the rest before they reach this.
        if let Some(turn) = automatic {
            restrict_automatic_turn(request);
            let mut scope = turn.scope;
            scope.automatic_batch = turn_metadata.automatic_batch().map(str::to_string);
            request.orchestrator_brief = Some(Box::new(turn.brief));
            turn_metadata.orchestrator = Some(Box::new(scope));

            return;
        }
        // A user's turn reads a brief only when the worker started it as a
        // read-only orchestrator turn, and stays read-only whether or not
        // its brief can still be built, since its lease is a shared
        // reader's; a turn started as ordinary chat never reads one, even
        // when the orchestrator is switched on as it runs.
        if !turn_metadata.reads_only || !turn_metadata.is_user_chat_turn() {
            return;
        }
        request.permission_mode = PermissionMode::ReadOnly;
        if let Some(turn) = context
            .orchestration
            .briefs
            .orchestrator_turn(&context.session_id, &request.folder)
            .await
        {
            let mut scope = turn.scope;
            // Only a user's turn reads a brief. Its prompt is the message
            // the user wrote verbatim only when admission says so, and only
            // until a later message is steered into the turn.
            scope.is_user_turn = true;
            scope.forwardable = turn_metadata.forwards_prompt.then(|| ForwardableMessage {
                steered_at_start: context.orchestration.steered.count(),
                steered: context.orchestration.steered.clone(),
                text: request.prompt.text.clone(),
            });
            request.orchestrator_brief = Some(Box::new(turn.brief));
            turn_metadata.orchestrator = Some(Box::new(scope));
        }
    })
}

/// Titles the session's request from the prompt of a turn of
/// `turn_metadata` in the background. The host wrote an automatic turn's
/// prompt, so it never titles the session.
async fn title_request(
    context: &SessionWorkerContext,
    run_client: &Arc<dyn RunClient>,
    prompt: &TurnPrompt,
    turn_metadata: &TurnMetadata,
    session_project_id: Option<i64>,
) {
    if turn_metadata.automatic_batch().is_some() {
        return;
    }
    spawn_request_title_generation(
        RequestTitleInput::from_worker(
            context,
            Arc::clone(run_client),
            &prompt.text,
            turn_metadata.session_agent,
        ),
        session_project_id,
    )
    .await;
}

/// Warms the session's cargo cache for a turn of `turn_metadata` in `env`,
/// in the background, so it never delays or fails the turn. A read-only
/// orchestrator turn builds nothing, so it warms nothing.
fn warm_cargo_cache(
    context: &SessionWorkerContext,
    turn_metadata: &TurnMetadata,
    env: &ResolvedEnv,
) -> Option<tokio::task::JoinHandle<()>> {
    if turn_metadata.is_read_only_orchestrator_turn() {
        return None;
    }

    context.cargo_cache.warm(
        &context.app_event_tx,
        &context.session_id,
        turn_metadata.session_agent.kind(),
        env,
        Announcement::Notices,
    )
}

/// The branch effects a turn of `turn_metadata` may run: none for a
/// read-only orchestrator turn, which never commits or pushes, and
/// `effects` for every other turn.
pub(super) fn branch_effects_of(
    turn_metadata: &TurnMetadata,
    effects: post_turn::BranchEffects,
) -> post_turn::BranchEffects {
    if turn_metadata.is_read_only_orchestrator_turn() {
        post_turn::BranchEffects::Withheld
    } else {
        effects
    }
}

/// Makes `request` an automatic turn's: it may read the workspace but never
/// edit it or reach the web or the network, and it makes at most three
/// provider attempts, the calls it allotted from the pool, so a turn nobody
/// asked for can only direct graphs.
pub(super) fn restrict_automatic_turn(request: &mut TurnRequest) {
    request.permission_mode = PermissionMode::ReadOnlyOffline;
    request.provider_call_budget = Some(ag_contracts::ProviderCallBudget::new(
        usize::try_from(SessionOrchestration::AUTOMATIC_TURN_CALLS).unwrap_or(usize::MAX),
    ));
    request.sync_mcp = None;
}

/// Returns whether the model of a turn of `turn_metadata` and
/// `request_kind` may ask to run commands outside the sandbox, with the
/// exact commands the session's user approved, and uses up the approvals
/// that serve only this turn. Only interactive harness session turns the
/// user is part of ask, because the user approves through the session's
/// questions: an automatic turn neither asks nor uses up what the user
/// approved for their next turn. An unreadable approval list still lets
/// the turn ask.
async fn take_sandbox_escapes(
    db: &AppRepositories,
    session_id: &str,
    turn_metadata: &TurnMetadata,
    request_kind: &AgentRequestKind,
) -> SandboxEscapes {
    if turn_metadata.session_agent.kind() != AgentKind::Harness
        || turn_metadata.is_read_only_orchestrator_turn()
        || request_kind.protocol_profile() != ProtocolRequestProfile::SessionTurn
    {
        return SandboxEscapes::Unavailable;
    }
    let approved = db
        .sandbox_escapes()
        .take_sandbox_escapes(session_id)
        .await
        .unwrap_or_else(|error| {
            warn!(
                session_id = session_id,
                error = %error,
                "failed to load the commands approved to run outside the sandbox"
            );

            BTreeSet::new()
        });

    SandboxEscapes::Ask { approved }
}

/// Cleans up and reports a failure that occurs after turn setup has started
/// but before the provider request can run.
async fn finalize_turn_setup_failure(
    context: &SessionWorkerContext,
    post_turn_context: &post_turn::PostTurnContext,
    turn_metadata: TurnMetadata,
    prompt: &TurnPrompt,
    error: &SessionError,
) -> Result<(), SessionError> {
    SessionManager::cleanup_prompt_attachment_paths(
        context.fs_client.clone(),
        &context.agentty_root,
        prompt.local_image_paths().cloned().collect(),
    )
    .await;
    let finalizer_context = post_turn::TurnFinalizerContext::from_worker(context);
    let result = post_turn::apply_turn_result(
        post_turn_context,
        turn_metadata,
        Err(match error {
            SessionError::StoppedByUser(message) => AgentError::InterruptedByUser(message.clone()),
            _ => AgentError::Backend(error.to_string()),
        }),
        &super::activity::TurnActivity::default(),
        post_turn::BranchEffects::Run,
    )
    .await;
    post_turn::finalize_channel_turn(&finalizer_context, &result).await;

    result.map(|_| ())
}

/// Loads the durable provider context needed to continue one session turn
/// that sends `prompt`.
async fn load_turn_continuation(
    context: &SessionWorkerContext,
    replay_transcript: Option<String>,
    prompt: &TurnPrompt,
) -> TurnContinuation {
    let provider_conversation_id = context
        .db
        .sessions()
        .get_session_provider_conversation_id(&context.session_id)
        .await
        .ok()
        .flatten();
    let instruction_conversation_id = context
        .db
        .sessions()
        .get_session_instruction_conversation_id(&context.session_id)
        .await
        .ok()
        .flatten();
    let usage_checkpoint = context
        .db
        .sessions()
        .get_session_usage_checkpoint(&context.session_id)
        .await
        .ok()
        .flatten();

    TurnContinuation::provider(
        // Most session turns write their prompt before they run; a hidden
        // durable message does not, so only this turn's own prompt is left
        // out.
        Some(
            LiveReplay::ExcludesPendingPrompt(prompt.transcript_text()).source(&context.transcript),
        ),
        instruction_conversation_id,
        provider_conversation_id,
        replay_transcript,
    )
    .with_usage_checkpoint(usage_checkpoint)
}

/// Marks an executing session turn in progress and clears resumed questions.
async fn prepare_session_turn(context: &SessionWorkerContext, request_kind: &AgentRequestKind) {
    if !matches!(
        request_kind,
        AgentRequestKind::SessionStart | AgentRequestKind::SessionResume
    ) {
        return;
    }

    if matches!(request_kind, AgentRequestKind::SessionResume) {
        let _ = context
            .db
            .sessions()
            .update_session_questions(&context.session_id, "")
            .await;
    }

    let status_transition = StatusTransition::from_parts(
        context.app_event_tx.clone(),
        Arc::clone(&context.clock),
        context.db.clone(),
        context.session_id.clone(),
        Arc::clone(&context.session_update_versions),
        Arc::clone(&context.status),
    )
    .with_graph_activity(context.graph_activity.clone());
    let _ = status_transition.apply(Status::InProgress).await;
}

/// Runs one turn through the headless worker's cancellation boundary and
/// records the usage of a completed turn on the current `session.turn` span.
pub(super) async fn run_turn_with_cancellation(
    context: &SessionWorkerContext,
    cancel_token: CancellationToken,
    req: TurnRequest,
    event_tx: mpsc::UnboundedSender<TurnEvent>,
) -> Result<TurnResult, AgentError> {
    let result = context
        .session_run
        .submit(req, event_tx, cancel_token)
        .await;
    if matches!(result, Err(AgentError::InterruptedByUser(_)))
        && let Ok(mut pid) = context.child_pid.lock()
    {
        *pid = None;
    }
    if let Ok(turn_result) = &result {
        ag_worker::record_turn_usage(&turn_result.usage);
    }
    result
}

/// Session a task, graph, or rebase-assist turn belongs to: where
/// [`finish_attempt`] stores its usage and clears its live timeline.
pub(super) struct UsageOwner<'a> {
    /// Channel receiving the cleared live timeline.
    pub(super) app_event_tx: &'a mpsc::UnboundedSender<AppEvent>,
    /// Store receiving the turn's usage.
    pub(super) db: &'a AppRepositories,
    /// Work the turn's usage is recorded under.
    pub(super) purpose: UsagePurpose,
    /// Model a failed turn's harness report is recorded under, or `None`
    /// for work whose completed turns record no report, such as a rebase
    /// assist.
    pub(super) report_model: Option<&'a str>,
    /// Session the turn belongs to.
    pub(super) session_id: &'a SessionId,
}

impl<'a> UsageOwner<'a> {
    /// Returns the owner of a task or graph turn of `context`'s session
    /// that runs `model`.
    pub(super) fn turn(context: &'a SessionWorkerContext, model: &'a str) -> Self {
        Self {
            app_event_tx: &context.app_event_tx,
            db: &context.db,
            purpose: UsagePurpose::Turn,
            report_model: Some(model),
            session_id: &context.session_id,
        }
    }

    /// Stores the harness `report` of a turn that failed, when the owner
    /// records reports and the turn has one.
    async fn persist_unstored_report(&self, report: Option<&str>) {
        let Some(model) = self.report_model else {
            return;
        };
        post_turn::persist_unstored_report(self.db, self.session_id, model, report).await;
    }
}

/// Ends the live timeline of a task, graph, or rebase-assist turn whose
/// backend returned `result`, then runs `checks`, such as base-branch
/// verification and cancellation, which can still fail a turn whose backend
/// succeeded.
///
/// Only a turn that passes stores its result's usage and harness report
/// later, so a failed turn stores them here: what its backend reported while
/// it ran when the backend failed, which no result carries, or the result's
/// when a check failed.
///
/// # Errors
/// Returns the backend's error as a session error, or the first failed
/// check's error.
pub(super) async fn finish_attempt(
    owner: UsageOwner<'_>,
    activity: &super::activity::TurnActivity,
    result: Result<TurnResult, AgentError>,
    checks: impl Future<Output = Result<(), SessionError>>,
) -> Result<TurnResult, SessionError> {
    if let (Err(_), Some(usage)) = (&result, activity.usage()) {
        post_turn::persist_unstored_usage(owner.db, owner.session_id, owner.purpose, usage).await;
    }
    // Only a backend that failed sent its report as an event.
    let failed_report = result.as_ref().err().and(activity.harness_report());
    owner.persist_unstored_report(failed_report).await;
    activity.clear_live(owner.app_event_tx, owner.session_id);
    let result = result.map_err(session_error_from_agent_error)?;
    if let Err(error) = checks.await {
        post_turn::persist_unstored_usage(owner.db, owner.session_id, owner.purpose, &result.usage)
            .await;
        owner
            .persist_unstored_report(result.harness_report.as_deref())
            .await;

        return Err(error);
    }

    Ok(result)
}

/// Fails a task or graph turn whose backend succeeded when the turn moved
/// its base branch, as [`BaseBranchSnapshot::verify`] checks, or when its
/// client's `cleanup` failed.
///
/// # Errors
/// Returns the moved base or the cleanup failure as a session error.
pub(super) async fn verify_attempt(
    base_branch: Option<&BaseBranchSnapshot>,
    scope: &BaseBranchScope<'_>,
    cleanup: Result<(), AgentError>,
) -> Result<(), SessionError> {
    BaseBranchSnapshot::verify(base_branch, scope, Ok(()))
        .await
        .and(cleanup)
        .map_err(session_error_from_agent_error)
}

/// Converts channel-layer turn failures into session workflow errors.
pub(super) fn session_error_from_agent_error(error: AgentError) -> SessionError {
    match error {
        AgentError::InterruptedByUser(message) => SessionError::StoppedByUser(message),
        other => SessionError::Workflow(other.to_string()),
    }
}

/// Loads the project identifier associated with one persisted session.
pub(super) async fn load_session_project_id(db: &AppRepositories, session_id: &str) -> Option<i64> {
    db.sessions()
        .load_session_project_id(session_id)
        .await
        .ok()
        .flatten()
}

/// Loads the effective reasoning level for one session context.
pub(super) async fn load_session_reasoning_level(
    db: &AppRepositories,
    session_id: &str,
) -> ReasoningLevel {
    db.sessions()
        .load_session_reasoning_level(session_id)
        .await
        .unwrap_or_default()
}

/// Loads the response style for one session context.
pub(super) async fn load_session_response_style(
    db: &AppRepositories,
    session_id: &str,
) -> ResponseStyle {
    db.sessions()
        .load_session_response_style(session_id)
        .await
        .unwrap_or_default()
}

/// Loads the response-speed preference for one session context.
pub(super) async fn load_session_speed_mode(
    db: &AppRepositories,
    session_id: &str,
) -> crate::domain::agent::SpeedMode {
    db.sessions()
        .load_session_speed_mode(session_id)
        .await
        .unwrap_or_default()
}

/// Live usage of one running turn.
///
/// Publishes the turn's cumulative usage as it runs. Dropping the last
/// handle reports that the live usage ended, so the owner drops it right
/// after the turn's usage is stored, or on any early return without it.
pub(super) struct LiveUsage {
    app_event_tx: mpsc::UnboundedSender<AppEvent>,
    key: LiveUsageKey,
}

impl LiveUsage {
    /// Starts live usage of `run` in `session_id`.
    pub(super) fn new(
        app_event_tx: mpsc::UnboundedSender<AppEvent>,
        session_id: SessionId,
        run: LiveUsageRun,
    ) -> Arc<Self> {
        Arc::new(Self {
            app_event_tx,
            key: LiveUsageKey { run, session_id },
        })
    }

    /// Publishes the turn's cumulative usage so far.
    fn publish(&self, usage: ag_contracts::TurnUsage) {
        SessionTaskService::set_session_live_usage(&self.app_event_tx, &self.key, usage);
    }
}

impl Drop for LiveUsage {
    fn drop(&mut self) {
        SessionTaskService::end_session_live_usage(&self.app_event_tx, &self.key);
    }
}

/// Returns the live usage of `run` in the worker's session and the
/// [`consume_turn_events`] future that publishes it from `event_rx`, for
/// the caller to spawn.
pub(super) fn turn_event_consumer(
    context: &SessionWorkerContext,
    event_rx: mpsc::UnboundedReceiver<TurnEvent>,
    run: LiveUsageRun,
) -> (
    Arc<LiveUsage>,
    impl Future<Output = super::activity::TurnActivity> + Send + 'static,
) {
    let live_usage = LiveUsage::new(
        context.app_event_tx.clone(),
        context.session_id.clone(),
        run,
    );
    let consume_events = consume_turn_events(
        event_rx,
        context.app_event_tx.clone(),
        context.session_id.clone(),
        Arc::clone(&context.child_pid),
        Arc::clone(&live_usage),
        Arc::clone(&context.clock),
    );

    (live_usage, consume_events)
}

/// Consumes [`TurnEvent`]s from `event_rx` and applies their side effects,
/// stamping them with `clock` so pinned clocks keep live times
/// deterministic.
///
/// - [`TurnEvent::Activity`]: adds tool rows to the live timeline and to the
///   calls the turn summary counts.
/// - [`TurnEvent::Output`]: adds streamed narration and reasoning to the live
///   timeline, published at most once per frame.
/// - [`TurnEvent::Notice`]: keeps a transcript notice the caller appends once
///   the turn ends; sandbox notices are deduplicated against the session's
///   earlier warnings then.
/// - [`TurnEvent::ThoughtDelta`]: coalesces immediately ready thought bursts
///   and keeps the latest message as the turn's fallback progress.
/// - [`TurnEvent::PidUpdate`]: writes the new PID into `child_pid`.
/// - [`TurnEvent::UsageUpdated`]: publishes the turn's cumulative live usage
///   through `live_usage` and keeps it on the activity; the final usage is
///   persisted from the turn's result, or a failed turn's from the activity.
/// - [`TurnEvent::HarnessReport`]: keeps the report of a harness turn that did
///   not complete on the activity, from which the session turn persists it.
/// - [`TurnEvent::Failed`]: reserved; ignored here because completion is
///   signalled by `run_turn`'s return value.
///
/// The session's progress text, which the loader and remote clients show,
/// follows the timeline's current action, such as `Running cargo test`, and
/// falls back to the latest thought.
pub(super) async fn consume_turn_events(
    mut event_rx: mpsc::UnboundedReceiver<TurnEvent>,
    app_event_tx: mpsc::UnboundedSender<AppEvent>,
    session_id: SessionId,
    child_pid: Arc<Mutex<Option<u32>>>,
    live_usage: Arc<LiveUsage>,
    clock: Arc<dyn Clock>,
) -> super::activity::TurnActivity {
    let mut activity = super::activity::TurnActivity::for_run(live_usage.key.run.clone());
    let mut active_progress: Option<String> = None;
    let mut latest_thought: Option<String> = None;
    let consumer = TurnEventConsumer {
        app_event_tx: &app_event_tx,
        child_pid: child_pid.as_ref(),
        clock: clock.as_ref(),
        live_usage: live_usage.as_ref(),
        session_id: &session_id,
    };
    activity.start(consumer.now());

    while let Some(event) = event_rx.recv().await {
        if let TurnEvent::ThoughtDelta(thought) = event {
            let Some(thought) = normalize_thinking_stream_text(&thought) else {
                continue;
            };
            let thought = coalesce_ready_turn_progress_events(
                &mut event_rx,
                &consumer,
                thought,
                &mut activity,
            );
            activity.observe_progress(thought.clone(), consumer.now(), &app_event_tx, &session_id);
            latest_thought = Some(thought);
        } else {
            consumer.apply(event, &mut activity);
        }
        let progress = activity
            .current_action_text()
            .or_else(|| latest_thought.clone());
        if progress.is_some() && progress != active_progress {
            active_progress.clone_from(&progress);
            SessionTaskService::set_session_progress(&app_event_tx, &session_id, progress);
        }
    }

    activity.finish_live(consumer.now(), &app_event_tx, &session_id);
    if active_progress.take().is_some() {
        SessionTaskService::clear_session_progress(&app_event_tx, &session_id);
    }

    activity
}

/// Borrowed targets of one turn's event side effects.
struct TurnEventConsumer<'a> {
    app_event_tx: &'a mpsc::UnboundedSender<AppEvent>,
    child_pid: &'a Mutex<Option<u32>>,
    clock: &'a dyn Clock,
    live_usage: &'a LiveUsage,
    session_id: &'a SessionId,
}

impl TurnEventConsumer<'_> {
    /// Applies one event other than a thought delta.
    fn apply(&self, event: TurnEvent, activity: &mut super::activity::TurnActivity) {
        match event {
            TurnEvent::Activity(event) => {
                activity.observe_live(event, self.now(), self.app_event_tx, self.session_id);
            }
            TurnEvent::Output(event) => {
                activity.observe_output(event, self.now(), self.app_event_tx, self.session_id);
            }
            TurnEvent::Notice(notice) => activity.observe_notice(&notice),
            TurnEvent::PidUpdate(pid) => set_child_pid(self.child_pid, pid),
            TurnEvent::UsageUpdated(usage) => {
                activity.observe_usage(usage.clone());
                self.live_usage.publish(usage);
            }
            TurnEvent::HarnessReport(report) => activity.observe_harness_report(report),
            TurnEvent::ThoughtDelta(_) | TurnEvent::Failed(_) => {
                // Completion arrives with run_turn's return value.
            }
        }
    }

    /// Returns the injected clock's time in Unix milliseconds.
    fn now(&self) -> u64 {
        u64::try_from(clock::unix_timestamp_millis(self.clock.now_system_time()))
            .unwrap_or(u64::MAX)
    }
}

/// Coalesces immediately ready turn progress events before app-event enqueue.
///
/// PID updates are still applied as they are encountered, while repeated
/// thought deltas collapse to the newest normalized message. Completion events
/// remain ignored here because turn completion is handled by the channel
/// result.
fn coalesce_ready_turn_progress_events(
    event_rx: &mut mpsc::UnboundedReceiver<TurnEvent>,
    consumer: &TurnEventConsumer<'_>,
    initial_thought: String,
    activity: &mut super::activity::TurnActivity,
) -> String {
    let mut latest_thought = initial_thought;
    let mut coalesced_events = 0;

    for _ in 1..TURN_EVENT_PROGRESS_COALESCE_BUDGET {
        let Ok(event) = event_rx.try_recv() else {
            break;
        };

        coalesced_events += 1;
        if let TurnEvent::ThoughtDelta(thought) = event {
            if let Some(thought) = normalize_thinking_stream_text(&thought) {
                latest_thought = thought;
            }
        } else {
            consumer.apply(event, activity);
        }
    }

    let remaining_events = event_rx.len();
    if remaining_events > 0 {
        debug!(
            budget = TURN_EVENT_PROGRESS_COALESCE_BUDGET,
            coalesced_events,
            remaining_events,
            session_id = consumer.session_id.as_str(),
            "turn event progress coalesce budget exhausted with queued events remaining"
        );
    }

    latest_thought
}

/// Records the latest child process id observed from a provider turn stream.
fn set_child_pid(child_pid: &Mutex<Option<u32>>, pid: Option<u32>) {
    // Sync critical section (single assignment, no `.await`);
    // `std::sync::Mutex` is the correct choice per CLAUDE.md §"Mutex
    // Selection".
    if let Ok(mut guard) = child_pid.lock() {
        *guard = pid;
    }
}

/// Converts post-turn main-checkout tracked-file changes into transcript
/// warnings while preserving the successful provider result.
///
/// When no main checkout was captured (bare shared repository), the provider
/// result passes through unchanged because there is no main checkout to guard.
/// When the status check fails, the turn fails and stores its result's usage
/// and, under `model`, its harness report, which no later step stores.
async fn add_main_checkout_warning(
    context: &SessionWorkerContext,
    model: &str,
    main_checkout_snapshot: Option<&MainCheckoutSnapshot>,
    turn_result: Result<TurnResult, AgentError>,
) -> Result<TurnResult, AgentError> {
    let result = turn_result?;
    let Some(main_checkout_snapshot) = main_checkout_snapshot else {
        return Ok(result);
    };
    match main_checkout_snapshot.dirty_warning(context).await {
        Ok(Some(warning)) => {
            append_transcript_notice(context, &warning).await;

            Ok(result)
        }
        Ok(None) => Ok(result),
        Err(error) => {
            post_turn::persist_unstored_usage(
                &context.db,
                &context.session_id,
                UsagePurpose::Turn,
                &result.usage,
            )
            .await;
            post_turn::persist_unstored_report(
                &context.db,
                &context.session_id,
                model,
                result.harness_report.as_deref(),
            )
            .await;

            Err(AgentError::Backend(error.to_string()))
        }
    }
}

/// Withholds commit and publish effects of a successful turn after which the
/// base `snapshot` recorded moved or no longer resolves, and tells the user
/// why in the transcript.
///
/// The turn's response is still applied: the Harness keeps the turn in its
/// own history, so discarding its answer and questions would make the next
/// turn ask them again.
async fn withhold_branch_effects_on_moved_base(
    context: &SessionWorkerContext,
    snapshot: Option<&BaseBranchSnapshot>,
    turn_result: &Result<TurnResult, AgentError>,
) -> post_turn::BranchEffects {
    if turn_result.is_err() {
        return post_turn::BranchEffects::Run;
    }
    let Some(moved) = BaseBranchSnapshot::moved(snapshot, &base_branch_scope(context)).await else {
        return post_turn::BranchEffects::Run;
    };
    append_transcript_notice(context, &moved.moved_notice()).await;

    post_turn::BranchEffects::Withheld
}

/// Replaces the shared cancellation token for a new turn and returns the
/// token used by the running channel future.
pub(super) fn fresh_turn_cancel_token(
    context: &SessionWorkerContext,
) -> Result<CancellationToken, SessionError> {
    // Sync critical section (assignment + clone, no `.await`);
    // `std::sync::Mutex` is the correct choice per CLAUDE.md §"Mutex
    // Selection".
    let mut guard = context
        .cancel_token
        .lock()
        .map_err(|_| SessionError::Workflow("cancel token lock poisoned".to_string()))?;
    *guard = CancellationToken::new();

    Ok(guard.clone())
}

/// Returns the session whose base branch a turn must leave in place.
pub(super) fn base_branch_scope(context: &SessionWorkerContext) -> BaseBranchScope<'_> {
    BaseBranchScope {
        db: &context.db,
        folder: &context.folder,
        git_client: context.git_client.as_ref(),
        session_id: &context.session_id,
    }
}

/// Relays a turn's provider events to its consumer until the provider stops
/// sending them.
///
/// Sandbox notices go to the session transcript as they arrive. When the
/// turn `edits_session_worktree`, finished tool calls also refresh the
/// session's diff stats, and a refresh still pending when the events end
/// runs before this returns, so post-turn effects start from current
/// totals. Read-only turns and turns in a task worktree change no session
/// diff.
///
/// Returns whether any refresh ran, which means the persisted totals already
/// include every edit the turn reported.
pub(super) async fn relay_turn_events(
    context: &SessionWorkerContext,
    edits_session_worktree: bool,
    provider_events: mpsc::UnboundedReceiver<TurnEvent>,
    consumer: mpsc::UnboundedSender<TurnEvent>,
) -> bool {
    let sandbox_notices = SandboxNoticeTarget {
        app_event_tx: &context.app_event_tx,
        db: &context.db,
        session_id: &context.session_id,
        session_update_versions: &context.session_update_versions,
        transcript: &context.transcript,
    };
    if !edits_session_worktree {
        sandbox_notices.relay(provider_events, consumer).await;

        return false;
    }

    let (sandbox_tx, diff_rx) = mpsc::unbounded_channel();
    let live_diff_stats = LiveDiffStats::start(context);
    tokio::join!(
        sandbox_notices.relay(provider_events, sandbox_tx),
        live_diff_stats.relay(diff_rx, consumer),
    );

    live_diff_stats.finish().await
}

/// Appends one turn notice, such as a main-checkout warning, to the live and
/// persisted transcript.
async fn append_transcript_notice(context: &SessionWorkerContext, notice: &str) {
    SessionTaskService::append_workflow_notice(
        &context.transcript,
        &context.db,
        &context.app_event_tx,
        &context.session_update_versions,
        &context.session_id,
        notice,
    )
    .await;
}

/// Spawns read-only title generation while a session still has its
/// provisional title.
pub(super) async fn spawn_request_title_generation(
    input: RequestTitleInput,
    session_project_id: Option<i64>,
) {
    let RequestTitleInput {
        app_event_tx,
        available_agent_kinds,
        db,
        folder,
        harness_models,
        prompt,
        run_client,
        session_agent,
        session_id,
    } = input;
    let title_agent = setting::load_session_utility_agent_selection_from_repositories(
        &db,
        session_project_id,
        session_agent,
        &available_agent_kinds,
        &harness_models.ready_models(),
    )
    .await;
    let title_reasoning_level = load_title_reasoning_level(&db, session_project_id).await;
    let title_speed_mode = setting::load_project_speed_mode_setting(
        &db,
        session_project_id,
        SettingName::DefaultFastSpeedMode,
    )
    .await;
    let title_speed_mode = setting::normalized_speed_mode(title_agent, title_speed_mode);

    let _title_generation_task =
        SessionManager::spawn_session_title_generation_task(SessionTitleGenerationTaskInput {
            app_event_tx,
            db,
            folder,
            latest_request: prompt,
            run_client,
            requires_provisional_title: true,
            reasoning_level: title_reasoning_level,
            session_agent: title_agent,
            session_id,
            speed_mode: title_speed_mode,
            tracked_generation: None,
        })
        .await;
}

/// Loads the Fast-role reasoning default used by detached title generation.
async fn load_title_reasoning_level(
    db: &AppRepositories,
    session_project_id: Option<i64>,
) -> ReasoningLevel {
    let Some(project_id) = session_project_id else {
        return ReasoningLevel::default();
    };

    db.settings()
        .load_project_reasoning_level(project_id, SettingName::DefaultFastReasoningLevel)
        .await
        .unwrap_or_default()
}

/// Returns one normalized thinking text line.
fn normalize_thinking_stream_text(text: &str) -> Option<String> {
    let trimmed_text = text.trim();
    if trimmed_text.is_empty() {
        return None;
    }

    Some(trimmed_text.to_string())
}

#[cfg(test)]
#[path = "turn_test.rs"]
mod tests;
