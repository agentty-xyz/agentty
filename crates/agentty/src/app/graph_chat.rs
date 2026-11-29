//! Loads the visible session's graphs without changing normal chat admission.

use std::collections::BTreeSet;

use ag_session::ExecutionGraph;

use crate::app::graph_reply::PendingGraphReply;
use crate::app::view::visible_review_session_id;
use crate::app::{App, AppServices};
use crate::domain::session::SessionId;
use crate::presentation::execution_graph::outputs_take_replies;
use crate::presentation::graph_chat::{GraphChatGraph, GraphChatRead, GraphChatSnapshot};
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
            return false;
        }
        let result = self.load_graph_chat(&session_id).await;

        self.graph_chat.complete(session_id, version, now, result)
    }

    /// Reads the items waiting for a chat reply and, once the session has a
    /// proposal, the sidebar snapshot: the latest proposal with the live
    /// progress of the graph it launched, and every graph a proposal
    /// launched with its name, label, and progress.
    async fn load_graph_chat(&self, session_id: &SessionId) -> Result<GraphChatRead, String> {
        let replies = self
            .services
            .pending_graph_replies(session_id)
            .await?
            .iter()
            .map(PendingGraphReply::item)
            .collect();
        let Some(proposal) = self
            .services
            .db()
            .graph_proposals()
            .latest(session_id)
            .await
            .map_err(|error| error.to_string())?
        else {
            return Ok(GraphChatRead {
                replies,
                snapshot: None,
            });
        };
        let launched = self.services.launched_graph_ids(session_id).await?;
        let repository = self.services.db().graphs();
        let mut labels = repository
            .graph_labels(session_id)
            .await
            .map_err(|error| error.to_string())?;
        let session_graphs = repository
            .list_graphs(session_id)
            .await
            .map_err(|error| error.to_string())?;
        let names = GraphNames::new(&session_graphs, &launched, &labels);
        let mut graphs = Vec::new();
        for (position, graph) in session_graphs.iter().enumerate() {
            if !launched.contains(&graph.id) {
                continue;
            }
            let progress = self
                .services
                .execution_graph_progress(&graph.id)
                .await
                .map_err(|error| error.to_string())?;
            graphs.push(GraphChatGraph {
                label: labels.remove(&graph.id),
                name: names.name(&graph.id),
                outputs_reachable: progress.as_ref().is_none_or(|progress| {
                    outputs_take_replies(&session_graphs, position, progress)
                }),
                progress,
                graph: graph.clone(),
            });
        }
        let progress = proposal.version.approval.as_ref().and_then(|approval| {
            graphs
                .iter()
                .find(|graph| graph.graph.id == approval.graph_id)
                .and_then(|graph| graph.progress.clone())
        });

        Ok(GraphChatRead {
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
