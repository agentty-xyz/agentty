//! Foreground dispatch preserving each workflow's admission and reply policy.

use ag_session::{CreateSessionRequest, ProjectScope, ReviewRequest, SessionError, SessionId};
use tokio::sync::oneshot;

use super::{
    CommandDelivery, CommandInitiator, RemoteScope, ReviewRequestCommand, SessionCallPoolExtension,
    SessionCommand, SessionMutation,
};
use crate::app::message_admission::{MessageIntent, MessagePlan};
use crate::app::restart::{NEW_WORK_HELD_MESSAGE, PROMPT_HELD_NOTICE};
use crate::app::session_api::api_error_from_app;
use crate::app::{App, AppError};
use crate::domain::session::Status;
use crate::domain::transcript_notice::TranscriptNotice;
use crate::domain::turn_prompt::TurnPrompt;

/// Refusal of a request from a paired device that remote control does not
/// serve.
const REMOTE_NOT_SERVED: &str = "Remote control does not serve this operation";

/// Refusal of a request from the session's orchestrator that no graph
/// directive applies through.
const ORCHESTRATOR_NOT_ALLOWED: &str = "The session's orchestrator may not do this";

/// What the chat says when the user switches its orchestrator on.
const ORCHESTRATOR_ON_NOTICE: &str = "The orchestrator is on: your messages carry the graphs' \
                                      status and direct them, and automatic turns follow up on \
                                      what settles from now on. Press `O` in the graph view to \
                                      switch it off.";

/// What the chat says when the user switches its orchestrator off.
const ORCHESTRATOR_OFF_NOTICE: &str =
    "The orchestrator is off: your messages carry no graph status, their graph directives are not \
     applied, and no automatic turn starts. Running graphs keep running and `/graph` still \
     proposes new ones; while a node's question or an output waits, a message answers it. Press \
     `O` in the graph view to switch it on.";

impl App {
    /// Admits a typed mutation on the foreground owner. Response senders retain
    /// their existing lifetime: immediate admission, prepared creation, or
    /// worker-owned publication completion.
    ///
    /// A paired device's mutation is refused first, in this same turn, when
    /// remote control does not serve it or it names a project or session
    /// the host does not list; see [`Self::remote_refusal`]. The session's
    /// orchestrator is refused anything but the mutations its directives
    /// apply; see [`SessionMutation::is_orchestrator_mutation`]. Every caller
    /// but the terminal renews the lease of the page holding the session it
    /// names.
    pub(crate) async fn admit_session_command(
        &mut self,
        command: SessionCommand,
    ) -> Result<(), SessionError> {
        let SessionCommand {
            id,
            correlation_id,
            initiator,
            delivery,
        } = command;
        let (kind, session_id) = delivery.target();
        tracing::debug!(
            kind,
            session_id = ?session_id,
            command_id = %id,
            correlation_id = ?correlation_id,
            initiator = ?initiator,
            "admitting session command"
        );
        if let Some(refusal) = self
            .remote_refusal(initiator, delivery.remote_scope())
            .await
        {
            return delivery.refuse(refusal);
        }
        // Only the terminal can ask the user where the project publishes: a
        // paired device or `agentty run` publishes once the user confirmed
        // that on the host.
        let publishes = matches!(
            delivery,
            CommandDelivery::Review { .. } | CommandDelivery::ReviewRequestMerge { .. }
        );
        if initiator != CommandInitiator::SessionView
            && publishes
            && let Some(session_id) = session_id
            && self.remote_needs_confirmation(session_id).await
        {
            return delivery.refuse(SessionError::Operation(
                crate::app::remote_confirmation::CONFIRM_ON_THE_HOST.to_string(),
            ));
        }
        // The orchestrator admits only the mutations its directives apply.
        if initiator == CommandInitiator::Orchestrator
            && !matches!(
                &delivery,
                CommandDelivery::Admission { request, .. } if request.is_orchestrator_mutation()
            )
        {
            return delivery.refuse(SessionError::Operation(
                ORCHESTRATOR_NOT_ALLOWED.to_string(),
            ));
        }
        if let Some(session_id) = session_id.cloned() {
            self.renew_session_page_lease(initiator, &session_id);
        }
        match delivery {
            CommandDelivery::Create {
                request,
                response_tx,
            } => {
                self.begin_session_creation(request, response_tx).await;
            }
            CommandDelivery::Admission {
                request,
                response_tx,
            } => {
                let changes_graph = request.changes_graph();
                let result = self.execute_session_mutation(request, initiator).await;
                // Remote devices refetch the graphs they show, whichever
                // frontend admitted the change.
                if changes_graph {
                    self.publish_session_change();
                }
                if let Some(response_tx) = response_tx {
                    let _ = response_tx.send(result);
                } else {
                    return result;
                }
            }
            CommandDelivery::Review {
                request,
                response_tx,
            } => {
                return self.execute_review_request(request, response_tx).await;
            }
            CommandDelivery::ReviewRequestMerge {
                bypass,
                response_tx,
                session_id,
            } => {
                return self
                    .start_review_request_merge(session_id, bypass, response_tx)
                    .await;
            }
        }

        Ok(())
    }

    /// Returns the error that turns away a request from `initiator` that
    /// reaches `scope`, checked in the foreground turn that serves it.
    ///
    /// Only a paired device is limited. It reaches the operations remote
    /// control serves, the list of projects the host lists, the active
    /// project or another project the host lists, which it otherwise
    /// answers as missing, and a session only while the host lists it: on
    /// the session page of a listed project, active sessions and the
    /// page's archive window, which it otherwise answers as missing. A
    /// listed session whose page is not loaded has that page loaded here,
    /// in this turn.
    ///
    /// `ag-remote` checks the same before it asks the host, in an earlier
    /// turn. A project the terminal switches to or away from in between
    /// changes nothing a device reaches; a project hidden or removed from
    /// the list, or a session deleted or archived out of its page, in
    /// between is refused here.
    pub(crate) async fn remote_refusal(
        &mut self,
        initiator: CommandInitiator,
        scope: RemoteScope<'_>,
    ) -> Option<SessionError> {
        if initiator != CommandInitiator::Remote {
            return None;
        }

        match scope {
            RemoteScope::NotServed => Some(SessionError::Operation(REMOTE_NOT_SERVED.to_string())),
            RemoteScope::Project(ProjectScope::Active) | RemoteScope::ProjectList => None,
            RemoteScope::Project(ProjectScope::Project(project_id)) => {
                (!self.projects.is_listed(project_id)).then_some(SessionError::NotFound)
            }
            RemoteScope::Session(session_id) => match self.listed_session_project(session_id).await
            {
                Ok(Some(_)) => None,
                Ok(None) => Some(SessionError::NotFound),
                Err(error) => Some(error),
            },
        }
    }

    /// Admits terminal creation directly, retaining staged workspace setup.
    pub(crate) async fn start_session_creation(
        &mut self,
        request: CreateSessionRequest,
        response_tx: Option<oneshot::Sender<Result<SessionId, SessionError>>>,
    ) {
        let initiator = if response_tx.is_some() {
            CommandInitiator::SessionApi
        } else {
            CommandInitiator::SessionView
        };
        let command = SessionCommand::new(
            initiator,
            CommandDelivery::Create {
                request,
                response_tx,
            },
        );
        let _ = self.admit_session_command(command).await;
    }

    /// Admits publication with its original terminal or worker-owned reply.
    pub(crate) async fn admit_review_request(
        &mut self,
        request: ReviewRequestCommand,
        response_tx: Option<oneshot::Sender<Result<ReviewRequest, SessionError>>>,
    ) -> Result<(), SessionError> {
        let initiator = if response_tx.is_some() {
            CommandInitiator::SessionApi
        } else {
            CommandInitiator::SessionView
        };
        let command = SessionCommand::new(
            initiator,
            CommandDelivery::Review {
                request,
                response_tx,
            },
        );

        self.admit_session_command(command).await
    }

    /// Admits the terminal's merge of a session's pull request, confirmed
    /// for its readiness: bypassing branch protections only when `bypass`.
    pub(crate) async fn admit_review_request_merge(
        &mut self,
        session_id: SessionId,
        bypass: bool,
    ) -> Result<(), SessionError> {
        let command = SessionCommand::new(
            CommandInitiator::SessionView,
            CommandDelivery::ReviewRequestMerge {
                bypass,
                response_tx: None,
                session_id,
            },
        );

        self.admit_session_command(command).await
    }

    /// Admits the terminal's explicit start action separately from staging.
    pub(crate) async fn admit_staged_start(
        &mut self,
        session_id: SessionId,
    ) -> Result<(), SessionError> {
        let command = SessionCommand::new(
            CommandInitiator::SessionView,
            CommandDelivery::Admission {
                request: SessionMutation::StartStaged { session_id },
                response_tx: None,
            },
        );

        self.admit_session_command(command).await
    }

    /// Applies a pure routing decision through existing workflow boundaries.
    /// Returns whether the workflow accepted the prompt, without waiting for
    /// worker completion or changing the caller's acknowledgement policy.
    ///
    /// While a restart waits for running work, a follow-up to a running turn
    /// or to a review-ready session joins the session's queue, with a notice
    /// saying why; a first prompt and a reply in any other status, such as
    /// an answer to a question, are refused, and a draft is still staged.
    ///
    /// # Errors
    /// Returns the workflow's error, or a workflow error saying why a first
    /// prompt or reply cannot start while a restart waits.
    pub(in crate::app) async fn execute_message_plan(
        &mut self,
        session_id: &SessionId,
        prompt: TurnPrompt,
        plan: MessagePlan,
    ) -> Result<bool, AppError> {
        let is_work_held = self.services.work_hold().is_held();
        // Only a review-ready session's worker drains its queue once the
        // hold ends; a reply in any other status would wait there for good.
        let is_review = self
            .sessions
            .session_for_id(session_id)
            .is_some_and(|session| session.status == Status::Review);
        let plan = match plan {
            MessagePlan::Resume if is_work_held && is_review => MessagePlan::Queue,
            MessagePlan::StageAndStart | MessagePlan::Start | MessagePlan::Resume
                if is_work_held =>
            {
                return Err(AppError::Session(
                    crate::app::session::SessionError::Workflow(NEW_WORK_HELD_MESSAGE.to_string()),
                ));
            }
            plan => plan,
        };
        match plan {
            MessagePlan::Stage => self.stage_draft_message(session_id, prompt).await?,
            MessagePlan::StageAndStart => {
                self.stage_draft_message(session_id, prompt).await?;
                self.start_staged_session(session_id).await?;
            }
            MessagePlan::Start => self.start_session(session_id, prompt).await?,
            MessagePlan::Queue => self.enqueue_message(session_id, prompt)?,
            MessagePlan::Resume => {
                let accepted = self.reply_to_user_message(session_id, prompt).await;
                if accepted {
                    self.reset_automatic_turns(session_id).await;
                }

                return Ok(accepted);
            }
        }
        // A message the user wrote to the chat starts a new row of
        // automatic turns, even one that waits behind an automatic turn.
        if plan == MessagePlan::Queue {
            self.reset_automatic_turns(session_id).await;
            if is_work_held {
                self.append_output_for_session(
                    session_id,
                    &TranscriptNotice::Restart.format(PROMPT_HELD_NOTICE),
                )
                .await;
            }
        }

        Ok(true)
    }

    /// Records the caller's acceptance of desired outcome `task_id`.
    async fn complete_api_task(&self, task_id: &str) -> Result<(), SessionError> {
        self.services
            .db()
            .tasks()
            .complete_task(task_id)
            .await
            .map_err(|error| SessionError::Operation(error.to_string()))
    }

    /// Applies application inputs without owning transport acknowledgement.
    async fn execute_session_mutation(
        &mut self,
        request: SessionMutation,
        initiator: CommandInitiator,
    ) -> Result<(), SessionError> {
        match request {
            SessionMutation::GraphProposal { command } => {
                self.admit_graph_proposal_command(command).await
            }
            SessionMutation::CancelExecutionGraph { request } => {
                self.cancel_api_execution_graph(request).await
            }
            SessionMutation::WithdrawExecutionGraphNode { request } => {
                self.withdraw_api_execution_graph_node(request).await
            }
            SessionMutation::CancelExecutionGraphNode { request } => {
                self.cancel_api_execution_graph_node(*request).await
            }
            SessionMutation::DiscardTaskWorktree { request } => {
                self.discard_api_task_worktree(*request).await
            }
            SessionMutation::ResumeExecutionGraph { request } => {
                self.resume_api_execution_graph(request).await
            }
            SessionMutation::ExtendExecutionGraphBudget { request } => {
                self.extend_api_execution_graph_budget(request).await
            }
            SessionMutation::ExtendSessionCallPool(extension) => {
                self.extend_session_call_pool(extension).await
            }
            SessionMutation::SetOrchestration(switch) => {
                self.set_session_orchestration(switch).await
            }
            SessionMutation::ContinueExecutionGraphNode { request } => {
                self.continue_api_execution_graph_node(*request).await
            }
            SessionMutation::StartExecutionGraph { request } => {
                self.start_api_execution_graph(*request).await
            }
            SessionMutation::AcceptExecutionGraphResult { reference } => {
                self.accept_api_execution_graph_result(*reference, initiator)
                    .await
            }
            SessionMutation::ActOnSessionGraph { request } => {
                match self.api_graph_action_mutation(*request).await {
                    Ok(mutation) => {
                        Box::pin(self.execute_session_mutation(mutation, initiator)).await
                    }
                    Err(error) => Err(SessionError::Operation(error)),
                }
            }
            SessionMutation::SubmitAgentTask {
                request,
                session_id,
            } => Box::pin(self.submit_api_agent_task(&session_id, *request)).await,
            SessionMutation::AcceptAgentPlan {
                request,
                session_id,
            } => self.accept_api_agent_plan(&session_id, &request).await,
            SessionMutation::Prompt {
                session_id,
                intent,
                prompt,
            } => {
                self.execute_prompt_command(session_id, intent, prompt)
                    .await
            }
            SessionMutation::StartStaged { session_id } => self
                .start_staged_session(&session_id)
                .await
                .map_err(api_error_from_app),
            SessionMutation::SendMessage {
                images,
                message,
                session_id,
            } => self.send_api_message(&session_id, message, images).await,
            SessionMutation::SubmitDurableMessage {
                request,
                session_id,
            } => self.submit_api_durable_message(&session_id, request).await,
            SessionMutation::CreateTask {
                request,
                session_id,
            } => self.create_api_task(&session_id, &request).await,
            SessionMutation::SubmitTask {
                request,
                session_id,
            } => self.submit_api_task(&session_id, request).await,
            SessionMutation::CompleteTask { task_id } => self.complete_api_task(&task_id).await,
            SessionMutation::AnswerQuestions {
                request,
                session_id,
            } => self.answer_api_questions(&session_id, request).await,
            SessionMutation::Cancel { session_id } => self.cancel_api_session(&session_id).await,
            SessionMutation::StopTurn { session_id } => self.stop_api_turn(&session_id).await,
            SessionMutation::Rebase { session_id } => self.rebase_api_session(&session_id).await,
            SessionMutation::UpdateSettings { change, session_id } => {
                self.update_api_session_settings(&session_id, change).await
            }
            SessionMutation::Merge { session_id } => self.merge_api_session(&session_id).await,
            SessionMutation::SyncProject { scope } => self.sync_api_project(scope).await,
        }
    }

    /// Raises a session's provider-call pool as `extension` asks, and has
    /// the reducer look at the session again; a redelivery adds nothing.
    async fn extend_session_call_pool(
        &self,
        extension: SessionCallPoolExtension,
    ) -> Result<(), SessionError> {
        self.services
            .db()
            .session_orchestration()
            .extend_session_call_pool(
                &extension.session_id,
                &extension.action_id,
                u64::try_from(extension.additional_calls).unwrap_or(u64::MAX),
            )
            .await
            .map_err(|error| SessionError::Operation(error.to_string()))?;
        // The session looks again, so a turn the pool can now pay for starts.
        crate::app::session::SessionTaskService::emit_session_updated(
            &self.services.event_sender(),
            &self.services.session_update_versions(),
            &extension.session_id,
        );
        self.say_when_settled_work_waits_for_the_user(&extension.session_id)
            .await;

        Ok(())
    }

    /// Switches the orchestrator of `session_id` on or off and says so in
    /// its chat; one already in that state changes nothing.
    async fn set_session_orchestration(
        &mut self,
        switch: super::OrchestrationSwitch,
    ) -> Result<(), SessionError> {
        let super::OrchestrationSwitch {
            is_enabled,
            session_id,
        } = switch;
        let refused = self
            .services
            .db()
            .session_orchestration()
            .set_session_orchestration_enabled(&session_id, is_enabled)
            .await
            .map_err(|error| SessionError::Operation(error.to_string()))?;
        let Some(refused) = refused else {
            return Ok(());
        };
        let notice = if is_enabled {
            ORCHESTRATOR_ON_NOTICE.to_string()
        } else if refused == 0 {
            ORCHESTRATOR_OFF_NOTICE.to_string()
        } else {
            format!(
                "{ORCHESTRATOR_OFF_NOTICE} Graph actions dropped while they waited to be applied \
                 or confirmed: {refused}."
            )
        };
        self.append_output_for_session(&session_id, &TranscriptNotice::Graph.format(notice))
            .await;

        Ok(())
    }

    /// Records the task `request` describes for `session_id`.
    async fn create_api_task(
        &self,
        session_id: &SessionId,
        request: &ag_session::CreateTaskRequest,
    ) -> Result<(), SessionError> {
        self.services
            .db()
            .tasks()
            .create_task(session_id, request)
            .await
            .map_err(|error| SessionError::Operation(error.to_string()))
    }

    /// Routes one prepared turn prompt through the lifecycle path for the
    /// active prompt session.
    ///
    /// # Errors
    /// Returns [`SessionError::Operation`] when the plan fails, after writing
    /// its transcript notice, or when the session declines the reply, so
    /// automatic callers can retry instead of assuming the turn started.
    async fn execute_prompt_command(
        &mut self,
        session_id: SessionId,
        intent: MessageIntent,
        prompt: TurnPrompt,
    ) -> Result<(), SessionError> {
        let session = self.sessions.session_for_id(&session_id);
        let status = session.map(|session| session.status);
        let has_queued_messages =
            session.is_some_and(|session| !session.queued_messages.is_empty());
        let plan = MessagePlan::for_prompt(intent, status, has_queued_messages);

        match self.execute_message_plan(&session_id, prompt, plan).await {
            Ok(true) => Ok(()),
            Ok(false) => Err(SessionError::Operation(
                "the session did not accept the prompt".to_string(),
            )),
            Err(error) => {
                let notice = if plan == MessagePlan::Queue {
                    TranscriptNotice::QueueError
                } else {
                    TranscriptNotice::Error
                };
                let message = error.to_string();
                self.append_output_for_session(&session_id, &notice.format(&message))
                    .await;

                Err(SessionError::Operation(message))
            }
        }
    }
}
