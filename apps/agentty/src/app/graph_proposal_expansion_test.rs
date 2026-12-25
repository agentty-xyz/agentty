//! Graph expansion proposals: the graphs a request may extend, generation
//! that chooses one of them or a new graph, an invalid choice that becomes
//! a question, and approval that runs the added nodes in the chosen graph.

use std::num::NonZeroU64;
use std::sync::Arc;
use std::time::Duration;

use ag_contracts::AgentRequestKind;
use ag_protocol::{
    GraphProposalDependency, GraphProposalGate, GraphProposalOutcome, GraphProposalResponse,
    GraphProposalTarget, TurnPrompt,
};
use ag_session::test_support::{graph_proposal, graph_proposal_state};
use ag_session::{
    ExecutionGraph, ExecutionGraphStatus, GenerateGraphProposalRequest, GraphControlRequest,
    GraphExecutionRef, GraphNodeStatus, GraphProposalState, GraphProposalVersionOutcome,
    StartExecutionGraphRequest, WithdrawGraphNodeRequest,
};
use ag_worker::test_support::{AppServerTurnResponse, MockAppServerClient};
use ag_worker::{GraphAdmission, GraphEnvLocation, RunState};

use crate::app::App;
use crate::app::execution_graph::tests::seed_session;
use crate::app::orchestrator_brief::OrchestratorBriefSource as _;
use crate::test_support::{new_test_app, new_test_app_with_clients, test_app_clients};

#[path = "graph_proposal_orchestrator_test.rs"]
mod orchestrator;

#[path = "graph_proposal_project_test.rs"]
mod project;

#[tokio::test]
async fn expansion_proposals_append_nodes_to_a_completed_graph_and_run_them() {
    // Arrange
    let clients = test_app_clients().with_app_server_client_override(Arc::new(provider()));
    let (mut app, _directory) = new_test_app_with_clients(clients).await;
    seed_session(&mut app.sessions, app.services.db()).await;
    let service = app.session_service();
    let base_input = graph_proposal_state("base", "sess").input;
    app.drive_session_request(service.generate_graph_proposal(base_input))
        .await
        .expect("generate base");
    let base = proposal(&app, "base").await;
    app.drive_session_request(service.approve_graph_proposal("base", 1))
        .await
        .expect("approve base");
    let graph_id = "proposal:base:1";
    wait_for_status(&app, graph_id, ExecutionGraphStatus::Completed).await;
    let completed = progress(&app, graph_id).await;

    // Act: the request names no target; generation chooses the graph.
    let input = GenerateGraphProposalRequest::from_text(
        "expand".into(),
        "sess".into(),
        "Summarize the findings".into(),
    );
    app.drive_session_request(service.generate_graph_proposal(input))
        .await
        .expect("generate expansion");
    let expansion = proposal(&app, "expand").await;
    app.drive_session_request(service.approve_graph_proposal("expand", 1))
        .await
        .expect("approve expansion");
    wait_for_node(&app, graph_id, "summary", GraphNodeStatus::Succeeded).await;
    wait_for_status(&app, graph_id, ExecutionGraphStatus::Completed).await;

    // Assert
    let candidate = expansion.expanded_candidate().expect("expansion target");
    assert_eq!(
        (candidate.graph.id.as_str(), candidate.graph.revision),
        (graph_id, NonZeroU64::MIN)
    );
    assert_eq!(candidate.status, ExecutionGraphStatus::Completed);
    assert_eq!(candidate.label.as_deref(), Some("research"));
    let launch = launch(&expansion);
    assert!(launch.provider_call_limits.is_empty());
    assert_eq!(launch.graph.revision.get(), 2);
    let stored = app
        .services
        .db()
        .graphs()
        .load_graph(graph_id, None)
        .await
        .expect("load")
        .expect("expanded graph");
    assert_eq!(stored, launch.graph);
    // Nothing that ran changes: the first node keeps its execution.
    assert_eq!(progress(&app, graph_id).await.nodes[0], completed.nodes[0]);
    assert_relaunch_matches_the_expanded_revision(&app, &base, &stored).await;
    assert_paused_graph_resumes_for_added_nodes(&mut app, &stored).await;
    app.services.stop_graph_drivers(None);
    app.services.wait_for_cleanup_tasks(None).await;
}

#[tokio::test]
async fn expansion_previews_mark_withdrawn_nodes_and_fail_when_they_use_one() {
    // Arrange: the base graph's `gated` is withdrawn while `kept` still
    // waits, so the graph keeps running.
    let clients =
        test_app_clients().with_app_server_client_override(Arc::new(withdrawal_provider()));
    let (mut app, _directory) = new_test_app_with_clients(clients).await;
    seed_session(&mut app.sessions, app.services.db()).await;
    let service = app.session_service();
    app.drive_session_request(
        service.generate_graph_proposal(graph_proposal_state("base", "sess").input),
    )
    .await
    .expect("generate base");
    proposal(&app, "base").await;
    app.drive_session_request(service.approve_graph_proposal("base", 1))
        .await
        .expect("approve base");
    let graph_id = "proposal:base:1";
    wait_for_node(&app, graph_id, "inspect", GraphNodeStatus::Succeeded).await;
    app.drive_session_request(
        service.withdraw_execution_graph_node(WithdrawGraphNodeRequest {
            action_id: "withdraw-gated".into(),
            actor: "user".into(),
            graph: GraphControlRequest {
                graph_id: graph_id.into(),
                revision: NonZeroU64::MIN,
            },
            node_id: "gated".into(),
        }),
    )
    .await
    .expect("withdraw gated");

    // Act: the provider answers with a node that waits for `gated`.
    let input = GenerateGraphProposalRequest::from_text(
        "replace".into(),
        "sess".into(),
        "Replace the gated step".into(),
    );
    app.drive_session_request(service.generate_graph_proposal(input))
        .await
        .expect("generate replacement");
    let replacement = proposal(&app, "replace").await;

    // Assert: the preview fails before anyone can approve it.
    assert!(matches!(
        &replacement.version.outcome,
        GraphProposalVersionOutcome::Failed(error)
            if error.contains("depends on withdrawn node `gated`")
    ));
    app.services.stop_graph_drivers(None);
    app.services.wait_for_cleanup_tasks(None).await;
}

/// Answers the base generation with `inspect` and two nodes that wait for
/// acceptance of its output, and the expansion, which must see `gated`
/// marked withdrawn, with a node that still waits for `gated`.
fn withdrawal_provider() -> MockAppServerClient {
    let mut provider = MockAppServerClient::new();
    provider.expect_run_isolated_turn().returning(|request, _| {
        let answer = match request.request_kind {
            AgentRequestKind::GraphProposal => {
                let mut proposal = graph_proposal();
                proposal.nodes[0].agent_id = "planner".into();
                let waiting = |id: &str, on: &str, gate| {
                    let mut node = proposal.nodes[0].clone();
                    node.id = id.into();
                    node.dependencies.push(GraphProposalDependency {
                        gate,
                        node_id: on.into(),
                    });

                    node
                };
                let accepted = || GraphProposalGate::ResultAccepted {
                    output_name: "report".into(),
                };
                if request
                    .prompt
                    .contains("each a possible expansion target (JSON data): []")
                {
                    let (gated, kept) = (
                        waiting("gated", "inspect", accepted()),
                        waiting("kept", "inspect", accepted()),
                    );
                    proposal.nodes.extend([gated, kept]);
                } else {
                    assert!(request.prompt.contains(r#""withdrawn":true"#));
                    proposal.nodes = vec![waiting(
                        "replacement",
                        "gated",
                        GraphProposalGate::ExecutionSucceeded {},
                    )];
                    proposal.target = Some(GraphProposalTarget::expansion("graph-1", 1));
                }
                let outcome = GraphProposalOutcome::Proposal { proposal };

                serde_json::json!(GraphProposalResponse { outcome }).to_string()
            }
            _ => r#"{"answer":"Graph node finished"}"#.into(),
        };

        Box::pin(async move {
            Ok(AppServerTurnResponse {
                assistant_message: answer,
                context_reset: false,
                pid: None,
                provider_conversation_id: None,
                usage: ag_contracts::TurnUsage::default(),
            })
        })
    });
    provider
        .expect_shutdown_session()
        .returning(|_| Box::pin(async {}));

    provider
}

/// Approving nodes for a graph whose driver stopped resumes it, so the added
/// node runs from the credit the graph has left.
async fn assert_paused_graph_resumes_for_added_nodes(app: &mut App, graph: &ExecutionGraph) {
    app.services.stop_graph_drivers(None);
    assert!(!app.services.has_live_graph_driver(&graph.id));
    let service = app.session_service();
    let input = GenerateGraphProposalRequest {
        id: "expand-paused".into(),
        request: TurnPrompt::from_text("Recap the findings".into()),
        session_id: "sess".into(),
    };
    app.drive_session_request(service.generate_graph_proposal(input))
        .await
        .expect("generate paused expansion");
    let generated = proposal(app, "expand-paused").await;
    assert_eq!(launch(&generated).graph.revision.get(), 3);
    app.drive_session_request(service.approve_graph_proposal("expand-paused", 1))
        .await
        .expect("approve paused expansion");
    // Only a resumed driver runs the added node.
    wait_for_node(app, &graph.id, "recap", GraphNodeStatus::Succeeded).await;
}

#[tokio::test]
async fn an_invalid_target_choice_becomes_a_question_instead_of_a_guess() {
    // Arrange
    let clients = test_app_clients().with_app_server_client_override(Arc::new(provider()));
    let (mut app, _directory) = new_test_app_with_clients(clients).await;
    seed_session(&mut app.sessions, app.services.db()).await;
    let service = app.session_service();
    app.drive_session_request(
        service.generate_graph_proposal(graph_proposal_state("base", "sess").input),
    )
    .await
    .expect("generate base");
    proposal(&app, "base").await;
    app.drive_session_request(service.approve_graph_proposal("base", 1))
        .await
        .expect("approve base");
    wait_for_status(&app, "proposal:base:1", ExecutionGraphStatus::Completed).await;

    // Act: generation names a graph it was not shown, then a revision it
    // was not shown.
    let mut generated = Vec::new();
    for (id, text) in [
        ("unknown", "Extend the unknown graph"),
        ("stale", "Extend the stale revision"),
    ] {
        let input = GenerateGraphProposalRequest::from_text(id.into(), "sess".into(), text.into());
        app.drive_session_request(service.generate_graph_proposal(input))
            .await
            .expect("generate");
        generated.push(proposal(&app, id).await);
    }

    // Assert
    for state in generated {
        let question = state.target_question();
        assert_eq!(
            state.version.outcome,
            GraphProposalVersionOutcome::Generated {
                launch: None,
                response: GraphProposalResponse {
                    outcome: GraphProposalOutcome::Clarification {
                        questions: vec![question.clone()],
                    },
                },
            }
        );
        assert_eq!(question.options, ["Start a new graph", "Add to research"]);
    }
    app.services.stop_graph_drivers(None);
    app.services.wait_for_cleanup_tasks(None).await;
}

#[tokio::test]
async fn approving_the_first_proposal_gives_the_sessions_chat_turns_a_brief_of_its_graphs() {
    // Arrange
    let clients = test_app_clients().with_app_server_client_override(Arc::new(provider()));
    let (mut app, directory, pool) =
        crate::test_support::new_test_app_with_clients_and_pool(clients).await;
    seed_session(&mut app.sessions, app.services.db()).await;
    let service = app.session_service();
    let session = crate::domain::session::SessionId::from("sess");
    let before = app
        .services
        .orchestrator_turn(&session, directory.path())
        .await;
    app.drive_session_request(
        service.generate_graph_proposal(graph_proposal_state("base", "sess").input),
    )
    .await
    .expect("generate base");
    proposal(&app, "base").await;
    app.drive_session_request(service.approve_graph_proposal("base", 1))
        .await
        .expect("approve base");
    wait_for_status(&app, "proposal:base:1", ExecutionGraphStatus::Completed).await;
    let pending = GenerateGraphProposalRequest::from_text(
        "pending".into(),
        "sess".into(),
        "Summarize the findings".into(),
    );
    app.drive_session_request(service.generate_graph_proposal(pending))
        .await
        .expect("generate pending");
    proposal(&app, "pending").await;

    // Act
    let turn = app
        .services
        .orchestrator_turn(&session, directory.path())
        .await
        .expect("orchestrated session");
    let header = inspector_call_pool_use(&app).await;
    sqlx::query("DROP TABLE session_document_entry")
        .execute(&pool)
        .await
        .expect("drop notes");
    let without_notes = app
        .services
        .orchestrator_turn(&session, directory.path())
        .await;
    let unreadable = brief_with_unreadable_graphs(&mut app, directory.path()).await;

    // Assert
    assert!(before.is_none());
    let brief = &turn.brief;
    assert_eq!(brief.graphs.len(), 1);
    let graph = &brief.graphs[0];
    assert_eq!(
        (
            graph.handle.as_str(),
            graph.name.as_str(),
            graph.status.as_str()
        ),
        ("graph-1", "research", "completed")
    );
    assert!(graph.nodes.iter().all(|node| node.status == "succeeded"));
    assert_eq!(
        turn.scope
            .graph("graph-1")
            .map(|graph| graph.graph_id.as_str()),
        Some("proposal:base:1")
    );
    assert_eq!(brief.limits.calls_allotted_by_chat.limit, 200);
    assert_eq!(brief.limits.worktrees.limit, 10);
    assert_eq!(
        brief
            .waiting
            .iter()
            .map(|item| item.kind)
            .collect::<Vec<_>>(),
        [ag_protocol::OrchestratorBriefWaitingKind::Proposal]
    );
    assert_eq!(header, "Calls 0/200");
    assert!(without_notes.is_none());
    assert!(unreadable.is_none());
    app.services.stop_graph_drivers(None);
    app.services.wait_for_cleanup_tasks(None).await;
}

/// The graphs a new graph request of `sess` may extend, with how many more
/// exist.
async fn candidates(app: &App) -> (Vec<ag_session::GraphProposalCandidate>, usize) {
    app.services
        .proposal_candidates("sess")
        .await
        .expect("candidates")
}

/// The call pool use the inspector header of `sess` shows.
async fn inspector_call_pool_use(app: &App) -> String {
    let mut view = crate::presentation::execution_graph::GraphView::new(
        crate::presentation::app_mode::ConfirmationViewMode {
            session_id: "sess".into(),
            scroll_offset: None,
        },
    );
    app.load_graph_view(&mut view).await.expect("inspector");

    view.orchestrator_header()
}

/// The brief of `sess` once its graphs can no longer be read.
async fn brief_with_unreadable_graphs(
    app: &mut App,
    folder: &std::path::Path,
) -> Option<crate::app::orchestrator_brief::OrchestratorTurn> {
    let mut offline = ag_store::MockGraphRepository::new();
    offline.expect_list_graphs().returning(|_| {
        Err(ag_store::DbError::InvalidData {
            entity: "graph",
            reason: "offline".into(),
        })
    });
    app.services.set_graph_repository(Arc::new(offline));

    app.services.orchestrator_turn(&"sess".into(), folder).await
}

#[tokio::test]
async fn proposal_candidates_are_the_launched_graphs_that_are_not_canceled() {
    // Arrange
    let (mut app, _directory) = new_test_app().await;
    seed_session(&mut app.sessions, app.services.db()).await;
    let graph = single_node_graph();
    let graph_named = |id: &str| ExecutionGraph {
        id: id.into(),
        ..single_node_graph()
    };
    let (doomed, unlaunched) = (graph_named("doomed"), graph_named("unlaunched"));
    for graph in [&graph, &doomed, &unlaunched] {
        app.services
            .db()
            .graphs()
            .save_graph(graph, None)
            .await
            .expect("graph");
    }

    // Act
    let no_proposal = app.services.proposal_candidates("sess").await;
    app.services
        .set_graph_proposal_repository(Arc::new(approved_proposals(&["missing"], &[])));
    let missing = app.services.proposal_candidates("sess").await;
    let mut cancelled = graph_proposal_state("expand", "sess");
    cancelled.version.is_cancelled = true;
    app.services
        .set_graph_proposal_repository(Arc::new(approved_proposals(
            &[&graph.id, &doomed.id],
            &[cancelled],
        )));
    let paused = app.services.proposal_candidates("sess").await;
    complete(&app, &graph).await;
    app.services
        .db()
        .graphs()
        .cancel(&GraphControlRequest {
            graph_id: doomed.id.clone(),
            revision: doomed.revision,
        })
        .await
        .expect("cancel");
    let settled = app.services.proposal_candidates("sess").await;

    // Assert
    assert_eq!(no_proposal, Ok((Vec::new(), 0)));
    assert_eq!(missing, Ok((Vec::new(), 0)));
    let statuses = |(candidates, omitted): (Vec<ag_session::GraphProposalCandidate>, usize)| {
        assert_eq!(omitted, 0);

        candidates
            .into_iter()
            .map(|candidate| (candidate.graph.id, candidate.ordinal, candidate.status))
            .collect::<Vec<_>>()
    };
    assert_eq!(
        paused.map(statuses),
        Ok(vec![
            (graph.id.clone(), Some(1), ExecutionGraphStatus::Paused),
            (doomed.id.clone(), Some(2), ExecutionGraphStatus::Paused),
        ])
    );
    assert_eq!(
        settled.map(statuses),
        Ok(vec![(
            graph.id.clone(),
            Some(1),
            ExecutionGraphStatus::Completed
        )])
    );
}

#[tokio::test]
async fn generation_sees_at_most_eight_graphs_that_can_run_first_and_never_pre_ledger_ones() {
    // Arrange: ten launched graphs, the first two completed, and one graph
    // whose nodes share a budget but that recorded no limits.
    let (mut app, _directory) = new_test_app().await;
    seed_session(&mut app.sessions, app.services.db()).await;
    let ids = (1..=10)
        .map(|index| format!("g{index:02}"))
        .collect::<Vec<_>>();
    for id in &ids {
        let graph = ExecutionGraph {
            id: id.clone(),
            ..single_node_graph()
        };
        app.services
            .db()
            .graphs()
            .save_graph(&graph, None)
            .await
            .expect("graph");
        if id == "g01" || id == "g02" {
            complete(&app, &graph).await;
        }
    }
    let mut pre_ledger = ExecutionGraph {
        id: "pre-ledger".into(),
        ..single_node_graph()
    };
    pre_ledger.nodes[0].execution.shared_budget_id = Some("calls".into());
    app.services
        .db()
        .graphs()
        .save_graph(&pre_ledger, None)
        .await
        .expect("pre-ledger graph");
    let launched = ids
        .iter()
        .map(String::as_str)
        .chain(["pre-ledger"])
        .collect::<Vec<_>>();
    app.services
        .set_graph_proposal_repository(Arc::new(approved_proposals(&launched, &[])));

    // Act
    let (shown, omitted) = candidates(&app).await;

    // Assert: the eight running graphs fill the list, in creation order;
    // both completed graphs and the pre-ledger one are left out.
    assert_eq!(
        shown
            .iter()
            .map(|candidate| candidate.graph.id.as_str())
            .collect::<Vec<_>>(),
        &ids[2..]
    );
    assert_eq!(
        shown
            .iter()
            .map(|candidate| candidate.ordinal)
            .collect::<Vec<_>>(),
        (3..=10).map(Some).collect::<Vec<_>>()
    );
    assert_eq!(omitted, 2);
    // With seven running graphs there is room for one completed graph, and
    // the newer one is shown.
    let nine = ids[..9].iter().map(String::as_str).collect::<Vec<_>>();
    app.services
        .set_graph_proposal_repository(Arc::new(approved_proposals(&nine, &[])));
    let (shown, omitted) = candidates(&app).await;
    assert_eq!(
        shown.first().map(|candidate| candidate.graph.id.as_str()),
        Some("g02")
    );
    assert_eq!(shown.len(), 8);
    assert_eq!(omitted, 1);
    // With ten graphs that can still run, the newest eight are shown.
    for id in ["g11", "g12"] {
        app.services
            .db()
            .graphs()
            .save_graph(
                &ExecutionGraph {
                    id: id.into(),
                    ..single_node_graph()
                },
                None,
            )
            .await
            .expect("graph");
    }
    let twelve = ids
        .iter()
        .map(String::as_str)
        .chain(["g11", "g12"])
        .collect::<Vec<_>>();
    app.services
        .set_graph_proposal_repository(Arc::new(approved_proposals(&twelve, &[])));
    let (shown, omitted) = candidates(&app).await;
    assert_eq!(
        shown
            .iter()
            .map(|candidate| candidate.graph.id.as_str())
            .collect::<Vec<_>>(),
        ["g05", "g06", "g07", "g08", "g09", "g10", "g11", "g12"]
    );
    assert_eq!(omitted, 4);
}

#[tokio::test]
async fn a_failed_spending_record_read_fails_the_candidate_capture() {
    // Arrange
    let (mut app, _directory) = new_test_app().await;
    let mut repository = ag_store::MockGraphRepository::new();
    repository
        .expect_graph_labels()
        .returning(|_| Ok(std::collections::BTreeMap::new()));
    repository
        .expect_list_graphs()
        .returning(|_| Ok(vec![single_node_graph()]));
    repository.expect_progress().returning(|_| Ok(None));
    repository.expect_budget_limits().returning(|_| {
        Err(ag_store::DbError::InvalidData {
            entity: "budget",
            reason: "offline".into(),
        })
    });
    app.services.set_graph_repository(Arc::new(repository));
    app.services
        .set_graph_proposal_repository(Arc::new(approved_proposals(&["single"], &[])));

    // Act
    let candidates = app.services.proposal_candidates("sess").await;

    // Assert
    assert!(
        matches!(&candidates, Err(error) if error.to_string().contains("offline")),
        "{candidates:?}"
    );
}

#[tokio::test]
async fn graphs_keep_one_name_everywhere_after_an_earlier_graph_is_canceled() {
    // Arrange: proposals launched `a`, `b`, and `c`, then `a` was canceled;
    // a focused review ran between `a` and `b`.
    let (mut app, _directory) = new_test_app().await;
    seed_session(&mut app.sessions, app.services.db()).await;
    let graph_named = |id: &str| ExecutionGraph {
        id: id.into(),
        ..single_node_graph()
    };
    let mut review = graph_named("review");
    review.nodes[0].execution.response_profile = ag_protocol::ProtocolRequestProfile::FocusedReview;
    review.nodes[0].execution.workspace_access = ag_session::GraphWorkspaceAccess::BackgroundRead;
    review.nodes[0].execution.context = ag_session::GraphContext::Fresh;
    review.nodes[0].outputs[0].schema = ag_protocol::ProtocolRequestProfile::FocusedReview;
    for graph in [graph_named("a"), review, graph_named("b"), graph_named("c")] {
        app.services
            .db()
            .graphs()
            .save_graph(&graph, None)
            .await
            .expect("graph");
    }
    app.services
        .db()
        .graphs()
        .cancel(&GraphControlRequest {
            graph_id: "a".into(),
            revision: NonZeroU64::MIN,
        })
        .await
        .expect("cancel");
    let mut proposals = approved_proposals(&["a", "b", "c"], &[]);
    proposals.expect_latest().returning(|_| Ok(None));
    app.services
        .set_graph_proposal_repository(Arc::new(proposals));

    // Act: what the sidebar, composer, and inspector name, and what
    // generation is shown.
    let graphs = app
        .services
        .db()
        .graphs()
        .list_graphs("sess")
        .await
        .expect("graphs");
    let names = app
        .services
        .graph_names("sess", &graphs)
        .await
        .expect("names");
    let inspected = app
        .load_graph_snapshot(
            "sess",
            crate::app::graph_view::GraphSelection {
                follows_proposal: false,
                graph_id: Some("b"),
                node: crate::app::graph_view::GraphNodeChoice::Index(0),
            },
        )
        .await
        .expect("snapshot");
    let (candidates, _) = app
        .services
        .proposal_candidates("sess")
        .await
        .expect("candidates");
    let mut state = graph_proposal_state("next", "sess");
    state.candidates = candidates;
    let mut proposal = graph_proposal();
    proposal.target = Some(GraphProposalTarget::expansion("graph-2", 1));

    // Assert: `b` is graph 2 wherever it is shown, and the option and handle
    // naming graph 2 extend `b`.
    assert_eq!(
        ["a", "review", "b", "c"].map(|id| names.name(id)),
        ["graph 1", "focused review", "graph 2", "graph 3"]
    );
    assert_eq!(names.title("b", "only"), "graph 2 › only");
    assert_eq!(inspected.names.name("b"), "graph 2");
    assert_eq!(
        state.target_question().options,
        ["Start a new graph", "Add to graph 2", "Add to graph 3"]
    );
    assert!(matches!(
        state.choice(&proposal),
        Ok(ag_session::GraphProposalChoice::Expansion(candidate)) if candidate.graph.id == "b"
    ));
    assert_eq!(app.services.graph_name("sess", "c").await, "graph 3");
}

/// Lists one proposal approved as each of `graph_ids`, followed by `later`
/// proposals.
fn approved_proposals(
    graph_ids: &[&str],
    later: &[GraphProposalState],
) -> ag_store::MockGraphProposalRepository {
    let approved = graph_ids.iter().map(|graph_id| {
        let mut approved = graph_proposal_state(graph_id, "sess");
        approved.version.approval = Some(ag_session::GraphProposalApproval {
            graph_id: (*graph_id).into(),
            limits: approved.limits.clone(),
            version: 1,
        });

        approved
    });
    let listed: Vec<_> = approved.chain(later.iter().cloned()).collect();
    let mut proposals = ag_store::MockGraphProposalRepository::new();
    proposals
        .expect_list()
        .returning(move |_| Ok(listed.clone()));

    proposals
}

/// Relaunching after a restart uses the expanded current revision under the
/// limits the original approval fixed; a different revision or limits do
/// not match that approval.
async fn assert_relaunch_matches_the_expanded_revision(
    app: &App,
    base: &GraphProposalState,
    expanded: &ExecutionGraph,
) {
    let approved = launch(base);
    let relaunch = StartExecutionGraphRequest {
        graph: expanded.clone(),
        provider_call_limits: approved.provider_call_limits.clone(),
    };
    let mut other_limits = relaunch.clone();
    other_limits.provider_call_limits.clear();
    let mut unknown_revision = relaunch.clone();
    unknown_revision.graph.nodes[0].objective = "Changed".into();
    let mut earlier = approved.clone();
    earlier.graph.nodes[0].objective = "Changed".into();

    assert!(app.validate_proposal_launch(&approved).await.is_ok());
    assert!(app.validate_proposal_launch(&relaunch).await.is_ok());
    for rejected in [other_limits, unknown_revision, earlier] {
        assert!(app.validate_proposal_launch(&rejected).await.is_err());
    }
}

/// Answers generation, titles, and node turns. Without a supplied graph,
/// generation proposes a new `research` graph of one node. With one, it
/// extends `graph-1` by `summary`, or by `recap` once `summary` exists,
/// except for requests about an unknown graph or a stale revision, which
/// name a graph or revision generation was not shown.
fn provider() -> MockAppServerClient {
    let mut provider = MockAppServerClient::new();
    provider.expect_run_isolated_turn().returning(|request, _| {
        let answer = match request.request_kind {
            AgentRequestKind::GraphProposal => proposal_answer(&request.prompt),
            _ => r#"{"answer":"Graph node finished"}"#.into(),
        };

        Box::pin(async move {
            Ok(AppServerTurnResponse {
                assistant_message: answer,
                context_reset: false,
                pid: None,
                provider_conversation_id: None,
                usage: ag_contracts::TurnUsage::default(),
            })
        })
    });
    provider
        .expect_shutdown_session()
        .returning(|_| Box::pin(async {}));

    provider
}

/// The generation answer [`provider`] gives for `prompt`.
pub(super) fn proposal_answer(prompt: &TurnPrompt) -> String {
    let mut proposal = graph_proposal();
    proposal.nodes[0].agent_id = "planner".into();
    if prompt.contains("each a possible expansion target (JSON data): []") {
        proposal.target = Some(GraphProposalTarget::new_graph("research"));
    } else {
        assert!(prompt.contains(r#""graph_id":"graph-1""#));
        assert!(prompt.contains(r#""label":"research""#));
        let mut node = proposal.nodes[0].clone();
        let is_recap = prompt.contains(r#""id":"summary""#);
        node.id = if is_recap { "recap" } else { "summary" }.into();
        node.dependencies.push(GraphProposalDependency {
            gate: GraphProposalGate::ExecutionSucceeded {},
            node_id: "inspect".into(),
        });
        proposal.nodes = vec![node];
        let (graph_id, revision) = if prompt.contains("unknown graph") {
            ("graph-9", 1)
        } else if prompt.contains("stale revision") {
            ("graph-1", 7)
        } else if is_recap {
            ("graph-1", 2)
        } else {
            ("graph-1", 1)
        };
        proposal.target = Some(GraphProposalTarget::expansion(graph_id, revision));
    }
    let outcome = GraphProposalOutcome::Proposal { proposal };

    serde_json::json!(GraphProposalResponse { outcome }).to_string()
}

/// Waits for proposal `id` to finish generating and returns it.
async fn proposal(app: &App, id: &str) -> GraphProposalState {
    let proposals = app.services.db().graph_proposals();
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let state = proposals
                .get(id, None)
                .await
                .expect("query")
                .expect("proposal");
            if !matches!(
                state.version.outcome,
                GraphProposalVersionOutcome::Generating
            ) {
                return state;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("generation deadline")
}

/// Reads the persisted progress of `graph_id`.
async fn progress(app: &App, graph_id: &str) -> ag_session::ExecutionGraphProgress {
    app.services
        .db()
        .graphs()
        .progress(graph_id)
        .await
        .expect("progress")
        .expect("graph")
}

/// Waits for `node_id` of `graph_id` to reach `status`.
pub(super) async fn wait_for_node(
    app: &App,
    graph_id: &str,
    node_id: &str,
    status: GraphNodeStatus,
) {
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let reached = progress(app, graph_id)
                .await
                .nodes
                .iter()
                .any(|node| node.node_id == node_id && node.status == status);
            if reached {
                return;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("node deadline");
}

/// Waits for the persisted status of `graph_id` to be `status`.
async fn wait_for_status(app: &App, graph_id: &str, status: ExecutionGraphStatus) {
    tokio::time::timeout(Duration::from_secs(5), async {
        while progress(app, graph_id).await.status != status {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("status deadline");
}

fn launch(state: &GraphProposalState) -> StartExecutionGraphRequest {
    let launch = match &state.version.outcome {
        GraphProposalVersionOutcome::Generated {
            launch: Some(launch),
            ..
        } => Some(launch.as_ref().clone()),
        _ => None,
    };

    launch.expect("expected a resolved proposal")
}

fn single_node_graph() -> ExecutionGraph {
    ExecutionGraph {
        id: "single".into(),
        nodes: vec![ag_session::test_support::graph_node("only", "sess")],
        revision: NonZeroU64::MIN,
        session_id: "sess".into(),
    }
}

/// Runs the single node of `graph` to a settled, question-free response.
async fn complete(app: &App, graph: &ExecutionGraph) {
    let db = app.services.db();
    let admission = db
        .graph_dispatch()
        .claim(
            &graph.id,
            graph.revision,
            "only",
            &uuid::Uuid::new_v4().to_string(),
            &GraphEnvLocation::Folder("workspace".into()),
        )
        .await
        .expect("claim");
    let dispatch = match admission {
        GraphAdmission::Claimed(dispatch) => Some(*dispatch),
        _ => None,
    }
    .expect("expected a claim");
    let run_id = match &dispatch.record.execution {
        GraphExecutionRef::UtilityRun { run_id } => Some(run_id.as_str()),
        GraphExecutionRef::TaskAttempt { .. } => None,
    }
    .expect("expected a utility run");
    db.runs()
        .transition(run_id, RunState::Completed, None)
        .await
        .expect("complete run");
    db.graph_dispatch()
        .finish(&dispatch, r#"{"answer":"done"}"#)
        .await
        .expect("finish");
    let status = app
        .services
        .execution_graph_progress(&graph.id)
        .await
        .expect("progress")
        .expect("graph")
        .status;
    assert_eq!(status, ExecutionGraphStatus::Completed);
}
