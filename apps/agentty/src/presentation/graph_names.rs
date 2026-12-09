//! How a session's graphs are named wherever they are shown: the sidebar,
//! the inspector header, the composer title, and the graphs a proposal may
//! extend.
//!
//! A graph a proposal launched takes one ordinal for the life of the
//! session: its position among the session's proposal-launched graphs in
//! creation order, canceled ones included, from 1. It is named by its
//! purpose label, with the ordinal beside the label when another such graph
//! shares it, or `graph N` without one. Graphs no proposal launched, such as
//! focused reviews, never take or shift an ordinal and are named by what
//! they are.

use std::collections::{BTreeMap, BTreeSet};

use ag_session::ExecutionGraph;

use crate::presentation::execution_graph::is_focused_review_graph;

/// How a graph no proposal launched that runs a focused review is named.
pub(crate) const FOCUSED_REVIEW_NAME: &str = "focused review";

/// The names of one session's graphs, in creation order.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub(crate) struct GraphNames {
    graphs: Vec<NamedGraph>,
}

/// One graph's identity, node order, and how it is named.
#[derive(Clone, Debug, Eq, PartialEq)]
struct NamedGraph {
    id: String,
    label: Option<String>,
    name: String,
    nodes: Vec<String>,
    ordinal: Option<usize>,
    shares_label: bool,
}

impl GraphNames {
    /// Names `graphs`, in creation order, of which `launched` are the ones a
    /// proposal launched, with their `labels`.
    pub(crate) fn new(
        graphs: &[ExecutionGraph],
        launched: &BTreeSet<String>,
        labels: &BTreeMap<String, String>,
    ) -> Self {
        let mut label_counts = BTreeMap::<&str, usize>::new();
        for graph in graphs.iter().filter(|graph| launched.contains(&graph.id)) {
            if let Some(label) = labels.get(&graph.id) {
                *label_counts.entry(label).or_default() += 1;
            }
        }
        let mut ordinal = 0;
        let graphs = graphs
            .iter()
            .map(|graph| {
                let label = labels.get(&graph.id).cloned();
                let is_launched = launched.contains(&graph.id);
                let shares_label = is_launched
                    && label
                        .as_deref()
                        .is_some_and(|label| label_counts.get(label).copied().unwrap_or(0) > 1);
                let graph_ordinal = is_launched.then(|| {
                    ordinal += 1;

                    ordinal
                });
                let name = match (graph_ordinal, &label) {
                    (Some(ordinal), label) => {
                        ExecutionGraph::display_name(label.as_deref(), ordinal, shares_label)
                    }
                    (None, Some(label)) => label.clone(),
                    (None, None) if is_focused_review_graph(graph) => {
                        FOCUSED_REVIEW_NAME.to_string()
                    }
                    (None, None) => graph.id.clone(),
                };

                NamedGraph {
                    id: graph.id.clone(),
                    label,
                    name,
                    nodes: graph.nodes.iter().map(|node| node.id.clone()).collect(),
                    ordinal: graph_ordinal,
                    shares_label,
                }
            })
            .collect();

        Self { graphs }
    }

    /// How the user knows `graph_id`; an unknown graph by its identity.
    pub(crate) fn name(&self, graph_id: &str) -> String {
        self.graph(graph_id)
            .map_or_else(|| graph_id.to_string(), |graph| graph.name.clone())
    }

    /// The ordinal of `graph_id`, when a proposal launched it.
    pub(crate) fn ordinal(&self, graph_id: &str) -> Option<usize> {
        self.graph(graph_id).and_then(|graph| graph.ordinal)
    }

    /// Whether another proposal-launched graph shares the label of
    /// `graph_id`, so its name carries its ordinal.
    pub(crate) fn shares_label(&self, graph_id: &str) -> bool {
        self.graph(graph_id).is_some_and(|graph| graph.shares_label)
    }

    /// The position of `graph_id` among the session's graphs and of
    /// `node_id` among its nodes; an unknown graph sorts last.
    pub(crate) fn order(&self, graph_id: &str, node_id: &str) -> (usize, usize) {
        let graph = self
            .graphs
            .iter()
            .position(|graph| graph.id == graph_id)
            .unwrap_or(self.graphs.len());
        let node = self
            .graphs
            .get(graph)
            .and_then(|graph| graph.nodes.iter().position(|id| id == node_id))
            .unwrap_or_default();

        (graph, node)
    }

    /// Names `node_id` of `graph_id` as `graph › node`, or just the node
    /// when the session has one unlabeled graph.
    pub(crate) fn title(&self, graph_id: &str, node_id: &str) -> String {
        let is_lone_unlabeled = self.graphs.len() < 2
            && self
                .graph(graph_id)
                .is_none_or(|graph| graph.label.is_none());
        if is_lone_unlabeled {
            return node_id.to_string();
        }

        format!("{} › {node_id}", self.name(graph_id))
    }

    fn graph(&self, graph_id: &str) -> Option<&NamedGraph> {
        self.graphs.iter().find(|graph| graph.id == graph_id)
    }
}

#[cfg(test)]
#[path = "graph_names_test.rs"]
mod tests;
