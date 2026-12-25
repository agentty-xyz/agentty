//! Named model fixtures shared by session, transport, persistence, and host
//! tests.
//!
//! These selections are pinned independently of provider defaults. Update them
//! only when their model is retired; tests of actual defaults and model ids
//! should keep explicit expectations instead.

use crate::{AgentDefinition, AgentKind, AgentModel, AgentSelection};

/// Builds a minimal definition for tests unrelated to bundled prompt content.
#[must_use]
pub fn agent_definition(id: &str) -> AgentDefinition {
    AgentDefinition {
        description: "Test agent".to_string(),
        id: id.to_string(),
        name: id.to_string(),
        prompt: "Follow the supplied task input within session permissions.".to_string(),
        read_only: false,
    }
}

/// Supported Codex model used by tests unrelated to a particular model version.
pub const CODEX_MODEL: AgentModel = AgentModel::Gpt61Sol;

/// Wire id of the pinned Codex fixture, including for persisted demo sessions.
pub const CODEX_MODEL_ID: &str = CODEX_MODEL.as_str();

/// Builds an explicit Codex selection without consulting the provider default.
#[must_use]
pub fn codex_selection() -> AgentSelection {
    AgentSelection::new(AgentKind::Codex, CODEX_MODEL)
}

/// Minimal utility proposal shared by resolution, persistence, and host tests.
#[must_use]
pub fn graph_proposal() -> ag_protocol::GraphProposal {
    ag_protocol::GraphProposal {
        nodes: vec![ag_protocol::GraphProposalNode {
            agent_id: "inspector".into(),
            dependencies: Vec::new(),
            environment: None,
            execution: ag_protocol::GraphProposalExecution {
                context: ag_protocol::GraphProposalContext::Fresh,
                post_processing: ag_protocol::GraphProposalPostProcessing::None,
                response_profile: ag_protocol::ProtocolRequestProfile::UtilityPrompt,
                workspace_access: ag_protocol::GraphProposalWorkspaceAccess::SharedRead,
            },
            id: "inspect".into(),
            inputs: Vec::new(),
            objective: "Inspect the requested change".into(),
            outputs: vec![ag_protocol::GraphProposalOutput {
                name: "report".into(),
                schema: ag_protocol::ProtocolRequestProfile::UtilityPrompt,
            }],
            parent_id: None,
        }],
        target: None,
    }
}

/// Captured host inputs for a first, durably reserved proposal generation.
#[must_use]
pub fn graph_proposal_state(id: &str, session_id: &str) -> crate::GraphProposalState {
    crate::GraphProposalState {
        agent: codex_selection(),
        candidates: Vec::new(),
        definitions: vec![agent_definition("inspector")],
        input: crate::GenerateGraphProposalRequest {
            id: id.into(),
            request: ag_protocol::TurnPrompt::from_text("Inspect the requested change".into()),
            session_id: session_id.into(),
        },
        limits: crate::GraphProposalLimits::default(),
        omitted_candidates: 0,
        permission: crate::PermissionMode::AutoEdit,
        version: crate::GraphProposalVersion {
            answers: Vec::new(),
            approval: None,
            attachments: Vec::new(),
            is_cancelled: false,
            number: 1,
            outcome: crate::GraphProposalVersionOutcome::Generating,
            parent_id: format!("graph-proposal:{id}:1"),
            utility_run_id: None,
        },
    }
}

/// Builds a fresh utility node `id` of `session_id` that reports `report`.
#[must_use]
pub fn graph_node(id: &str, session_id: &str) -> crate::GraphNode {
    crate::GraphNode {
        agent: codex_selection(),
        definition: agent_definition("inspector"),
        dependencies: Vec::new(),
        env_id: crate::EnvId::SessionWorktree(session_id.into()),
        execution: crate::GraphExecutionProfile {
            context: crate::GraphContext::Fresh,
            post_processing: crate::GraphPostProcessing::None,
            response_profile: ag_protocol::ProtocolRequestProfile::UtilityPrompt,
            shared_budget_id: None,
            workspace_access: crate::GraphWorkspaceAccess::SharedRead,
        },
        id: id.into(),
        inputs: Vec::new(),
        objective: format!("Run {id}"),
        outputs: vec![crate::GraphOutput {
            name: "report".into(),
            schema: ag_protocol::ProtocolRequestProfile::UtilityPrompt,
        }],
        parent_id: None,
        request: ag_protocol::TurnPrompt::from_agent_data(format!("Run {id}")),
    }
}

#[test]
fn codex_fixture_uses_an_explicit_supported_selection() {
    // Arrange
    let expected_id = "gpt-6.1-sol";

    // Act
    let selection = codex_selection();

    // Assert
    assert_eq!(selection.kind(), AgentKind::Codex);
    assert_eq!(selection.model(), CODEX_MODEL);
    assert_eq!(CODEX_MODEL_ID, expected_id);
    assert_eq!(selection.model().as_str(), expected_id);
    assert!(selection.supports_fast_mode());
}

#[test]
fn only_the_withdrawal_the_pool_and_the_orchestrator_are_node_actions() {
    // Arrange
    let kinds = [
        (crate::SessionGraphActionKind::Accept, false),
        (crate::SessionGraphActionKind::Cancel, false),
        (crate::SessionGraphActionKind::ExtendBudget, false),
        (crate::SessionGraphActionKind::ExtendPool, true),
        (crate::SessionGraphActionKind::Reply, false),
        (crate::SessionGraphActionKind::Resume, false),
        (crate::SessionGraphActionKind::Retry, false),
        (crate::SessionGraphActionKind::SetOrchestrator, true),
        (crate::SessionGraphActionKind::Withdraw, true),
    ];

    // Act
    let node_actions = kinds.map(|(kind, _)| kind.is_node_action());

    // Assert
    assert_eq!(
        node_actions,
        kinds.map(|(_, is_node_action)| is_node_action)
    );
}
