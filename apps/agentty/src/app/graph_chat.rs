//! Loads the visible session's graphs without changing normal chat admission.

use std::collections::BTreeSet;

use ag_session::ExecutionGraph;

use crate::app::graph_proposal_reply::is_pending;
use crate::app::graph_reply::PendingGraphReply;
use crate::app::view::visible_review_session_id;
use crate::app::{App, AppServices};
use crate::domain::session::SessionId;
use crate::presentation::app_mode::{AppMode, ConfirmationIntent, ConfirmationViewMode};
use crate::presentation::execution_graph::outputs_take_replies;
use crate::presentation::graph_chat::{
    GraphChatGraph, GraphChatRead, GraphChatSnapshot, OrchestratorConfirmation,
};
use crate::presentation::graph_names::GraphNames;

impl App {
    /// Refreshes the bounded graph sidebar through repository boundaries.
    pub(crate) async fn refresh_graph_chat_if_needed(&mut self) -> bool {
        let Some(session_id) = visible_review_session_id(&self.mode).map(SessionId::from) else {
            return false;
        };
        let version = self.session_update_version(&session_id);
        let now = self.services.clock().now_instant();
        if !self.graph_chat.needs_refresh(&session_id, version, now) {
            // A confirmation read while the view showed something else is
            // asked once the view shows the session again, from what is
            // still current.
            self.ask_orchestrator_confirmation(&session_id);

            return false;
        }
        let result = self.load_graph_chat(&session_id).await;
        let changed = self
            .graph_chat
            .complete(session_id.clone(), version, now, result);
        self.ask_orchestrator_confirmation(&session_id);

        changed
    }

    /// Asks the user about the orchestrator cancel the visible session's
    /// chat waits on, once the session view shows nothing else; the
    /// confirmation stays asked until the user answers it.
    fn ask_orchestrator_confirmation(&mut self, session_id: &SessionId) {
        let AppMode::View {
            session_id: viewed,
            scroll_offset,
        } = &self.mode
        else {
            return;
        };
        let scroll_offset = *scroll_offset;
        let Some(confirmation) = self
            .graph_chat
            .confirmation(session_id)
            .filter(|_| viewed == session_id)
            .cloned()
            .filter(|confirmation| self.graph_chat.ask(session_id, confirmation.clone()))
        else {
            return;
        };
        self.mode = AppMode::Confirmation {
            confirmation_intent: ConfirmationIntent::OrchestratorCancel,
            confirmation_message: confirmation.question,
            confirmation_title: "Confirm Cancel".to_string(),
            restore_view: Some(ConfirmationViewMode {
                scroll_offset,
                session_id: session_id.clone(),
            }),
            session_id: Some(session_id.clone()),
            selected_confirmation_index: 1,
        };
    }

    /// Reads the items waiting for a chat reply and, once the session has a
    /// proposal, the sidebar snapshot: the latest proposal with the live
    /// progress of the graph it launched, and every graph a proposal
    /// launched with its name, label, and progress.
    ///
    /// The waiting items and the sidebar derive from one read of the
    /// proposal and one projection of every graph, so a node or proposal
    /// that changes during the refresh never shows as awaiting the user
    /// before the composer can answer it. An older paused graph still shows
    /// its waiting outputs, which take no replies while it is paused.
    async fn load_graph_chat(&self, session_id: &SessionId) -> Result<GraphChatRead, String> {
        let proposal = self
            .services
            .db()
            .graph_proposals()
            .latest(session_id)
            .await
            .map_err(|error| format!("Graph proposal: {error}"))?;
        let graph_snapshot = self
            .services
            .session_graph_snapshot(session_id)
            .await
            .map_err(|error| error.to_string())?;
        let replies = self
            .services
            .graph_replies_of(
                session_id,
                proposal.clone().filter(is_pending),
                &graph_snapshot,
            )
            .await?
            .iter()
            .map(PendingGraphReply::item)
            .collect();
        let is_orchestrated = self
            .services
            .db()
            .session_orchestration()
            .load_session_orchestration(session_id)
            .await
            .map_err(|error| error.to_string())?
            .is_some_and(|orchestration| orchestration.is_enabled);
        let confirmation = self
            .pending_orchestrator_confirmation(session_id)
            .await
            .map(|(key, question)| OrchestratorConfirmation {
                batch_id: key.batch_id,
                position: key.position,
                question,
            });
        let Some(proposal) = proposal else {
            return Ok(GraphChatRead {
                confirmation,
                is_orchestrated,
                replies,
                snapshot: None,
            });
        };
        let launched = self.services.launched_graph_ids(session_id).await?;
        let mut labels = self
            .services
            .db()
            .graphs()
            .graph_labels(session_id)
            .await
            .map_err(|error| error.to_string())?;
        let session_graphs = graph_snapshot.definitions();
        let names = GraphNames::new(&session_graphs, &launched, &labels);
        let mut graphs = Vec::new();
        for (position, (graph, progress)) in graph_snapshot.graphs.into_iter().enumerate() {
            if !launched.contains(&graph.id) {
                continue;
            }
            graphs.push(GraphChatGraph {
                label: labels.remove(&graph.id),
                name: names.name(&graph.id),
                outputs_reachable: progress.as_ref().is_none_or(|progress| {
                    outputs_take_replies(&session_graphs, position, progress)
                }),
                progress,
                graph,
            });
        }
        let progress = proposal.version.approval.as_ref().and_then(|approval| {
            graphs
                .iter()
                .find(|graph| graph.graph.id == approval.graph_id)
                .and_then(|graph| graph.progress.clone())
        });

        Ok(GraphChatRead {
            confirmation,
            is_orchestrated,
            replies,
            snapshot: Some(GraphChatSnapshot {
                error: None,
                graphs,
                progress,
                proposal,
            }),
        })
    }
}

impl AppServices {
    /// The graphs of `session_id` an approved proposal launched or extended.
    ///
    /// # Errors
    /// Returns a displayable error when the proposal lookup fails.
    pub(crate) async fn launched_graph_ids(
        &self,
        session_id: &str,
    ) -> Result<BTreeSet<String>, String> {
        Ok(self
            .db()
            .graph_proposals()
            .list(session_id)
            .await
            .map_err(|error| error.to_string())?
            .into_iter()
            .filter_map(|state| state.version.approval.map(|approval| approval.graph_id))
            .collect())
    }

    /// Names `graphs` of `session_id` as [`GraphNames`] names them.
    ///
    /// # Errors
    /// Returns a displayable error when the proposal or label lookup fails.
    pub(crate) async fn graph_names(
        &self,
        session_id: &str,
        graphs: &[ExecutionGraph],
    ) -> Result<GraphNames, String> {
        let launched = self.launched_graph_ids(session_id).await?;
        let labels = self
            .db()
            .graphs()
            .graph_labels(session_id)
            .await
            .map_err(|error| error.to_string())?;

        Ok(GraphNames::new(graphs, &launched, &labels))
    }

    /// How every view names graph `graph_id` of `session_id`, for a notice
    /// that only accompanies other work: a failed read names it by its
    /// identity.
    pub(crate) async fn graph_name(&self, session_id: &str, graph_id: &str) -> String {
        let Ok(graphs) = self.db().graphs().list_graphs(session_id).await else {
            return graph_id.to_string();
        };

        self.graph_names(session_id, &graphs)
            .await
            .map_or_else(|_| graph_id.to_string(), |names| names.name(graph_id))
    }
}

#[cfg(test)]
#[path = "graph_chat_test.rs"]
mod tests;
