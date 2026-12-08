//! Session graph snapshot tests.

use std::num::NonZeroU64;

use super::SessionGraphSnapshot;
use crate::presentation::execution_graph::tests::graph_view;

#[test]
fn a_snapshot_is_partial_once_a_graph_and_its_projection_disagree_on_its_revision() {
    // Arrange
    let view = graph_view();
    let graph = view.graphs[0].clone();
    let progress = view.progress.expect("progress");
    let mut expanded = progress.clone();
    expanded.revision = NonZeroU64::new(graph.revision.get() + 1).expect("revision");
    let consistent = SessionGraphSnapshot {
        graphs: vec![(graph.clone(), Some(progress)), (graph.clone(), None)],
    };
    let partial = SessionGraphSnapshot {
        graphs: vec![(graph.clone(), Some(expanded))],
    };

    // Act, Assert
    assert!(!consistent.is_partial());
    assert!(partial.is_partial());
    assert_eq!(consistent.definitions(), vec![graph.clone(), graph]);
}
