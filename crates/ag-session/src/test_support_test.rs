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

/// Builds what a host reports for `session_id` while its approved graph
/// `graph` waits for the user: `inspect` succeeded, holds an open draft pull
/// request, and its validated `report` waits for acceptance, which `fix`
/// needs before it can run. The graph offers cancellation and the output
/// acceptance, as a host's inspector would, and the session's orchestrator
/// has used 48 of 200 calls, its publishing allowed, and one of ten
/// worktrees. The graph is labeled `Parser rewrite`; `inspect` works in a
/// worktree of its own, `fix` is its child, and `retire` was withdrawn.
#[must_use]
pub fn session_graphs(session_id: &str) -> crate::SessionGraphs {
    let revision = std::num::NonZeroU64::MIN;
    let mut proposal = graph_proposal_state("proposal", session_id);
    proposal.version.approval = Some(crate::GraphProposalApproval {
        graph_id: "graph".into(),
        limits: proposal.limits.clone(),
        version: 1,
    });
    let execution = crate::GraphExecutionRef::UtilityRun {
        run_id: "run".into(),
    };
    let report = crate::GraphResult {
        reference: crate::GraphResultRef {
            execution: execution.clone(),
            graph_id: "graph".into(),
            graph_revision: revision,
            id: "result".into(),
            node_id: "inspect".into(),
            output_name: "report".into(),
            schema: ag_protocol::ProtocolRequestProfile::UtilityPrompt,
            version: revision,
        },
        state: crate::GraphResultState::Validated,
    };

    crate::SessionGraphs {
        graph: Some(crate::SessionGraph {
            actions: vec![crate::SessionGraphActionKind::Cancel],
            exhausted_budget: None,
            id: "graph".into(),
            is_focused_review: false,
            label: Some("Parser rewrite".into()),
            node_id: Some("inspect".into()),
            nodes: vec![
                crate::SessionGraphNode {
                    actions: Vec::new(),
                    awaits_approval: true,
                    blocked: Vec::new(),
                    hint: None,
                    is_withdrawn: false,
                    node: standalone_node("inspect", None, session_id),
                    progress: Some(crate::GraphNodeProgress {
                        blocked: Vec::new(),
                        executions: vec![execution],
                        last_error: None,
                        node_id: "inspect".into(),
                        questions: Vec::new(),
                        results: vec![report.clone()],
                        status: crate::GraphNodeStatus::Succeeded,
                    }),
                    pull_request: Some(draft_pull_request()),
                    reasoning_level: crate::ReasoningLevel::Low,
                    requirements: Vec::new(),
                    status_label: "Awaiting your approval".into(),
                    withdraws: Vec::new(),
                },
                waiting_fix_node(session_id),
                withdrawn_node(session_id),
            ],
            note: None,
            outputs: vec![crate::SessionGraphOutput {
                actions: vec![crate::SessionGraphActionKind::Accept],
                body: "{\"answer\":\"### Findings\"}".into(),
                display: "### Findings\n- One issue".into(),
                result: report,
            }],
            revision,
            snapshot: "5eed".into(),
            status: Some(crate::ExecutionGraphStatus::Blocked),
            status_label: "Blocked".into(),
        }),
        graphs: vec![crate::SessionGraphEntry {
            id: "graph".into(),
            is_focused_review: false,
            label: Some("Parser rewrite".into()),
            revision,
        }],
        open_pull_requests: vec![draft_pull_request()],
        proposal: Some(crate::SessionGraphProposal {
            hint: None,
            phase: crate::SessionGraphProposalPhase::Approved,
            preview: "## Graph proposal v1".into(),
            questions: Vec::new(),
            state: proposal,
        }),
        resources: crate::SessionGraphResources {
            calls: Some(crate::SessionGraphCalls {
                allotted: 48,
                limit: 200,
            }),
            is_orchestrated: true,
            is_publishing_allowed: true,
            worktrees_limit: crate::TASK_WORKTREE_LIMIT,
            worktrees_used: 1,
        },
    }
}

/// The open draft pull request of the `inspect` node of [`session_graphs`],
/// the only one of its session.
fn draft_pull_request() -> crate::NodePullRequestLine {
    crate::NodePullRequestLine {
        base: "main".into(),
        display_id: Some("#12".into()),
        forge: Some(crate::ForgeKind::GitHub),
        is_draft: true,
        problem: None,
        stack: crate::NodeStackPlace::Alone,
        state: crate::NodePullRequestState::Open,
        text: "PR #12 draft".into(),
        url: Some("https://github.com/acme/widgets/pull/12".into()),
    }
}

/// Builds what [`session_graphs`] reports with nothing but what the first
/// protocol version carried: no graph label, no node parent, every node in
/// the session's own worktree, no withdrawn node, no pull request, and a
/// session that uses none of its resources, whose host still reports the
/// worktree limit.
#[must_use]
pub fn bare_session_graphs(session_id: &str) -> crate::SessionGraphs {
    let mut graphs = session_graphs(session_id);
    for entry in &mut graphs.graphs {
        entry.label = None;
    }
    if let Some(graph) = &mut graphs.graph {
        graph.label = None;
        graph.nodes.retain(|node| !node.is_withdrawn);
        for graph_node in &mut graph.nodes {
            graph_node.node.env_id = crate::EnvId::SessionWorktree(session_id.into());
            graph_node.node.parent_id = None;
            graph_node.pull_request = None;
        }
    }
    graphs.open_pull_requests.clear();
    graphs.resources = crate::SessionGraphResources {
        worktrees_limit: crate::TASK_WORKTREE_LIMIT,
        ..crate::SessionGraphResources::default()
    };

    graphs
}

/// Builds what [`session_graphs`] reports for a host that also offers the
/// actions of [`crate::SessionOperation::GraphNodeActions`]: the graph takes
/// a pool extension and an orchestrator switch beside its cancellation, and
/// `fix`, which never started, takes a withdrawal that also takes `ship`, a
/// pending node that waits for it.
#[must_use]
pub fn session_graphs_with_node_actions(session_id: &str) -> crate::SessionGraphs {
    let mut graphs = session_graphs(session_id);
    if let Some(graph) = &mut graphs.graph {
        graph.actions = vec![
            crate::SessionGraphActionKind::Cancel,
            crate::SessionGraphActionKind::ExtendPool,
            crate::SessionGraphActionKind::SetOrchestrator,
        ];
        let mut ship = waiting_fix_node(session_id);
        ship.node.id = "ship".into();
        ship.node.parent_id = None;
        ship.status_label = "Waiting for fix".into();
        if let Some(progress) = &mut ship.progress {
            progress.node_id = "ship".into();
        }
        graph.nodes[1].actions = vec![crate::SessionGraphActionKind::Withdraw];
        graph.nodes[1].withdraws = vec!["ship".into()];
        graph.nodes.push(ship);
    }

    graphs
}

/// Builds the node `id` in a worktree of its own, a child of `parent_id`
/// when it names one, which works in its parent's worktree.
fn standalone_node(id: &str, parent_id: Option<&str>, session_id: &str) -> crate::GraphNode {
    let mut node = graph_node(id, session_id);
    node.env_id = crate::EnvId::TaskWorktree(crate::TaskWorktreeId::for_node(
        &session_id.into(),
        "graph",
        parent_id.unwrap_or(id),
    ));
    node.parent_id = parent_id.map(Into::into);

    node
}

/// The `retire` node of [`session_graphs`], withdrawn before it started.
fn withdrawn_node(session_id: &str) -> crate::SessionGraphNode {
    crate::SessionGraphNode {
        actions: Vec::new(),
        awaits_approval: false,
        blocked: Vec::new(),
        hint: None,
        is_withdrawn: true,
        node: graph_node("retire", session_id),
        progress: Some(crate::GraphNodeProgress {
            blocked: Vec::new(),
            executions: Vec::new(),
            last_error: None,
            node_id: "retire".into(),
            questions: Vec::new(),
            results: Vec::new(),
            status: crate::GraphNodeStatus::Withdrawn,
        }),
        pull_request: None,
        reasoning_level: crate::ReasoningLevel::Low,
        requirements: Vec::new(),
        status_label: "Withdrawn".into(),
        withdraws: Vec::new(),
    }
}

/// The `fix` node of [`session_graphs`], waiting for `inspect`'s `report`
/// to be accepted.
fn waiting_fix_node(session_id: &str) -> crate::SessionGraphNode {
    let gate = crate::GraphCompletionGate::ResultAccepted {
        output_name: "report".into(),
    };
    let mut fix = standalone_node("fix", Some("inspect"), session_id);
    fix.dependencies.push(crate::GraphDependency {
        gate: gate.clone(),
        node_id: "inspect".into(),
    });

    crate::SessionGraphNode {
        actions: Vec::new(),
        awaits_approval: false,
        blocked: vec!["inspect: accepted report".into()],
        hint: None,
        is_withdrawn: false,
        node: fix,
        progress: Some(crate::GraphNodeProgress {
            blocked: vec![crate::GraphBlockedReason::Dependency {
                gate,
                node_id: "inspect".into(),
            }],
            executions: Vec::new(),
            last_error: None,
            node_id: "fix".into(),
            questions: Vec::new(),
            results: Vec::new(),
            status: crate::GraphNodeStatus::Pending,
        }),
        pull_request: None,
        reasoning_level: crate::ReasoningLevel::Low,
        requirements: vec![crate::SessionGraphRequirement {
            gate: "accepted report".into(),
            is_satisfied: false,
            label: "needs report accepted".into(),
            node_id: "inspect".into(),
        }],
        status_label: "Waiting".into(),
        withdraws: Vec::new(),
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
fn seeded_graphs_hold_one_open_draft_pull_request_that_the_session_lists() {
    // Arrange
    let graphs = session_graphs("session");

    // Act
    let graph = graphs.graph.expect("selected graph");
    let nodes = graph
        .nodes
        .iter()
        .map(|node| node.pull_request.is_some())
        .collect::<Vec<_>>();

    // Assert
    assert_eq!(nodes, [true, false, false]);
    assert_eq!(
        graphs.open_pull_requests,
        [graph.nodes[0].pull_request.clone().expect("draft")]
    );
    assert_eq!(
        graph
            .nodes
            .iter()
            .map(|node| node.is_withdrawn)
            .collect::<Vec<_>>(),
        [false, false, true]
    );
    assert!(graphs.resources.is_publishing_allowed);
    assert_eq!(graphs.resources.worktrees_used, 1);
}

#[test]
fn seeded_graphs_label_the_graph_nest_a_child_and_withdraw_a_node() {
    // Arrange
    let graphs = session_graphs("session");

    // Act
    let graph = graphs.graph.expect("selected graph");
    let parents = graph
        .nodes
        .iter()
        .map(|node| node.node.parent_id.as_deref())
        .collect::<Vec<_>>();
    let standalone = graph
        .nodes
        .iter()
        .map(|node| matches!(node.node.env_id, crate::EnvId::TaskWorktree(_)))
        .collect::<Vec<_>>();

    // Assert
    assert_eq!(graph.label.as_deref(), Some("Parser rewrite"));
    assert_eq!(graphs.graphs[0].label.as_deref(), Some("Parser rewrite"));
    assert_eq!(parents, [None, Some("inspect"), None]);
    assert_eq!(standalone, [true, true, false]);
    assert_eq!(graph.nodes[0].node.env_id, graph.nodes[1].node.env_id);
}

#[test]
fn bare_graphs_keep_the_seeded_shape_without_what_later_versions_added() {
    // Arrange
    let seeded = session_graphs("session");

    // Act
    let bare = bare_session_graphs("session");

    // Assert
    let graph = bare.graph.expect("selected graph");
    let seeded_graph = seeded.graph.expect("selected graph");
    assert_eq!(graph.label, None);
    assert_eq!(bare.graphs[0].label, None);
    assert_eq!(graph.nodes.len(), 2);
    assert!(graph.nodes.iter().all(|node| {
        node.pull_request.is_none()
            && !node.is_withdrawn
            && node.node.parent_id.is_none()
            && node.node.env_id == crate::EnvId::SessionWorktree("session".into())
    }));
    assert_eq!(graph.actions, seeded_graph.actions);
    assert_eq!(graph.snapshot, seeded_graph.snapshot);
    assert_eq!(bare.open_pull_requests.len(), 0);
    assert_eq!(
        bare.resources,
        crate::SessionGraphResources {
            worktrees_limit: crate::TASK_WORKTREE_LIMIT,
            ..crate::SessionGraphResources::default()
        }
    );
    assert_eq!(bare.proposal, seeded.proposal);
}

#[test]
fn seeded_node_actions_withdraw_a_pending_node_with_the_node_that_waits_for_it() {
    // Arrange
    let graphs = session_graphs_with_node_actions("session");

    // Act
    let graph = graphs.graph.expect("selected graph");

    // Assert
    assert_eq!(
        graph.actions,
        [
            crate::SessionGraphActionKind::Cancel,
            crate::SessionGraphActionKind::ExtendPool,
            crate::SessionGraphActionKind::SetOrchestrator
        ]
    );
    assert_eq!(
        graph
            .nodes
            .iter()
            .map(|node| node.node.id.as_str())
            .collect::<Vec<_>>(),
        ["inspect", "fix", "retire", "ship"]
    );
    assert_eq!(
        graph.nodes[1].actions,
        [crate::SessionGraphActionKind::Withdraw]
    );
    assert_eq!(graph.nodes[1].withdraws, ["ship"]);
    assert_eq!(
        graph.nodes[3].progress.as_ref().map(|node| &node.node_id),
        Some(&"ship".to_string())
    );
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
