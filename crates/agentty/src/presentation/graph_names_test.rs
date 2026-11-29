//! One name and ordinal per graph: proposal-launched graphs keep their
//! position for good, shared labels carry it, and other graphs take none.

use std::collections::{BTreeMap, BTreeSet};

use ag_session::ExecutionGraph;

use super::{FOCUSED_REVIEW_NAME, GraphNames};
use crate::presentation::execution_graph::tests::graph_view;

/// A one-node copy of the inspector fixture's graph named `id`.
fn graph(id: &str) -> ExecutionGraph {
    let mut graph = graph_view().graphs[0].clone();
    graph.id = id.into();
    graph.nodes.truncate(1);

    graph
}

/// A focused-review graph named `id`, which no proposal launches.
fn review(id: &str) -> ExecutionGraph {
    let mut graph = graph(id);
    graph.nodes[0].execution.response_profile = ag_protocol::ProtocolRequestProfile::FocusedReview;
    graph.nodes[0].execution.workspace_access = ag_session::GraphWorkspaceAccess::BackgroundRead;

    graph
}

#[test]
fn proposal_graphs_keep_their_ordinal_whatever_else_the_session_holds() {
    // Arrange: canceled `a`, a focused review, then `b` and `c`, of which
    // `b` and `d` share a label; `api` was started without a proposal.
    let graphs = [
        graph("a"),
        review("review"),
        graph("b"),
        graph("c"),
        graph("d"),
        graph("api"),
    ];
    let launched = ["a", "b", "c", "d"]
        .map(String::from)
        .into_iter()
        .collect::<BTreeSet<_>>();
    let labels = BTreeMap::from([
        ("b".to_string(), "research".to_string()),
        ("c".to_string(), "build".to_string()),
        ("d".to_string(), "research".to_string()),
    ]);

    // Act
    let names = GraphNames::new(&graphs, &launched, &labels);

    // Assert
    let shown = graphs
        .iter()
        .map(|graph| (names.name(&graph.id), names.ordinal(&graph.id)))
        .collect::<Vec<_>>();
    assert_eq!(
        shown,
        [
            ("graph 1".to_string(), Some(1)),
            (FOCUSED_REVIEW_NAME.to_string(), None),
            ("research (graph 2)".to_string(), Some(2)),
            ("build".to_string(), Some(3)),
            ("research (graph 4)".to_string(), Some(4)),
            ("api".to_string(), None),
        ]
    );
    assert!(names.shares_label("b"));
    assert!(!names.shares_label("c"));
    assert_eq!(names.name("missing"), "missing");
    assert_eq!(names.title("b", "first"), "research (graph 2) › first");
    assert_eq!(names.order("c", "first"), (3, 0));
    assert_eq!(names.order("missing", "first"), (6, 0));
}

#[test]
fn a_lone_unlabeled_graph_names_only_its_node() {
    // Arrange
    let launched = BTreeSet::from(["a".to_string()]);
    let labeled = BTreeMap::from([("a".to_string(), "research".to_string())]);

    // Act
    let unlabeled = GraphNames::new(&[graph("a")], &launched, &BTreeMap::new());
    let named = GraphNames::new(&[graph("a")], &launched, &labeled);
    let none = GraphNames::default();

    // Assert
    assert_eq!(unlabeled.title("a", "first"), "first");
    assert_eq!(named.title("a", "first"), "research › first");
    assert_eq!(none.title("a", "first"), "first");
}
