//! Foreground-owned session workflow actor and cloneable control handle.
//!
//! [`SessionRuntime`] owns the live [`SessionManager`] plus a bounded command
//! mailbox. The terminal runtime drives accepted commands on the foreground
//! task so reducer-owned render snapshots and session handles remain coherent,
//! while [`SessionRuntimeHandle`] gives background callers a cloneable
//! `Send + Sync` capability without sharing all of [`crate::app::App`] behind
//! a mutex.

use std::future::poll_fn;
use std::ops::{Deref, DerefMut};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::task::Poll;

use ag_session::{
    AnswerQuestionsRequest, CreateSessionRequest, DurableMessageRequest, HostContext, HostProject,
    HostProjectStatus, MessageImage, ProjectScope, ProjectSessions, ReviewRequest,
    ReviewRequestMerge, Session, SessionDiffFile, SessionError, SessionFileEntry, SessionId,
    SessionListEntry, SessionSummary,
};
use tokio::sync::{mpsc, oneshot, watch};
use tokio_util::sync::CancellationToken;

use crate::app::SessionManager;
use crate::app::command_gateway::{
    CommandDelivery, CommandInitiator, GraphProposalCommand, RemoteScope, ReviewRequestCommand,
    SessionCommand, SessionMutation,
};

/// Maximum number of accepted API commands waiting for foreground execution.
const SESSION_RUNTIME_COMMAND_CAPACITY: usize = 32;
/// Stable error returned after the foreground session runtime has stopped.
const SESSION_RUNTIME_UNAVAILABLE: &str = "Session runtime is unavailable";

/// A read query or an enveloped mutation awaiting foreground admission.
///
/// Each read sits in the query type of its remote-control scope, which the
/// foreground dispatch applies by variant: [`ProjectQuery`] reads a listed
/// project, or the list, and reaches a paired device only for a project the
/// host lists, [`SessionQuery`] reads the session [`Self::Session`] names
/// and reaches a paired device only while the host lists that session on a
/// listed project's page, and [`LocalQuery`] is not served to remote
/// control.
pub(crate) enum SessionRuntimeCommand {
    /// A read of a listed project, or of the projects the host lists.
    Project {
        initiator: CommandInitiator,
        query: ProjectQuery,
    },
    /// A read of one session.
    Session {
        initiator: CommandInitiator,
        query: SessionQuery,
        session_id: SessionId,
    },
    /// A read of graphs, proposals, or tasks by their own identity.
    Local {
        initiator: CommandInitiator,
        query: LocalQuery,
    },
    /// Trusted handoff of an already admitted graph task to its serial owner.
    /// No session service exposes it.
    RunGraphNode {
        admitted_tx: oneshot::Sender<()>,
        cancellation: CancellationToken,
        request: Box<ag_worker::GraphRunRequest>,
        response_tx: oneshot::Sender<Result<String, ag_contracts::OneShotError>>,
    },
    /// A mutation, which shared admission checks against its initiator.
    Mutation(SessionCommand),
}

/// A read of the project a [`ProjectScope`] names, or of the projects the
/// host lists.
pub(crate) enum ProjectQuery {
    HostContext {
        response_tx: oneshot::Sender<Result<HostContext, SessionError>>,
        scope: ProjectScope,
    },
    /// Lists the project's loaded sessions, the ones the host lists for it,
    /// with its status read in the same turn.
    List {
        response_tx: oneshot::Sender<Result<ProjectSessions, SessionError>>,
        scope: ProjectScope,
    },
    ListProjectFiles {
        response_tx: oneshot::Sender<Result<Vec<SessionFileEntry>, SessionError>>,
        scope: ProjectScope,
    },
    /// Lists the projects the host lists, in its switcher's order.
    ListProjects {
        response_tx: oneshot::Sender<Result<Vec<HostProject>, SessionError>>,
    },
    /// Reports the active project's status.
    ProjectStatus {
        response_tx: oneshot::Sender<Result<HostProjectStatus, SessionError>>,
    },
    /// Reports whether the host lists the session.
    SessionListed {
        response_tx: oneshot::Sender<Result<bool, SessionError>>,
        session_id: SessionId,
    },
}

impl ProjectQuery {
    /// Classifies the read for a paired device: the project its scope
    /// names, the session it asks about, or the project list.
    pub(crate) fn remote_scope(&self) -> RemoteScope<'_> {
        match self {
            Self::HostContext { scope, .. }
            | Self::List { scope, .. }
            | Self::ListProjectFiles { scope, .. } => RemoteScope::Project(*scope),
            Self::ListProjects { .. } => RemoteScope::ProjectList,
            Self::ProjectStatus { .. } => RemoteScope::Project(ProjectScope::Active),
            Self::SessionListed { session_id, .. } => RemoteScope::Session(session_id),
        }
    }

    /// Answers the read with `refusal` instead of serving it. A session out
    /// of the caller's reach is reported as not listed.
    pub(crate) fn refuse(self, refusal: SessionError) {
        match self {
            Self::HostContext { response_tx, .. } => {
                let _ = response_tx.send(Err(refusal));
            }
            Self::List { response_tx, .. } => {
                let _ = response_tx.send(Err(refusal));
            }
            Self::ListProjectFiles { response_tx, .. } => {
                let _ = response_tx.send(Err(refusal));
            }
            Self::ListProjects { response_tx } => {
                let _ = response_tx.send(Err(refusal));
            }
            Self::ProjectStatus { response_tx } => {
                let _ = response_tx.send(Err(refusal));
            }
            Self::SessionListed { response_tx, .. } => {
                let _ = response_tx.send(Ok(false));
            }
        }
    }
}

/// A read of the session its [`SessionRuntimeCommand::Session`] names.
pub(crate) enum SessionQuery {
    Get {
        response_tx: oneshot::Sender<Result<Option<Session>, SessionError>>,
    },
    GetDiff {
        response_tx: oneshot::Sender<Result<Option<Vec<SessionDiffFile>>, SessionError>>,
    },
    /// Reads the session's shared notes document.
    GetDocument {
        response_tx: oneshot::Sender<Result<ag_session::SessionDocument, SessionError>>,
    },
    /// Reads the session's graphs as the terminal inspector loads them.
    GetGraphs {
        graph_id: Option<String>,
        node_id: Option<String>,
        response_tx: oneshot::Sender<Result<ag_session::SessionGraphs, SessionError>>,
    },
    ListFiles {
        response_tx: oneshot::Sender<Result<Option<Vec<SessionFileEntry>>, SessionError>>,
    },
}

impl SessionQuery {
    /// Answers the read as the host answers a session it does not list: no
    /// session, diff, or files, and not found for its document and graphs,
    /// as remote control reports a session it cannot see.
    pub(crate) fn answer_unlisted(self) {
        match self {
            Self::Get { response_tx } => {
                let _ = response_tx.send(Ok(None));
            }
            Self::GetDiff { response_tx } => {
                let _ = response_tx.send(Ok(None));
            }
            Self::GetDocument { response_tx } => {
                let _ = response_tx.send(Err(SessionError::NotFound));
            }
            Self::GetGraphs { response_tx, .. } => {
                let _ = response_tx.send(Err(SessionError::NotFound));
            }
            Self::ListFiles { response_tx } => {
                let _ = response_tx.send(Ok(None));
            }
        }
    }
}

/// A read by graph, proposal, or task identity, or of a session's tasks,
/// which only the terminal and in-process callers make.
pub(crate) enum LocalQuery {
    GetAgentTaskHistory {
        response_tx: oneshot::Sender<Result<Option<ag_session::TaskAgentHistory>, SessionError>>,
        task_id: String,
    },
    GetExecutionGraph {
        graph_id: String,
        response_tx:
            oneshot::Sender<Result<Option<ag_session::ExecutionGraphProgress>, SessionError>>,
    },
    GetGraphProposal {
        id: String,
        response_tx: oneshot::Sender<Result<Option<ag_session::GraphProposalState>, SessionError>>,
    },
    GetTask {
        response_tx: oneshot::Sender<Result<Option<ag_session::Task>, SessionError>>,
        task_id: String,
    },
    ListTasks {
        response_tx: oneshot::Sender<Result<Vec<ag_session::Task>, SessionError>>,
        session_id: SessionId,
    },
}

impl LocalQuery {
    /// Answers the read with `refusal` instead of serving it.
    pub(crate) fn refuse(self, refusal: SessionError) {
        match self {
            Self::GetAgentTaskHistory { response_tx, .. } => {
                let _ = response_tx.send(Err(refusal));
            }
            Self::GetExecutionGraph { response_tx, .. } => {
                let _ = response_tx.send(Err(refusal));
            }
            Self::GetGraphProposal { response_tx, .. } => {
                let _ = response_tx.send(Err(refusal));
            }
            Self::GetTask { response_tx, .. } => {
                let _ = response_tx.send(Err(refusal));
            }
            Self::ListTasks { response_tx, .. } => {
                let _ = response_tx.send(Err(refusal));
            }
        }
    }
}

/// Cloneable control capability for the foreground session runtime.
#[derive(Clone)]
pub(crate) struct SessionRuntimeHandle {
    command_tx: mpsc::Sender<SessionRuntimeCommand>,
    consumer_state: Arc<SessionRuntimeConsumerState>,
    initiator: CommandInitiator,
}

impl SessionRuntimeHandle {
    /// Returns whether `error` reports that the foreground runtime did not
    /// answer the command, so its caller may deliver the command again.
    pub(crate) fn is_unavailable(error: &SessionError) -> bool {
        matches!(error, SessionError::Operation(message) if message == SESSION_RUNTIME_UNAVAILABLE)
    }

    /// Waits until a foreground consumer accepts commands, for work that
    /// starts before the terminal loop does.
    pub(crate) async fn wait_until_available(&self) {
        let mut consumer_rx = self.consumer_state.subscribe();
        // This handle keeps the sender alive, so the wait cannot fail.
        let _ = consumer_rx.wait_for(|is_active| *is_active).await;
    }

    pub(crate) async fn get_graph_proposal(
        &self,
        id: &str,
    ) -> Result<Option<ag_session::GraphProposalState>, SessionError> {
        self.request_local(|response_tx| LocalQuery::GetGraphProposal {
            id: id.into(),
            response_tx,
        })
        .await
    }

    pub(crate) async fn generate_graph_proposal(
        &self,
        request: ag_session::GenerateGraphProposalRequest,
    ) -> Result<(), SessionError> {
        self.request_admission(SessionMutation::GraphProposal {
            command: GraphProposalCommand::Generate(Box::new(request)),
        })
        .await
    }

    pub(crate) async fn act_on_graph_proposal(
        &self,
        id: &str,
        version: u32,
        action: ag_session::GraphProposalAction,
    ) -> Result<(), SessionError> {
        self.request_admission(SessionMutation::GraphProposal {
            command: GraphProposalCommand::Act {
                id: id.into(),
                version,
                action,
            },
        })
        .await
    }

    pub(crate) async fn get_execution_graph(
        &self,
        graph_id: &str,
    ) -> Result<Option<ag_session::ExecutionGraphProgress>, SessionError> {
        self.request_local(|response_tx| LocalQuery::GetExecutionGraph {
            graph_id: graph_id.into(),
            response_tx,
        })
        .await
    }

    /// Reads a session's graphs as the terminal inspector loads them.
    pub(crate) async fn session_graphs(
        &self,
        request: ag_session::SessionGraphsRequest,
    ) -> Result<ag_session::SessionGraphs, SessionError> {
        let ag_session::SessionGraphsRequest {
            graph_id,
            node_id,
            session_id,
        } = request;

        self.request_session(session_id, |response_tx| SessionQuery::GetGraphs {
            graph_id,
            node_id,
            response_tx,
        })
        .await
    }

    /// Admits one snapshot-bound inspector action, which the foreground
    /// owner checks against the graph's current snapshot.
    pub(crate) async fn act_on_session_graph(
        &self,
        request: ag_session::SessionGraphActionRequest,
    ) -> Result<(), SessionError> {
        self.request_admission(SessionMutation::ActOnSessionGraph {
            request: Box::new(request),
        })
        .await
    }

    pub(crate) async fn cancel_execution_graph(
        &self,
        request: ag_session::GraphControlRequest,
    ) -> Result<(), SessionError> {
        self.request_admission(SessionMutation::CancelExecutionGraph { request })
            .await
    }

    pub(crate) async fn withdraw_execution_graph_node(
        &self,
        request: ag_session::WithdrawGraphNodeRequest,
    ) -> Result<(), SessionError> {
        self.request_admission(SessionMutation::WithdrawExecutionGraphNode { request })
            .await
    }

    pub(crate) async fn cancel_execution_graph_node(
        &self,
        request: ag_session::CancelGraphNodeRequest,
    ) -> Result<(), SessionError> {
        self.request_admission(SessionMutation::CancelExecutionGraphNode {
            request: Box::new(request),
        })
        .await
    }

    pub(crate) async fn resume_execution_graph(
        &self,
        request: ag_session::ResumeExecutionGraphRequest,
    ) -> Result<(), SessionError> {
        self.request_admission(SessionMutation::ResumeExecutionGraph { request })
            .await
    }

    pub(crate) async fn extend_execution_graph_budget(
        &self,
        request: ag_session::ExtendGraphBudgetRequest,
    ) -> Result<(), SessionError> {
        self.request_admission(SessionMutation::ExtendExecutionGraphBudget { request })
            .await
    }

    pub(crate) async fn continue_execution_graph_node(
        &self,
        request: ag_session::ContinueGraphNodeRequest,
    ) -> Result<(), SessionError> {
        self.request_admission(SessionMutation::ContinueExecutionGraphNode {
            request: Box::new(request),
        })
        .await
    }

    pub(crate) async fn run_graph_node(
        &self,
        request: ag_worker::GraphRunRequest,
        cancellation: CancellationToken,
    ) -> Result<String, ag_contracts::OneShotError> {
        // The executor already owns durable admission. This handoff only asks
        // the foreground owner to enqueue it, and completion belongs to the
        // worker.
        let mut consumer_rx = self.consumer_state.subscribe();
        if !*consumer_rx.borrow_and_update() {
            return Err(ag_contracts::OneShotError::new(SESSION_RUNTIME_UNAVAILABLE));
        }
        let (response_tx, response_rx) = oneshot::channel();
        let (admitted_tx, admitted_rx) = oneshot::channel();
        let command = SessionRuntimeCommand::RunGraphNode {
            admitted_tx,
            cancellation,
            request: Box::new(request),
            response_tx,
        };
        tokio::select! {
            biased;
            _ = consumer_rx.wait_for(|active| !*active) => return Err(ag_contracts::OneShotError::new(SESSION_RUNTIME_UNAVAILABLE)),
            result = self.command_tx.send(command) => result.map_err(|_| ag_contracts::OneShotError::new(SESSION_RUNTIME_UNAVAILABLE))?,
        }
        // Only the worker may acknowledge settlement once it owns delivery.
        tokio::select! {
            biased;
            result = admitted_rx => result.map_err(|_| ag_contracts::OneShotError::new(SESSION_RUNTIME_UNAVAILABLE))?,
            _ = consumer_rx.wait_for(|active| !*active) => return Err(ag_contracts::OneShotError::new(SESSION_RUNTIME_UNAVAILABLE)),
        }
        response_rx
            .await
            .map_err(|_| ag_contracts::OneShotError::new(SESSION_RUNTIME_UNAVAILABLE))?
    }

    pub(crate) async fn start_execution_graph(
        &self,
        request: ag_session::StartExecutionGraphRequest,
    ) -> Result<(), SessionError> {
        self.request_admission(SessionMutation::StartExecutionGraph {
            request: Box::new(request),
        })
        .await
    }

    pub(crate) async fn accept_execution_graph_result(
        &self,
        reference: ag_session::GraphResultRef,
    ) -> Result<(), SessionError> {
        self.request_admission(SessionMutation::AcceptExecutionGraphResult {
            reference: Box::new(reference),
        })
        .await
    }

    /// Admits an isolated task through the same foreground gateway.
    pub(crate) async fn submit_agent_task(
        &self,
        session_id: &SessionId,
        request: ag_session::SubmitAgentTaskRequest,
    ) -> Result<(), SessionError> {
        self.request_admission(SessionMutation::SubmitAgentTask {
            request: Box::new(request),
            session_id: session_id.clone(),
        })
        .await
    }

    /// Records standalone acceptance through the shared mutation gateway.
    pub(crate) async fn accept_agent_plan(
        &self,
        session_id: &SessionId,
        request: ag_session::AcceptTaskPlanRequest,
    ) -> Result<(), SessionError> {
        self.request_admission(SessionMutation::AcceptAgentPlan {
            request,
            session_id: session_id.clone(),
        })
        .await
    }

    /// Loads a task-owned conversation through the foreground query path.
    pub(crate) async fn get_agent_task_history(
        &self,
        task_id: &str,
    ) -> Result<Option<ag_session::TaskAgentHistory>, SessionError> {
        self.request_local(|response_tx| LocalQuery::GetAgentTaskHistory {
            response_tx,
            task_id: task_id.to_string(),
        })
        .await
    }

    /// Persists a desired outcome through shared admission without execution.
    pub(crate) async fn create_task(
        &self,
        session_id: &SessionId,
        request: ag_session::CreateTaskRequest,
    ) -> Result<(), SessionError> {
        self.request_admission(SessionMutation::CreateTask {
            request,
            session_id: session_id.clone(),
        })
        .await
    }

    /// Lists one session's task history through the foreground actor.
    pub(crate) async fn list_tasks(
        &self,
        session_id: &SessionId,
    ) -> Result<Vec<ag_session::Task>, SessionError> {
        self.request_local(|response_tx| LocalQuery::ListTasks {
            response_tx,
            session_id: session_id.clone(),
        })
        .await
    }

    /// Submits an explicit attempt through shared admission.
    pub(crate) async fn submit_task(
        &self,
        session_id: &SessionId,
        request: ag_session::SubmitTaskRequest,
    ) -> Result<(), SessionError> {
        self.request_admission(SessionMutation::SubmitTask {
            request,
            session_id: session_id.clone(),
        })
        .await
    }

    /// Reads task history through the foreground actor.
    pub(crate) async fn get_task(
        &self,
        task_id: &str,
    ) -> Result<Option<ag_session::Task>, SessionError> {
        self.request_local(|response_tx| LocalQuery::GetTask {
            response_tx,
            task_id: task_id.to_string(),
        })
        .await
    }

    /// Persists explicit outcome acceptance through shared admission.
    pub(crate) async fn complete_task(&self, task_id: &str) -> Result<(), SessionError> {
        self.request_admission(SessionMutation::CompleteTask {
            task_id: task_id.to_string(),
        })
        .await
    }

    /// Selects caller provenance without changing mailbox ordering. The
    /// foreground owner answers every request a session service can make
    /// through a [`CommandInitiator::Remote`] handle within the
    /// remote-control scope, refusing the others.
    pub(crate) fn with_initiator(mut self, initiator: CommandInitiator) -> Self {
        self.initiator = initiator;

        self
    }

    /// Creates one session through the runtime actor.
    pub(crate) async fn create_session(
        &self,
        request: CreateSessionRequest,
    ) -> Result<SessionId, SessionError> {
        self.request_mutation(|response_tx| CommandDelivery::Create {
            request,
            response_tx: Some(response_tx),
        })
        .await
    }

    /// Loads one complete session aggregate through the runtime actor.
    pub(crate) async fn get_session(
        &self,
        session_id: &SessionId,
    ) -> Result<Option<Session>, SessionError> {
        self.request_session(session_id.clone(), |response_tx| SessionQuery::Get {
            response_tx,
        })
        .await
    }

    /// Loads the files one session changes through the runtime actor, which
    /// computes the diff off the foreground loop.
    pub(crate) async fn get_session_diff(
        &self,
        session_id: &SessionId,
    ) -> Result<Option<Vec<SessionDiffFile>>, SessionError> {
        self.request_session(session_id.clone(), |response_tx| SessionQuery::GetDiff {
            response_tx,
        })
        .await
    }

    /// Reads one session's shared notes document through the runtime actor.
    pub(crate) async fn get_session_document(
        &self,
        session_id: &SessionId,
    ) -> Result<ag_session::SessionDocument, SessionError> {
        self.request_session(session_id.clone(), |response_tx| {
            SessionQuery::GetDocument { response_tx }
        })
        .await
    }

    /// Lists the files and directories in one session's worktree through
    /// the runtime actor, which walks the worktree off the foreground loop.
    pub(crate) async fn list_session_files(
        &self,
        session_id: &SessionId,
    ) -> Result<Option<Vec<SessionFileEntry>>, SessionError> {
        self.request_session(session_id.clone(), |response_tx| SessionQuery::ListFiles {
            response_tx,
        })
        .await
    }

    /// Lists the files and directories in `scope`'s checkout through the
    /// runtime actor, which walks the checkout off the foreground loop.
    pub(crate) async fn list_project_files_for(
        &self,
        scope: ProjectScope,
    ) -> Result<Vec<SessionFileEntry>, SessionError> {
        self.request_project(|response_tx| ProjectQuery::ListProjectFiles { response_tx, scope })
            .await
    }

    /// Describes `scope`'s project, which new sessions requested for it are
    /// created in, through the runtime actor.
    pub(crate) async fn host_context_for(
        &self,
        scope: ProjectScope,
    ) -> Result<HostContext, SessionError> {
        self.request_project(|response_tx| ProjectQuery::HostContext { response_tx, scope })
            .await
    }

    /// Reports the active project's branch, its distance from upstream, and
    /// its latest explicit sync through the runtime actor.
    pub(crate) async fn project_status(&self) -> Result<HostProjectStatus, SessionError> {
        self.request_project(|response_tx| ProjectQuery::ProjectStatus { response_tx })
            .await
    }

    /// Lists the projects the host lists, in its switcher's order, through
    /// the runtime actor.
    pub(crate) async fn list_projects(&self) -> Result<Vec<HostProject>, SessionError> {
        self.request_project(|response_tx| ProjectQuery::ListProjects { response_tx })
            .await
    }

    /// Lists `scope`'s sessions with the project's status, both read in one
    /// foreground turn, through the runtime actor.
    pub(crate) async fn project_sessions(
        &self,
        scope: ProjectScope,
    ) -> Result<ProjectSessions, SessionError> {
        self.request_project(|response_tx| ProjectQuery::List { response_tx, scope })
            .await
    }

    /// Reports whether the host lists `session_id` through the runtime
    /// actor, which loads the page of the session's listed project when
    /// needed.
    pub(crate) async fn is_session_listed(
        &self,
        session_id: &SessionId,
    ) -> Result<bool, SessionError> {
        self.request_project(|response_tx| ProjectQuery::SessionListed {
            response_tx,
            session_id: session_id.clone(),
        })
        .await
    }

    /// Starts or queues a sync of `scope`'s branch through the runtime
    /// actor.
    pub(crate) async fn sync_project_for(&self, scope: ProjectScope) -> Result<(), SessionError> {
        self.request_admission(SessionMutation::SyncProject { scope })
            .await
    }

    /// Lists the loaded sessions in display order through the runtime actor.
    pub(crate) async fn list_sessions(&self) -> Result<Vec<SessionSummary>, SessionError> {
        let entries = self.list_session_entries().await?;

        Ok(entries.into_iter().map(|entry| entry.summary).collect())
    }

    /// Lists the active project's loaded sessions in display order, with
    /// their list stats, through the runtime actor.
    pub(crate) async fn list_session_entries(&self) -> Result<Vec<SessionListEntry>, SessionError> {
        let project_sessions = self.project_sessions(ProjectScope::Active).await?;

        Ok(project_sessions.entries)
    }

    /// Sends one message through the runtime actor.
    pub(crate) async fn send_message(
        &self,
        session_id: &SessionId,
        message: String,
    ) -> Result<(), SessionError> {
        let session_id = session_id.clone();

        self.request_admission(SessionMutation::SendMessage {
            images: Vec::new(),
            message,
            session_id,
        })
        .await
    }

    /// Sends one message with images through the runtime actor.
    pub(crate) async fn send_message_with_images(
        &self,
        session_id: &SessionId,
        message: String,
        images: Vec<MessageImage>,
    ) -> Result<(), SessionError> {
        let session_id = session_id.clone();

        self.request_admission(SessionMutation::SendMessage {
            images,
            message,
            session_id,
        })
        .await
    }

    /// Submits one durable turn through the runtime actor.
    pub(crate) async fn submit_durable_message(
        &self,
        session_id: &SessionId,
        request: DurableMessageRequest,
    ) -> Result<(), SessionError> {
        let session_id = session_id.clone();

        self.request_admission(SessionMutation::SubmitDurableMessage {
            request,
            session_id,
        })
        .await
    }

    /// Answers one complete clarification-question set through the runtime
    /// actor.
    pub(crate) async fn answer_questions(
        &self,
        session_id: &SessionId,
        request: AnswerQuestionsRequest,
    ) -> Result<(), SessionError> {
        let session_id = session_id.clone();

        self.request_admission(SessionMutation::AnswerQuestions {
            request,
            session_id,
        })
        .await
    }

    /// Cancels one session through the runtime actor.
    pub(crate) async fn cancel_session(&self, session_id: &SessionId) -> Result<(), SessionError> {
        let session_id = session_id.clone();

        self.request_admission(SessionMutation::Cancel { session_id })
            .await
    }

    /// Stops one session's running turn through the runtime actor.
    pub(crate) async fn stop_turn(&self, session_id: &SessionId) -> Result<(), SessionError> {
        let session_id = session_id.clone();

        self.request_admission(SessionMutation::StopTurn { session_id })
            .await
    }

    /// Starts or queues one session branch rebase through the runtime actor.
    pub(crate) async fn rebase_session(&self, session_id: &SessionId) -> Result<(), SessionError> {
        let session_id = session_id.clone();

        self.request_admission(SessionMutation::Rebase { session_id })
            .await
    }

    /// Changes one session's settings through the runtime actor.
    pub(crate) async fn update_session_settings(
        &self,
        session_id: &SessionId,
        change: ag_session::SessionSettingsChange,
    ) -> Result<(), SessionError> {
        let session_id = session_id.clone();

        self.request_admission(SessionMutation::UpdateSettings { change, session_id })
            .await
    }

    /// Enqueues one session for merge through the runtime actor.
    pub(crate) async fn merge_session(&self, session_id: &SessionId) -> Result<(), SessionError> {
        let session_id = session_id.clone();

        self.request_admission(SessionMutation::Merge { session_id })
            .await
    }

    /// Queues creation or refresh of one review request through the runtime
    /// actor.
    pub(crate) async fn create_review_request(
        &self,
        session_id: &SessionId,
    ) -> Result<ReviewRequest, SessionError> {
        let session_id = session_id.clone();

        self.request_mutation(|response_tx| CommandDelivery::Review {
            request: ReviewRequestCommand::new(session_id, None),
            response_tx: Some(response_tx),
        })
        .await
    }

    /// Merges one session's pull request on its forge through the runtime
    /// actor, bypassing branch protections only when `bypass`, and waits for
    /// the forge's answer.
    pub(crate) async fn merge_review_request(
        &self,
        session_id: &SessionId,
        bypass: bool,
    ) -> Result<ReviewRequestMerge, SessionError> {
        let session_id = session_id.clone();

        self.request_mutation(|response_tx| CommandDelivery::ReviewRequestMerge {
            bypass,
            response_tx: Some(response_tx),
            session_id,
        })
        .await
    }

    /// Asks for one project read under this handle's initiator.
    async fn request_project<ResultValue>(
        &self,
        query: impl FnOnce(oneshot::Sender<Result<ResultValue, SessionError>>) -> ProjectQuery,
    ) -> Result<ResultValue, SessionError> {
        self.request(|response_tx| SessionRuntimeCommand::Project {
            initiator: self.initiator,
            query: query(response_tx),
        })
        .await
    }

    /// Asks for one graph, proposal, or task read under this handle's
    /// initiator.
    async fn request_local<ResultValue>(
        &self,
        query: impl FnOnce(oneshot::Sender<Result<ResultValue, SessionError>>) -> LocalQuery,
    ) -> Result<ResultValue, SessionError> {
        self.request(|response_tx| SessionRuntimeCommand::Local {
            initiator: self.initiator,
            query: query(response_tx),
        })
        .await
    }

    /// Asks for one read of `session_id` under this handle's initiator.
    async fn request_session<ResultValue>(
        &self,
        session_id: SessionId,
        query: impl FnOnce(oneshot::Sender<Result<ResultValue, SessionError>>) -> SessionQuery,
    ) -> Result<ResultValue, SessionError> {
        self.request(|response_tx| SessionRuntimeCommand::Session {
            initiator: self.initiator,
            query: query(response_tx),
            session_id,
        })
        .await
    }

    /// Delivers ordinary inputs with a reply that ends at admission.
    async fn request_admission(&self, request: SessionMutation) -> Result<(), SessionError> {
        self.request_mutation(|response_tx| CommandDelivery::Admission {
            request,
            response_tx: Some(response_tx),
        })
        .await
    }

    /// Attaches identity before a mutation enters the bounded mailbox.
    async fn request_mutation<ResultValue>(
        &self,
        delivery: impl FnOnce(oneshot::Sender<Result<ResultValue, SessionError>>) -> CommandDelivery,
    ) -> Result<ResultValue, SessionError> {
        self.request(|response_tx| {
            SessionRuntimeCommand::Mutation(SessionCommand::new(
                self.initiator,
                delivery(response_tx),
            ))
        })
        .await
    }

    /// Enqueues one typed command and waits for its per-command response.
    async fn request<ResultValue>(
        &self,
        command: impl FnOnce(
            oneshot::Sender<Result<ResultValue, SessionError>>,
        ) -> SessionRuntimeCommand,
    ) -> Result<ResultValue, SessionError> {
        let mut consumer_rx = self.consumer_state.subscribe();
        let consumer_is_active = *consumer_rx.borrow_and_update();
        if !consumer_is_active {
            return Err(SessionError::Operation(
                SESSION_RUNTIME_UNAVAILABLE.to_string(),
            ));
        }

        let (response_tx, response_rx) = oneshot::channel();
        tokio::select! {
            biased;
            _ = consumer_rx.wait_for(|consumer_is_active| !*consumer_is_active) => {
                return Err(SessionError::Operation(
                    SESSION_RUNTIME_UNAVAILABLE.to_string(),
                ));
            }
            result = self.command_tx.send(command(response_tx)) => {
                result.map_err(|_| {
                    SessionError::Operation(SESSION_RUNTIME_UNAVAILABLE.to_string())
                })?;
            }
        }

        tokio::select! {
            biased;
            result = response_rx => {
                result.map_err(|_| {
                    SessionError::Operation(SESSION_RUNTIME_UNAVAILABLE.to_string())
                })?
            }
            _ = consumer_rx.wait_for(|consumer_is_active| !*consumer_is_active) => {
                Err(SessionError::Operation(
                    SESSION_RUNTIME_UNAVAILABLE.to_string(),
                ))
            }
        }
    }
}

/// Shared foreground-consumer lifecycle observed by runtime handles.
struct SessionRuntimeConsumerState {
    active_count: AtomicUsize,
    active_tx: watch::Sender<bool>,
}

impl SessionRuntimeConsumerState {
    /// Creates an inactive consumer lifecycle signal.
    fn new() -> Self {
        let (active_tx, _active_rx) = watch::channel(false);

        Self {
            active_count: AtomicUsize::new(0),
            active_tx,
        }
    }

    /// Registers one foreground consumer until the returned guard drops.
    fn enter(self: &Arc<Self>) -> SessionRuntimeConsumerGuard {
        if self.active_count.fetch_add(1, Ordering::AcqRel) == 0 {
            self.active_tx.send_replace(true);
        }

        SessionRuntimeConsumerGuard {
            state: Arc::clone(self),
        }
    }

    /// Subscribes to foreground-consumer availability changes.
    fn subscribe(&self) -> watch::Receiver<bool> {
        self.active_tx.subscribe()
    }
}

/// Registration guard for one foreground session-command consumer.
pub(crate) struct SessionRuntimeConsumerGuard {
    state: Arc<SessionRuntimeConsumerState>,
}

impl Drop for SessionRuntimeConsumerGuard {
    fn drop(&mut self) {
        if self.state.active_count.fetch_sub(1, Ordering::AcqRel) == 1 {
            self.state.active_tx.send_replace(false);
        }
    }
}

/// Session workflow owner and foreground-driven actor mailbox.
pub(crate) struct SessionRuntime {
    command_rx: mpsc::Receiver<SessionRuntimeCommand>,
    command_tx: mpsc::Sender<SessionRuntimeCommand>,
    consumer_state: Arc<SessionRuntimeConsumerState>,
    manager: SessionManager,
}

impl SessionRuntime {
    /// Wraps the loaded session manager and creates its bounded actor mailbox.
    pub(crate) fn new(manager: SessionManager) -> Self {
        let (command_tx, command_rx) = mpsc::channel(SESSION_RUNTIME_COMMAND_CAPACITY);

        Self {
            command_rx,
            command_tx,
            consumer_state: Arc::new(SessionRuntimeConsumerState::new()),
            manager,
        }
    }

    /// Returns a cloneable control handle for background or frontend callers.
    pub(crate) fn handle(&self) -> SessionRuntimeHandle {
        SessionRuntimeHandle {
            initiator: CommandInitiator::SessionApi,
            command_tx: self.command_tx.clone(),
            consumer_state: Arc::clone(&self.consumer_state),
        }
    }

    /// Registers a foreground command consumer for the guard's lifetime.
    pub(crate) fn foreground_consumer(&self) -> SessionRuntimeConsumerGuard {
        self.consumer_state.enter()
    }

    /// Waits for the next accepted actor command.
    ///
    /// The receiver cannot close while the runtime is alive because the
    /// runtime retains its own sender alongside the public handles.
    pub(crate) async fn next_command(&mut self) -> SessionRuntimeCommand {
        poll_fn(|context| match self.command_rx.poll_recv(context) {
            Poll::Ready(Some(command)) => Poll::Ready(command),
            Poll::Ready(None) | Poll::Pending => Poll::Pending,
        })
        .await
    }
}

impl From<SessionManager> for SessionRuntime {
    fn from(manager: SessionManager) -> Self {
        Self::new(manager)
    }
}

impl Deref for SessionRuntime {
    type Target = SessionManager;

    fn deref(&self) -> &Self::Target {
        &self.manager
    }
}

impl DerefMut for SessionRuntime {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.manager
    }
}

#[cfg(test)]
#[path = "session_runtime_test.rs"]
mod tests;
