use std::collections::{BTreeMap, BTreeSet};

use ag_protocol::{
    GraphDirectiveNode, GraphProposalEnvironment, GraphProposalGate, GraphProposalPostProcessing,
    GraphProposalTargetKind, GraphProposalWorkspaceAccess,
};

use super::{
    DIRECTIVE_NODE_OUTPUT, DirectiveBaseNode, DirectiveNodeRefusal, DirectivePublication,
    DirectiveTarget, ORCHESTRATOR_WRITERS_SHARE_SESSION_WORKTREE, directive_proposal,
};
use crate::{
    AgentDefinition, AgentKind, AgentModel, AgentSelection, EnvId, ExecutionGraphStatus,
    GraphProposalCandidate, GraphProposalVersionOutcome, GraphWorkspaceAccess, SessionId,
};

/// A node `id` of the agent `coder` doing `task`, after `depends_on`.
fn node(id: &str, depends_on: &[&str], writes: bool) -> GraphDirectiveNode {
    GraphDirectiveNode {
        agent_id: "coder".into(),
        depends_on: depends_on.iter().map(ToString::to_string).collect(),
        id: id.into(),
        parent_id: None,
        shares_session_worktree: false,
        task: format!("Do the {id} part."),
        writes,
    }
}

/// The catalog the brief listed.
fn agents() -> BTreeSet<String> {
    BTreeSet::from(["coder".to_string()])
}

/// A new graph labeled `label`.
fn new_graph(label: &str) -> DirectiveTarget<'_> {
    DirectiveTarget::NewGraph { label: Some(label) }
}

/// The listed nodes of an expanded graph: top-level `api` with one output
/// and `notes` with none.
fn base() -> BTreeMap<String, DirectiveBaseNode> {
    BTreeMap::from([
        (
            "api".to_string(),
            DirectiveBaseNode {
                is_top_level: true,
                output: Some("response".into()),
            },
        ),
        (
            "notes".to_string(),
            DirectiveBaseNode {
                is_top_level: false,
                output: None,
            },
        ),
    ])
}

#[test]
fn directive_nodes_become_task_conversations_with_their_tasks_and_results() {
    // Arrange
    let mut research = node("research", &[], false);
    research.task = " Read\u{200B} the notes. ".into();
    let mut implement = node("implement", &["research"], true);
    implement.shares_session_worktree = false;

    // Act
    let proposal = directive_proposal(&[research, implement], &agents(), new_graph(" impl "))
        .expect("converts");

    // Assert
    let target = proposal.target.as_ref().expect("target");
    assert_eq!(target.kind, GraphProposalTargetKind::NewGraph);
    assert_eq!(target.label.as_deref(), Some("impl"));
    assert_eq!(proposal.nodes.len(), 2);
    let (reader, writer) = (&proposal.nodes[0], &proposal.nodes[1]);
    assert_eq!(reader.objective, "Read the notes.");
    assert_eq!(
        reader.execution.workspace_access,
        GraphProposalWorkspaceAccess::SharedRead
    );
    assert_eq!(
        reader.execution.post_processing,
        GraphProposalPostProcessing::None
    );
    assert_eq!(reader.outputs[0].name, DIRECTIVE_NODE_OUTPUT);
    assert_eq!(
        writer.execution.workspace_access,
        GraphProposalWorkspaceAccess::ExclusiveWrite
    );
    assert_eq!(
        writer.execution.post_processing,
        GraphProposalPostProcessing::SessionWorkflow
    );
    // Until node pull requests land, every writer shares the session
    // worktree, whatever the directive asks.
    assert_eq!(
        writer.environment.is_none(),
        ORCHESTRATOR_WRITERS_SHARE_SESSION_WORKTREE
    );
    assert_eq!(
        writer.dependencies[0].gate,
        GraphProposalGate::ResultValidated {
            output_name: DIRECTIVE_NODE_OUTPUT.into(),
        }
    );
    assert_eq!(writer.inputs[0].producer_node_id, "research");
}

#[test]
fn an_expansion_reads_and_extends_only_the_nodes_the_brief_listed() {
    // Arrange
    let base = base();
    let target = DirectiveTarget::Expansion {
        handle: "graph-2",
        nodes: &base,
        revision: 3,
    };
    let mut step = node("tests", &["api"], true);
    step.parent_id = Some("api".into());
    let mut blank_parent = node("docs", &[], false);
    blank_parent.parent_id = Some(" ".into());

    // Act
    let proposal = directive_proposal(&[step, blank_parent], &agents(), target).expect("converts");

    // Assert
    let target = proposal.target.as_ref().expect("target");
    assert_eq!(
        (target.kind, target.graph_id.as_deref(), target.revision),
        (GraphProposalTargetKind::Expansion, Some("graph-2"), Some(3))
    );
    assert_eq!(proposal.nodes[0].parent_id.as_deref(), Some("api"));
    assert_eq!(
        proposal.nodes[0].dependencies[0].gate,
        GraphProposalGate::ResultValidated {
            output_name: "response".into(),
        }
    );
    assert_eq!(proposal.nodes[1].parent_id, None);
}

#[test]
fn nodes_that_do_not_fit_are_refused_never_repaired() {
    // Arrange
    let base = base();
    let expansion = || DirectiveTarget::Expansion {
        handle: "graph-2",
        nodes: &base,
        revision: 3,
    };
    let with = |change: fn(&mut GraphDirectiveNode)| {
        let mut changed = node("one", &[], false);
        change(&mut changed);
        vec![changed]
    };
    let long_id = "a".repeat(GraphDirectiveNode::ID_MAX_CHARS + 1);
    let cases: Vec<(
        Vec<GraphDirectiveNode>,
        DirectiveTarget<'_>,
        DirectiveNodeRefusal,
    )> = vec![
        (Vec::new(), new_graph("impl"), DirectiveNodeRefusal::NoNodes),
        (
            vec![node("one", &[], false)],
            DirectiveTarget::NewGraph { label: None },
            DirectiveNodeRefusal::InvalidLabel,
        ),
        (
            vec![node("one", &[], false)],
            new_graph("\u{200B} "),
            DirectiveNodeRefusal::InvalidLabel,
        ),
        (
            with(|node| node.id = "-api".into()),
            new_graph("impl"),
            DirectiveNodeRefusal::InvalidId,
        ),
        (
            with(|node| node.id = "Api".into()),
            new_graph("impl"),
            DirectiveNodeRefusal::InvalidId,
        ),
        (
            with(|node| node.id = String::new()),
            new_graph("impl"),
            DirectiveNodeRefusal::InvalidId,
        ),
        (
            vec![node(&long_id, &[], false)],
            new_graph("impl"),
            DirectiveNodeRefusal::InvalidId,
        ),
        (
            vec![node("one", &[], false), node("one", &[], false)],
            new_graph("impl"),
            DirectiveNodeRefusal::DuplicateId,
        ),
        (
            vec![node("api", &[], false)],
            expansion(),
            DirectiveNodeRefusal::DuplicateId,
        ),
        (
            with(|node| node.agent_id = "stranger".into()),
            new_graph("impl"),
            DirectiveNodeRefusal::UnknownAgent,
        ),
        (
            with(|node| node.task = "\u{200B} ".into()),
            new_graph("impl"),
            DirectiveNodeRefusal::InvalidTask,
        ),
        (
            with(|node| node.task = "x".repeat(GraphDirectiveNode::TASK_MAX_BYTES + 1)),
            new_graph("impl"),
            DirectiveNodeRefusal::InvalidTask,
        ),
    ];

    for (nodes, target, expected) in cases {
        // Act
        let refused = directive_proposal(&nodes, &agents(), target);

        // Assert
        assert_eq!(refused, Err(expected));
    }
}

#[test]
fn dependencies_and_parents_name_only_what_the_directive_or_brief_listed() {
    // Arrange
    let base = base();
    let expansion = || DirectiveTarget::Expansion {
        handle: "graph-2",
        nodes: &base,
        revision: 3,
    };
    let with = |change: fn(&mut GraphDirectiveNode)| {
        let mut changed = node("one", &[], false);
        change(&mut changed);
        vec![changed]
    };
    let cases: Vec<(
        Vec<GraphDirectiveNode>,
        DirectiveTarget<'_>,
        DirectiveNodeRefusal,
    )> = vec![
        (
            vec![node("one", &["one"], false)],
            new_graph("impl"),
            DirectiveNodeRefusal::UnknownDependency,
        ),
        (
            vec![node("one", &["api"], false)],
            new_graph("impl"),
            DirectiveNodeRefusal::UnknownDependency,
        ),
        (
            vec![node("one", &["hidden"], false)],
            expansion(),
            DirectiveNodeRefusal::UnknownDependency,
        ),
        (
            vec![node("one", &["notes"], false)],
            expansion(),
            DirectiveNodeRefusal::NoResultToRead,
        ),
        (
            vec![node("two", &[], false), node("one", &["two", "two"], false)],
            new_graph("impl"),
            DirectiveNodeRefusal::DuplicateDependency,
        ),
        (
            with(|node| node.parent_id = Some("one".into())),
            new_graph("impl"),
            DirectiveNodeRefusal::UnknownParent,
        ),
        (
            with(|node| node.parent_id = Some("notes".into())),
            expansion(),
            DirectiveNodeRefusal::UnknownParent,
        ),
        (
            with(|node| node.parent_id = Some("missing".into())),
            expansion(),
            DirectiveNodeRefusal::UnknownParent,
        ),
    ];

    for (nodes, target, expected) in cases {
        // Act
        let refused = directive_proposal(&nodes, &agents(), target);

        // Assert
        assert_eq!(refused, Err(expected));
    }
}

#[test]
fn a_parent_in_the_same_directive_must_be_top_level() {
    // Arrange
    let top = node("top", &[], false);
    let mut child = node("child", &[], false);
    child.parent_id = Some("top".into());
    let mut grandchild = node("grandchild", &[], false);
    grandchild.parent_id = Some("child".into());

    // Act
    let nested = directive_proposal(
        &[top.clone(), child.clone(), grandchild],
        &agents(),
        new_graph("impl"),
    );
    let flat = directive_proposal(&[top, child], &agents(), new_graph("impl"));

    // Assert
    assert_eq!(nested, Err(DirectiveNodeRefusal::UnknownParent));
    assert!(flat.is_ok());
}

#[test]
fn every_refusal_has_a_reason_the_model_reads() {
    // Arrange
    let refusals = [
        DirectiveNodeRefusal::DuplicateDependency,
        DirectiveNodeRefusal::DuplicateId,
        DirectiveNodeRefusal::InvalidId,
        DirectiveNodeRefusal::InvalidLabel,
        DirectiveNodeRefusal::InvalidTask,
        DirectiveNodeRefusal::NoNodes,
        DirectiveNodeRefusal::NoResultToRead,
        DirectiveNodeRefusal::UnknownDependency,
        DirectiveNodeRefusal::UnknownParent,
        DirectiveNodeRefusal::UnknownAgent,
    ];

    // Act
    let reasons = refusals.map(DirectiveNodeRefusal::reason);

    // Assert
    assert_eq!(
        reasons.iter().collect::<BTreeSet<_>>().len(),
        refusals.len()
    );
}

/// The session's catalog: one writer, `coder`, and one read-only
/// definition, `reader`.
fn definitions() -> Vec<AgentDefinition> {
    let mut coder = crate::test_support::agent_definition("coder");
    coder.read_only = false;
    let mut reader = crate::test_support::agent_definition("reader");
    reader.read_only = true;

    vec![coder, reader]
}

/// A publication of `proposal` for session `sess`.
fn publication(
    proposal: ag_protocol::GraphProposal,
    candidate: Option<GraphProposalCandidate>,
) -> DirectivePublication {
    DirectivePublication {
        agent: AgentSelection::new(AgentKind::Antigravity, AgentModel::Gemini38Flash),
        candidate,
        definitions: definitions(),
        id: "orchestrator:batch:0".into(),
        proposal,
        provider_calls: 20,
        request: "Research, then implement.".into(),
        session_id: SessionId::from("sess"),
    }
}

#[test]
fn a_publication_resolves_like_a_generated_proposal_with_its_allotment() {
    // Arrange
    let proposal = directive_proposal(
        &[
            node("research", &[], false),
            node("implement", &["research"], true),
        ],
        &agents(),
        new_graph("impl"),
    )
    .expect("converts");

    // Act
    let (state, launch) = publication(proposal, None).state().expect("resolves");

    // Assert
    assert_eq!(state.input.id, "orchestrator:batch:0");
    assert_eq!(state.input.request.text, "Research, then implement.");
    assert_eq!(state.limits.provider_calls, 20);
    assert!(matches!(
        &state.version.outcome,
        GraphProposalVersionOutcome::Generated { launch: Some(stored), .. } if **stored == launch
    ));
    assert_eq!(launch.graph.id, "proposal:orchestrator:batch:0:1");
    assert_eq!(
        launch.provider_call_limits.values().copied().sum::<usize>(),
        20
    );
    let writer = &launch.graph.nodes[1];
    assert_eq!(writer.objective, "Do the implement part.");
    assert_eq!(writer.request.text, "Research, then implement.");
    assert_eq!(
        writer.execution.workspace_access,
        GraphWorkspaceAccess::ExclusiveWrite
    );
    assert_eq!(
        writer.env_id,
        EnvId::SessionWorktree(SessionId::from("sess"))
    );
}

#[test]
fn a_publication_that_does_not_resolve_is_refused_with_why() {
    // Arrange
    let mut read_only = node("write", &[], true);
    read_only.agent_id = "reader".into();
    let reader_ids = BTreeSet::from(["reader".to_string()]);
    let writer =
        directive_proposal(&[read_only], &reader_ids, new_graph("impl")).expect("converts");
    let stale = directive_proposal(
        &[node("more", &[], false)],
        &agents(),
        DirectiveTarget::Expansion {
            handle: "graph-1",
            nodes: &BTreeMap::new(),
            revision: 9,
        },
    )
    .expect("converts");
    let graph = crate::ExecutionGraph {
        id: "graph".into(),
        nodes: vec![crate::test_support::graph_node("inspect", "sess")],
        revision: std::num::NonZeroU64::MIN,
        session_id: SessionId::from("sess"),
    };
    let candidate = GraphProposalCandidate {
        graph,
        label: Some("impl".into()),
        ordinal: Some(1),
        shares_label: false,
        status: ExecutionGraphStatus::Running,
    };

    // Act
    let escalating = publication(writer, None).state();
    let moved_on = publication(stale, Some(candidate)).state();

    // Assert
    assert!(
        escalating
            .expect_err("read-only writer")
            .contains("permissions")
    );
    assert!(moved_on.expect_err("stale revision").contains("revision"));
}

#[test]
fn once_the_switch_flips_standalone_writers_meet_the_worktree_rules() {
    // Arrange
    let mut shared = node("shared", &[], true);
    shared.shares_session_worktree = true;
    let mut step = node("step", &[], true);
    step.parent_id = Some("api".into());
    let nodes = [
        node("api", &[], true),
        step,
        shared,
        node("reader", &[], false),
    ];

    // Act
    let flipped = super::convert(&nodes, &agents(), new_graph("impl"), false).expect("converts");
    let today = directive_proposal(&nodes, &agents(), new_graph("impl")).expect("converts");
    let (_, launch) = publication(flipped.clone(), None)
        .state()
        .expect("validates");

    // Assert
    let environments = |proposal: &ag_protocol::GraphProposal| {
        proposal
            .nodes
            .iter()
            .map(|node| node.environment)
            .collect::<Vec<_>>()
    };
    assert_eq!(
        environments(&flipped),
        [Some(GraphProposalEnvironment::Standalone), None, None, None]
    );
    assert_eq!(environments(&today), [None; 4]);
    // The standalone writer and its step share its own worktree.
    assert!(matches!(
        launch.graph.nodes[0].env_id,
        EnvId::TaskWorktree(_)
    ));
    assert_eq!(launch.graph.nodes[1].env_id, launch.graph.nodes[0].env_id);
    assert_eq!(
        launch.graph.nodes[2].env_id,
        EnvId::SessionWorktree(SessionId::from("sess"))
    );
}
