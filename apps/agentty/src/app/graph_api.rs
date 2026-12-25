//! Session API summary of a session's graph work, built from its stored
//! proposal and progress with the wording of the terminal's graph sidebar.

use ag_session::{GraphProposalState, NodePullRequestState, SessionGraphSummary};

use crate::app::App;
use crate::presentation::execution_graph::{UNAVAILABLE_STATUS_LABEL, outputs_take_replies};
use crate::presentation::graph_chat::graph_summary;

impl App {
    /// Summarizes the proposal [`Self::summarized_proposal`] selects and,
    /// once it is approved, its graph's live progress, as the terminal's
    /// sidebar does.
    ///
    /// The summary only accompanies a session snapshot, so a failed read
    /// never fails the snapshot: an unreadable proposal leaves no summary,
    /// and unreadable progress leaves the proposal's summary with its status
    /// unavailable, as the sidebar keeps the chat and says so.
    ///
    /// It also counts the open pull requests of the session's nodes, which an
    /// unreadable record set leaves at zero.
    pub(super) async fn api_graph_summary(&self, session_id: &str) -> Option<SessionGraphSummary> {
        let proposal = match self.summarized_proposal(session_id).await {
            Ok(proposal) => proposal?,
            Err(error) => {
                tracing::warn!(session_id, %error, "Graph proposal summary unavailable");

                return None;
            }
        };
        let progress = match &proposal.version.approval {
            Some(approval) => {
                self.services
                    .execution_graph_progress(&approval.graph_id)
                    .await
            }
            None => Ok(None),
        };

        let mut summary = match progress {
            Ok(progress) => {
                let outputs_reachable = match (&proposal.version.approval, &progress) {
                    (Some(approval), Some(progress)) => {
                        self.graph_outputs_take_replies(session_id, &approval.graph_id, progress)
                            .await
                    }
                    _ => true,
                };

                graph_summary(&proposal, progress.as_ref(), outputs_reachable)
            }
            Err(error) => {
                tracing::warn!(session_id, %error, "Graph progress summary unavailable");

                SessionGraphSummary {
                    label: UNAVAILABLE_STATUS_LABEL.to_string(),
                    ..graph_summary(&proposal, None, true)
                }
            }
        };
        summary.open_node_pull_requests = self
            .session_node_pull_requests(session_id)
            .await
            .iter()
            .filter(|record| record.state == NodePullRequestState::Open)
            .count();

        Some(summary)
    }

    /// Whether a chat reply can reach the outputs of `graph_id` awaiting
    /// acceptance in `progress`, as `outputs_take_replies` decides among the
    /// session's graphs. An unreadable graph list leaves them reachable, as
    /// before several graphs existed.
    async fn graph_outputs_take_replies(
        &self,
        session_id: &str,
        graph_id: &str,
        progress: &ag_session::ExecutionGraphProgress,
    ) -> bool {
        let graphs = match self.services.db().graphs().list_graphs(session_id).await {
            Ok(graphs) => graphs,
            Err(error) => {
                tracing::warn!(session_id, %error, "Graph list unavailable for the summary");

                return true;
            }
        };

        graphs
            .iter()
            .position(|graph| graph.id == graph_id)
            .is_none_or(|position| outputs_take_replies(&graphs, position, progress))
    }

    /// The proposal the session snapshot's graph summary shows, and whose
    /// graph a session API reply may answer outputs of: the latest one while
    /// it is pending or approved, and otherwise, once it was canceled, the
    /// newest approved one, so a canceled later proposal never hides the
    /// graph that still waits.
    ///
    /// # Errors
    /// Returns a displayable error when a proposal read fails.
    pub(crate) async fn summarized_proposal(
        &self,
        session_id: &str,
    ) -> Result<Option<GraphProposalState>, String> {
        let proposals = self.services.db().graph_proposals();
        let latest = proposals
            .latest(session_id)
            .await
            .map_err(|error| error.to_string())?;
        if latest
            .as_ref()
            .is_none_or(|state| !state.version.is_cancelled || state.version.approval.is_some())
        {
            return Ok(latest);
        }

        Ok(proposals
            .list(session_id)
            .await
            .map_err(|error| error.to_string())?
            .into_iter()
            .rev()
            .find(|state| state.version.approval.is_some()))
    }
}
