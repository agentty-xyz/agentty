//! Natural-language chat replies to a graph node awaiting answers.
//!
//! A graph node asks its clarification questions in session chat, where the
//! question panel answers that exact execution. While one waits, a chat
//! message, from the composer or the session API, can also be that node's
//! answer, when [`crate::app::graph_reply`] routes it there in the order the
//! waiting items arose. The reply is shown in chat and admitted through the
//! command gateway as a reply to the exact execution that asked, so a new
//! attempt of the same task conversation continues with it.

use std::sync::Arc;

use ag_session::{
    ContinueGraphNodeRequest, ExecutionGraph, ExecutionGraphStatus, GraphContext,
    GraphExecutionRef, GraphNode, GraphNodeContinuation, GraphNodeStatus, QuestionItem,
    SessionError,
};
use uuid::Uuid;

use crate::app::command_gateway::{
    CommandDelivery, CommandInitiator, SessionCommand, SessionMutation,
};
use crate::app::graph_question::GraphAnswerOutcome;
use crate::app::graph_reply::GraphReplyOutcome;
use crate::app::graph_snapshot::SessionGraphSnapshot;
use crate::app::session::SessionTaskService;
use crate::app::{App, AppServices};
use crate::domain::session::SessionId;
use crate::domain::transcript_notice::TranscriptNotice;
use crate::domain::turn_prompt::TurnPrompt;

/// Rejection shown when answered questions no longer wait for a reply.
pub(crate) const QUESTIONS_NOT_PENDING: &str =
    "These questions were already answered or are no longer pending.";

/// Graph node whose latest execution waits for answers in chat.
pub(crate) struct AwaitingNode {
    /// The execution that asked.
    pub(crate) execution: GraphExecutionRef,
    /// The graph that owns the node, at its current revision.
    pub(crate) graph: ExecutionGraph,
    /// The asking node.
    pub(crate) node_id: String,
    /// Questions the waiting execution asked.
    pub(crate) questions: Vec<QuestionItem>,
    /// No live driver dispatches the answered node until an explicit resume.
    is_paused: bool,
}

impl App {
    /// Sends answers to the exact node execution whose questions the user
    /// answered, rejecting them as stale once that execution no longer waits.
    pub(crate) async fn answer_graph_node_questions(
        &mut self,
        session_id: &SessionId,
        execution: &GraphExecutionRef,
        prompt: &TurnPrompt,
    ) -> GraphAnswerOutcome {
        let node = match self.awaiting_graph_nodes(session_id).await {
            Ok(nodes) => nodes.into_iter().find(|node| node.execution == *execution),
            Err(error) => {
                self.reject_graph_node_reply(session_id, &error).await;

                return GraphAnswerOutcome::Retry;
            }
        };
        let Some(node) = node else {
            self.reject_graph_node_reply(session_id, QUESTIONS_NOT_PENDING)
                .await;

            return GraphAnswerOutcome::Stale;
        };

        GraphAnswerOutcome::from_reply(&self.reply_to_graph_node(session_id, node, prompt).await)
    }

    /// Admits one reply for the node's asking execution and echoes it in
    /// chat.
    pub(crate) async fn reply_to_graph_node(
        &mut self,
        session_id: &SessionId,
        node: AwaitingNode,
        prompt: &TurnPrompt,
    ) -> GraphReplyOutcome {
        let request = ContinueGraphNodeRequest {
            action_id: Uuid::new_v4().to_string(),
            execution: node.execution,
            graph_id: node.graph.id.clone(),
            kind: GraphNodeContinuation::Reply {
                attachments: prompt.attachments.clone(),
                message: prompt.text.clone(),
            },
            node_id: node.node_id.clone(),
            revision: node.graph.revision,
        };
        if let Err(error) = self
            .admit_session_command(SessionCommand::new(
                CommandInitiator::SessionView,
                CommandDelivery::Admission {
                    request: SessionMutation::ContinueExecutionGraphNode {
                        request: Box::new(request),
                    },
                    response_tx: None,
                },
            ))
            .await
        {
            return self
                .reject_graph_node_reply(session_id, &error.to_string())
                .await;
        }
        if let Ok(handles) = self.sessions.session_handles_or_err(session_id) {
            let transcript = Arc::clone(&handles.transcript);
            SessionTaskService::append_user_prompt(
                &transcript,
                self.services.db(),
                &self.services.event_sender(),
                &self.services.session_update_versions(),
                session_id,
                &prompt.transcript_text(),
            )
            .await;
            SessionTaskService::append_workflow_notice(
                &transcript,
                self.services.db(),
                &self.services.event_sender(),
                &self.services.session_update_versions(),
                session_id,
                &if node.is_paused {
                    format!(
                        "Answer sent to `{}`. The graph is paused; resume it from `w` to continue.",
                        node.node_id
                    )
                } else {
                    format!("Answer sent to `{}` · continuing", node.node_id)
                },
            )
            .await;
        }
        self.graph_chat.invalidate();

        GraphReplyOutcome::Accepted
    }

    /// Lists every node of `session_id`'s graphs, in graph creation and
    /// declaration order, whose latest task-conversation execution waits for
    /// a chat answer.
    async fn awaiting_graph_nodes(
        &self,
        session_id: &SessionId,
    ) -> Result<Vec<AwaitingNode>, String> {
        let snapshot = self
            .services
            .session_graph_snapshot(session_id)
            .await
            .map_err(|error| error.to_string())?;

        Ok(self.services.awaiting_nodes_in(&snapshot))
    }
}

impl AppServices {
    /// Lists every node of `snapshot`'s graphs, in their order and
    /// declaration order, whose latest task-conversation execution waits
    /// for a chat answer. Canceled graphs wait for nothing.
    pub(crate) fn awaiting_nodes_in(&self, snapshot: &SessionGraphSnapshot) -> Vec<AwaitingNode> {
        let asks_in_chat = |node: &GraphNode| {
            matches!(
                node.execution.context,
                GraphContext::TaskConversation { .. }
            )
        };
        let mut candidates = Vec::new();
        for (graph, progress) in &snapshot.graphs {
            let Some(progress) = progress
                .as_ref()
                .filter(|progress| progress.status != ExecutionGraphStatus::Cancelled)
            else {
                continue;
            };
            let is_paused = !self.has_live_graph_driver(&graph.id);
            // Matched by identity, so a node the definition and the
            // projection disagree on is left out rather than misread.
            candidates.extend(
                progress
                    .nodes
                    .iter()
                    .filter(|state| {
                        state.status == GraphNodeStatus::AwaitingAnswers
                            && graph
                                .nodes
                                .iter()
                                .any(|node| node.id == state.node_id && asks_in_chat(node))
                    })
                    .filter_map(|state| {
                        Some(AwaitingNode {
                            execution: state.executions.last()?.clone(),
                            graph: graph.clone(),
                            is_paused,
                            node_id: state.node_id.clone(),
                            questions: state.questions.clone(),
                        })
                    }),
            );
        }

        candidates
    }
}

impl App {
    /// Reports a rejected answer in the session transcript and returns it.
    async fn reject_graph_node_reply(
        &self,
        session_id: &SessionId,
        message: &str,
    ) -> GraphReplyOutcome {
        let message = format!("Graph answer: {message}");
        self.append_prompt_status_line(session_id, TranscriptNotice::ReplyError, &message)
            .await;

        GraphReplyOutcome::Rejected(SessionError::Operation(message))
    }
}

#[cfg(test)]
#[path = "graph_node_reply_test.rs"]
pub(crate) mod tests;
