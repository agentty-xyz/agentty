//! Isolated task execution on the owning session's serialized worker.

use std::sync::{Arc, Mutex};

use ag_contracts::{
    AgentDefinitionPrompt, AgentRequestKind, LiveTranscript, SandboxEscapes, TurnContinuation,
    TurnRequest,
};
use ag_session::{SubmitAgentTaskRequest, TaskAgentRole};
use ag_worker::RunClient;
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

use super::base_branch::BaseBranchSnapshot;
use super::post_turn::{PostTurnContext, TurnFinalizerContext};
use super::worker::{SessionWorkerContext, TurnMetadata};
use super::{SessionTaskService, StatusTransition, isolation, post_turn, turn};
use crate::app::service::SessionRunFactory;
use crate::app::session::SessionError;
use crate::app::{AppEvent, platform_sync, spawn};
use crate::domain::permission::PermissionMode;
use crate::domain::session::Status;
use crate::domain::session_message::{SessionMessage, SessionMessageKind, SessionTranscript};
use crate::domain::session_usage::LiveUsageRun;
use crate::domain::turn_prompt::TurnPrompt;
use crate::infra::db::{TaskAgentHistoryRow, TaskAgentTurnMetadata};

/// Executes a role-bound attempt with its own provider conversation and
/// history.
pub(super) async fn run(
    context: &SessionWorkerContext,
    run_client: Arc<dyn RunClient>,
    request: &SubmitAgentTaskRequest,
    factory: &dyn SessionRunFactory,
    cancellation: CancellationToken,
) -> Result<(), SessionError> {
    *context
        .cancel_token
        .lock()
        .map_err(|_| SessionError::Workflow("cancel token lock poisoned".to_string()))? =
        cancellation.clone();
    let transition = StatusTransition::from_parts(
        context.app_event_tx.clone(),
        Arc::clone(&context.clock),
        context.db.clone(),
        context.session_id.clone(),
        Arc::clone(&context.session_update_versions),
        Arc::clone(&context.status),
    )
    .with_graph_activity(context.graph_activity.clone());
    transition
        .apply_or_invalid_transition(Status::InProgress)
        .await?;
    let result = execute(context, run_client, request, factory, cancellation).await;
    let finalizer = TurnFinalizerContext::from_worker(context);
    let status_result = match &result {
        Ok(()) | Err(SessionError::StoppedByUser(_)) => Ok(Status::Review),
        Err(error) => Err(SessionError::Workflow(error.to_string())),
    };
    post_turn::finalize_channel_turn(&finalizer, &status_result).await;

    result
}

/// Task-only replay is a fixed snapshot, never the mutable session transcript.
#[derive(Debug)]
struct TaskReplay(String);

impl LiveTranscript for TaskReplay {
    fn replay_text(&self) -> Option<String> {
        Some(self.0.clone())
    }
}

async fn execute(
    context: &SessionWorkerContext,
    run_client: Arc<dyn RunClient>,
    request: &SubmitAgentTaskRequest,
    factory: &dyn SessionRunFactory,
    cancellation: CancellationToken,
) -> Result<(), SessionError> {
    let (history, prepared) = tokio::select! {
        biased;
        () = cancellation.cancelled() => return Err(stopped()),
        result = prepare(context, request) => result?,
    };
    let client = factory
        .create_task(&history.context.context)
        .map_err(turn::session_error_from_agent_error)?;
    let (event_tx, relayed_rx) = mpsc::unbounded_channel();
    let (relay_tx, event_rx) = mpsc::unbounded_channel();
    let (live_usage, consume_events) = turn::turn_event_consumer(
        context,
        event_rx,
        LiveUsageRun::Attempt(request.attempt_id.clone()),
    );
    let consumer = spawn::spawn_detached(consume_events);
    let permission_mode = prepared.permission_mode;
    let base_branch_scope = turn::base_branch_scope(context);
    let base_branch = BaseBranchSnapshot::capture(
        &base_branch_scope,
        history.context.context.assignment.agent.kind(),
    )
    .await?;
    let (result, diff_stats_current) = tokio::join!(
        client.submit(prepared, event_tx, cancellation.clone()),
        turn::relay_turn_events(
            context,
            !permission_mode.is_read_only(),
            relayed_rx,
            relay_tx
        ),
    );
    if let Ok(result) = &result {
        ag_worker::record_turn_usage(&result.usage);
    }
    let cleanup = client.shutdown().await;
    let activity = consumer.await.unwrap_or_default();
    let task_model = history.context.context.assignment.agent.model();
    let owner = turn::UsageOwner::turn(context, task_model.as_str());
    let result = turn::finish_attempt(owner, &activity, result, async {
        turn::verify_attempt(base_branch.as_ref(), &base_branch_scope, cleanup).await?;

        check_cancellation(&cancellation)
    })
    .await?;
    let assignment = &history.context.context.assignment;
    let instruction_conversation_id = if ag_worker::uses_persistent_session(assignment.agent.kind())
    {
        ag_contracts::normalize_instruction_conversation_id(
            result.provider_conversation_id.as_deref(),
        )
    } else {
        None
    };
    context
        .db
        .tasks()
        .persist_agent_turn(
            &request.attempt_id,
            &TaskAgentTurnMetadata {
                assistant_message: serde_json::json!(result.assistant_message).to_string(),
                harness_turn_report: result.harness_report,
                instruction_conversation_id,
                provider_conversation_id: result.provider_conversation_id,
                usage: result.usage,
            },
        )
        .await?;
    // The turn's usage is stored now; any earlier return drops it unstored.
    drop(live_usage);
    if assignment.role == TaskAgentRole::Implementer && !diff_stats_current {
        // The answer can be visible while commit hooks and publishing still
        // run. Project its changes before exposing that answer, unless the
        // event relay already did, then refresh again during finalization to
        // include any post-turn edits.
        post_turn::refresh_channel_diff_stats(&TurnFinalizerContext::from_worker(context)).await;
    }
    // Task questions are retained in task history; they never replace the
    // ordinary session's pending question set or trigger implementation
    // effects.
    let implementation_succeeded = assignment.role == TaskAgentRole::Implementer
        && result.assistant_message.questions.is_empty();
    if implementation_succeeded && !permission_mode.is_read_only() {
        apply_implementation_effects(
            context,
            run_client,
            &history,
            request,
            &result.assistant_message,
            cancellation.clone(),
        )
        .await?;
    }
    check_cancellation(&cancellation)?;
    if implementation_succeeded {
        // Sent after implementation effects and before the review-ready
        // status, matching ordinary completion ordering. Fire-and-forget:
        // receiver may be dropped during shutdown.
        let _ = context
            .app_event_tx
            .send(AppEvent::ImplementerAttemptSucceeded {
                attempt_id: request.attempt_id.clone(),
                session_id: context.session_id.clone(),
            });
    }

    Ok(())
}

/// Runs commit and publishing effects with only the Implementer's transcript.
async fn apply_implementation_effects(
    context: &SessionWorkerContext,
    run_client: Arc<dyn RunClient>,
    history: &TaskAgentHistoryRow,
    request: &SubmitAgentTaskRequest,
    response: &ag_protocol::AgentResponse,
    cancellation: CancellationToken,
) -> Result<(), SessionError> {
    let run_client = ag_worker::scoped_client(
        run_client,
        ag_worker::RunScope {
            cancellation: Some(cancellation.clone()),
            ..ag_worker::RunScope::default()
        },
    );
    let mut post = PostTurnContext::from_worker(context, run_client, cancellation);
    post.transcript = Arc::new(Mutex::new(effect_transcript(history, request, response)));
    let upstream = context.load_published_upstream_ref().await;

    post_turn::apply_successful_turn_effects(
        &post,
        TurnMetadata {
            is_user_message: false,
            forwards_prompt: false,
            published_upstream_ref: upstream,
            reads_only: false,
            generated_turn: None,
            orchestrator: None,
            review_comment_thread_ids: Vec::new(),
            session_agent: history.context.context.assignment.agent,
        },
        &[],
        Status::Review,
        post_turn::TurnEffectPolicy::Task,
    )
    .await?;

    Ok(())
}

async fn prepare(
    context: &SessionWorkerContext,
    request: &SubmitAgentTaskRequest,
) -> Result<(TaskAgentHistoryRow, TurnRequest), SessionError> {
    drop(context.branch_operation_lock.lock().await);
    context
        .db
        .tasks()
        .verify_agent_plan(&context.session_id, request)
        .await?;
    let env = isolation::validate_session_worktree(
        context.fs_client.as_ref(),
        context.git_client.as_ref(),
        &context.folder,
        &context.session_id,
    )
    .await?;
    let history = context
        .db
        .tasks()
        .load_agent_history(&request.task_id)
        .await?
        .ok_or_else(|| SessionError::Workflow("Task context is missing".to_string()))?;
    let assignment = &history.context.context.assignment;
    let agent_profile = AgentDefinitionPrompt::active(assignment.definition.prompt.clone(), true);
    let replay = replay(&history);
    let persistent = ag_worker::uses_persistent_session(assignment.agent.kind());
    let continuation = TurnContinuation::provider(
        replay
            .as_ref()
            .map(|text| Arc::new(TaskReplay(text.clone())) as Arc<dyn LiveTranscript>),
        history.instruction_conversation_id.clone(),
        history.provider_conversation_id.clone(),
        if persistent { None } else { replay },
    )
    // Task and chat turns share the worktree's most recent conversation, so
    // they share the session's usage checkpoint.
    .with_usage_checkpoint(
        context
            .db
            .sessions()
            .get_session_usage_checkpoint(&context.session_id)
            .await?,
    );
    let (task_milestone, task_context) =
        platform_sync::load_task_context(&context.db, &context.session_id).await;
    let permission_mode = assignment
        .definition
        .permission_mode(assignment.role.permission_mode(PermissionMode::AutoEdit));
    let session_project_id = turn::load_session_project_id(&context.db, &context.session_id).await;
    let sync_mcp = context
        .session_sync_mcp(session_project_id, permission_mode)
        .await;
    let base_commit = turn::base_branch_scope(context)
        .fork_point(assignment.agent.kind())
        .await;
    let prepared = TurnRequest {
        base_commit,
        // Task agents run bounded assignments, and no transcript shows their
        // compaction notices.
        context_compaction: ag_contracts::ContextCompaction::Off,
        delegation: ag_contracts::Delegation::Off,
        provider_call_budget: None,
        continuation,
        execution_policy: ag_contracts::ExecutionPolicy::default(),
        folder: env.folder,
        main_checkout_root: env.main_checkout,
        model: assignment.agent.model().provider_model_str().to_string(),
        permission_mode,
        agent_profile,
        prompt: task_prompt(request),
        reasoning_level: turn::load_session_reasoning_level(&context.db, &context.session_id).await,
        request_kind: if history.turns.is_empty() {
            AgentRequestKind::SessionStart
        } else {
            AgentRequestKind::SessionResume
        },
        response_style: turn::load_session_response_style(&context.db, &context.session_id).await,
        // Task agents have no question through which the user could approve.
        sandbox_escapes: SandboxEscapes::Unavailable,
        // Task agents neither orchestrate, resolve review threads, nor add
        // session notes.
        session_turn_kind: ag_protocol::SessionTurnKind::Chat,
        host_caches: SessionTaskService::load_host_cache_sharing(&context.db, &context.session_id)
            .await,
        speed_mode: turn::load_session_speed_mode(&context.db, &context.session_id).await,
        sync_mcp,
        task_context,
        task_milestone,
        orchestrator_brief: None,
        tool_environment: ag_contracts::ToolEnvironment::default(),
    };

    Ok((history, prepared))
}

/// Places images after the JSON input with unique transport placeholders.
fn task_prompt(request: &SubmitAgentTaskRequest) -> TurnPrompt {
    let input = serde_json::json!(request.input).to_string();
    let mut prompt =
        TurnPrompt::from_agent_data(format!("Explicit task input (JSON data):\n{input}"));
    prompt.append_trailing_attachments(&request.input.attachments);

    prompt
}

fn replay(history: &TaskAgentHistoryRow) -> Option<String> {
    if history.turns.is_empty() {
        return None;
    }
    let turns = history
        .turns
        .iter()
        .map(|turn| {
            serde_json::json!({
                "input": turn.input,
                "response": turn.assistant_message,
            })
        })
        .collect::<Vec<_>>();

    Some(serde_json::json!({"task_history": turns}).to_string())
}

fn effect_transcript(
    history: &TaskAgentHistoryRow,
    request: &SubmitAgentTaskRequest,
    response: &ag_protocol::AgentResponse,
) -> SessionTranscript {
    let mut transcript = SessionTranscript::ephemeral(Vec::<SessionMessage>::new());
    for turn in &history.turns {
        transcript.append_message(
            SessionMessageKind::UserPrompt,
            &serde_json::json!(turn.input).to_string(),
        );
        transcript.append_message(SessionMessageKind::AssistantAnswer, &turn.assistant_message);
    }
    transcript.append_message(
        SessionMessageKind::UserPrompt,
        &serde_json::json!(request.input).to_string(),
    );
    transcript.append_message(SessionMessageKind::AssistantAnswer, &response.answer);

    transcript
}

fn stopped() -> SessionError {
    SessionError::StoppedByUser("[Stopped] Task interrupted by user.".to_string())
}

fn check_cancellation(cancellation: &CancellationToken) -> Result<(), SessionError> {
    if cancellation.is_cancelled() {
        return Err(stopped());
    }

    Ok(())
}

#[cfg(test)]
#[path = "task_turn_test.rs"]
mod tests;
