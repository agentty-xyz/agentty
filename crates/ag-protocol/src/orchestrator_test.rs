//! Graph directive kind and item reading unit tests.

use serde_json::json;

use super::{
    GraphDirectiveItem, GraphDirectiveKind, InvalidGraphDirective, InvalidGraphDirectiveReason,
};

#[test]
fn only_directives_that_add_nodes_are_structural_and_each_kind_keeps_its_wire_name() {
    // Arrange
    let kinds = [
        (GraphDirectiveKind::StartGraph, true),
        (GraphDirectiveKind::ExpandGraph, true),
        (GraphDirectiveKind::WithdrawNode, false),
        (GraphDirectiveKind::CancelNode, false),
        (GraphDirectiveKind::AnswerNode, false),
        (GraphDirectiveKind::AcceptOutput, false),
        (GraphDirectiveKind::ResumeGraph, false),
        (GraphDirectiveKind::ExtendBudget, false),
    ];

    // Act, Assert
    for (kind, is_structural) in kinds {
        assert_eq!(kind.is_structural(), is_structural);
        assert_eq!(json!(kind), json!(kind.as_str()));
    }
}

#[test]
fn an_entry_that_is_not_a_directive_keeps_only_its_reason_and_size() {
    // Arrange
    let entries = [
        (
            json!({"kind": "resume_graph", "graph": "graph-1"}),
            InvalidGraphDirectiveReason::Malformed,
        ),
        (
            json!(["resume_graph"]),
            InvalidGraphDirectiveReason::NotAnObject,
        ),
        (json!(7), InvalidGraphDirectiveReason::NotAnObject),
    ];

    for (entry, reason) in entries {
        // Act
        let item = GraphDirectiveItem::from_value(entry.clone());

        // Assert
        assert_eq!(
            item,
            GraphDirectiveItem::Invalid(InvalidGraphDirective {
                bytes: entry.to_string().len(),
                reason,
            })
        );
    }
}
