//! One read of a session's graphs and their projected progress, which
//! candidate selection and the waiting items derive from together.

use ag_session::{ExecutionGraph, ExecutionGraphProgress, SessionError};

use crate::app::AppServices;

/// A session's graphs in creation order, each with the progress projected
/// for it in the same pass, or `None` when the projection found no graph.
pub(crate) struct SessionGraphSnapshot {
    /// Every graph with its projection.
    pub(crate) graphs: Vec<(ExecutionGraph, Option<ExecutionGraphProgress>)>,
}

impl SessionGraphSnapshot {
    /// The graph definitions, in creation order.
    pub(crate) fn definitions(&self) -> Vec<ExecutionGraph> {
        self.graphs.iter().map(|(graph, _)| graph.clone()).collect()
    }

    /// Whether some graph changed between reading its definition and
    /// projecting its progress, such as an expansion that landed in
    /// between, so the two disagree on its revision.
    pub(crate) fn is_partial(&self) -> bool {
        self.graphs.iter().any(|(graph, progress)| {
            progress
                .as_ref()
                .is_some_and(|progress| progress.revision != graph.revision)
        })
    }
}

impl AppServices {
    /// Reads `session_id`'s graphs and projects each graph's progress once.
    ///
    /// # Errors
    /// Returns an operation error when the graphs or a projection cannot be
    /// read.
    pub(crate) async fn session_graph_snapshot(
        &self,
        session_id: &str,
    ) -> Result<SessionGraphSnapshot, SessionError> {
        let graphs = self
            .db()
            .graphs()
            .list_graphs(session_id)
            .await
            .map_err(|error| SessionError::Operation(error.to_string()))?;

        self.graph_snapshot_of(graphs).await
    }

    /// Projects the progress of each of `graphs` once.
    ///
    /// # Errors
    /// Returns an operation error when a projection cannot be read.
    pub(crate) async fn graph_snapshot_of(
        &self,
        graphs: Vec<ExecutionGraph>,
    ) -> Result<SessionGraphSnapshot, SessionError> {
        let mut projected = Vec::with_capacity(graphs.len());
        for graph in graphs {
            let progress = self.execution_graph_progress(&graph.id).await?;
            projected.push((graph, progress));
        }

        Ok(SessionGraphSnapshot { graphs: projected })
    }
}

#[cfg(test)]
#[path = "graph_snapshot_test.rs"]
mod tests;
