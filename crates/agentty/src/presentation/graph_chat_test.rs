//! Graph chat snapshot cache refresh and proposal-outcome notice unit tests.

use std::collections::BTreeMap;
use std::num::NonZeroU64;
use std::time::{Duration, Instant};

use ag_protocol::{GraphProposalOutcome, GraphProposalResponse, GraphProposalTarget, QuestionItem};
use ag_session::{
    ExecutionGraph, ExecutionGraphProgress, ExecutionGraphStatus, GraphCompletionGate,
    GraphDependency, GraphNode, GraphNodeProgress, GraphNodeStatus, GraphProposalApproval,
    GraphProposalCandidate, GraphProposalResolution, GraphProposalState,
    GraphProposalVersionOutcome, SessionGraphApproval, SessionGraphProposalPhase,
    SessionGraphSummary, SessionId, StartExecutionGraphRequest, test_support,
};

use super::{
    ChildrenProgress, GraphChatCache, GraphChatGraph, GraphChatRead, GraphChatSnapshot,
    GraphReplyBinding, GraphReplyItem, GraphReplyTarget, OrchestratorConfirmation, edge_label,
    graph_summary, output_approval_notice, proposal_chat_notice, proposal_preview,
    proposal_standing, withdrawn_approval_notice, withdrawn_count,
};

#[test]
fn cache_is_session_scoped_and_refreshes_on_updates_live_status_and_failures() {
    // Arrange
    let mut cache = GraphChatCache::default();
    let now = Instant::now();
    let snapshot = GraphChatSnapshot {
        error: None,
        graphs: Vec::new(),
        progress: None,
        proposal: test_support::graph_proposal_state("proposal", "session"),
    };

    // Act / Assert
    assert!(cache.needs_refresh("session", 1, now));
    assert!(!cache.complete("session".into(), 1, now, Ok(GraphChatRead::default())));
    assert!(!cache.needs_refresh("session", 1, now + Duration::from_secs(2)));
    assert!(cache.needs_refresh("session", 2, now));
    assert!(cache.complete("session".into(), 2, now, Ok(read(Some(snapshot.clone())))));
    assert_eq!(cache.snapshot("session"), Some(&snapshot));
    assert!(cache.snapshot("other").is_none());
    assert!(!cache.needs_refresh("session", 2, now));
    assert!(cache.needs_refresh("session", 2, now + Duration::from_secs(1)));
    assert!(cache.complete("session".into(), 2, now, Err("offline".into())));
    assert_eq!(
        cache
            .snapshot("session")
            .expect("retained snapshot")
            .error
            .as_deref(),
        Some("offline")
    );
    assert!(cache.complete("session".into(), 2, now, Ok(read(Some(snapshot.clone())))));
    assert!(!cache.complete("session".into(), 2, now, Ok(read(Some(snapshot)))));
    assert!(cache.needs_refresh("other", 2, now));
    assert!(cache.complete("other".into(), 2, now, Err("offline".into())));
    assert!(cache.snapshot("session").is_none());
    assert!(cache.snapshot("other").is_none());
    assert!(cache.needs_refresh("other", 2, now + Duration::from_secs(1)));
}

/// A read with `snapshot` and no waiting items.
fn read(snapshot: Option<GraphChatSnapshot>) -> GraphChatRead {
    GraphChatRead {
        confirmation: None,
        is_orchestrated: false,
        replies: Vec::new(),
        snapshot,
    }
}

/// A waiting output whose result is `result_id`, titled `title`.
fn waiting_output(result_id: &str, title: &str) -> GraphReplyItem {
    GraphReplyItem {
        target: GraphReplyTarget::Output {
            result_id: result_id.into(),
        },
        title: title.into(),
    }
}

#[test]
fn cache_names_the_next_reply_target_and_moves_to_the_following_one() {
    // Arrange
    let mut cache = GraphChatCache::default();
    let now = Instant::now();
    let first = waiting_output("first", "research › inspect");
    let second = waiting_output("second", "build › plan");
    let replies = GraphChatRead {
        confirmation: None,
        is_orchestrated: false,
        replies: vec![first.clone(), second.clone()],
        snapshot: None,
    };

    // Act / Assert
    assert_eq!(cache.reply_binding("session"), GraphReplyBinding::Next);
    assert!(!cache.choose_next_reply("session"));
    cache.complete("session".into(), 1, now, Ok(GraphChatRead::default()));
    assert_eq!(
        cache.reply_binding("session"),
        GraphReplyBinding::Shown(None)
    );
    assert!(cache.complete("session".into(), 1, now, Ok(replies.clone())));
    let title = cache.reply_title("session").expect("next reply");
    assert_eq!(title.label(), "Reply to research › inspect (1/2)");
    assert_eq!(
        cache.reply_binding("session"),
        GraphReplyBinding::Shown(Some(first.target.clone()))
    );
    assert!(cache.needs_refresh("session", 1, now + Duration::from_secs(1)));
    assert!(cache.choose_next_reply("session"));
    assert_eq!(cache.choice("session"), Some(&second.target));
    assert_eq!(
        cache.reply_title("session").map(|title| title.label()),
        Some("Reply to build › plan (2/2)".to_string())
    );
    assert!(cache.choose_next_reply("session"));
    assert_eq!(cache.choice("session"), Some(&first.target));
    assert!(cache.choose_next_reply("session"));
    // Once the chosen item stops waiting, the next reply answers the first.
    cache.complete(
        "session".into(),
        2,
        now,
        Ok(GraphChatRead {
            confirmation: None,
            is_orchestrated: false,
            replies: vec![first],
            snapshot: None,
        }),
    );
    let title = cache.reply_title("session").expect("remaining reply");
    assert_eq!(title.label(), "Reply to research › inspect");
    assert!(!cache.choose_next_reply("session"));
    assert!(cache.reply_title("other").is_none());
    assert_eq!(cache.choice("other"), None);
    cache.complete("other".into(), 1, now, Ok(replies));
    assert_eq!(cache.choice("other"), None);
}

#[test]
fn snapshot_animates_only_while_a_preview_generates_or_graph_work_runs() {
    // Arrange
    let mut snapshot = GraphChatSnapshot {
        error: None,
        graphs: Vec::new(),
        progress: None,
        proposal: test_support::graph_proposal_state("proposal", "session"),
    };
    let generating = snapshot.is_animating();
    snapshot.proposal.version.is_cancelled = true;
    let cancelled = snapshot.is_animating();
    snapshot.proposal.version.is_cancelled = false;
    snapshot.proposal.version.outcome = GraphProposalVersionOutcome::Failed("invalid".into());
    let failed = snapshot.is_animating();
    let mut progress = ExecutionGraphProgress {
        graph_id: "graph".into(),
        nodes: Vec::new(),
        revision: NonZeroU64::MIN,
        session_id: "session".into(),
        status: ExecutionGraphStatus::Running,
    };
    snapshot.progress = Some(progress.clone());

    // Act
    let running = snapshot.is_animating();
    progress.status = ExecutionGraphStatus::Failed;
    progress.nodes = [GraphNodeStatus::Failed, GraphNodeStatus::Running]
        .into_iter()
        .map(|status| GraphNodeProgress {
            blocked: Vec::new(),
            executions: Vec::new(),
            last_error: None,
            node_id: format!("{status:?}"),
            questions: Vec::new(),
            results: Vec::new(),
            status,
        })
        .collect();
    snapshot.progress = Some(progress.clone());
    let failed_with_running_sibling = snapshot.is_animating();
    progress.nodes.pop();
    snapshot.progress = Some(progress.clone());
    let failed_settled = snapshot.is_animating();
    progress.status = ExecutionGraphStatus::Completed;
    snapshot.progress = Some(progress.clone());
    let completed = snapshot.is_animating();
    let listed = |status| GraphChatGraph {
        graph: crate::presentation::execution_graph::tests::graph_view().graphs[0].clone(),
        label: None,
        name: "graph 1".into(),
        outputs_reachable: true,
        progress: Some(ExecutionGraphProgress {
            status,
            ..progress.clone()
        }),
    };
    snapshot.graphs = vec![listed(ExecutionGraphStatus::Completed)];
    let listed_settled = snapshot.is_animating();
    snapshot.graphs.push(listed(ExecutionGraphStatus::Running));
    let listed_running = snapshot.is_animating();

    // Assert
    assert!(!listed_settled);
    assert!(listed_running);
    assert!(generating);
    assert!(!cancelled);
    assert!(!failed);
    assert!(running);
    assert!(failed_with_running_sibling);
    assert!(!failed_settled);
    assert!(!completed);
}

#[test]
fn cache_invalidation_refreshes_an_empty_session_once() {
    // Arrange
    let mut cache = GraphChatCache::default();
    let now = Instant::now();
    cache.complete("session".into(), 1, now, Ok(GraphChatRead::default()));

    // Act
    cache.invalidate();

    // Assert
    assert!(cache.needs_refresh("session", 1, now));
    assert!(!cache.complete("session".into(), 1, now, Ok(GraphChatRead::default())));
    assert!(!cache.needs_refresh("session", 1, now + Duration::from_secs(2)));
}

#[test]
fn chat_notice_reports_each_proposal_outcome_in_one_short_message() {
    // Arrange
    let mut state = test_support::graph_proposal_state("proposal", "session");
    let declaration = test_support::graph_proposal();
    let graph = GraphProposalResolution {
        agent: state.agent,
        answers: &state.version.answers,
        definitions: &state.definitions,
        graph_id: "graph",
        limits: &state.limits,
        permission: state.permission,
        request: &state.input.request,
        revision_attachments: &state.version.attachments,
        session_id: &state.input.session_id,
    }
    .resolve(&declaration)
    .expect("resolved graph");
    let mut second = graph.clone();
    second.nodes.push(graph.nodes[0].clone());
    let generated =
        |launch: Option<ExecutionGraph>, outcome| GraphProposalVersionOutcome::Generated {
            launch: launch.map(|graph| {
                Box::new(StartExecutionGraphRequest {
                    graph,
                    provider_call_limits: BTreeMap::new(),
                })
            }),
            response: GraphProposalResponse { outcome },
        };
    let proposal = || GraphProposalOutcome::Proposal {
        proposal: declaration.clone(),
    };
    let cases = [
        (
            GraphProposalVersionOutcome::Generating,
            "Generating graph proposal v1…",
        ),
        (
            GraphProposalVersionOutcome::Failed("invalid graph".into()),
            "Graph proposal v1 failed: invalid graph. Reply to revise or cancel it.",
        ),
        (
            generated(
                None,
                GraphProposalOutcome::Clarification {
                    questions: vec![
                        QuestionItem::new("Which target?"),
                        QuestionItem::with_options("Scope?", vec!["All".into(), "Docs".into()]),
                    ],
                },
            ),
            "Graph proposal v1 needs your input:\n1. Which target?\n2. Scope? (All / Docs)",
        ),
        (
            generated(None, proposal()),
            "Graph proposal v1 is unresolved. Reply to revise or cancel it.",
        ),
        (
            generated(Some(graph), proposal()),
            "Graph proposal v1 ready: 1 node. Reply to approve, revise, or cancel it.",
        ),
        (
            generated(Some(second), proposal()),
            "Graph proposal v1 ready: 2 nodes. Reply to approve, revise, or cancel it.",
        ),
    ];

    // Act / Assert
    for (outcome, expected) in cases {
        state.version.outcome = outcome;
        assert_eq!(proposal_chat_notice(&state), expected);
    }
    state.version.is_cancelled = true;
    assert_eq!(proposal_chat_notice(&state), "Graph proposal v1 cancelled.");
}

/// A proposal capture showing `base`, labeled `label`, whose current version
/// adds the nodes of `expanded` to it.
fn expansion_state(
    base: ExecutionGraph,
    label: Option<&str>,
    expanded: ExecutionGraph,
) -> GraphProposalState {
    let mut state = test_support::graph_proposal_state("proposal", "session");
    state.candidates = vec![GraphProposalCandidate {
        graph: base,
        label: label.map(str::to_string),
        ordinal: Some(2),
        shares_label: false,
        status: ExecutionGraphStatus::Blocked,
    }];
    let mut proposal = test_support::graph_proposal();
    proposal.target = Some(GraphProposalTarget::expansion("graph-2", 1));
    state.version.outcome = GraphProposalVersionOutcome::Generated {
        launch: Some(Box::new(StartExecutionGraphRequest {
            graph: expanded,
            provider_call_limits: BTreeMap::new(),
        })),
        response: GraphProposalResponse {
            outcome: GraphProposalOutcome::Proposal { proposal },
        },
    };

    state
}

#[test]
fn expansion_notice_and_preview_name_the_chosen_graph_and_show_only_the_added_nodes() {
    // Arrange
    let base = ExecutionGraph {
        id: "graph".into(),
        nodes: vec![test_support::graph_node("inspect", "session")],
        revision: NonZeroU64::MIN,
        session_id: "session".into(),
    };
    let expanded = base
        .expand(vec![test_support::graph_node("summary", "session")])
        .expect("expanded");
    let labeled = expansion_state(base.clone(), Some("re`search"), expanded.clone());
    let unlabeled = expansion_state(base.clone(), None, expanded.clone());
    // A pending expansion stored before candidates existed names its base
    // only, and its untargeted proposal adds to it.
    let mut legacy = expansion_state(base, None, expanded);
    legacy.candidates[0].ordinal = None;
    if let GraphProposalVersionOutcome::Generated { response, .. } = &mut legacy.version.outcome
        && let GraphProposalOutcome::Proposal { proposal } = &mut response.outcome
    {
        proposal.target = None;
    }

    // Act
    let notice = proposal_chat_notice(&labeled);
    let unlabeled_notice = proposal_chat_notice(&unlabeled);
    let preview = proposal_preview(&labeled);
    let legacy_preview = proposal_preview(&legacy);

    // Assert: names are inert code spans carrying the graph's ordinal.
    assert_eq!(
        notice,
        "Graph proposal v1 ready: 1 new node for `reˋsearch`. Reply to approve, revise, or cancel \
         it."
    );
    assert!(
        unlabeled_notice.contains("1 new node for `graph 2`."),
        "{unlabeled_notice}"
    );
    assert!(
        preview.contains(
            "Adds nodes to `reˋsearch` (graph `graph`) after revision 1; its 1 existing nodes \
             stay unchanged."
        ),
        "{preview}"
    );
    assert!(preview.contains("### Nodes (1)"), "{preview}");
    assert!(preview.contains("#### 1. summary · inspector"), "{preview}");
    assert!(!preview.contains("Run inspect"), "{preview}");
    assert!(
        legacy_preview.contains("Adds nodes to `graph graph` (graph `graph`)"),
        "{legacy_preview}"
    );
    assert!(legacy_preview.contains("### Nodes (1)"), "{legacy_preview}");
}

#[test]
fn new_graph_notice_and_preview_name_its_label() {
    // Arrange
    let mut state = test_support::graph_proposal_state("proposal", "session");
    let mut proposal = test_support::graph_proposal();
    proposal.target = Some(GraphProposalTarget::new_graph("implementation"));
    let launch = state
        .launch(&state.choice(&proposal).expect("new graph"), &proposal)
        .expect("launch");
    state.version.outcome = GraphProposalVersionOutcome::Generated {
        launch: Some(Box::new(launch)),
        response: GraphProposalResponse {
            outcome: GraphProposalOutcome::Proposal { proposal },
        },
    };

    // Act
    let notice = proposal_chat_notice(&state);
    let preview = proposal_preview(&state);

    // Assert
    assert_eq!(
        notice,
        "Graph proposal v1 ready: 1 node · new graph `implementation`. Reply to approve, revise, \
         or cancel it."
    );
    assert!(
        preview.contains("Starts a new graph labeled `implementation`."),
        "{preview}"
    );
}

#[test]
fn snapshots_list_graphs_unless_the_latest_proposal_concerns_the_only_one() {
    // Arrange
    let graph = crate::presentation::execution_graph::tests::graph_view().graphs[0].clone();
    let entry = |id: &str| GraphChatGraph {
        graph: ExecutionGraph {
            id: id.into(),
            ..graph.clone()
        },
        label: None,
        name: id.into(),
        outputs_reachable: true,
        progress: None,
    };
    let mut snapshot = GraphChatSnapshot {
        error: None,
        graphs: Vec::new(),
        progress: None,
        proposal: test_support::graph_proposal_state("proposal", "session"),
    };
    let alone = snapshot.lists_graphs();
    snapshot.graphs = vec![entry("graph")];
    let pending_new_graph = snapshot.lists_graphs();
    snapshot.proposal.version.approval = Some(GraphProposalApproval {
        graph_id: "graph".into(),
        limits: snapshot.proposal.limits.clone(),
        version: 1,
    });
    let launched_it = snapshot.lists_graphs();
    snapshot.proposal.version.is_cancelled = true;
    let canceled = snapshot.lists_graphs();
    snapshot.proposal.version.is_cancelled = false;
    snapshot.graphs.push(entry("other"));

    // Act
    let several = snapshot.lists_graphs();
    let base = ExecutionGraph {
        id: "graph".into(),
        nodes: vec![test_support::graph_node("inspect", "session")],
        revision: NonZeroU64::MIN,
        session_id: "session".into(),
    };
    let expanded = base
        .expand(vec![test_support::graph_node("summary", "session")])
        .expect("expanded");
    snapshot.proposal = expansion_state(base.clone(), None, expanded);
    snapshot.graphs = vec![entry("graph")];
    snapshot.graphs[0].graph = base;
    let extends_it = snapshot.lists_graphs();

    // Assert
    assert!(!alone);
    assert!(pending_new_graph);
    assert!(!launched_it);
    assert!(canceled);
    assert!(several);
    assert!(!extends_it);
    assert!(snapshot.proposal_concerns("graph"));
    assert!(!snapshot.proposal_concerns("other"));
}

#[test]
fn preview_numbers_children_under_their_parent_and_names_each_parent() {
    // Arrange
    let mut state = test_support::graph_proposal_state("proposal", "session");
    let child = |id: &str, parent: &str| GraphNode {
        parent_id: Some(parent.into()),
        ..test_support::graph_node(id, "session")
    };
    let graph = ExecutionGraph {
        id: "graph".into(),
        nodes: vec![
            child("tests", "build"),
            test_support::graph_node("build", "session"),
            test_support::graph_node("report", "session"),
            child("docs", "build"),
        ],
        revision: NonZeroU64::MIN,
        session_id: "session".into(),
    };
    let base = ExecutionGraph {
        nodes: vec![test_support::graph_node("build", "session")],
        ..graph.clone()
    };
    let expanded = base.expand(vec![child("lint", "build")]).expect("expanded");
    state.version.outcome = resolved_outcome(Some(graph));
    let expansion = expansion_state(base, None, expanded);

    // Act
    let preview = proposal_preview(&state);
    let expansion_preview = proposal_preview(&expansion);

    // Assert
    let headings = preview
        .lines()
        .filter(|line| line.starts_with("#### "))
        .collect::<Vec<_>>();
    assert_eq!(
        headings,
        [
            "#### 1. build · inspector",
            "#### 1.1. tests · inspector",
            "#### 1.2. docs · inspector",
            "#### 2. report · inspector",
        ]
    );
    assert_eq!(preview.matches("- **Parent:** `build`").count(), 2);
    assert!(
        expansion_preview.contains("#### 1. lint · inspector\n\n- **Parent:** `build`\n"),
        "{expansion_preview}"
    );
}

#[test]
fn children_progress_says_whether_children_still_work() {
    // Arrange
    let child = |id: &str| GraphNode {
        parent_id: Some("build".into()),
        ..test_support::graph_node(id, "session")
    };
    let nodes = [
        test_support::graph_node("build", "session"),
        child("tests"),
        child("docs"),
        child("lint"),
    ];
    let state = |node_id: &str, status| GraphNodeProgress {
        blocked: Vec::new(),
        executions: Vec::new(),
        last_error: None,
        node_id: node_id.into(),
        questions: Vec::new(),
        results: Vec::new(),
        status,
    };
    let mut progress = ExecutionGraphProgress {
        graph_id: "graph".into(),
        revision: NonZeroU64::MIN,
        session_id: "session".into(),
        status: ExecutionGraphStatus::Running,
        nodes: vec![
            state("build", GraphNodeStatus::Succeeded),
            state("tests", GraphNodeStatus::Running),
            state("docs", GraphNodeStatus::Queued),
            state("lint", GraphNodeStatus::Succeeded),
        ],
    };

    // Act
    let working = ChildrenProgress::of(&nodes, Some(&progress), "build");
    progress.nodes[1].status = GraphNodeStatus::Succeeded;
    progress.nodes[2].status = GraphNodeStatus::Failed;
    let settled = ChildrenProgress::of(&nodes, Some(&progress), "build");
    progress.nodes[3].status = GraphNodeStatus::Running;
    let failed_while_working = ChildrenProgress::of(&nodes, Some(&progress), "build");
    let unloaded = ChildrenProgress::of(&nodes[..2], None, "build");

    // Assert
    assert_eq!(
        working.map(ChildrenProgress::label).as_deref(),
        Some("2 of 3 children working")
    );
    assert!(working.is_some_and(ChildrenProgress::is_working));
    assert!(!working.is_some_and(ChildrenProgress::has_failed));
    assert_eq!(
        settled.map(ChildrenProgress::label).as_deref(),
        Some("2 of 3 children done · 1 failed")
    );
    assert!(settled.is_some_and(ChildrenProgress::has_failed));
    assert_eq!(
        failed_while_working.map(ChildrenProgress::label).as_deref(),
        Some("1 of 3 children working · 1 failed")
    );
    assert_eq!(
        unloaded.map(ChildrenProgress::label).as_deref(),
        Some("0 of 1 child done")
    );
    assert_eq!(ChildrenProgress::of(&nodes, Some(&progress), "tests"), None);
    // Withdrawn children leave the count, and a parent left with none shows
    // no children line.
    progress.nodes[3].status = GraphNodeStatus::Withdrawn;
    assert_eq!(
        ChildrenProgress::of(&nodes, Some(&progress), "build")
            .map(ChildrenProgress::label)
            .as_deref(),
        Some("1 of 2 children done · 1 failed")
    );
    for state in &mut progress.nodes[1..] {
        state.status = GraphNodeStatus::Withdrawn;
    }
    assert_eq!(ChildrenProgress::of(&nodes, Some(&progress), "build"), None);
    assert_eq!(withdrawn_count(Some(&progress)), 3);
    assert_eq!(withdrawn_count(None), 0);
    assert_eq!(
        withdrawn_approval_notice("re`search", "plan"),
        "`plan` of `reˋsearch` no longer awaits your approval: the work waiting for its output \
         was withdrawn, so chat replies no longer reach it."
    );
}

#[test]
fn output_approval_notice_shows_the_output_and_the_reply_guidance() {
    // Arrange
    let cases = [
        (
            "Plan body\n",
            true,
            "Plan body\n\n`plan` of `research` awaits your approval; reply in chat to accept or \
             revise it.",
        ),
        (
            " ",
            false,
            "`plan` of `research` awaits your approval; reply in chat to accept it.",
        ),
    ];

    // Act / Assert
    for (output, takes_revision, expected) in cases {
        assert_eq!(
            output_approval_notice("research", "plan", output, takes_revision),
            expected
        );
    }
}

/// Returns a proposal outcome that resolved to `graph`, or that the host
/// could not resolve without one.
fn resolved_outcome(graph: Option<ExecutionGraph>) -> GraphProposalVersionOutcome {
    GraphProposalVersionOutcome::Generated {
        launch: graph.map(|graph| {
            Box::new(StartExecutionGraphRequest {
                graph,
                provider_call_limits: BTreeMap::new(),
            })
        }),
        response: GraphProposalResponse {
            outcome: GraphProposalOutcome::Proposal {
                proposal: test_support::graph_proposal(),
            },
        },
    }
}

#[test]
fn proposal_standing_names_each_phase_with_the_sidebar_row() {
    // Arrange
    let mut state = test_support::graph_proposal_state("proposal", "session");
    let graph = crate::presentation::execution_graph::tests::graph_view().graphs[0].clone();
    let cases = [
        (
            GraphProposalVersionOutcome::Generating,
            SessionGraphProposalPhase::Generating,
            "Generating preview...",
        ),
        (
            GraphProposalVersionOutcome::Failed("invalid graph".into()),
            SessionGraphProposalPhase::Failed,
            "Generation failed: invalid graph",
        ),
        (
            GraphProposalVersionOutcome::Generated {
                launch: None,
                response: GraphProposalResponse {
                    outcome: GraphProposalOutcome::Clarification {
                        questions: vec![QuestionItem::new("Which target?")],
                    },
                },
            },
            SessionGraphProposalPhase::NeedsInput,
            "Needs your input",
        ),
        (
            resolved_outcome(None),
            SessionGraphProposalPhase::Unresolved,
            "Unresolved. Reply to revise or cancel it.",
        ),
        (
            resolved_outcome(Some(graph)),
            SessionGraphProposalPhase::AwaitingApproval,
            "Awaiting your approval",
        ),
    ];

    // Act / Assert
    for (outcome, phase, label) in cases {
        state.version.outcome = outcome;
        assert_eq!(proposal_standing(&state), (phase, label.to_string()));
    }
    state.version.approval = Some(GraphProposalApproval {
        graph_id: "graph".into(),
        limits: state.limits.clone(),
        version: 1,
    });
    assert_eq!(
        proposal_standing(&state),
        (
            SessionGraphProposalPhase::Approved,
            "Approved; loading execution status".to_string()
        )
    );
    state.version.is_cancelled = true;
    assert_eq!(
        proposal_standing(&state),
        (
            SessionGraphProposalPhase::Cancelled,
            "Cancelled. No graph was launched.".to_string()
        )
    );
}

#[test]
fn graph_summary_counts_nodes_and_names_outputs_awaiting_approval() {
    // Arrange
    let view = crate::presentation::execution_graph::tests::acceptance_gated_view();
    let graph = view.graphs[0].clone();
    let mut progress = view.progress.expect("progress");
    let mut state = test_support::graph_proposal_state("proposal", "session");
    state.version.outcome = resolved_outcome(Some(graph));
    state.version.approval = Some(GraphProposalApproval {
        graph_id: "graph".into(),
        limits: state.limits.clone(),
        version: 1,
    });

    // Act
    let starting = graph_summary(&state, None, true);
    let blocked = graph_summary(&state, Some(&progress), true);
    progress.status = ExecutionGraphStatus::Paused;
    let paused = graph_summary(&state, Some(&progress), true);
    let needs_resume = graph_summary(&state, Some(&progress), false);
    let mut withdrawn = progress.clone();
    withdrawn.nodes[1].status = GraphNodeStatus::Withdrawn;
    withdrawn.status = ExecutionGraphStatus::Completed;
    let completed = graph_summary(&state, Some(&withdrawn), true);
    state.version.is_cancelled = true;
    let cancelled = graph_summary(&state, Some(&progress), true);

    // Assert: a withdrawn node leaves the total, and an output no reply
    // reaches until a resume awaits no approval.
    assert_eq!((completed.done, completed.total), (1, 1));
    assert_eq!(needs_resume.awaiting_approval, Vec::new());
    assert_eq!(
        starting,
        SessionGraphSummary {
            awaiting_approval: Vec::new(),
            done: 0,
            label: "Approved; loading execution status".into(),
            open_node_pull_requests: 0,
            phase: SessionGraphProposalPhase::Approved,
            status: None,
            total: 2,
            version: 1,
        }
    );
    assert_eq!(
        blocked,
        SessionGraphSummary {
            awaiting_approval: vec![SessionGraphApproval {
                node_id: "first".into(),
                takes_revision: true,
                text: "first awaits your approval; reply in chat to accept or revise it".into(),
            }],
            done: 1,
            label: "Blocked".into(),
            open_node_pull_requests: 0,
            phase: SessionGraphProposalPhase::Approved,
            status: Some(ExecutionGraphStatus::Blocked),
            total: 2,
            version: 1,
        }
    );
    assert_eq!(
        paused.awaiting_approval[0].text,
        "first awaits your approval; reply in chat to accept or revise it and resume the graph"
    );
    assert_eq!(paused.label, "Paused");
    assert_eq!(
        cancelled,
        SessionGraphSummary {
            awaiting_approval: Vec::new(),
            done: 0,
            label: "Cancelled. No graph was launched.".into(),
            open_node_pull_requests: 0,
            phase: SessionGraphProposalPhase::Cancelled,
            status: None,
            total: 0,
            version: 1,
        }
    );
}

#[test]
fn dependency_labels_name_their_source_unless_it_is_drawn_above() {
    // Arrange
    let output = |output_name: &str, accepted: bool| GraphDependency {
        gate: if accepted {
            GraphCompletionGate::ResultAccepted {
                output_name: output_name.into(),
            }
        } else {
            GraphCompletionGate::ResultValidated {
                output_name: output_name.into(),
            }
        },
        node_id: "plan".into(),
    };
    let after = GraphDependency {
        gate: GraphCompletionGate::ExecutionSucceeded,
        node_id: "plan".into(),
    };

    // Act / Assert
    assert_eq!(edge_label(&after, Some("plan")), "after plan");
    assert_eq!(
        edge_label(&output("report", false), Some("plan")),
        "needs report"
    );
    assert_eq!(
        edge_label(&output("report", true), Some("other")),
        "needs report accepted from plan"
    );
    assert_eq!(
        edge_label(&output("report", false), None),
        "needs report from plan"
    );
}

#[test]
fn proposal_graph_labels_name_the_launched_extended_or_proposed_graph() {
    // Arrange
    let base = ExecutionGraph {
        id: "graph".into(),
        nodes: vec![test_support::graph_node("inspect", "session")],
        revision: NonZeroU64::MIN,
        session_id: "session".into(),
    };
    let expanded = base
        .expand(vec![test_support::graph_node("summary", "session")])
        .expect("expanded");
    let mut snapshot = GraphChatSnapshot {
        error: None,
        graphs: vec![GraphChatGraph {
            graph: base.clone(),
            label: Some("research".into()),
            name: "research".into(),
            outputs_reachable: true,
            progress: None,
        }],
        progress: None,
        proposal: expansion_state(base, Some("research"), expanded),
    };
    let extending = snapshot.proposal_graph_label();
    snapshot.proposal.version.approval = Some(GraphProposalApproval {
        graph_id: "graph".into(),
        limits: snapshot.proposal.limits.clone(),
        version: 1,
    });
    let launched = snapshot.proposal_graph_label();
    // A stored version whose target names no shown graph has no label.
    snapshot.proposal.version.approval = None;
    if let GraphProposalVersionOutcome::Generated { response, .. } =
        &mut snapshot.proposal.version.outcome
        && let GraphProposalOutcome::Proposal { proposal } = &mut response.outcome
    {
        proposal.target = Some(GraphProposalTarget::expansion("graph-9", 1));
    }
    let unknown_target = snapshot.proposal_graph_label();
    snapshot.proposal = test_support::graph_proposal_state("proposal", "session");

    // Act
    let generating = snapshot.proposal_graph_label();

    // Assert
    assert_eq!(extending.as_deref(), Some("research"));
    assert_eq!(launched.as_deref(), Some("research"));
    assert_eq!(unknown_target, None);
    assert_eq!(generating, None);
}

#[test]
fn an_orchestrated_chat_reaches_the_orchestrator_until_n_moves_it_to_an_item() {
    // Arrange
    let item = |title: &str| GraphReplyItem {
        target: GraphReplyTarget::Proposal {
            proposal_id: title.into(),
        },
        title: title.into(),
    };
    let confirmation = OrchestratorConfirmation {
        batch_id: "batch".into(),
        position: 0,
        question: "Cancel?".into(),
    };
    let mut cache = GraphChatCache::default();
    let now = Instant::now();
    cache.complete(
        "sess".into(),
        1,
        now,
        Ok(GraphChatRead {
            confirmation: Some(confirmation.clone()),
            is_orchestrated: true,
            replies: vec![item("first"), item("second")],
            snapshot: None,
        }),
    );
    let label = |cache: &GraphChatCache| cache.reply_title("sess").map(|title| title.label());

    // Act
    let to_orchestrator = (label(&cache), cache.reply_binding("sess"));
    let moved_first = cache.choose_next_reply("sess");
    let to_first = label(&cache);
    cache.choose_next_reply("sess");
    let to_second = label(&cache);
    cache.choose_next_reply("sess");
    let back = label(&cache);
    let asked = cache.ask(&"sess".into(), confirmation.clone());
    let asked_again = cache.ask(&"sess".into(), confirmation.clone());

    // Assert
    assert_eq!(
        to_orchestrator,
        (
            Some("Chat (2 waiting)".to_string()),
            GraphReplyBinding::Shown(None)
        )
    );
    assert!(moved_first);
    assert_eq!(to_first.as_deref(), Some("Reply to first (1/2)"));
    assert_eq!(to_second.as_deref(), Some("Reply to second (2/2)"));
    assert_eq!(back.as_deref(), Some("Chat (2 waiting)"));
    assert!(cache.is_orchestrated("sess"));
    assert!(!cache.is_orchestrated("other"));
    assert_eq!(cache.confirmation("sess"), Some(&confirmation));
    assert!(asked);
    assert!(!asked_again);
    assert_eq!(
        cache.take_asked(),
        Some((SessionId::from("sess"), confirmation))
    );
    assert_eq!(cache.take_asked(), None);
}
