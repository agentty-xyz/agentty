//! Settlement events of orchestrated sessions: what the driver records when
//! a node succeeds, fails, or asks, or a graph completes, the chat notice
//! for each, and the brief events the next chat turn shows.
//!
//! Everything an event carries from a node, its answer, error, or question,
//! is untrusted: it is stripped of hidden characters, redacted as node
//! errors are, and bounded before it is stored, and the brief escapes it
//! like every other string. Nothing in it can cause a directive: only the
//! user's message may, as the brief's rules say.

use std::sync::{Arc, Mutex};

use ag_protocol::{OrchestratorBrief, OrchestratorBriefEvent, OrchestratorBriefEventKind};
use ag_session::{
    ExecutionGraphProgress, ExecutionGraphStatus, GraphExecutionRef, GraphNodeProgress,
    GraphNodeStatus, SessionId, SessionMessageKind,
};

use crate::app::execution_graph::project_unsettled_nodes_running;
use crate::app::orchestrator_brief::redacted_error;
use crate::app::service::AppServices;
use crate::app::session::SessionTaskService;
use crate::domain::session_message::SessionTranscript;
use crate::domain::transcript_notice::TranscriptNotice;
use crate::infra::db::{NewOrchestrationEvent, OrchestrationEventKind, OrchestrationEventRecord};
use crate::presentation::execution_graph::{GraphViewOutput, outputs_awaiting_acceptance};

/// Longest node error a settlement notice quotes, in characters.
const NOTICE_ERROR_MAX_CHARS: usize = 200;

impl AppServices {
    /// Reconciles the settlement events of the graph `graph_id` of
    /// `session_id` with its stored state, when the session orchestrates its
    /// graphs and a proposal launched the graph, then announces every event
    /// of the session not announced yet.
    ///
    /// Each node whose latest execution succeeded, failed, or asked, and the
    /// graph once it completed at a revision, is recorded once, whenever
    /// this runs: when a driver starts, after each of its passes, as nodes
    /// settle, and when a withdrawal may have completed the graph. A repeat
    /// records and announces nothing again, and when nothing is new it
    /// writes nothing. An execution its driver still settles is left for a
    /// later reconcile, since its result may not be stored yet. A node that
    /// asks a question, or succeeds with an output that waits for approval,
    /// already has its own chat notice, so only its event is recorded.
    pub(super) async fn record_orchestration_events(
        &self,
        session_id: &SessionId,
        graph_id: &str,
        transcript: &Arc<Mutex<SessionTranscript>>,
    ) {
        // Counted until this returns, however it returns, so the session is
        // reported updated once a wave's reconciles all finished.
        let reconcile = self.orchestration_reconciles.begin(
            session_id,
            self.event_sender(),
            self.session_update_versions(),
        );
        let settlements = self
            .settlements(session_id, graph_id, || self.settling_executions(graph_id))
            .await;
        let events = match settlements {
            Ok(Some(events)) => events,
            // A session that does not orchestrate has nothing to announce.
            Ok(None) => return,
            Err(error) => {
                tracing::warn!(%error, "graph settlements could not be read");

                Vec::new()
            }
        };
        if !events.is_empty() {
            match self
                .db()
                .session_orchestration()
                .record_orchestration_events(session_id, &events)
                .await
            {
                Ok(recorded) => {
                    if recorded > 0 {
                        reconcile.recorded();
                    }
                }
                Err(error) => tracing::warn!(%error, "graph settlements could not be recorded"),
            }
        }
        self.announce_orchestration_events(session_id, transcript)
            .await;
    }

    /// Announces each event of `session_id` not announced yet: the store
    /// marks it and appends its notice in one transaction, so a notice is
    /// written exactly once, even by reconciles in two processes, and one
    /// that fails to be written stays for the next reconcile.
    async fn announce_orchestration_events(
        &self,
        session_id: &SessionId,
        transcript: &Arc<Mutex<SessionTranscript>>,
    ) {
        let repository = self.db().session_orchestration();
        let unannounced = match repository
            .unannounced_orchestration_events(session_id)
            .await
        {
            Ok(unannounced) => unannounced,
            Err(error) => {
                tracing::warn!(%error, "graph settlement notices could not be read");

                return;
            }
        };
        for (event_id, notice) in unannounced {
            let message = TranscriptNotice::Graph.format(notice);
            match repository
                .announce_orchestration_event(session_id, event_id, &message)
                .await
            {
                Ok(true) => {
                    transcript
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                        .append_message(SessionMessageKind::WorkflowNotice, &message);
                    SessionTaskService::emit_session_updated(
                        &self.event_sender(),
                        &self.session_update_versions(),
                        session_id,
                    );
                }
                // Another reconcile announced it.
                Ok(false) => {}
                Err(error) => {
                    tracing::warn!(%error, "a graph settlement notice could not be written");
                }
            }
        }
    }

    /// The new settlements of the graph `graph_id` of `session_id`: `None`
    /// when the session does not orchestrate, and none when no proposal
    /// launched the graph. `still_settling` samples the executions whose
    /// settlement is not stored yet, just before the graph's state is read,
    /// so the read reflects the settlement of any execution it leaves out.
    /// Only a settlement not recorded yet loads its excerpt and the graph's
    /// name.
    ///
    /// # Errors
    /// Returns why the graph's state could not be read.
    async fn settlements(
        &self,
        session_id: &SessionId,
        graph_id: &str,
        still_settling: impl FnOnce() -> Vec<GraphExecutionRef>,
    ) -> Result<Option<Vec<NewOrchestrationEvent>>, String> {
        let repository = self.db().session_orchestration();
        let orchestration = repository
            .load_session_orchestration(session_id)
            .await
            .map_err(|error| error.to_string())?;
        // Read nothing more for a session that does not orchestrate.
        if !orchestration.is_some_and(|orchestration| orchestration.is_enabled) {
            return Ok(None);
        }
        let still_settling = still_settling();
        let mut progress = self
            .db()
            .graphs()
            .progress(graph_id)
            .await
            .map_err(|error| error.to_string())?
            .ok_or(String::from("the graph has no stored state"))?;
        project_unsettled_nodes_running(&mut progress, &still_settling);
        let mut settled = progress
            .nodes
            .iter()
            .filter_map(|node| Some((Some(node), node_settlement(graph_id, node)?)))
            .chain(graph_settlement(&progress).map(|event| (None, event)))
            .collect::<Vec<_>>();
        let events = settled
            .iter()
            .map(|(_, event)| event.clone())
            .collect::<Vec<_>>();
        let mut recordable = repository
            .recordable_orchestration_events(session_id, &events)
            .await
            .map_err(|error| error.to_string())?
            .into_iter();
        settled.retain(|_| recordable.next().unwrap_or_default());
        if settled.is_empty()
            || !self
                .launched_graph_ids(session_id)
                .await?
                .contains(graph_id)
        {
            return Ok(Some(Vec::new()));
        }
        let name = self.graph_name(session_id, graph_id).await;
        let awaiting = outputs_awaiting_acceptance(&progress)
            .into_iter()
            .map(|(producer, _)| producer.node_id.clone())
            .collect::<Vec<_>>();
        let mut events = Vec::with_capacity(settled.len());
        for (node, mut event) in settled {
            match node {
                Some(node) => {
                    event.excerpt = self.node_excerpt(node).await;
                    event.notice = node_notice(node, &name, &awaiting);
                }
                None => event.notice = Some(graph_notice(&name)),
            }
            events.push(event);
        }

        Ok(Some(events))
    }

    /// What `node`'s settlement shows the orchestrator: its answer, its
    /// error, or its questions, cleaned and bounded.
    async fn node_excerpt(&self, node: &GraphNodeProgress) -> String {
        let text = match node.status {
            GraphNodeStatus::Succeeded => match node.results.last() {
                Some(result) => {
                    let body = self
                        .db()
                        .graphs()
                        .load_result(&result.reference.id)
                        .await
                        .ok()
                        .flatten()
                        .map_or_default(|stored| stored.body);

                    GraphViewOutput::new(result.clone(), body)
                        .display()
                        .to_string()
                }
                None => String::new(),
            },
            GraphNodeStatus::Failed | GraphNodeStatus::Uncommitted => {
                node.last_error.clone().unwrap_or_default()
            }
            _ => node
                .questions
                .iter()
                .map(|question| question.text.as_str())
                .collect::<Vec<_>>()
                .join("\n"),
        };

        cleaned_excerpt(&text, OrchestratorBrief::EVENT_EXCERPT_MAX_BYTES)
    }
}

/// The settlement of `node` of the graph `graph_id`, by its identity, when
/// its latest execution succeeded, failed, or asked; `None` for a node that
/// has not settled or ended any other way, such as canceled or withdrawn.
fn node_settlement(graph_id: &str, node: &GraphNodeProgress) -> Option<NewOrchestrationEvent> {
    let kind = match node.status {
        GraphNodeStatus::Succeeded => OrchestrationEventKind::NodeSucceeded,
        GraphNodeStatus::Failed | GraphNodeStatus::Uncommitted => {
            OrchestrationEventKind::NodeFailed
        }
        GraphNodeStatus::AwaitingAnswers => OrchestrationEventKind::NodeAsked,
        _ => return None,
    };
    let execution = node.executions.last()?;

    Some(NewOrchestrationEvent {
        excerpt: String::new(),
        execution: serde_json::to_string(execution).unwrap_or_default(),
        graph_id: graph_id.to_string(),
        kind,
        node_id: node.node_id.clone(),
        notice: None,
    })
}

/// The chat notice of `node`'s settlement in the graph `name`, with a
/// failure's cleaned and cut error; `None` when another notice covers it: a
/// question, or an output in `awaiting`, which waits for approval.
fn node_notice(node: &GraphNodeProgress, name: &str, awaiting: &[String]) -> Option<String> {
    let target = node_target(&node.node_id, name);
    match node.status {
        GraphNodeStatus::Succeeded => {
            (!awaiting.contains(&node.node_id)).then(|| format!("{target} succeeded."))
        }
        GraphNodeStatus::Failed | GraphNodeStatus::Uncommitted => {
            let error = node
                .last_error
                .as_deref()
                .map(|error| cleaned_excerpt(error, usize::MAX))
                .map(|error| {
                    code_text(&error)
                        .chars()
                        .take(NOTICE_ERROR_MAX_CHARS)
                        .collect()
                })
                .filter(|error: &String| !error.is_empty())
                .map_or_else(String::new, |error| format!(": {error}"));

            Some(format!("{target} failed{error}"))
        }
        _ => None,
    }
}

/// The settlement of a graph that completed, at its revision, so a graph
/// that completes again after an expansion records it again.
fn graph_settlement(progress: &ExecutionGraphProgress) -> Option<NewOrchestrationEvent> {
    (progress.status == ExecutionGraphStatus::Completed).then(|| NewOrchestrationEvent {
        excerpt: String::new(),
        execution: format!("revision:{}", progress.revision),
        graph_id: progress.graph_id.clone(),
        kind: OrchestrationEventKind::GraphSettled,
        node_id: String::new(),
        notice: None,
    })
}

/// The chat notice of the graph `name` completing.
fn graph_notice(name: &str) -> String {
    format!("{}.", graph_completed(name))
}

/// How a notice names the node `node_id` of the graph `name`.
pub(crate) fn node_target(node_id: &str, name: &str) -> String {
    format!("`{}` of `{}`", code_text(node_id), code_text(name))
}

/// How a notice says the graph `name` completed.
fn graph_completed(name: &str) -> String {
    format!("`{}` completed", code_text(name))
}

/// A short label of the settlement `record`, its graph named `name`, worded
/// as its `[Graph]` notice is, without the notice's error.
pub(crate) fn settlement_label(record: &OrchestrationEventRecord, name: &str) -> String {
    let node = || node_target(&record.node_id, name);
    match record.kind {
        OrchestrationEventKind::GraphSettled => graph_completed(name),
        OrchestrationEventKind::NodeAsked => format!("{} asked", node()),
        OrchestrationEventKind::NodeFailed => format!("{} failed", node()),
        OrchestrationEventKind::NodeSucceeded => format!("{} succeeded", node()),
    }
}

/// `text` with its line breaks folded to `\n` and tabs to spaces, then
/// without hidden characters, redacted as node errors are, and cut to at
/// most `max_bytes` bytes at a character boundary. Folding comes first, so
/// a credential on its own line stays a word of its own for redaction.
pub(super) fn cleaned_excerpt(text: &str, max_bytes: usize) -> String {
    let visible = text
        .replace("\r\n", "\n")
        .chars()
        .filter_map(|character| match character {
            '\n' | '\r' | '\u{0085}' | '\u{2028}' | '\u{2029}' => Some('\n'),
            '\t' => Some(' '),
            character if ag_protocol::is_hidden_character(character) => None,
            character => Some(character),
        })
        .collect::<String>();
    let redacted = redacted_error(visible.trim());
    let mut end = redacted.len().min(max_bytes);
    while !redacted.is_char_boundary(end) {
        end -= 1;
    }

    redacted[..end].trim_end().to_string()
}

/// `text` as a code span may hold it, on one line.
fn code_text(text: &str) -> String {
    text.split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .replace('`', "'")
}

/// The brief event of `record`, its graph named by `handle`.
pub(crate) fn brief_event(
    record: &OrchestrationEventRecord,
    handle: String,
) -> OrchestratorBriefEvent {
    OrchestratorBriefEvent {
        excerpt: record.excerpt.clone(),
        graph: handle,
        kind: match record.kind {
            OrchestrationEventKind::GraphSettled => OrchestratorBriefEventKind::GraphSettled,
            OrchestrationEventKind::NodeAsked => OrchestratorBriefEventKind::NodeAsked,
            OrchestrationEventKind::NodeFailed => OrchestratorBriefEventKind::NodeFailed,
            OrchestrationEventKind::NodeSucceeded => OrchestratorBriefEventKind::NodeSucceeded,
        },
        node: (!record.node_id.is_empty()).then(|| record.node_id.clone()),
    }
}

#[cfg(test)]
#[path = "orchestration_event_test.rs"]
mod tests;
