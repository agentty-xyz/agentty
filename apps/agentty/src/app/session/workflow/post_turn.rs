//! Post-turn result application for session workers.

use std::collections::{HashSet, VecDeque};
use std::future::Future;
use std::path::PathBuf;
use std::pin::Pin;
use std::sync::{Arc, Mutex};

use ag_contracts::{AgentError, TurnResult, TurnUsage, UsagePurpose};
use ag_forge as forge;
use ag_git::{CommitHookRunner, GitClient};
use ag_protocol::{AgentResponse, ReviewCommentOutcome, ReviewCommentResolution};
use ag_telemetry::{FutureExt as _, Outcome, Span};
use ag_worker::RunClient;
use serde_json;
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;
use tracing::warn;
use uuid::Uuid;

use super::task::{
    AutoCommitBase, AutoCommitOutcome, SessionTranscriptMessageAppend, TaskWorktreeCommit,
};
use super::worker::{
    SessionWorkerContext, TurnMetadata, has_queued_session_operation,
    has_unfinished_branch_operation,
};
use super::{SessionTaskService, StatusTransition, published_branch};
use crate::app::assist::AssistContext;
use crate::app::automatic_turn::release_automatic_turn;
use crate::app::graph_activity::GraphActivityRegistry;
use crate::app::node_commit::NodeCommitSteps;
use crate::app::service::{HarnessModels, SessionUpdateVersionMap};
use crate::app::session::{Clock, SessionError, TurnAppliedState};
use crate::app::{AppEvent, DirectiveBatch};
use crate::domain::agent::{AgentKind, AgentSelection};
use crate::domain::session::{QueuedMessage, SessionFollowUpTask, SessionId, Status};
use crate::domain::session_message::{SessionMessageKind, SessionTranscript};
use crate::domain::transcript_notice::TranscriptNotice;
use crate::infra::db::{
    AppRepositories, AutomaticTurnRelease, NewSessionReviewCommentResolution,
    OrchestratorTurnRecord, SessionTurnMetadata,
};
use crate::infra::fs::FsClient;

/// Completion requirements for ordered effects after a persisted response.
#[derive(Clone, Copy, Eq, PartialEq)]
pub(super) enum TurnEffectPolicy<'a> {
    Ordinary,
    Task,
    /// A graph node in a task worktree: its changes go into one evolving
    /// commit on the worktree's own branch against its base commit, a
    /// failed commit fails the node, and nothing is ever pushed.
    TaskWorktree(TaskWorktreeCommit<'a>),
}

/// Whether a completed session turn's commit and publish effects run after
/// its response is persisted.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum BranchEffects {
    /// Commit and publish the turn's changes.
    Run,
    /// Keep the response but leave its changes uncommitted, as when the
    /// session's base branch moved during the turn.
    Withheld,
}

/// Narrow dependency set used to apply a completed provider turn.
///
/// This context intentionally excludes channel execution, filesystem diff
/// refresh, and status mutation dependencies from the successful-turn path.
/// New post-turn effects should add dependencies here, or to a smaller nested
/// input, instead of widening [`SessionWorkerContext`].
pub(super) struct PostTurnContext {
    /// Reducer event sender used for output and post-turn projections.
    pub(super) app_event_tx: mpsc::UnboundedSender<AppEvent>,
    /// Locally installed agent CLIs that auto-commit prompts may target.
    pub(super) available_agent_kinds: Arc<[AgentKind]>,
    /// Serializes post-turn publish ownership with queued branch operations.
    pub(super) branch_operation_lock: Arc<tokio::sync::Mutex<()>>,
    /// Cancellation scoped to this turn, including awaited review effects.
    pub(super) cancel_token: CancellationToken,
    /// Shared child-process PID slot reused by auto-commit cancellation.
    pub(super) child_pid: Arc<Mutex<Option<u32>>>,
    /// Clock used by linked review-request metadata refresh.
    pub(super) clock: Arc<dyn Clock>,
    /// Runs the worktree's commit hooks inside the session sandbox during
    /// auto-commit.
    pub(super) commit_hooks: Arc<dyn CommitHookRunner>,
    /// Repository bundle used for turn metadata, settings, and auto-commit.
    pub(super) db: AppRepositories,
    /// Session worktree folder used by auto-commit and auto-push effects.
    pub(super) folder: PathBuf,
    /// Git boundary used by auto-commit and published-branch auto-push.
    pub(super) git_client: Arc<dyn GitClient>,
    /// Harness models a Fast default naming one needs ready before
    /// auto-commit prompts use it.
    pub(super) harness_models: HarnessModels,
    /// Where a graph node's commit reports its steps instead of the session
    /// transcript and status line; `None` for the session's own turns.
    pub(super) node_commit: Option<NodeCommitSteps>,
    /// Provider-neutral boundary used by post-turn auto-commit prompts.
    pub(super) run_client: Arc<dyn RunClient>,
    /// In-memory queue checked before starting detached auto-push effects.
    pub(super) queued_messages: Arc<Mutex<VecDeque<QueuedMessage>>>,
    /// Forge boundary used for optional linked PR/MR metadata refresh.
    pub(super) review_request_client: Arc<dyn forge::ReviewRequestClient>,
    /// Session identifier whose completed turn is being applied.
    pub(super) session_id: SessionId,
    /// Per-app session update versions shared with the main runtime.
    pub(super) session_update_versions: SessionUpdateVersionMap,
    /// Shared typed transcript snapshot mirrored to the render layer.
    pub(super) transcript: Arc<Mutex<SessionTranscript>>,
}

impl PostTurnContext {
    /// Clones the worker fields required by post-turn result application.
    pub(super) fn from_worker(
        context: &SessionWorkerContext,
        run_client: Arc<dyn RunClient>,
        cancel_token: CancellationToken,
    ) -> Self {
        Self {
            app_event_tx: context.app_event_tx.clone(),
            available_agent_kinds: Arc::clone(&context.available_agent_kinds),
            branch_operation_lock: Arc::clone(&context.branch_operation_lock),
            cancel_token,
            child_pid: Arc::clone(&context.child_pid),
            clock: Arc::clone(&context.clock),
            commit_hooks: context.commit_hooks(),
            db: context.db.clone(),
            folder: context.folder.clone(),
            git_client: Arc::clone(&context.git_client),
            harness_models: context.harness_models.clone(),
            node_commit: None,
            run_client,
            queued_messages: Arc::clone(&context.queued_messages),
            review_request_client: Arc::clone(&context.review_request_client),
            session_update_versions: context.session_update_versions.clone(),
            session_id: context.session_id.clone(),
            transcript: Arc::clone(&context.transcript),
        }
    }

    /// Returns whether follow-up prompts are waiting for inline drainage.
    ///
    /// Treats a poisoned queue lock as non-empty so detached post-turn effects
    /// do not start unless the worker can prove no queued user messages are
    /// waiting to run.
    fn has_queued_messages(&self) -> bool {
        self.queued_messages
            .lock()
            .map_or(true, |guard| !guard.is_empty())
    }

    /// Returns persisted session work that must run before automatic
    /// publishing, failing closed when operation state cannot be read.
    async fn load_pending_publish_work(&self) -> PendingPublishWork {
        let unfinished_operations = match self
            .db
            .operations()
            .load_unfinished_session_operations()
            .await
        {
            Ok(unfinished_operations) => unfinished_operations,
            Err(error) => {
                warn!(
                    session_id = %self.session_id,
                    %error,
                    "Skipping post-turn auto-push because unfinished session operations could not be loaded"
                );

                return PendingPublishWork {
                    has_branch_operation: true,
                    has_queued_operation: true,
                };
            }
        };
        let session_id = self.session_id.as_str();

        PendingPublishWork {
            has_branch_operation: has_unfinished_branch_operation(
                &unfinished_operations,
                session_id,
            ),
            has_queued_operation: has_queued_session_operation(&unfinished_operations, session_id),
        }
    }
}

/// Persisted session work observed before automatic post-turn publishing.
struct PendingPublishWork {
    /// Whether session sync or review-request publishing is queued or running.
    has_branch_operation: bool,
    /// Whether any accepted worker action, such as a review-comment reply,
    /// is still waiting to run after the current item.
    has_queued_operation: bool,
}

/// Narrow dependency set used after a turn result to refresh status and diff
/// projections.
pub(super) struct TurnFinalizerContext {
    /// Reducer event sender used for size and status updates.
    pub(super) app_event_tx: mpsc::UnboundedSender<AppEvent>,
    /// Clock used to timestamp status transitions.
    pub(super) clock: Arc<dyn Clock>,
    /// Repository bundle used to refresh persisted diff stats and status.
    pub(super) db: AppRepositories,
    /// Session worktree folder whose diff stats are refreshed.
    pub(super) folder: PathBuf,
    /// Filesystem boundary used by diff-stat refresh.
    pub(super) fs_client: Arc<dyn FsClient>,
    /// Git boundary used by diff-stat refresh.
    pub(super) git_client: Arc<dyn GitClient>,
    /// Graph leases that may defer the turn-ending `Review`.
    pub(super) graph_activity: GraphActivityRegistry,
    /// Session identifier whose final state is being refreshed.
    pub(super) session_id: SessionId,
    /// Per-app session update versions shared with the main runtime.
    pub(super) session_update_versions: SessionUpdateVersionMap,
    /// Shared status handle updated after the turn result is known.
    pub(super) status: Arc<Mutex<Status>>,
}

impl TurnFinalizerContext {
    /// Clones the worker fields required by turn finalization.
    pub(super) fn from_worker(context: &SessionWorkerContext) -> Self {
        Self {
            app_event_tx: context.app_event_tx.clone(),
            clock: Arc::clone(&context.clock),
            db: context.db.clone(),
            folder: context.folder.clone(),
            fs_client: Arc::clone(&context.fs_client),
            git_client: Arc::clone(&context.git_client),
            graph_activity: context.graph_activity.clone(),
            session_update_versions: context.session_update_versions.clone(),
            session_id: context.session_id.clone(),
            status: Arc::clone(&context.status),
        }
    }
}

/// Applies one successful turn result to persistence and returns the
/// corresponding reducer projection.
struct TurnPersistence<'a> {
    context: &'a PostTurnContext,
    /// Whether the turn read the worktree only, so its completion keeps the
    /// session's focused review.
    keeps_review: bool,
    /// The directives an orchestrator turn sent and the outcomes its brief
    /// reported, recorded in the same transaction as the turn.
    orchestrator: Option<OrchestratorTurnRecord>,
    review_comment_resolutions: &'a [NewSessionReviewCommentResolution],
    session_agent: AgentSelection,
}

impl TurnPersistence<'_> {
    /// Persists one completed turn and returns the reducer projection derived
    /// from the canonical stored values.
    async fn apply(
        &self,
        assistant_message: &AgentResponse,
        harness_report: Option<String>,
        usage: TurnUsage,
        provider_conversation_id: Option<&str>,
    ) -> Result<TurnAppliedState, SessionError> {
        let questions = assistant_message.question_items();
        let questions_json = if questions.is_empty() {
            String::new()
        } else {
            serde_json::to_string(&questions).unwrap_or_default()
        };
        let follow_up_tasks = turn_applied_follow_up_tasks(assistant_message);
        let instruction_conversation_id =
            if ag_worker::uses_persistent_session(self.session_agent.kind()) {
                // The worker contract exposes a conversation ID, not the
                // adapter's policy fingerprint. Persist only
                // that ID; the adapter treats it as unversioned
                // and safely sends the full bootstrap again.
                ag_contracts::normalize_instruction_conversation_id(provider_conversation_id)
            } else {
                None
            };
        let session_model = self.session_agent.model();
        self.context
            .db
            .sessions()
            .persist_session_turn_metadata(
                &self.context.session_id,
                &SessionTurnMetadata {
                    orchestrator: self.orchestrator.clone(),
                    harness_turn_report: harness_report,
                    instruction_conversation_id,
                    model: session_model.as_str().to_string(),
                    provider_conversation_id: provider_conversation_id.map(str::to_string),
                    questions_json,
                    review_comment_resolutions: self.review_comment_resolutions.to_vec(),
                    usage,
                },
            )
            .await?;

        Ok(TurnAppliedState {
            follow_up_tasks,
            keeps_review: self.keeps_review,
            questions,
        })
    }
}

/// Applies the turn result: appends the final response, persists follow-up
/// metadata, updates stats, and runs auto-commit. Returns `Ok(Status)` on
/// success or `Err(description)` on turn failure after appending the error as
/// a workflow notice.
///
/// The final parsed response appends non-empty protocol `answer` text once the
/// turn completes. When no `answer` text exists, worker output falls back to
/// joined question text so clarification prompts remain visible while
/// thought-only responses are not persisted as assistant messages.
///
/// If canonical metadata persistence fails, the worker appends a recovery
/// error, triggers `RefreshSessions`, and skips reducer projection emission.
///
/// [`BranchEffects::Withheld`] persists a successful response, including its
/// questions, without auto-commit, review-comment replies, or auto-push.
/// An automatic orchestrator turn always runs with its effects withheld.
///
/// A harness turn that did not complete first stores the report its backend
/// sent while it ran, as a completed turn stores its result's.
pub(super) async fn apply_turn_result(
    context: &PostTurnContext,
    turn_metadata: TurnMetadata,
    turn_result: Result<TurnResult, AgentError>,
    activity: &super::activity::TurnActivity,
    branch_effects: BranchEffects,
) -> Result<Status, SessionError> {
    let automatic_batch = turn_metadata.automatic_batch().map(str::to_string);
    let branch_effects = super::turn::branch_effects_of(&turn_metadata, branch_effects);
    let session_model = turn_metadata.session_agent.model();
    // Only a backend that failed sent its report as an event; a result
    // carries its own, which is stored with it.
    let failed_report = turn_result.as_ref().err().and(activity.harness_report());
    persist_unstored_report(
        &context.db,
        &context.session_id,
        session_model.as_str(),
        failed_report,
    )
    .await;
    let result = apply_turn_outcome(
        context,
        turn_metadata,
        turn_result,
        activity,
        branch_effects,
    )
    .await;
    // An automatic turn that did not persist never runs again: its events
    // go to the user's next turn. One that failed stays counted, so failing
    // turns stop at the cap; one the user stopped does not.
    if let (Err(error), Some(batch_id)) = (&result, &automatic_batch) {
        let release = if matches!(error, SessionError::StoppedByUser(_)) {
            AutomaticTurnRelease::Abandoned
        } else {
            AutomaticTurnRelease::Failed
        };
        release_automatic_turn(
            &context.db,
            &context.transcript,
            &context.app_event_tx,
            &context.session_update_versions,
            (&context.session_id, batch_id),
            release,
        )
        .await;
    }

    result
}

/// Applies a turn's result: persists a successful one, and reports a
/// stopped or failed one.
async fn apply_turn_outcome(
    context: &PostTurnContext,
    turn_metadata: TurnMetadata,
    turn_result: Result<TurnResult, AgentError>,
    activity: &super::activity::TurnActivity,
    branch_effects: BranchEffects,
) -> Result<Status, SessionError> {
    match turn_result {
        Ok(result) => {
            apply_successful_turn_result(context, turn_metadata, result, activity, branch_effects)
                .await
        }
        Err(AgentError::InterruptedByUser(message)) => {
            append_turn_summary(context, activity).await;
            append_turn_error(context, &message).await;
            activity.clear_live(&context.app_event_tx, &context.session_id);

            Err(SessionError::StoppedByUser(message))
        }
        Err(error) => {
            let error_text = error.to_string();
            append_turn_summary(context, activity).await;
            append_turn_error(context, &error_text).await;
            activity.clear_live(&context.app_event_tx, &context.session_id);

            Err(SessionError::Workflow(error_text))
        }
    }
}

/// Stores the usage the backend of a turn that ended with `result`
/// reported while it ran, such as that of a native harness request cut off
/// at its output-token limit, when the turn failed or was interrupted, since
/// no turn result carries it. A successful turn stores its result's usage
/// with the rest of its result instead, and a failed turn whose backend
/// reported none stores nothing. A store failure is logged, as the turn
/// already failed.
pub(super) async fn persist_failed_turn_usage(
    db: &AppRepositories,
    session_id: &SessionId,
    activity: &super::activity::TurnActivity,
    result: &Result<TurnResult, AgentError>,
) {
    let (Err(_), Some(usage)) = (result, activity.usage()) else {
        return;
    };
    persist_unstored_usage(db, session_id, UsagePurpose::Turn, usage).await;
}

/// Stores the harness `report` of a turn that failed without storing its
/// result, under `model`, so its requests are recorded like a completed
/// turn's: the report its backend sent as an event when the backend failed,
/// or its result's when a later check failed. Each turn has at most one of
/// the two, and a turn without a report stores nothing. A store failure is
/// logged, as the turn already failed.
pub(super) async fn persist_unstored_report(
    db: &AppRepositories,
    session_id: &SessionId,
    model: &str,
    report: Option<&str>,
) {
    let Some(report) = report else {
        return;
    };
    if let Err(error) = db
        .usage()
        .record_harness_turn_report(session_id, model, report)
        .await
    {
        warn!(
            session_id = %session_id,
            error = %error,
            "failed to persist the harness report of a failed turn"
        );
    }
}

/// Stores `usage` under `purpose` for a turn that failed without storing
/// its result. A store failure is logged, as the turn already failed.
pub(super) async fn persist_unstored_usage(
    db: &AppRepositories,
    session_id: &SessionId,
    purpose: UsagePurpose,
    usage: &TurnUsage,
) {
    if let Err(error) = db
        .usage()
        .upsert_session_usage(session_id, purpose, usage)
        .await
    {
        warn!(
            session_id = %session_id,
            error = %error,
            "failed to persist the usage of a failed turn"
        );
    }
}

/// Refreshes durable session projections and status after a turn result.
pub(super) async fn finalize_channel_turn(
    context: &TurnFinalizerContext,
    result: &Result<Status, SessionError>,
) {
    refresh_channel_diff_stats(context).await;
    if let Some(target_status) = status_update_after_turn_result(result) {
        // Best-effort: status transition failure is non-critical.
        let status_transition = StatusTransition::from_parts(
            context.app_event_tx.clone(),
            Arc::clone(&context.clock),
            context.db.clone(),
            context.session_id.clone(),
            Arc::clone(&context.session_update_versions),
            Arc::clone(&context.status),
        )
        .with_graph_activity(context.graph_activity.clone());
        let _ = status_transition.apply(target_status).await;
    }
}

/// Refreshes durable and visible diff stats without ending the active turn.
pub(super) async fn refresh_channel_diff_stats(context: &TurnFinalizerContext) {
    if let Some(diff_stats) = SessionTaskService::refresh_persisted_session_diff_stats(
        &context.db,
        context.fs_client.as_ref(),
        context.git_client.as_ref(),
        &context.session_id,
        &context.folder,
    )
    .await
    {
        // Fire-and-forget: receiver may be dropped during shutdown.
        let _ = context
            .app_event_tx
            .send(AppEvent::SessionDiffStatsUpdated {
                diff_stats,
                session_id: context.session_id.clone(),
            });
    }
}

/// Returns the status transition the worker should emit after a turn result.
///
/// User-stopped turns are finalized by the UI cancellation path, which has
/// already requested `Review` and signaled the worker. The worker therefore
/// skips its normal error fallback so the stopped turn cannot race with the
/// explicit UI status transition.
pub(super) fn status_update_after_turn_result(
    result: &Result<Status, SessionError>,
) -> Option<Status> {
    match result {
        Ok(status) => Some(*status),
        Err(SessionError::StoppedByUser(_)) => None,
        Err(_) => Some(Status::Review),
    }
}

/// Maximum characters of one turn error kept in the session transcript.
///
/// Transcript notices are rendered as chat content, so an unbounded error text
/// paints raw provider output into the session. Providers already bound their
/// own failure messages; this is the backstop that holds for every error path.
const TURN_ERROR_NOTICE_MAX_CHARS: usize = 800;

/// Appends one terminal turn error to the live and persisted transcript.
///
/// The notice is truncated to [`TURN_ERROR_NOTICE_MAX_CHARS`] so no failure can
/// dump a screenful of provider diagnostics into the chat.
async fn append_turn_error(context: &PostTurnContext, error_text: &str) {
    let message = format!("\n{}\n", truncate_turn_error_notice(error_text));
    SessionTaskService::append_workflow_notice(
        &context.transcript,
        &context.db,
        &context.app_event_tx,
        &context.session_update_versions,
        &context.session_id,
        &message,
    )
    .await;
}

/// Truncates one turn error to the transcript notice budget.
fn truncate_turn_error_notice(error_text: &str) -> String {
    let mut characters = error_text.trim().chars();
    let mut notice: String = characters
        .by_ref()
        .take(TURN_ERROR_NOTICE_MAX_CHARS)
        .collect();

    if characters.next().is_some() {
        notice.push_str("\n[error truncated]");
    }

    notice
}

/// Persists the display-only turn summary, which precedes the turn's answer
/// or failure notice. The live timeline stays until that answer or notice
/// is saved too.
async fn append_turn_summary(context: &PostTurnContext, activity: &super::activity::TurnActivity) {
    let summary = activity.summary().render(None);
    if !summary.is_empty() {
        SessionTaskService::append_session_transcript_message(
            &context.transcript,
            &context.db,
            &context.app_event_tx,
            &context.session_update_versions,
            &context.session_id,
            SessionTranscriptMessageAppend {
                kind: SessionMessageKind::ActivitySummary,
                raw_content: &summary,
            },
        )
        .await;
    }
}

/// Returns whether `transcript` already answers its newest prompt with
/// `message`, whatever spacing either ends with: its newest assistant answer
/// is `message` and no prompt follows it.
///
/// A Harness turn sent again under its host request ID is answered from the
/// harness's record, and returns no report, as the turn's report was stored
/// when it ran. When the earlier execution failed only after it appended
/// the answer, the transcript already holds it after the turn's prompt, which
/// is stored before the turn and not again when its operation is claimed
/// anew. An equal answer before that prompt belongs to an earlier turn.
fn is_latest_answer(transcript: &Mutex<SessionTranscript>, message: &str) -> bool {
    transcript.lock().is_ok_and(|transcript| {
        transcript
            .messages()
            .iter()
            .rev()
            .find(|stored| {
                matches!(
                    stored.kind,
                    SessionMessageKind::AssistantAnswer
                        | SessionMessageKind::UserPrompt
                        | SessionMessageKind::AgentPrompt
                )
            })
            .is_some_and(|stored| {
                stored.kind == SessionMessageKind::AssistantAnswer
                    && stored.content.trim() == message.trim()
            })
    })
}

/// Appends the answer of `assistant_message` to the session transcript,
/// unless the turn was `answered_from_record` and the transcript already ends
/// its answers with it.
async fn append_answer(
    context: &PostTurnContext,
    assistant_message: &AgentResponse,
    answered_from_record: bool,
) {
    let message = build_assistant_message_content(assistant_message).filter(|message| {
        !(answered_from_record && is_latest_answer(&context.transcript, message))
    });
    if let Some(message) = message {
        SessionTaskService::append_session_transcript_message(
            &context.transcript,
            &context.db,
            &context.app_event_tx,
            &context.session_update_versions,
            &context.session_id,
            SessionTranscriptMessageAppend {
                kind: SessionMessageKind::AssistantAnswer,
                raw_content: message.as_str(),
            },
        )
        .await;
    }
}

/// Persists the successful turn payload, emits the reducer projection, and,
/// unless `branch_effects` withholds them, runs the auto-commit workflow with
/// the project's fast-model default before returning the next session status.
///
/// A Harness turn answered from its record adds its answer to the transcript
/// only when the transcript does not already end its answers with it.
async fn apply_successful_turn_result(
    context: &PostTurnContext,
    turn_metadata: TurnMetadata,
    result: TurnResult,
    activity: &super::activity::TurnActivity,
    branch_effects: BranchEffects,
) -> Result<Status, SessionError> {
    let TurnResult {
        assistant_message,
        context_reset: _,
        harness_report,
        provider_conversation_id,
        usage,
    } = result;

    append_turn_summary(context, activity).await;
    let answered_from_record =
        turn_metadata.session_agent.kind() == AgentKind::Harness && harness_report.is_none();
    append_answer(context, &assistant_message, answered_from_record).await;
    activity.clear_live(&context.app_event_tx, &context.session_id);
    let (orchestrator, pending_directive_batch) =
        check_orchestrator_directives(context, &turn_metadata, &assistant_message).await;
    // Review-comment replies cite the commit the withheld effects never make.
    let review_comment_resolutions =
        if assistant_message.questions.is_empty() && branch_effects == BranchEffects::Run {
            let prepared = prepare_review_comment_resolutions(
                context,
                &turn_metadata.review_comment_thread_ids,
                &assistant_message.review_comment_outcomes,
            )
            .await;
            match prepared {
                Ok(resolutions) => resolutions,
                Err(error) => {
                    let report = harness_report.as_deref();
                    persist_unapplied_result(context, &turn_metadata, &usage, report).await;

                    return Err(error);
                }
            }
        } else {
            Vec::new()
        };
    let persistence = Span::child("turn.persist");
    let turn_applied_state = match (TurnPersistence {
        context,
        keeps_review: turn_metadata.is_read_only_orchestrator_turn(),
        orchestrator,
        review_comment_resolutions: &review_comment_resolutions,
        session_agent: turn_metadata.session_agent,
    }
    .apply(
        &assistant_message,
        harness_report,
        usage,
        provider_conversation_id.as_deref(),
    )
    .await)
    {
        Ok(turn_applied_state) => {
            persistence.finish(Outcome::Completed);
            turn_applied_state
        }
        Err(error) => {
            persistence.finish(Outcome::Failed);
            handle_turn_persistence_failure(context, &error).await;

            return Err(error);
        }
    };
    let target_status = if turn_applied_state.questions.is_empty() {
        Status::Review
    } else {
        Status::Question
    };
    // Fire-and-forget: receiver may be dropped during shutdown.
    let _ = context.app_event_tx.send(AppEvent::AgentResponseReceived {
        session_id: context.session_id.clone(),
        turn_applied_state,
    });
    if let Some(batch_id) = pending_directive_batch {
        let _ = context
            .app_event_tx
            .send(AppEvent::OrchestratorDirectivesRecorded(DirectiveBatch {
                batch_id,
                session_id: context.session_id.clone(),
            }));
    }
    if branch_effects == BranchEffects::Run {
        apply_successful_turn_effects(
            context,
            turn_metadata,
            &review_comment_resolutions,
            target_status,
            TurnEffectPolicy::Ordinary,
        )
        .await?;
    }

    Ok(target_status)
}

/// Applies the same ordered branch effects after ordinary or task persistence,
/// returning whether the automatic commit committed changes.
pub(super) async fn apply_successful_turn_effects(
    context: &PostTurnContext,
    turn_metadata: TurnMetadata,
    review_comment_resolutions: &[NewSessionReviewCommentResolution],
    target_status: Status,
    policy: TurnEffectPolicy<'_>,
) -> Result<bool, SessionError> {
    let base = match policy {
        TurnEffectPolicy::TaskWorktree(commit) => AutoCommitBase::TaskWorktree(commit),
        TurnEffectPolicy::Ordinary | TurnEffectPolicy::Task => AutoCommitBase::Session,
    };
    let commit = run_auto_commit(
        context,
        (turn_metadata.session_agent, base),
        !turn_metadata.review_comment_thread_ids.is_empty(),
        review_comment_resolutions,
    )
    .await?;
    let is_task_worktree = matches!(policy, TurnEffectPolicy::TaskWorktree(_));
    if let Some(failure) = &commit.failure
        && (policy == TurnEffectPolicy::Task || is_task_worktree)
    {
        // A node fails with what its commit reported, which its settlement
        // event then carries.
        return Err(SessionError::Workflow(match &context.node_commit {
            Some(steps) => steps.failure_message(failure),
            None => "Task automatic commit failed".to_string(),
        }));
    }
    let can_auto_push = commit.failure.is_none();
    let review_request_commit_message = commit.message;
    let committed = review_request_commit_message.is_some();
    // A task worktree's branch is never published.
    if is_task_worktree {
        return Ok(committed);
    }
    if can_auto_push
        && (turn_metadata.review_comment_thread_ids.is_empty() || target_status != Status::Question)
    {
        start_published_branch_auto_push(
            context,
            turn_metadata,
            review_request_commit_message,
            policy,
        )
        .await?;
    }
    Ok(committed)
}

/// Stores the `usage` and harness `report` of a completed turn whose result
/// is not persisted because its review-comment replies could not be
/// prepared, which no later step stores.
async fn persist_unapplied_result(
    context: &PostTurnContext,
    turn_metadata: &TurnMetadata,
    usage: &TurnUsage,
    report: Option<&str>,
) {
    let session_model = turn_metadata.session_agent.model();
    persist_unstored_usage(&context.db, &context.session_id, UsagePurpose::Turn, usage).await;
    persist_unstored_report(
        &context.db,
        &context.session_id,
        session_model.as_str(),
        report,
    )
    .await;
}

/// Builds durable operations for accepted review-comment outcomes.
async fn prepare_review_comment_resolutions(
    context: &PostTurnContext,
    allowed_thread_ids: &[String],
    outcomes: &[ReviewCommentOutcome],
) -> Result<Vec<NewSessionReviewCommentResolution>, SessionError> {
    let validation = validate_review_comment_outcomes(allowed_thread_ids, outcomes);
    if !validation.is_complete {
        append_incomplete_review_comment_outcomes_notice(
            context,
            validation.accepted_count,
            validation.expected_count,
        )
        .await;
    }
    if validation.outcomes.is_empty() {
        return Ok(Vec::new());
    }
    let review_request = match context
        .db
        .reviews()
        .load_session_review_request(&context.session_id)
        .await
    {
        Ok(Some(review_request)) => review_request,
        Ok(None) => {
            let error = SessionError::Workflow(
                "the session no longer has a linked review request".to_string(),
            );
            append_review_comment_persistence_failure_notice(context, &error.to_string()).await;

            return Err(error);
        }
        Err(error) => {
            append_review_comment_persistence_failure_notice(context, &error.to_string()).await;

            return Err(error.into());
        }
    };
    let pending = context
        .db
        .reviews()
        .load_session_review_comment_resolutions(&context.session_id)
        .await?;

    Ok(validation
        .outcomes
        .iter()
        .map(|outcome| {
            let resolution = match outcome.resolution {
                ReviewCommentResolution::Fixed => "fixed",
                ReviewCommentResolution::NoChangeNeeded => "no_change_needed",
            };
            let prior_reply = pending.iter().find(|operation| {
                operation.review_request_display_id == review_request.display_id
                    && operation.thread_id == outcome.thread_id
                    && operation.is_posting
                    && operation.reply == outcome.reply
                    && operation.resolution == resolution
            });

            NewSessionReviewCommentResolution {
                commit_hash: None,
                reply: outcome.reply.clone(),
                reply_token: prior_reply.map_or_else(
                    || Uuid::new_v4().to_string(),
                    |operation| operation.reply_token.clone(),
                ),
                resolution: resolution.to_string(),
                review_request_display_id: review_request.display_id.clone(),
                thread_id: outcome.thread_id.clone(),
            }
        })
        .collect())
}

/// Reports that accepted outcomes could not be made durable and therefore
/// cannot safely drive forge mutations.
async fn append_review_comment_persistence_failure_notice(context: &PostTurnContext, error: &str) {
    let message = TranscriptNotice::ReviewCommentsWarning.format(format!(
        "Could not save the review-comment operation, so this response will not post replies or \
         resolve threads: {error}"
    ));
    SessionTaskService::append_workflow_notice(
        &context.transcript,
        &context.db,
        &context.app_event_tx,
        &context.session_update_versions,
        &context.session_id,
        &message,
    )
    .await;
}

/// Runs the automatic commit on the branch `base` names and returns whether
/// post-commit branch effects may continue plus the optional generated
/// commit message.
async fn run_auto_commit(
    context: &PostTurnContext,
    (session_agent, base): (AgentSelection, AutoCommitBase<'_>),
    has_review_comment_targets: bool,
    review_comment_resolutions: &[NewSessionReviewCommentResolution],
) -> Result<AutoCommitEffects, SessionError> {
    let phase = Span::child("commit.auto");
    let outcome = SessionTaskService::handle_auto_commit(
        AssistContext {
            app_event_tx: context.app_event_tx.clone(),
            available_agent_kinds: Arc::clone(&context.available_agent_kinds),
            child_pid: Arc::clone(&context.child_pid),
            commit_hooks: Arc::clone(&context.commit_hooks),
            db: context.db.clone(),
            folder: context.folder.clone(),
            git_client: Arc::clone(&context.git_client),
            harness_models: context.harness_models.clone(),
            id: context.session_id.to_string(),
            node_commit: context.node_commit.clone(),
            run_client: Arc::clone(&context.run_client),
            session_agent,
            session_update_versions: context.session_update_versions.clone(),
            transcript: Arc::clone(&context.transcript),
        },
        base,
    )
    .with_context(phase.context())
    .await;
    phase.finish(if matches!(outcome, AutoCommitOutcome::Failed { .. }) {
        Outcome::Failed
    } else {
        Outcome::Completed
    });

    match outcome {
        AutoCommitOutcome::Committed(outcome) => {
            if !review_comment_resolutions.is_empty() {
                let commit_hash = context.git_client.head_hash(context.folder.clone()).await?;
                context
                    .db
                    .reviews()
                    .bind_session_review_comment_resolutions_to_commit(
                        &context.session_id,
                        review_comment_resolutions,
                        &commit_hash,
                    )
                    .await?;
            }

            Ok(AutoCommitEffects {
                failure: None,
                message: Some(outcome.commit_message),
            })
        }
        AutoCommitOutcome::NoChanges => {
            if !review_comment_resolutions.is_empty() {
                let commit_hash = context.git_client.head_hash(context.folder.clone()).await?;
                context
                    .db
                    .reviews()
                    .bind_session_review_comment_resolutions_to_commit(
                        &context.session_id,
                        review_comment_resolutions,
                        &commit_hash,
                    )
                    .await?;
            }

            Ok(AutoCommitEffects {
                failure: None,
                message: None,
            })
        }
        AutoCommitOutcome::Failed { summary } => {
            context
                .db
                .reviews()
                .discard_session_review_comment_resolutions(
                    &context.session_id,
                    review_comment_resolutions,
                )
                .await?;
            if has_review_comment_targets {
                append_review_comment_commit_failure_notice(context).await;
            }

            Ok(AutoCommitEffects {
                failure: Some(summary),
                message: None,
            })
        }
    }
}

/// What the automatic commit leaves for the effects after it.
#[derive(Debug, Eq, PartialEq)]
struct AutoCommitEffects {
    /// Why the commit failed, when it did, so no later effect publishes the
    /// previous `HEAD` as the agent's latest changes.
    failure: Option<String>,
    /// The commit message the commit generated, if it made a commit.
    message: Option<String>,
}

/// Result of validating agent-reported outcomes against one turn's thread
/// allowlist.
struct ReviewCommentOutcomeValidation {
    accepted_count: usize,
    expected_count: usize,
    is_complete: bool,
    outcomes: Vec<ReviewCommentOutcome>,
}

/// Returns normalized outcomes only when the agent supplied exactly one valid
/// outcome for every allowlisted thread.
fn validate_review_comment_outcomes(
    allowed_thread_ids: &[String],
    outcomes: &[ReviewCommentOutcome],
) -> ReviewCommentOutcomeValidation {
    let allowed_thread_ids = allowed_thread_ids
        .iter()
        .map(String::as_str)
        .collect::<HashSet<_>>();
    let mut accepted_thread_ids = HashSet::new();
    let mut has_invalid_allowlisted_outcome = false;
    let mut accepted_outcomes = Vec::new();

    for outcome in outcomes {
        if !allowed_thread_ids.contains(outcome.thread_id.as_str()) {
            continue;
        }
        if outcome.reply.trim().is_empty() || !accepted_thread_ids.insert(outcome.thread_id.clone())
        {
            has_invalid_allowlisted_outcome = true;
            continue;
        }

        accepted_outcomes.push(ReviewCommentOutcome {
            reply: outcome.reply.trim().to_string(),
            resolution: outcome.resolution,
            thread_id: outcome.thread_id.clone(),
        });
    }

    let accepted_count = accepted_outcomes.len();
    let expected_count = allowed_thread_ids.len();
    let is_complete = accepted_count == expected_count && !has_invalid_allowlisted_outcome;
    if !is_complete {
        accepted_outcomes.clear();
    }

    ReviewCommentOutcomeValidation {
        accepted_count,
        expected_count,
        is_complete,
        outcomes: accepted_outcomes,
    }
}

/// Checks the graph directives of a turn that read a brief and returns
/// what its persistence records, with the batch the app still has to apply
/// when any directive of it is pending, after telling the user which the
/// host refused. Every other turn's directives are ignored unseen.
async fn check_orchestrator_directives(
    context: &PostTurnContext,
    turn_metadata: &TurnMetadata,
    assistant_message: &AgentResponse,
) -> (Option<OrchestratorTurnRecord>, Option<String>) {
    let Some(scope) = turn_metadata.orchestrator.as_deref() else {
        return (None, None);
    };
    let recorded = scope.record_directives(&assistant_message.graph_directives);
    append_refused_directives_notice(context, recorded.notice.as_deref()).await;
    // An automatic turn's batch was chosen when it was queued, and its
    // events already carry it.
    let batch_id = scope
        .automatic_batch
        .clone()
        .unwrap_or_else(|| Uuid::new_v4().to_string());
    let pending_batch = recorded.has_pending().then(|| batch_id.clone());

    (
        Some(OrchestratorTurnRecord {
            batch_id,
            directives: recorded.directives,
            events: scope.events.clone(),
            reported: scope.reported.clone(),
        }),
        pending_batch,
    )
}

/// Tells the user which of an orchestrator turn's graph directives the
/// host refused when it recorded them, in the bounded `notice`, if any,
/// [`crate::app::orchestrator_brief::OrchestratorScope::record_directives`]
/// wrote, so none is silently
/// ignored. The work is boxed, so it adds nothing to the state of every
/// turn's future.
fn append_refused_directives_notice<'a>(
    context: &'a PostTurnContext,
    notice: Option<&'a str>,
) -> Pin<Box<dyn Future<Output = ()> + Send + 'a>> {
    Box::pin(async move {
        let Some(notice) = notice else {
            return;
        };
        let message = TranscriptNotice::GraphRefused.format(notice);
        SessionTaskService::append_workflow_notice(
            &context.transcript,
            &context.db,
            &context.app_event_tx,
            &context.session_update_versions,
            &context.session_id,
            &message,
        )
        .await;
    })
}

/// Reports an incomplete structured response without applying a partial set of
/// forge mutations.
async fn append_incomplete_review_comment_outcomes_notice(
    context: &PostTurnContext,
    accepted_count: usize,
    expected_count: usize,
) {
    let message = TranscriptNotice::ReviewCommentsWarning.format(format!(
        "The agent returned exactly one valid outcome for {accepted_count} of {expected_count} \
         selected review thread(s). No review replies were posted or threads resolved. Reopen \
         review comments to retry."
    ));
    SessionTaskService::append_workflow_notice(
        &context.transcript,
        &context.db,
        &context.app_event_tx,
        &context.session_update_versions,
        &context.session_id,
        &message,
    )
    .await;
}

/// Reports that forge effects were withheld because pending worktree changes
/// did not reach a commit.
async fn append_review_comment_commit_failure_notice(context: &PostTurnContext) {
    let message = TranscriptNotice::ReviewCommentsWarning.format(
        "Agentty could not commit the review-comment changes, so it did not push the branch, post \
         replies, or resolve threads. Fix the commit error, then reopen review comments to retry.",
    );
    SessionTaskService::append_workflow_notice(
        &context.transcript,
        &context.db,
        &context.app_event_tx,
        &context.session_update_versions,
        &context.session_id,
        &message,
    )
    .await;
}

/// Starts the optional published-branch auto-push effect from explicit
/// post-turn inputs.
async fn start_published_branch_auto_push(
    context: &PostTurnContext,
    turn_metadata: TurnMetadata,
    review_request_commit_message: Option<String>,
    policy: TurnEffectPolicy<'_>,
) -> Result<(), SessionError> {
    let Some(published_upstream_ref) = turn_metadata.published_upstream_ref else {
        return Ok(());
    };
    let finishes_review_comments = !turn_metadata.review_comment_thread_ids.is_empty();
    let task_owned = policy == TurnEffectPolicy::Task;
    if context.has_queued_messages() && !task_owned {
        return Ok(());
    }
    let branch_operation_guard = tokio::select! {
        biased;
        () = context.cancel_token.cancelled() => return Err(SessionError::StoppedByUser(
            "[Stopped] Turn canceled before publishing.".to_string(),
        )),
        guard = Arc::clone(&context.branch_operation_lock).lock_owned() => guard,
    };
    let pending_work = context.load_pending_publish_work().await;
    if pending_work.has_branch_operation {
        if task_owned {
            return Err(SessionError::Workflow(
                "Task publication is blocked by another branch operation".to_string(),
            ));
        }
        return Ok(());
    }
    // Queued worker actions publish after they run. Messages can arrive while
    // waiting for branch ownership or operation state.
    if !task_owned && (pending_work.has_queued_operation || context.has_queued_messages()) {
        return Ok(());
    }

    let input = published_branch::PublishedBranchAutoPushStartInput {
        app_event_tx: context.app_event_tx.clone(),
        branch_operation_guard,
        clock: Arc::clone(&context.clock),
        db: context.db.clone(),
        folder: context.folder.clone(),
        git_client: Arc::clone(&context.git_client),
        run_client: Arc::clone(&context.run_client),
        published_upstream_ref,
        review_request_client: Arc::clone(&context.review_request_client),
        review_request_commit_message,
        session_agent: turn_metadata.session_agent,
        session_id: context.session_id.clone(),
        session_update_versions: context.session_update_versions.clone(),
        transcript: Arc::clone(&context.transcript),
    };
    let cancellation = if finishes_review_comments || task_owned {
        context.cancel_token.clone()
    } else {
        CancellationToken::new()
    };
    let push_task = if task_owned {
        published_branch::start_task_published_branch_auto_push(input, cancellation)
    } else {
        published_branch::start_published_branch_auto_push(input, cancellation)
    };
    if finishes_review_comments || task_owned {
        // Keep the worker serialized through forge effects so a queued turn
        // cannot replace the commit being acknowledged on the forge.
        let result = push_task.await;
        if context.cancel_token.is_cancelled() {
            return Err(SessionError::StoppedByUser(
                "[Stopped] Review publishing canceled; unfinished thread updates remain pending."
                    .to_string(),
            ));
        }
        if task_owned {
            result.map_err(|error| {
                SessionError::Workflow(format!("Task publishing worker failed: {error}"))
            })??;
        }
    }

    Ok(())
}

/// Reconciles a failed turn-metadata write by surfacing the error and forcing
/// the next UI reload to prefer durable state.
async fn handle_turn_persistence_failure(context: &PostTurnContext, error: &SessionError) {
    let message = TranscriptNotice::TurnMetadataError.format(format!(
        "Failed to persist completed turn metadata: {error}"
    ));
    SessionTaskService::append_workflow_notice(
        &context.transcript,
        &context.db,
        &context.app_event_tx,
        &context.session_update_versions,
        &context.session_id,
        &message,
    )
    .await;

    let _ = context.app_event_tx.send(AppEvent::RefreshSessions);
}

/// Builds the persisted assistant message for one parsed response.
///
/// Prefers the top-level `answer` text so normal chat output stays concise.
/// Falls back to joined question text when no answer is present so
/// clarification prompts stay visible while thought-only responses are not
/// persisted as assistant messages.
pub(super) fn build_assistant_message_content(assistant_message: &AgentResponse) -> Option<String> {
    let answer_text = assistant_message.to_answer_display_text();
    if !answer_text.trim().is_empty() {
        return Some(format!("{}\n\n", answer_text.trim_end()));
    }

    let question_text = assistant_message
        .question_items()
        .into_iter()
        .filter_map(|question_item| {
            let trimmed_question = question_item.text.trim();
            if trimmed_question.is_empty() {
                return None;
            }

            Some(trimmed_question.to_string())
        })
        .collect::<Vec<_>>()
        .join("\n\n");
    if question_text.is_empty() {
        return None;
    }

    Some(format!("{question_text}\n\n"))
}

/// Builds the reducer-facing follow-up-task projection for one assistant
/// response.
fn turn_applied_follow_up_tasks(_assistant_message: &AgentResponse) -> Vec<SessionFollowUpTask> {
    Vec::new()
}

#[cfg(test)]
#[path = "post_turn_test.rs"]
mod tests;
