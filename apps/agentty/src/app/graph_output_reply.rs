//! Natural-language chat replies to a graph output awaiting acceptance.
//!
//! While a pending node of a live or paused graph waits for a predecessor's
//! output to be accepted, a chat message, from the composer or the session
//! API, can be a reply to that output, when [`crate::app::graph_reply`]
//! routes it there in the order the waiting items arose. A paused graph is
//! resumed first, so the
//! reply never runs as an ordinary turn outside the graph. The reply is
//! recorded once with its visible prompt, bound to the exact inspected output
//! version and execution. A read-only utility run on the Run Worker decides
//! whether it accepts the output or asks for a revision; the first decision is
//! durable, and its action is admitted through the command gateway. Recovery
//! after a restart or a project switch decides or applies every reply whose
//! action was not attempted, resuming its paused graph first. Only one reply
//! per output is decided at a time.
//!
//! Acceptance cannot carry images, so a reply with attachments always
//! revises without a decision run. A producer without a task conversation, or
//! whose output already reached a started dependent, cannot take revision
//! guidance: chat can only accept its output, and a reply with attachments is
//! rejected before it is recorded and keeps the draft.

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};

use ag_session::{
    ContinueGraphNodeRequest, ExecutionGraph, ExecutionGraphProgress, ExecutionGraphStatus,
    GraphControlRequest, GraphExecutionRef, GraphNode, GraphNodeContinuation,
    GraphOutputReplyOutcome, GraphResult, GraphResultRef, ResumeExecutionGraphRequest,
    SessionError, SessionMessageKind,
};
use askama::Template;
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use crate::app::command_gateway::{
    CommandDelivery, CommandInitiator, SessionCommand, SessionMutation,
};
use crate::app::graph_output_decision::GraphOutputReplyDecision;
use crate::app::graph_reply::GraphReplyOutcome;
use crate::app::graph_reply_decision::ReplyDecision;
use crate::app::graph_snapshot::SessionGraphSnapshot;
use crate::app::session::SessionTaskService;
use crate::app::{App, AppServices, SessionRuntimeHandle, spawn};
use crate::domain::session::SessionId;
use crate::domain::session_message::SessionTranscript;
use crate::domain::transcript_notice::TranscriptNotice;
use crate::domain::turn_prompt::TurnPrompt;
use crate::infra::db::GraphOutputReplyRecord;
use crate::presentation::execution_graph::{
    GraphViewOutput, outputs_awaiting_acceptance, outputs_take_replies, takes_revision_guidance,
};

/// Run purpose recorded for the reply decision.
const DECISION_RUN_PURPOSE: &str = "graph output reply decision";

/// Askama view model for the output text a reply decision refers to.
#[derive(Template)]
#[template(path = "graph_output_awaiting_prompt.txt", escape = "none")]
struct GraphOutputAwaitingPromptTemplate<'a> {
    body: &'a str,
    node_id: &'a str,
    objective: &'a str,
    output_name: &'a str,
}

/// Validated output a chat reply acts on, as inspected with that reply.
pub(crate) struct AwaitingOutput {
    /// Producing node definition.
    pub(crate) node: GraphNode,
    /// Exact output version acceptance targets.
    pub(crate) reference: GraphResultRef,
    /// Display text of the exact output version.
    body: String,
    /// Producer execution that revision guidance targets.
    execution: GraphExecutionRef,
    /// No live driver dispatches the graph, so acting on the output needs a
    /// resume first.
    is_paused: bool,
    /// Whether the producer can still take revision guidance, with the same
    /// restrictions as the inspector's reply action.
    takes_revision_guidance: bool,
}

impl AwaitingOutput {
    /// Captures one output version of `node` from a graph snapshot.
    fn new(
        graph: &ExecutionGraph,
        progress: &ExecutionGraphProgress,
        node: &GraphNode,
        execution: GraphExecutionRef,
        result: GraphResult,
        body: String,
    ) -> Self {
        Self {
            execution,
            is_paused: progress.status == ExecutionGraphStatus::Paused,
            node: node.clone(),
            reference: result.reference.clone(),
            takes_revision_guidance: takes_revision_guidance(&graph.nodes, progress, &node.id),
            body: GraphViewOutput::new(result, body).display().to_string(),
        }
    }

    /// Renders the producer, its objective, and the output text a reply
    /// decision judges the user's reply against.
    fn decision_text(&self) -> String {
        let template = GraphOutputAwaitingPromptTemplate {
            body: &self.body,
            node_id: &self.node.id,
            objective: &self.node.objective,
            output_name: &self.reference.output_name,
        };

        // This template writes borrowed strings into a `String`, whose
        // formatter cannot fail.
        template.render().unwrap_or_default()
    }

    /// Addresses the graph that owns the output at its inspected revision.
    fn graph_control(&self) -> GraphControlRequest {
        GraphControlRequest {
            graph_id: self.reference.graph_id.clone(),
            revision: self.reference.graph_revision,
        }
    }
}

impl App {
    /// Decides or applies the unsettled output replies of the active page's
    /// sessions after a restart or a project switch, at most one per output.
    /// A decided reply reapplies its recorded decision instead of deciding
    /// again.
    pub(crate) async fn recover_graph_output_replies(&mut self) {
        let session_ids: Vec<SessionId> = self
            .sessions
            .sessions()
            .iter()
            .map(|session| session.id.clone())
            .collect();
        for session_id in session_ids {
            // A failed read leaves the replies unsettled for the next start.
            let replies = self
                .services
                .db()
                .graphs()
                .unsettled_output_replies(session_id.as_str())
                .await
                .unwrap_or_default();
            for reply in replies {
                if self.is_deciding_graph_output_reply(&reply.reference.id) {
                    continue;
                }
                if let Some(output) = self.replied_graph_output(&reply).await
                    && let Some((folder, transcript)) = self.reply_session_handles(&session_id)
                {
                    self.spawn_graph_output_reply_decision(
                        &session_id,
                        reply,
                        output,
                        folder,
                        transcript,
                    );
                }
            }
        }
    }

    /// Returns whether an earlier reply to the output is still being decided.
    fn is_deciding_graph_output_reply(&self, result_id: &str) -> bool {
        self.services
            .output_reply_decisions
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .contains_key(result_id)
    }
}

impl AppServices {
    /// Lists every awaited output of `snapshot`, a session's graphs in
    /// creation order, with when its version was validated, in Unix seconds
    /// (zero when unknown), in graph and producer declaration order.
    /// Cancelled graphs are skipped.
    ///
    /// A paused graph counts only while [`outputs_take_replies`] says so:
    /// an older paused graph the user moved on from never captures a
    /// message, because the reply would resume it.
    pub(crate) async fn awaiting_outputs_in(
        &self,
        snapshot: &SessionGraphSnapshot,
    ) -> Result<Vec<(AwaitingOutput, i64)>, String> {
        let repository = self.db().graphs();
        let graphs = snapshot.definitions();
        let mut outputs = Vec::new();
        for (position, (graph, progress)) in snapshot.graphs.iter().enumerate() {
            let Some(progress) = progress else {
                continue;
            };
            if !outputs_take_replies(&graphs, position, progress) {
                continue;
            }
            for (producer, result) in outputs_awaiting_acceptance(progress) {
                let (Some(node), Some(execution)) = (
                    graph.nodes.iter().find(|node| node.id == producer.node_id),
                    producer.executions.last(),
                ) else {
                    continue;
                };
                let stored = repository
                    .load_result(&result.reference.id)
                    .await
                    .map_err(|error| error.to_string())?;
                let validated_at = stored
                    .as_ref()
                    .and_then(|stored| stored.validation.as_ref())
                    .map_or_default(|validation| validation.recorded_at);
                let output = AwaitingOutput::new(
                    graph,
                    progress,
                    node,
                    execution.clone(),
                    result.clone(),
                    stored.map_or_default(|stored| stored.body),
                );
                outputs.push((output, validated_at));
            }
        }

        Ok(outputs)
    }
}

impl App {
    /// Reads the output a recorded reply answered, with the execution its
    /// revision guidance was bound to. A failed or empty read leaves the reply
    /// unsettled for the next recovery.
    async fn replied_graph_output(&self, reply: &GraphOutputReplyRecord) -> Option<AwaitingOutput> {
        let repository = self.services.db().graphs();
        let graph = repository
            .load_graph(&reply.reference.graph_id, None)
            .await
            .ok()??;
        let projected = self.services.execution_graph_progress(&graph.id).await;
        let progress = projected.ok()??;
        let node = graph
            .nodes
            .iter()
            .find(|node| node.id == reply.reference.node_id)?;
        let stored = repository.load_result(&reply.reference.id).await.ok()??;

        Some(AwaitingOutput::new(
            &graph,
            &progress,
            node,
            reply.execution.clone(),
            stored.result,
            stored.body,
        ))
    }

    /// Records one reply with its visible prompt and decides it in the
    /// background. A reply with attachments to a producer that cannot take
    /// revision guidance is rejected before it is recorded, as is a reply to
    /// a paused graph that cannot be resumed.
    pub(crate) async fn reply_to_graph_output(
        &mut self,
        session_id: &SessionId,
        mut output: AwaitingOutput,
        prompt: &TurnPrompt,
    ) -> GraphReplyOutcome {
        let Some((folder, transcript)) = self.reply_session_handles(session_id) else {
            return GraphReplyOutcome::Rejected(SessionError::NotFound);
        };
        let node_id = output.node.id.clone();
        if !prompt.attachments.is_empty() && !output.takes_revision_guidance {
            return self
                .reject_graph_output_reply(
                    session_id,
                    &format!(
                        "`{node_id}` cannot take images as revision guidance. Remove them to \
                         accept its output in chat, or use `w`."
                    ),
                )
                .await;
        }
        if self.is_deciding_graph_output_reply(&output.reference.id) {
            return self
                .reject_graph_output_reply(
                    session_id,
                    &format!(
                        "Still deciding on your previous reply to `{node_id}`. Wait for it to \
                         finish."
                    ),
                )
                .await;
        }
        if output.is_paused {
            if let Err(error) = self.resume_paused_graph(&output).await {
                return self
                    .reject_graph_output_reply(session_id, &resume_failure(&node_id, &error))
                    .await;
            }
            output.is_paused = false;
        }
        let reply = GraphOutputReplyRecord {
            attachments: prompt.attachments.clone(),
            execution: output.execution.clone(),
            id: Uuid::new_v4().to_string(),
            message: prompt.text.clone(),
            outcome: None,
            reference: output.reference.clone(),
        };
        if let Err(error) = self
            .services
            .db()
            .graphs()
            .record_output_reply(&reply)
            .await
        {
            return self
                .reject_graph_output_reply(session_id, &error.to_string())
                .await;
        }
        SessionTaskService::mirror_session_transcript_message(
            &transcript,
            &self.services.event_sender(),
            &self.services.session_update_versions(),
            session_id,
            SessionMessageKind::UserPrompt,
            &prompt.transcript_text(),
        );
        self.spawn_graph_output_reply_decision(session_id, reply, output, folder, transcript);

        GraphReplyOutcome::Accepted
    }

    /// Restarts dispatch of the paused graph that owns `output`, through the
    /// same admission as the inspector's resume control. The reply is the
    /// user's explicit request to continue, so it does not replay anything on
    /// its own: nodes run only from what the graph already admitted.
    async fn resume_paused_graph(&mut self, output: &AwaitingOutput) -> Result<(), SessionError> {
        self.admit_session_command(SessionCommand::new(
            CommandInitiator::SessionView,
            CommandDelivery::Admission {
                request: SessionMutation::ResumeExecutionGraph {
                    request: ResumeExecutionGraphRequest {
                        graph: output.graph_control(),
                    },
                },
                response_tx: None,
            },
        ))
        .await
    }

    /// Decides with the producer's captured selection, session ownership, and
    /// a bounded provider budget, then admits the action for the exact
    /// replied-to output and execution. An output or execution that changed
    /// meanwhile rejects the action instead of retargeting it. Stopping the
    /// session abandons a reply whose action was not attempted, decided or
    /// not; shutdown leaves it for restart recovery.
    fn spawn_graph_output_reply_decision(
        &self,
        session_id: &SessionId,
        reply: GraphOutputReplyRecord,
        output: AwaitingOutput,
        folder: PathBuf,
        transcript: Arc<Mutex<SessionTranscript>>,
    ) {
        let cancellation = CancellationToken::new();
        let is_abandoned = Arc::new(AtomicBool::new(false));
        self.services
            .output_reply_decisions
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(
                reply.reference.id.clone(),
                ReplyDecision {
                    cancellation: cancellation.clone(),
                    is_abandoned: Arc::clone(&is_abandoned),
                    session_id: session_id.clone(),
                },
            );
        let decision = GraphOutputReplyDecision {
            agent: output.node.agent,
            folder,
            output: output.decision_text(),
            reply: reply.message.clone(),
        };
        let run_client = ag_worker::scoped_client(
            self.services.run_client(),
            ag_worker::RunScope {
                cancellation: Some(cancellation.clone()),
                purpose: Some(DECISION_RUN_PURPOSE.to_string()),
                session_id: Some(session_id.to_string()),
                usage_purpose: Some(ag_contracts::UsagePurpose::GraphChat),
                ..ag_worker::RunScope::default()
            },
        );
        let handle = self.sessions.handle();
        let services = self.services.clone();
        let session_id = session_id.clone();
        let status = self
            .sessions
            .session_handles_or_err(&session_id)
            .ok()
            .map(|handles| Arc::clone(&handles.status));
        let activity = services.begin_graph_activity(&session_id, status);
        self.services
            .track_cleanup_task(spawn::spawn_detached(async move {
                activity.record(&services).await;
                let outcome = match reply.outcome {
                    Some(outcome) => outcome,
                    None if reply.attachments.is_empty() => {
                        decision.decide(run_client.as_ref()).await
                    }
                    None => GraphOutputReplyOutcome::Revise,
                };
                let notice = if cancellation.is_cancelled() {
                    None
                } else {
                    services
                        .apply_output_reply(&handle, &cancellation, &reply, &output, outcome)
                        .await
                };
                let notice = match notice {
                    // The action was not attempted and the session was
                    // stopped, whether or not a decision was recorded.
                    None if is_abandoned.load(Ordering::Acquire) => {
                        // A failed write leaves the reply for restart recovery.
                        let _ = services.db().graphs().settle_output_reply(&reply.id).await;

                        Some(reply_failure(&format!(
                            "the reply decision for `{}` was canceled. Reply again to act on its \
                             output.",
                            output.node.id
                        )))
                    }
                    notice => notice,
                };
                services
                    .output_reply_decisions
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .remove(&reply.reference.id);
                // A reply left for recovery reports once its action is
                // attempted.
                if let Some(notice) = notice {
                    SessionTaskService::append_workflow_notice(
                        &transcript,
                        services.db(),
                        &services.event_sender(),
                        &services.session_update_versions(),
                        &session_id,
                        &notice,
                    )
                    .await;
                }
                activity.finish(&services).await;
            }));
    }

    /// Reports a rejected reply in the session transcript and returns it.
    async fn reject_graph_output_reply(
        &self,
        session_id: &SessionId,
        message: &str,
    ) -> GraphReplyOutcome {
        let message = format!("Graph output: {message}");
        self.append_prompt_status_line(session_id, TranscriptNotice::ReplyError, &message)
            .await;

        GraphReplyOutcome::Rejected(SessionError::Operation(message))
    }
}

impl AppServices {
    /// Records the first decision and admits its action for the replied-to
    /// output, then settles the reply whether or not the attempted action
    /// succeeded, and returns the notice to show.
    ///
    /// The session runtime can stop before it answers. The action then was
    /// not attempted, so the reply stays unsettled and `None` is returned:
    /// recovery applies the recorded decision unless the caller abandons the
    /// reply with its stopped session. A reply recovered at startup waits for
    /// the runtime to accept commands; cancellation ends that wait.
    async fn apply_output_reply(
        &self,
        handle: &SessionRuntimeHandle,
        cancellation: &CancellationToken,
        reply: &GraphOutputReplyRecord,
        output: &AwaitingOutput,
        outcome: GraphOutputReplyOutcome,
    ) -> Option<String> {
        let graphs = self.db().graphs();
        // An earlier recorded decision wins over this one.
        let outcome = match graphs.decide_output_reply(&reply.id, outcome).await {
            Ok(recorded) => recorded,
            Err(error) => return Some(reply_failure(&error.to_string())),
        };
        tokio::select! {
            biased;
            () = handle.wait_until_available() => {}
            () = cancellation.cancelled() => return None,
        }
        let result = Self::act_on_graph_output(handle, reply, output, outcome).await;
        if result
            .as_ref()
            .is_err_and(SessionRuntimeHandle::is_unavailable)
        {
            return None;
        }
        let settled = graphs
            .settle_output_reply(&reply.id)
            .await
            .map_err(|error| error.to_string());

        Some(
            result
                .map_err(|error| error.to_string())
                .and_then(|success| settled.map(|()| success))
                .unwrap_or_else(|error| reply_failure(&error)),
        )
    }

    /// Admits the decided action for the exact replied-to output and
    /// execution, resuming a recovered reply's paused graph first, and
    /// returns the success notice.
    ///
    /// Revision guidance reuses the reply identity as its action identity,
    /// so redelivery after an interrupted settlement does not continue the
    /// node twice.
    async fn act_on_graph_output(
        handle: &SessionRuntimeHandle,
        reply: &GraphOutputReplyRecord,
        output: &AwaitingOutput,
        outcome: GraphOutputReplyOutcome,
    ) -> Result<String, SessionError> {
        let node_id = &output.node.id;
        if outcome == GraphOutputReplyOutcome::Revise && !output.takes_revision_guidance {
            return Err(SessionError::Operation(format!(
                "`{node_id}` cannot take revision guidance. Reply with clear acceptance, or \
                 accept or cancel it from `w`."
            )));
        }
        if output.is_paused {
            handle
                .resume_execution_graph(ResumeExecutionGraphRequest {
                    graph: output.graph_control(),
                })
                .await
                .map_err(|error| {
                    if SessionRuntimeHandle::is_unavailable(&error) {
                        error
                    } else {
                        SessionError::Operation(resume_failure(node_id, &error))
                    }
                })?;
        }
        match outcome {
            GraphOutputReplyOutcome::Accept => handle
                .accept_execution_graph_result(output.reference.clone())
                .await
                .map(|()| {
                    format!(
                        "Accepted `{}` from `{node_id}` · continuing",
                        output.reference.output_name
                    )
                }),
            GraphOutputReplyOutcome::Revise => handle
                .continue_execution_graph_node(ContinueGraphNodeRequest {
                    action_id: reply.id.clone(),
                    execution: reply.execution.clone(),
                    graph_id: reply.reference.graph_id.clone(),
                    kind: GraphNodeContinuation::Reply {
                        attachments: reply.attachments.clone(),
                        message: reply.message.clone(),
                    },
                    node_id: node_id.clone(),
                    revision: reply.reference.graph_revision,
                })
                .await
                .map(|()| format!("Revision guidance sent to `{node_id}` · continuing")),
        }
    }
}

/// Describes a paused graph that could not resume for a reply.
fn resume_failure(node_id: &str, error: &SessionError) -> String {
    format!(
        "the paused graph could not resume to act on `{node_id}`: {error}. Resume it from `w`, \
         then reply again."
    )
}

/// Describes a reply whose action was not applied.
fn reply_failure(error: &str) -> String {
    TranscriptNotice::ReplyError.format(format!("Graph output: {error}"))
}

#[cfg(test)]
#[path = "graph_output_reply_test.rs"]
mod tests;
