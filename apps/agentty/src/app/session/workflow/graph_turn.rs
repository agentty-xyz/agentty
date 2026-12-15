//! Graph task conversations: writers on the serial session worker, readers
//! beside it.

use std::fmt::Write as _;
use std::path::Path;
use std::sync::{Arc, Mutex};

use ag_contracts::{
    AgentDefinitionPrompt, AgentRequestKind, BaseCommit, OneShotError, SandboxEscapes,
    ToolEnvironment, TurnContinuation, TurnRequest,
};
use ag_protocol::{SessionTurnKind, parse_protocol_response_strict};
use ag_session::{
    AgentKind, EnvId, GraphExecutionRef, GraphPostProcessing, GraphWorkspaceAccess, ResolvedEnv,
    SessionDocumentAuthor, TaskWorktreeId, TranscriptNotice, node_question_notice,
};
use ag_worker::{GraphEnvLocation, GraphRunRequest, RunClient};
use async_trait::async_trait;
use tokio::sync::{mpsc, oneshot};
use tokio_util::sync::CancellationToken;

use super::base_branch::BaseBranchSnapshot;
use super::post_turn::{PostTurnContext, TurnFinalizerContext};
use super::task::{SessionTaskService, TaskWorktreeCommit};
use super::worker::{SessionWorkerContext, TurnMetadata};
use super::{StatusTransition, isolation, post_turn, session_document, turn};
use crate::app::node_commit::NodeCommitSteps;
use crate::app::service::SessionRunFactory;
use crate::app::session::SessionError;
use crate::app::{AppEvent, platform_sync, spawn};
use crate::domain::session::Status;
use crate::domain::session_message::{SessionMessage, SessionMessageKind, SessionTranscript};
use crate::domain::session_usage::LiveUsageRun;
use crate::domain::turn_prompt::{TurnPrompt, TurnPromptAttachment};
use crate::infra::db::{DbError, TaskAgentTurnMetadata};

/// Captured graph input and completion owned by one serial mailbox command.
pub(super) struct GraphTaskCommand {
    pub(super) cancellation: Arc<CancellationToken>,
    pub(super) completion: GraphTaskCompletion,
    pub(super) factory: Arc<dyn SessionRunFactory>,
    pub(super) operation_id: String,
    pub(super) request: GraphRunRequest,
    pub(super) resources: Arc<ag_worker::GraphResources>,
    /// Build job caps a writer's tool commands receive, resolved against
    /// the user's environment; empty for readers.
    pub(super) tool_environment: ToolEnvironment,
}

impl GraphTaskCommand {
    /// Whether this conversation runs beside the session worker instead of
    /// on its serial mailbox: it reads, or it works in a task worktree.
    ///
    /// Read-only nodes make no host effects, so only their shared Env lease
    /// orders them against writers and ordinary session work. A node in a
    /// task worktree touches no session work at all, and its Env lease
    /// orders it against the other nodes in that worktree. Their node's
    /// graph lease owns the session status, so neither hides a pending chat
    /// question behind `InProgress`.
    pub(super) fn runs_beside_worker(&self) -> bool {
        self.is_reader() || self.task_worktree().is_some()
    }

    /// Whether this conversation only reads its Env.
    fn is_reader(&self) -> bool {
        self.request
            .dispatch
            .node
            .execution
            .workspace_access
            .is_read()
    }

    /// Whether this conversation may change the session worktree, whose
    /// diff its edits then refresh.
    fn edits_session_worktree(&self) -> bool {
        !self.request.permission_mode.is_read_only() && self.task_worktree().is_none()
    }

    /// The task worktree this conversation works in, if any.
    fn task_worktree(&self) -> Option<&TaskWorktreeId> {
        match &self.request.dispatch.node.env_id {
            EnvId::TaskWorktree(worktree) => Some(worktree),
            EnvId::SessionWorktree(_) => None,
        }
    }

    /// The folder the claim located this conversation in.
    fn folder(&self) -> &Path {
        let GraphEnvLocation::Folder(folder) = &self.request.location;

        folder
    }
}

/// A worker completion acknowledges durable settlement, never provider return.
#[derive(Clone)]
pub(super) struct GraphTaskCompletion {
    body: Arc<Mutex<Option<String>>>,
    environment: Arc<Mutex<Option<GraphTaskEnvironment>>>,
    sender: Arc<Mutex<Option<GraphTaskResponse>>>,
}

type GraphTaskResponse = oneshot::Sender<Result<String, OneShotError>>;

impl GraphTaskCompletion {
    pub(super) fn new(sender: oneshot::Sender<Result<String, OneShotError>>) -> Self {
        Self {
            body: Arc::default(),
            environment: Arc::default(),
            sender: Arc::new(Mutex::new(Some(sender))),
        }
    }

    pub(super) fn finish(&self, result: Result<(), String>) {
        let result = result
            .and_then(|()| {
                self.body
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .take()
                    .ok_or_else(|| "Graph task finished without a response".into())
            })
            .map_err(OneShotError::new);
        drop(
            self.environment
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .take(),
        );
        if let Some(sender) = self
            .sender
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take()
        {
            let _ = sender.send(result);
        }
    }
}

pub(super) async fn run(
    context: &SessionWorkerContext,
    run_client: Arc<dyn RunClient>,
    task: &GraphTaskCommand,
) -> Result<(), SessionError> {
    *context
        .cancel_token
        .lock()
        .map_err(|_| SessionError::Workflow("cancel token lock poisoned".into()))? =
        task.cancellation.as_ref().clone();
    // Work in a task worktree changes neither the session's status nor its
    // diff.
    if task.task_worktree().is_some() {
        return attempt(context, run_client, task).await;
    }
    if task.is_reader() {
        let result = attempt(context, run_client, task).await;
        // Provider read-only modes are not a sandbox, so still surface any
        // change the reader made.
        post_turn::refresh_channel_diff_stats(&TurnFinalizerContext::from_worker(context)).await;

        return result;
    }
    let transition = StatusTransition::from_parts(
        context.app_event_tx.clone(),
        context.clock.clone(),
        context.db.clone(),
        context.session_id.clone(),
        context.session_update_versions.clone(),
        context.status.clone(),
    )
    .with_graph_activity(context.graph_activity.clone());
    transition
        .apply_or_invalid_transition(Status::InProgress)
        .await?;
    let result = attempt(context, run_client, task).await;
    let status_result = match &result {
        Ok(()) | Err(SessionError::StoppedByUser(_)) => Ok(Status::Review),
        Err(error) => Err(SessionError::Workflow(error.to_string())),
    };
    post_turn::finalize_channel_turn(&TurnFinalizerContext::from_worker(context), &status_result)
        .await;

    result
}

/// Waits for the node's Env lease, which completion keeps through
/// settlement, then runs the attempt.
async fn attempt(
    context: &SessionWorkerContext,
    run_client: Arc<dyn RunClient>,
    task: &GraphTaskCommand,
) -> Result<(), SessionError> {
    let environment = tokio::select! {
        biased;
        () = task.cancellation.cancelled() => return Err(stopped()),
        environment = GraphTaskEnvironment::acquire(task) => environment,
    };
    *task
        .completion
        .environment
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(environment);

    execute(context, run_client, task).await
}

/// Completion retains the selected task's leases through durable operation
/// settlement. Cancellation while acquiring either gate releases partial
/// leases.
struct GraphTaskEnvironment {
    _background_writer: Option<tokio::sync::OwnedRwLockWriteGuard<()>>,
    _reader: Option<tokio::sync::OwnedRwLockReadGuard<()>>,
    _writer: Option<tokio::sync::OwnedRwLockWriteGuard<()>>,
}

impl GraphTaskEnvironment {
    async fn acquire(task: &GraphTaskCommand) -> Self {
        let node = &task.request.dispatch.node;
        let environment = task.resources.environment(&node.env_id);

        match node.execution.workspace_access {
            // Validation limits background readers to fresh utilities; a task
            // conversation always takes the stricter shared-reader lease.
            GraphWorkspaceAccess::SharedRead | GraphWorkspaceAccess::BackgroundRead => Self {
                _background_writer: None,
                _reader: Some(environment.read_owned().await),
                _writer: None,
            },
            GraphWorkspaceAccess::ExclusiveWrite => Self {
                _background_writer: Some(
                    task.resources
                        .background_readers(&node.env_id)
                        .write_owned()
                        .await,
                ),
                _reader: None,
                _writer: Some(environment.write_owned().await),
            },
        }
    }
}

/// Whether the execution `execution` only commits the saved turn of its
/// node instead of running a turn.
async fn retries_commit(
    context: &SessionWorkerContext,
    execution: &GraphExecutionRef,
) -> Result<bool, SessionError> {
    Ok(context
        .db
        .graphs()
        .execution_history(execution)
        .await?
        .is_some_and(|history| history.retries_commit))
}

/// The provider conversation a turn of `kind` leaves for its instructions,
/// for the agents that keep one.
fn instruction_conversation_id(
    kind: AgentKind,
    provider_conversation_id: Option<&str>,
) -> Option<String> {
    if ag_worker::uses_persistent_session(kind) {
        ag_contracts::normalize_instruction_conversation_id(provider_conversation_id)
    } else {
        None
    }
}

async fn execute(
    context: &SessionWorkerContext,
    run_client: Arc<dyn RunClient>,
    task: &GraphTaskCommand,
) -> Result<(), SessionError> {
    let dispatch = &task.request.dispatch;
    let GraphExecutionRef::TaskAttempt { attempt_id, .. } = &dispatch.record.execution else {
        return Err(SessionError::Workflow(
            "Graph conversation requires a task attempt".into(),
        ));
    };
    let author = SessionDocumentAuthor::GraphNode {
        execution_id: attempt_id.clone(),
        graph_id: dispatch.record.graph_id.clone(),
        node_id: dispatch.node.id.clone(),
    };
    // A node whose turn is saved and whose commit failed runs no turn again.
    if retries_commit(context, &dispatch.record.execution).await? {
        return commit_saved_turn(context, run_client, (task, attempt_id)).await;
    }
    let (prepared, effects_prompt) = tokio::select! {
        biased;
        () = task.cancellation.cancelled() => return Err(stopped()),
        prepared = prepare(context, task, &author) => prepared?,
    };
    let permission_mode = prepared.permission_mode;
    let client = task
        .factory
        .create_graph_task(attempt_id, &context.session_id, dispatch.node.agent.kind())
        .map_err(turn::session_error_from_agent_error)?;
    let (event_tx, relayed_rx) = mpsc::unbounded_channel();
    let (relay_tx, event_rx) = mpsc::unbounded_channel();
    let (live_usage, consume_events) =
        turn::turn_event_consumer(context, event_rx, LiveUsageRun::Attempt(attempt_id.clone()));
    let consumer = spawn::spawn_detached(consume_events);
    let base_branch_scope = turn::base_branch_scope(context);
    let base_branch =
        BaseBranchSnapshot::capture(&base_branch_scope, dispatch.node.agent.kind()).await?;
    let (result, _) = tokio::join!(
        client.submit(prepared, event_tx, task.cancellation.as_ref().clone()),
        turn::relay_turn_events(context, task.edits_session_worktree(), relayed_rx, relay_tx),
    );
    if let Ok(result) = &result {
        ag_worker::record_turn_usage(&result.usage);
    }
    let cleanup = client.shutdown().await;
    let activity = consumer.await.unwrap_or_default();
    let node_model = dispatch.node.agent.model();
    let owner = turn::UsageOwner::turn(context, node_model.as_str());
    let result = turn::finish_attempt(owner, &activity, result, async {
        turn::verify_attempt(base_branch.as_ref(), &base_branch_scope, cleanup).await?;

        check_cancellation(&task.cancellation)
    })
    .await?;
    // Notes reach other nodes only through the session document, so the
    // saved response and the output bound consumers read leave them out.
    // Nodes never orchestrate: the run worker already drops their graph
    // directives, and the saved response leaves them out as well.
    let mut saved_response = result.assistant_message.clone();
    saved_response.notes.clear();
    saved_response.graph_directives.clear();
    let body = serde_json::json!(saved_response).to_string();
    let instruction_conversation_id = instruction_conversation_id(
        dispatch.node.agent.kind(),
        result.provider_conversation_id.as_deref(),
    );
    let recorded = context
        .db
        .graphs()
        .record_task_turn(
            dispatch,
            &TaskAgentTurnMetadata {
                assistant_message: body.clone(),
                harness_turn_report: result.harness_report,
                instruction_conversation_id,
                provider_conversation_id: result.provider_conversation_id,
                usage: result.usage,
            },
        )
        .await?;
    // The turn's usage is stored now; any earlier return drops it unstored.
    drop(live_usage);
    if recorded {
        mirror_node_questions(context, &dispatch.node.id, &result.assistant_message);
    }
    let effects_succeeded = result.assistant_message.questions.is_empty();
    if dispatch.node.execution.post_processing == GraphPostProcessing::SessionWorkflow
        && effects_succeeded
        && !permission_mode.is_read_only()
    {
        apply_effects(
            context,
            run_client,
            (task, attempt_id),
            &effects_prompt,
            &result.assistant_message.answer,
        )
        .await?;
    }
    check_cancellation(&task.cancellation)?;
    // Only a complete turn publishes its notes: one that asked questions
    // publishes nothing, and its continuation publishes its own.
    if effects_succeeded {
        publish_notes(context, &author, &result.assistant_message.notes, recorded).await;
    }
    *task
        .completion
        .body
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(body);

    Ok(())
}

/// Commits again the work of a node whose turn an earlier attempt saved and
/// whose commit failed, without running the turn.
///
/// The saved response is the node's response: the commit message and the
/// settlement read it as the turn itself would have. The turn's notes are
/// not saved with it, so none are published.
async fn commit_saved_turn(
    context: &SessionWorkerContext,
    run_client: Arc<dyn RunClient>,
    (task, attempt_id): (&GraphTaskCommand, &str),
) -> Result<(), SessionError> {
    let dispatch = &task.request.dispatch;
    let saved = context
        .db
        .graphs()
        .load_task_turn(&dispatch.record.execution)
        .await?
        .ok_or(SessionError::Workflow(
            "The node's saved turn is missing".into(),
        ))?;
    let response = parse_protocol_response_strict(
        &saved.assistant_message,
        dispatch.node.execution.response_profile,
    )
    .map_err(|error| SessionError::Workflow(error.to_string()))?;
    // As after a turn, a response that asks questions has no effects yet.
    if dispatch.node.execution.post_processing == GraphPostProcessing::SessionWorkflow
        && response.questions.is_empty()
        && !task.request.permission_mode.is_read_only()
    {
        validate_worktree(context, task).await?;
        apply_effects(
            context,
            run_client,
            (task, attempt_id),
            &graph_prompt(&task.request, None, &[], None),
            &response.answer,
        )
        .await?;
    }
    check_cancellation(&task.cancellation)?;
    *task
        .completion
        .body
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(saved.assistant_message);

    Ok(())
}

/// Mirrors a graph node's durably recorded clarification questions
/// into live chat, where the next reply answers them. Other answers stay in
/// the node's task conversation.
///
/// Storage appends the same question with its response receipt, so the
/// question is never lost when the response is saved, and redelivery never
/// asks twice.
fn mirror_node_questions(
    context: &SessionWorkerContext,
    node_id: &str,
    response: &ag_protocol::AgentResponse,
) {
    let Some(notice) = node_question_notice(node_id, response) else {
        return;
    };
    SessionTaskService::mirror_session_transcript_message(
        &context.transcript,
        &context.app_event_tx,
        &context.session_update_versions,
        &context.session_id,
        SessionMessageKind::WorkflowNotice,
        &notice,
    );
}

/// Runs host effects with only the graph node's explicit input and
/// response: `prompt` is the node's prompt without the session document,
/// so commit messages and review requests never quote other nodes' notes.
///
/// A node in a task worktree commits there, as one evolving commit against
/// the worktree's base commit, and never publishes. A node in the session's
/// worktree invalidates the session's focused review unless its effects
/// found nothing to commit.
async fn apply_effects(
    context: &SessionWorkerContext,
    run_client: Arc<dyn RunClient>,
    (task, attempt_id): (&GraphTaskCommand, &str),
    prompt: &TurnPrompt,
    answer: &str,
) -> Result<(), SessionError> {
    let dispatch = &task.request.dispatch;
    let run_client = ag_worker::scoped_client(
        run_client,
        ag_worker::RunScope {
            cancellation: Some(task.cancellation.as_ref().clone()),
            ..ag_worker::RunScope::default()
        },
    );
    let run_client: Arc<dyn RunClient> = match &task.request.provider_call_budget {
        Some(budget) => Arc::new(GraphEffectClient {
            client: run_client,
            budget: budget.clone(),
        }),
        None => run_client,
    };
    let mut post =
        PostTurnContext::from_worker(context, run_client, task.cancellation.as_ref().clone());
    let mut transcript = SessionTranscript::ephemeral(Vec::<SessionMessage>::new());
    transcript.append_message(SessionMessageKind::UserPrompt, &prompt.agent_text());
    transcript.append_message(SessionMessageKind::AssistantAnswer, answer);
    post.transcript = Arc::new(Mutex::new(transcript));
    // The node's commit steps belong to the node, not to the session chat,
    // which gets only the outcome of a failure: the node's own transcript
    // above is a throwaway.
    post.node_commit = Some(NodeCommitSteps::new(
        context.graph_activity.node_commits(),
        (
            context.session_id.as_str(),
            &dispatch.record.graph_id,
            &dispatch.node.id,
        ),
        (
            context.app_event_tx.clone(),
            context.session_update_versions.clone(),
        ),
        (context.db.clone(), Arc::clone(&context.transcript)),
    ));
    let base_commit = match task.task_worktree() {
        Some(worktree) => {
            // The node's commit hooks run in its own runtime's sandbox, since
            // nodes in other worktrees of the session commit meanwhile.
            let runtime_id = ag_worker::SessionRunClient::isolated_runtime_id(attempt_id)
                .map_err(turn::session_error_from_agent_error)?;
            post.commit_hooks = context.runtime_commit_hooks(runtime_id);
            post.folder = task.folder().to_path_buf();

            Some((
                task_worktree_base_commit(context, worktree).await?,
                worktree.branch(),
                worktree.worktree_id.as_str(),
            ))
        }
        None => None,
    };
    let (published_upstream_ref, policy) = match &base_commit {
        Some((base_commit, branch, worktree_id)) => (
            None,
            post_turn::TurnEffectPolicy::TaskWorktree(TaskWorktreeCommit {
                base_commit,
                branch,
                node_id: &dispatch.node.id,
                worktree_id,
            }),
        ),
        None => (
            context.load_published_upstream_ref().await,
            post_turn::TurnEffectPolicy::Task,
        ),
    };
    let effects = post_turn::apply_successful_turn_effects(
        &post,
        TurnMetadata {
            is_user_message: false,
            forwards_prompt: false,
            published_upstream_ref,
            reads_only: false,
            generated_turn: None,
            orchestrator: None,
            review_comment_thread_ids: Vec::new(),
            session_agent: dispatch.node.agent,
        },
        &[],
        Status::Review,
        policy,
    )
    .await;
    // No completion of this node's turn reaches the reducer, so a node in the
    // session's worktree ends the focused review itself unless it left
    // nothing to commit.
    if base_commit.is_none() && !matches!(effects, Ok(false)) {
        let _ = context
            .app_event_tx
            .send(AppEvent::SessionReviewInvalidated {
                session_id: context.session_id.clone(),
            });
    }
    effects?;

    Ok(())
}

/// Loads the commit task worktree `worktree` started from, which its
/// creation recorded before marking it ready.
async fn task_worktree_base_commit(
    context: &SessionWorkerContext,
    worktree: &TaskWorktreeId,
) -> Result<String, SessionError> {
    context
        .db
        .task_worktrees()
        .load_task_worktree(worktree)
        .await?
        .and_then(|row| row.base_commit)
        .ok_or_else(|| {
            SessionError::Workflow(format!(
                "Task worktree `{}` has no base commit to commit against",
                worktree.branch()
            ))
        })
}

/// Publishes the `notes` of a graph node's completed turn as `author` and
/// says in session chat what the document did not add.
///
/// Publication never fails the node: a document that cannot be written
/// leaves one warning instead. A redelivered turn, which `recorded` is
/// `false` for, repeats no warning about notes it refused or could not
/// save before.
async fn publish_notes(
    context: &SessionWorkerContext,
    author: &SessionDocumentAuthor,
    notes: &[String],
    recorded: bool,
) {
    if notes.is_empty() {
        return;
    }
    let notice =
        match session_document::publish_node_notes(&context.db, &context.session_id, author, notes)
            .await
        {
            Ok(notice) => {
                // An open notes panel reloads on the session's update.
                SessionTaskService::emit_session_updated(
                    &context.app_event_tx,
                    &context.session_update_versions,
                    &context.session_id,
                );

                notice.filter(|_| recorded)
            }
            Err(error) => recorded.then(|| {
                TranscriptNotice::SessionNotesWarning.format(format!(
                    "Could not save the notes from {}: {error}",
                    author.label()
                ))
            }),
        };
    if let Some(notice) = notice {
        SessionTaskService::append_workflow_notice(
            &context.transcript,
            &context.db,
            &context.app_event_tx,
            &context.session_update_versions,
            &context.session_id,
            &notice,
        )
        .await;
    }
}

/// Says once in session chat that the nodes of graph `graph_id` run
/// without the session notes, which could not be read.
async fn warn_unreadable_document(context: &SessionWorkerContext, graph_id: &str, error: &DbError) {
    let key = format!("Graph `{graph_id}` runs its nodes without the session notes");
    SessionTaskService::append_workflow_notice_once(
        &context.transcript,
        &context.db,
        &context.app_event_tx,
        &context.session_update_versions,
        &context.session_id,
        &key,
        &TranscriptNotice::SessionNotesWarning
            .format(format!("{key}, which could not be read: {error}")),
    )
    .await;
}

/// Builds the node's turn request, whose prompt carries the session
/// document as `author` reads it and whose tool commands get the task's
/// build job caps, and the same prompt without the document for host
/// effects.
///
/// A document that cannot be read fails no node: the node runs without the
/// document section, and session chat says so once per graph.
/// Waits out any branch operation of the session, then checks that the
/// node's worktree is still the linked worktree it was given, and resolves
/// it.
async fn validate_worktree(
    context: &SessionWorkerContext,
    task: &GraphTaskCommand,
) -> Result<ResolvedEnv, SessionError> {
    drop(context.branch_operation_lock.lock().await);
    match task.task_worktree() {
        Some(worktree) => {
            isolation::validate_task_worktree(
                context.fs_client.as_ref(),
                context.git_client.as_ref(),
                task.folder(),
                worktree,
            )
            .await
        }
        None => {
            isolation::validate_session_worktree(
                context.fs_client.as_ref(),
                context.git_client.as_ref(),
                &context.folder,
                &context.session_id,
            )
            .await
        }
    }
}

async fn prepare(
    context: &SessionWorkerContext,
    task: &GraphTaskCommand,
    author: &SessionDocumentAuthor,
) -> Result<(TurnRequest, TurnPrompt), SessionError> {
    let request = &task.request;
    let env = validate_worktree(context, task).await?;
    let node = &request.dispatch.node;
    let history = context
        .db
        .graphs()
        .execution_history(&request.dispatch.record.execution)
        .await?;
    let reply_attachments = history
        .as_ref()
        .map_or_else(Vec::new, |history| history.attachments.clone());
    let document = match context
        .db
        .session_documents()
        .load_session_document_tail(&context.session_id)
        .await
    {
        Ok(tail) => Some(session_document::prompt_section(&tail, author)),
        Err(error) => {
            warn_unreadable_document(context, &request.dispatch.record.graph_id, &error).await;

            None
        }
    };
    let continuation_prompt = history
        .as_ref()
        .and_then(|history| history.continuation_prompt.as_deref());
    let prompt = graph_prompt(
        request,
        document.as_deref(),
        &reply_attachments,
        continuation_prompt,
    );
    let effects_prompt = graph_prompt(request, None, &reply_attachments, continuation_prompt);
    let (task_milestone, task_context) =
        platform_sync::load_task_context(&context.db, &context.session_id).await;
    let session_project_id = turn::load_session_project_id(&context.db, &context.session_id).await;
    let sync_mcp = context
        .session_sync_mcp(session_project_id, request.permission_mode)
        .await;
    // A task worktree recorded the commit it started from; the session
    // worktree forked from its base branch.
    let base_commit = match task.task_worktree() {
        Some(worktree) => task_worktree_base_commit(context, worktree)
            .await
            .ok()
            .map(BaseCommit::new),
        None => {
            turn::base_branch_scope(context)
                .fork_point(node.agent.kind())
                .await
        }
    };
    let turn = TurnRequest {
        agent_profile: AgentDefinitionPrompt::active(node.definition.prompt.clone(), true),
        base_commit,
        // Graph nodes run bounded work whose results their graph keeps, and
        // no transcript shows their compaction notices.
        context_compaction: ag_contracts::ContextCompaction::Off,
        continuation: history.map_or_else(TurnContinuation::fresh, |history| {
            TurnContinuation::replaying(history.text)
        }),
        delegation: ag_contracts::Delegation::Off,
        execution_policy: ag_contracts::ExecutionPolicy::default(),
        folder: env.folder,
        main_checkout_root: env.main_checkout,
        model: node.agent.model().provider_model_str().to_string(),
        permission_mode: request.permission_mode,
        prompt,
        provider_call_budget: request.provider_call_budget.clone(),
        reasoning_level: turn::load_session_reasoning_level(&context.db, &context.session_id).await,
        // Each graph attempt owns a fresh provider context, even when it
        // replays this node's persisted transcript.
        request_kind: AgentRequestKind::SessionStart,
        response_style: turn::load_session_response_style(&context.db, &context.session_id).await,
        // Graph answers carry no approval, so graph turns cannot ask.
        sandbox_escapes: SandboxEscapes::Unavailable,
        // The node's prompt invites notes, also when it runs without the
        // session document, so every attempt keeps one schema.
        session_turn_kind: SessionTurnKind::GraphNode,
        host_caches: SessionTaskService::load_host_cache_sharing(&context.db, &context.session_id)
            .await,
        speed_mode: turn::load_session_speed_mode(&context.db, &context.session_id).await,
        sync_mcp,
        task_context,
        task_milestone,
        // Nodes never orchestrate, so their directives are never honoured.
        orchestrator_brief: None,
        tool_environment: task.tool_environment.clone(),
    };

    Ok((turn, effects_prompt))
}

/// Places every image after the JSON data and the session document section,
/// when given, with unique transport placeholders. Composer numbering
/// restarts on each reply, so cumulative attachments must not reuse those
/// markers or replace strings inside the JSON data or the document.
fn graph_prompt(
    request: &GraphRunRequest,
    document: Option<&str>,
    reply_attachments: &[TurnPromptAttachment],
    continuation_prompt: Option<&str>,
) -> TurnPrompt {
    let node = &request.dispatch.node;
    let mut prompt = TurnPrompt::from_agent_data(node.request.agent_text());
    let input = serde_json::json!({
        "objective": node.objective,
        "bound_results": request.dispatch.inputs.iter().map(|input| serde_json::json!({
            "reference": input.reference,
            "body": input.body,
        })).collect::<Vec<_>>(),
    });
    let _ = write!(
        prompt.text,
        "\n\nGraph objective and exact bound results (JSON data):\n{input}"
    );
    if let Some(document) = document {
        let _ = write!(prompt.text, "\n\n{document}");
    }
    if let Some(continuation) = continuation_prompt {
        let _ = write!(
            prompt.text,
            "\n\nCurrent instruction for this attempt:\n{continuation}\n\nFollow this \
             continuation with the original task and bound results as context. Prior responses \
             are historical evidence; check the current workspace when addressing requested fixes."
        );
    }
    prompt.append_trailing_attachments(node.request.attachments.iter().chain(reply_attachments));

    prompt
}

fn stopped() -> SessionError {
    SessionError::StoppedByUser("[Stopped] Graph task interrupted by user.".into())
}

fn check_cancellation(cancellation: &CancellationToken) -> Result<(), SessionError> {
    if cancellation.is_cancelled() {
        return Err(stopped());
    }

    Ok(())
}

/// Ordered utility children retain their own limits under the graph ceiling.
struct GraphEffectClient {
    budget: ag_contracts::ProviderCallBudget,
    client: Arc<dyn RunClient>,
}

#[async_trait]
impl RunClient for GraphEffectClient {
    async fn submit(
        &self,
        mut request: ag_contracts::OneShotRequest,
    ) -> Result<ag_contracts::OneShotSubmission, OneShotError> {
        request.provider_call_budget = Some(match request.provider_call_budget {
            Some(budget) => budget.with_ceiling(self.budget.clone()),
            None => self.budget.clone(),
        });

        self.client.submit(request).await
    }
}

#[cfg(test)]
#[path = "graph_turn_test.rs"]
mod tests;
