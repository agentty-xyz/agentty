//! Target choice of a proposal among the graphs its capture showed
//! generation, and the launch an approval of each choice starts.

use std::collections::BTreeSet;
use std::num::NonZeroU64;

use ag_protocol::{
    GraphProposal, GraphProposalContext, GraphProposalDependency, GraphProposalEnvironment,
    GraphProposalGate, GraphProposalOutcome, GraphProposalPostProcessing, GraphProposalResponse,
    GraphProposalTarget, GraphProposalWorkspaceAccess, ProtocolRequestProfile,
};

use crate::test_support::{graph_node, graph_proposal, graph_proposal_state};
use crate::{
    EnvId, ExecutionGraph, ExecutionGraphStatus, GraphContext, GraphPostProcessing,
    GraphProposalCandidate, GraphProposalChoice, GraphProposalState, GraphProposalVersionOutcome,
    GraphWorkspaceAccess, PermissionMode, StartExecutionGraphRequest, TaskWorktreeId,
};

/// A capture of proposal `proposal` that shows two graphs of a session whose
/// first proposal-launched graph was canceled: `research`, its second graph,
/// completed at revision two, and its unlabeled third graph, paused at
/// revision one.
fn state_with_candidates() -> GraphProposalState {
    let mut state = graph_proposal_state("proposal", "session");
    let graph = |id: &str, revision: u64| {
        let mut node = graph_node("survey", "session");
        node.execution.shared_budget_id = Some(format!("{id}:calls"));

        ExecutionGraph {
            id: id.into(),
            nodes: vec![node],
            revision: NonZeroU64::new(revision).expect("nonzero revision"),
            session_id: "session".into(),
        }
    };
    state.candidates = vec![
        GraphProposalCandidate {
            graph: graph("proposal:research:1", 2),
            label: Some("research".into()),
            ordinal: Some(2),
            shares_label: false,
            status: ExecutionGraphStatus::Completed,
        },
        GraphProposalCandidate {
            graph: graph("proposal:other:1", 1),
            label: None,
            ordinal: Some(3),
            shares_label: false,
            status: ExecutionGraphStatus::Paused,
        },
    ];

    state
}

/// The shared fixture proposal aimed at `target`.
fn proposal_to(target: Option<GraphProposalTarget>) -> GraphProposal {
    GraphProposal {
        target,
        ..graph_proposal()
    }
}

fn expansion(graph_id: &str, revision: u64) -> GraphProposalTarget {
    GraphProposalTarget::expansion(graph_id, revision)
}

/// A capture stored before candidates existed, which names the graph it
/// extends as `base`.
fn legacy_state() -> GraphProposalState {
    let base = state_with_candidates().candidates[0].graph.clone();
    let mut stored = serde_json::to_value(graph_proposal_state("proposal", "session"))
        .expect("state serializes");
    stored["base"] = serde_json::to_value(&base).expect("graph serializes");

    serde_json::from_value(stored).expect("legacy capture loads")
}

#[test]
fn proposal_targets_resolve_only_to_graphs_the_capture_showed() {
    // Arrange
    let with_candidates = state_with_candidates();
    let without_candidates = graph_proposal_state("proposal", "session");
    let legacy = legacy_state();
    let new_graph = GraphProposalTarget::new_graph;
    let mut copied_label = expansion("graph-2", 2);
    copied_label.label = Some("research".into());
    let mut named_graph = new_graph("plan");
    named_graph.graph_id = Some("graph-2".into());
    let mut no_revision = expansion("graph-2", 2);
    no_revision.revision = None;
    let mut unlabeled = new_graph("x");
    unlabeled.label = None;
    let cases = [
        (&without_candidates, None, "new graph None"),
        (&with_candidates, None, "did not say"),
        (&legacy, None, "expands proposal:research:1"),
        (
            &with_candidates,
            Some(new_graph(" implementation\u{200B} plan ")),
            "new graph Some(\"implementation plan\")",
        ),
        (
            &with_candidates,
            Some(new_graph("\u{2060} ")),
            "new graph None",
        ),
        (&with_candidates, Some(unlabeled), "new graph None"),
        // The kind decides; keys that do not apply are ignored.
        (
            &with_candidates,
            Some(named_graph),
            "new graph Some(\"plan\")",
        ),
        (
            &with_candidates,
            Some(copied_label),
            "expands proposal:research:1",
        ),
        (
            &with_candidates,
            Some(no_revision),
            "without naming its `graph_id` and `revision`",
        ),
        // The canceled first graph keeps its ordinal, so `graph-1` names no
        // candidate and the handles of the others never shift.
        (
            &with_candidates,
            Some(expansion("graph-1", 1)),
            "not one of",
        ),
        (
            &with_candidates,
            Some(expansion("proposal:research:1", 2)),
            "not one of",
        ),
        (
            &with_candidates,
            Some(expansion("graph-2", 1)),
            "shown at revision 2",
        ),
        (
            &with_candidates,
            Some(expansion("graph-3", 1)),
            "expands proposal:other:1",
        ),
        (
            &legacy,
            Some(expansion("proposal:research:1", 2)),
            "expands proposal:research:1",
        ),
    ];

    for (state, target, expected) in cases {
        // Act
        let choice = match state.choice(&proposal_to(target.clone())) {
            Ok(GraphProposalChoice::NewGraph { label }) => format!("new graph {label:?}"),
            Ok(GraphProposalChoice::Expansion(candidate)) => {
                format!("expands {}", candidate.graph.id)
            }
            Err(reason) => reason,
        };

        // Assert
        assert!(choice.contains(expected), "{choice} for {target:?}");
    }
}

#[test]
fn proposal_launches_start_a_budgeted_graph_or_append_to_the_chosen_one() {
    // Arrange
    let state = state_with_candidates();
    let new_graph = GraphProposalChoice::NewGraph {
        label: Some("plan".into()),
    };
    let expansion = GraphProposalChoice::Expansion(&state.candidates[0]);

    // Act
    let launched = state
        .launch(&new_graph, &graph_proposal())
        .expect("new graph");
    let expanded = state
        .launch(&expansion, &graph_proposal())
        .expect("expansion");

    // Assert
    assert_eq!(launched.graph.id, "proposal:proposal:1");
    assert_eq!(launched.graph.revision, NonZeroU64::MIN);
    assert_eq!(
        launched.provider_call_limits,
        [(
            "proposal:proposal:1:calls".to_string(),
            state.limits.provider_calls
        )]
        .into()
    );
    let StartExecutionGraphRequest {
        graph,
        provider_call_limits,
    } = expanded;
    assert_eq!(graph.id, "proposal:research:1");
    assert_eq!(graph.revision.get(), 3);
    assert_eq!(graph.nodes.len(), 2);
    assert_eq!(
        graph.nodes[1].execution.shared_budget_id.as_deref(),
        Some("proposal:research:1:calls")
    );
    assert_eq!(provider_call_limits, std::collections::BTreeMap::new());
}

#[test]
fn expansions_of_completed_graphs_follow_the_worktree_rules() {
    // Arrange: the completed `research` graph predates task worktrees, and a
    // copy of it whose `survey` is a shared writer that never commits.
    let mut state = state_with_candidates();
    state.permission = PermissionMode::AutoEdit;
    let mut uncommitted = state.candidates[0].clone();
    let survey = &mut uncommitted.graph.nodes[0];
    survey.definition.read_only = false;
    survey.execution.context = GraphContext::TaskConversation {
        task_id: "task-survey".into(),
    };
    survey.execution.post_processing = GraphPostProcessing::None;
    survey.execution.response_profile = ProtocolRequestProfile::SessionTurn;
    survey.execution.workspace_access = GraphWorkspaceAccess::ExclusiveWrite;
    survey.outputs[0].schema = ProtocolRequestProfile::SessionTurn;
    let mut proposal = graph_proposal();
    let api = &mut proposal.nodes[0];
    api.id = "api".into();
    api.dependencies = vec![GraphProposalDependency {
        gate: GraphProposalGate::ExecutionSucceeded {},
        node_id: "survey".into(),
    }];
    api.environment = Some(GraphProposalEnvironment::Standalone);
    api.execution.context = GraphProposalContext::TaskConversation;
    api.execution.post_processing = GraphProposalPostProcessing::SessionWorkflow;
    api.execution.response_profile = ProtocolRequestProfile::SessionTurn;
    api.execution.workspace_access = GraphProposalWorkspaceAccess::ExclusiveWrite;
    api.outputs[0].schema = ProtocolRequestProfile::SessionTurn;

    // Act
    let extended = state.launch(
        &GraphProposalChoice::Expansion(&state.candidates[0]),
        &proposal,
    );
    let refused = state.launch(&GraphProposalChoice::Expansion(&uncommitted), &proposal);

    // Assert: the new writer's worktree hashes the graph it extends.
    let graph = extended.expect("standalone writer after a reader").graph;
    assert_eq!(
        graph.nodes[1].env_id,
        EnvId::TaskWorktree(TaskWorktreeId::for_node(
            &"session".into(),
            "proposal:research:1",
            "api"
        ))
    );
    assert!(
        refused
            .expect_err("work that never commits reaches no branch")
            .contains("depends on writer `survey`")
    );
}

#[test]
fn expanded_candidates_come_from_the_current_resolved_version_only() {
    // Arrange
    let mut state = state_with_candidates();
    let generated = |proposal: GraphProposal| GraphProposalVersionOutcome::Generated {
        launch: None,
        response: GraphProposalResponse {
            outcome: GraphProposalOutcome::Proposal { proposal },
        },
    };
    let clarification = GraphProposalVersionOutcome::Generated {
        launch: None,
        response: GraphProposalResponse {
            outcome: GraphProposalOutcome::Clarification {
                questions: vec![state.target_question()],
            },
        },
    };
    let cases = [
        (GraphProposalVersionOutcome::Generating, None),
        (clarification, None),
        (generated(proposal_to(None)), None),
        (
            generated(proposal_to(Some(expansion("graph-3", 1)))),
            Some(1),
        ),
    ];

    for (outcome, expected) in cases {
        state.version.outcome = outcome;

        // Act
        let candidate = state.expanded_candidate();

        // Assert
        assert_eq!(candidate, expected.map(|index| &state.candidates[index]));
    }
}

#[test]
fn target_questions_offer_a_new_graph_and_each_graph_by_its_name() {
    // Arrange
    let mut state = state_with_candidates();
    let legacy = legacy_state();

    // Act
    let question = state.target_question();
    state.candidates[0].shares_label = true;
    let shared = state.target_question();

    // Assert: names carry the ordinals the sidebar shows.
    assert!(question.text.contains("new execution graph"));
    assert_eq!(
        question.options,
        ["Start a new graph", "Add to research", "Add to graph 3"]
    );
    assert_eq!(shared.options[1], "Add to research (graph 2)");
    assert_eq!(
        legacy.target_question().options[1],
        "Add to graph proposal:research:1"
    );
}

#[test]
fn candidates_show_generation_their_handle_and_round_trip_with_the_capture() {
    // Arrange
    let state = state_with_candidates();

    // Act
    let input = state.candidates[0].proposal_input(&BTreeSet::new());
    let marked = state.candidates[0].proposal_input(&BTreeSet::from(["survey".to_string()]));
    let mut omitting = state.clone();
    omitting.omitted_candidates = 4;
    let value = serde_json::to_value(&omitting).expect("state serializes");
    let restored: GraphProposalState = serde_json::from_value(value).expect("state loads");
    let legacy = legacy_state();

    // Assert
    assert_eq!(input["graph_id"], "graph-2");
    assert_eq!(input["revision"], 2);
    assert_eq!(input["label"], "research");
    assert_eq!(input["status"], "completed");
    assert_eq!(input["nodes"][0]["id"], "survey");
    assert_eq!(input["nodes"][0].get("withdrawn"), None);
    assert_eq!(marked["nodes"][0]["withdrawn"], true);
    assert_eq!(restored, omitting);
    // A legacy base loads as the single candidate, known to generation by
    // its graph identity since it has no ordinal.
    assert_eq!(legacy.candidates.len(), 1);
    assert_eq!(legacy.candidates[0].ordinal, None);
    assert_eq!(legacy.candidates[0].handle(), "proposal:research:1");
    assert_eq!(legacy.candidates[0].graph, state.candidates[0].graph);
    let stored = serde_json::to_string(&graph_proposal_state("proposal", "session"))
        .expect("state serializes");
    assert!(!stored.contains("\"candidates\""));
    let mut older = serde_json::to_value(graph_proposal_state("proposal", "session"))
        .expect("state serializes");
    older
        .as_object_mut()
        .expect("capture object")
        .remove("omitted_candidates");
    let older: GraphProposalState = serde_json::from_value(older).expect("older capture loads");
    assert_eq!(older.omitted_candidates, 0);
}
