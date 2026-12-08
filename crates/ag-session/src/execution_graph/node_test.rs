//! Graph execution profile validation and permission-ceiling unit tests.

use ag_protocol::ProtocolRequestProfile;

use crate::execution_graph::test_support::reader;
use crate::{
    GraphContext, GraphContractError, GraphExecutionProfile, GraphNode, GraphNodePlacement,
    GraphPostProcessing, GraphWorkspaceAccess, PermissionMode,
};

/// Every session mode, including the one no selector offers.
const ALL_PERMISSION_MODES: [PermissionMode; 3] = [
    PermissionMode::AutoEdit,
    PermissionMode::ReadOnly,
    PermissionMode::ReadOnlyOffline,
];

#[test]
fn profiles_reject_incompatible_paths_effects_and_blank_identities() {
    // Arrange
    type Mutation = fn(&mut GraphExecutionProfile);
    let cases: &[(Mutation, GraphContractError)] = &[
        (
            |profile| profile.response_profile = ProtocolRequestProfile::SessionTurn,
            GraphContractError::InvalidProfile(
                "fresh utilities require a utility schema and no session effects",
            ),
        ),
        (
            |profile| profile.post_processing = GraphPostProcessing::SessionWorkflow,
            GraphContractError::InvalidProfile(
                "fresh utilities require a utility schema and no session effects",
            ),
        ),
        (
            |profile| {
                profile.context = GraphContext::TaskConversation {
                    task_id: " ".into(),
                }
            },
            GraphContractError::EmptyField("task_id"),
        ),
        (
            |profile| {
                profile.context = GraphContext::TaskConversation {
                    task_id: "task".into(),
                }
            },
            GraphContractError::InvalidProfile(
                "task conversations require the session-turn schema",
            ),
        ),
        (
            |profile| {
                profile.context = GraphContext::TaskConversation {
                    task_id: "task".into(),
                };
                profile.response_profile = ProtocolRequestProfile::SessionTurn;
                profile.post_processing = GraphPostProcessing::SessionWorkflow;
            },
            GraphContractError::InvalidProfile(
                "shared readers cannot perform host mutation effects",
            ),
        ),
        (
            |profile| {
                profile.context = GraphContext::TaskConversation {
                    task_id: "task".into(),
                };
                profile.response_profile = ProtocolRequestProfile::SessionTurn;
                profile.workspace_access = GraphWorkspaceAccess::BackgroundRead;
            },
            GraphContractError::InvalidProfile(
                "background readers require a fresh utility context",
            ),
        ),
        (
            |profile| profile.shared_budget_id = Some("\t".into()),
            GraphContractError::EmptyField("shared_budget_id"),
        ),
    ];

    for (mutate, expected) in cases {
        let mut profile = reader("node").execution;
        mutate(&mut profile);

        // Act
        let result = profile.validate();

        // Assert
        assert_eq!(result, Err(expected.clone()), "{profile:?}");
    }
}

#[test]
fn profiles_preserve_permission_ceilings_for_every_session_mode() {
    // Arrange
    for access in [
        GraphWorkspaceAccess::SharedRead,
        GraphWorkspaceAccess::BackgroundRead,
        GraphWorkspaceAccess::ExclusiveWrite,
    ] {
        for read_only in [false, true] {
            for session_mode in ALL_PERMISSION_MODES {
                let mut node = reader("node");
                node.execution.workspace_access = access;
                node.definition.read_only = read_only;
                let expected = if read_only || access != GraphWorkspaceAccess::ExclusiveWrite {
                    session_mode.intersect(PermissionMode::ReadOnly)
                } else {
                    session_mode
                };

                // Act
                let resolved = node
                    .execution
                    .permission_mode(&node.definition, session_mode);

                // Assert
                assert_eq!(resolved, expected);
            }
        }
    }
}

#[test]
fn task_workflow_profiles_allow_ordered_effects_and_optional_shared_budgets() {
    // Arrange
    let mut profile = reader("node").execution;
    profile.context = GraphContext::TaskConversation {
        task_id: "task".into(),
    };
    profile.response_profile = ProtocolRequestProfile::SessionTurn;
    profile.post_processing = GraphPostProcessing::SessionWorkflow;
    profile.workspace_access = GraphWorkspaceAccess::ExclusiveWrite;
    profile.shared_budget_id = None;

    // Act
    let result = profile.validate();

    // Assert
    assert_eq!(result, Ok(()));
}

#[test]
fn hierarchy_order_places_children_under_their_parent_in_declaration_order() {
    // Arrange: children declared before and after their parent, a child of
    // a node outside the slice, and a child of a child.
    let child = |id: &str, parent: &str| GraphNode {
        parent_id: Some(parent.into()),
        ..reader(id)
    };
    let nodes = [
        child("late-test", "build"),
        reader("research"),
        reader("build"),
        child("orphan", "existing"),
        child("docs", "build"),
        child("nested", "docs"),
        child("notes", "research"),
    ];

    // Act
    let order = GraphNode::hierarchy_order(&nodes);

    // Assert
    assert_eq!(
        order
            .iter()
            .map(|placement| (nodes[placement.index].id.as_str(), placement.is_child))
            .collect::<Vec<_>>(),
        [
            ("research", false),
            ("notes", true),
            ("build", false),
            ("late-test", true),
            ("docs", true),
            ("orphan", false),
            ("nested", false),
        ]
    );
    assert_eq!(
        order.first(),
        Some(&GraphNodePlacement {
            index: 1,
            is_child: false
        })
    );
}
