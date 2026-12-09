//! Session API graph action tests: the actions a graph read offers, which
//! match the terminal inspector's with the same node and output selected,
//! and each action's admission and refusals.

use std::sync::Arc;

use ag_protocol::ProtocolRequestProfile;
use ag_session::{
    ExecutionGraph, ExecutionGraphProgress, ExecutionGraphStatus, ExtendGraphBudgetRequest,
    GraphBlockedReason, GraphCompletionGate, GraphDependency, GraphNodeContinuation,
    GraphNodeStatus, GraphWorkspaceAccess, SessionError, SessionGraph, SessionGraphAction,
    SessionGraphActionKind, SessionGraphActionRequest, SessionId,
};
use ag_store::MockGraphRepository;

use super::{gated_graph, graph_repository, request_graphs, serve_proposal};
use crate::app::App;
use crate::app::graph_node_reply::tests::with_graph_defaults;
use crate::app::orchestrator::tests::orchestrated_app;
use crate::presentation::app_mode::ConfirmationViewMode;
use crate::presentation::execution_graph::GraphView;
use crate::test_support::new_test_app;

/// The terminal inspector's view of `sess` with the node at `index` selected.
async fn inspected(app: &mut App, index: usize) -> GraphView {
    let mut view = GraphView::new(ConfirmationViewMode {
        session_id: "sess".into(),
        scroll_offset: None,
    });
    view.is_proposal_selected = false;
    view.selected_node = index;
    view.selects_first_node = false;
    app.load_graph_view(&mut view)
        .await
        .expect("view should load");

    view
}

/// Sends `action` on `graph_id` of `sess`, bound to `snapshot`, through the
/// session API.
async fn act(
    app: &mut App,
    graph_id: &str,
    action: SessionGraphAction,
    snapshot: &str,
) -> Result<(), SessionError> {
    let service = app.session_service();
    let request = SessionGraphActionRequest {
        action,
        graph_id: graph_id.to_string(),
        session_id: SessionId::from("sess"),
        snapshot: snapshot.to_string(),
    };

    app.drive_session_request(async move { service.act_on_session_graph(request).await })
        .await
}

/// The selected graph of a read of `graph` with `node_id` selected.
async fn read_graph(app: &mut App, node_id: &str) -> SessionGraph {
    request_graphs(app, Some("graph"), Some(node_id))
        .await
        .expect("graphs should load")
        .graph
        .expect("selected graph")
}

/// Serves `graph` with `progress` and no proposal, expecting of the
/// repository what `expect` adds; any other mutation fails the test.
fn serve(
    app: &mut App,
    graph: ExecutionGraph,
    progress: ExecutionGraphProgress,
    expect: impl FnOnce(&mut MockGraphRepository),
) {
    serve_proposal(app, None);
    let mut repository = graph_repository(vec![graph], move |_| Some(progress.clone()));
    expect(&mut repository);
    app.services
        .set_graph_repository(Arc::new(with_graph_defaults(repository)));
}

/// [`gated_graph`] changed as `variant` names: `first` failed, `second`
/// waits for the spent `calls` budget, a pending `third` node also waits
/// for the spent `other` budget, the graph was cancelled, or it is a
/// focused review.
fn graph_variant(variant: &str) -> (ExecutionGraph, ExecutionGraphProgress) {
    let (mut graph, mut progress) = gated_graph();
    match variant {
        "failed" => progress.nodes[0].status = GraphNodeStatus::Failed,
        "uncommitted" => progress.nodes[0].status = GraphNodeStatus::Uncommitted,
        "budget" => progress.nodes[1]
            .blocked
            .push(GraphBlockedReason::BudgetExhausted("calls".into())),
        "budgets" => {
            progress.nodes[1]
                .blocked
                .push(GraphBlockedReason::BudgetExhausted("calls".into()));
            let mut third = graph.nodes[1].clone();
            third.id = "third".into();
            graph.nodes.push(third);
            let mut third_progress = progress.nodes[1].clone();
            third_progress.node_id = "third".into();
            third_progress.blocked = vec![GraphBlockedReason::BudgetExhausted("other".into())];
            progress.nodes.push(third_progress);
        }
        "chain" => {
            // A pending `third` waits for `second` to succeed, so
            // withdrawing `second` takes it too.
            let gate = GraphCompletionGate::ExecutionSucceeded;
            let mut third = graph.nodes[1].clone();
            third.id = "third".into();
            third.dependencies = vec![GraphDependency {
                gate: gate.clone(),
                node_id: "second".into(),
            }];
            graph.nodes.push(third);
            let mut third_progress = progress.nodes[1].clone();
            third_progress.node_id = "third".into();
            third_progress.blocked = vec![GraphBlockedReason::Dependency {
                gate,
                node_id: "second".into(),
            }];
            progress.nodes.push(third_progress);
        }
        "cancelled" => progress.status = ExecutionGraphStatus::Cancelled,
        "focused-review" => {
            graph.nodes[0].execution.response_profile = ProtocolRequestProfile::FocusedReview;
            graph.nodes[0].execution.workspace_access = GraphWorkspaceAccess::BackgroundRead;
        }
        _ => {}
    }

    (graph, progress)
}

/// The actions whose flag is set, in the given order.
fn offered<const COUNT: usize>(
    actions: [(SessionGraphActionKind, bool); COUNT],
) -> Vec<SessionGraphActionKind> {
    actions
        .into_iter()
        .filter_map(|(action, is_offered)| is_offered.then_some(action))
        .collect()
}

#[tokio::test]
async fn graph_reads_offer_what_the_terminal_inspector_offers_with_each_node_selected() {
    for (is_orchestrated, variant) in [false, true].into_iter().flat_map(|is_orchestrated| {
        [
            "gated",
            "chain",
            "failed",
            "uncommitted",
            "budget",
            "budgets",
            "cancelled",
            "focused-review",
        ]
        .map(|variant| (is_orchestrated, variant))
    }) {
        // Arrange
        let (mut app, _directory) = if is_orchestrated {
            orchestrated_app(None).await
        } else {
            new_test_app().await
        };
        let (graph, progress) = graph_variant(variant);
        let node_ids = graph
            .nodes
            .iter()
            .map(|node| node.id.clone())
            .collect::<Vec<_>>();
        serve(&mut app, graph, progress, |_| {});

        for (index, node_id) in node_ids.iter().enumerate() {
            // Act
            let read = read_graph(&mut app, node_id).await;
            let mut view = inspected(&mut app, index).await;
            // A pool extension names no node, so the first one is selected.
            let first = inspected(&mut app, 0).await;

            // Assert
            let context = format!("{variant}: {node_id}, orchestrated: {is_orchestrated}");
            assert_eq!(
                read.actions,
                offered([
                    (SessionGraphActionKind::Cancel, view.can_cancel()),
                    (
                        SessionGraphActionKind::ExtendBudget,
                        view.can_extend_budget()
                    ),
                    (SessionGraphActionKind::ExtendPool, first.can_extend_pool()),
                    (SessionGraphActionKind::Resume, view.can_resume()),
                    (
                        SessionGraphActionKind::SetOrchestrator,
                        view.is_orchestrating.is_some()
                    ),
                ]),
                "{context}"
            );
            assert_eq!(
                view.is_orchestrating.is_some(),
                is_orchestrated,
                "{context}"
            );
            assert_eq!(
                read.exhausted_budget.as_deref(),
                view.exhausted_budget().filter(|_| view.can_extend_budget()),
                "{context}"
            );
            assert_eq!(
                read.nodes[index].actions,
                offered([
                    (SessionGraphActionKind::Reply, view.can_continue()),
                    (SessionGraphActionKind::Retry, view.can_retry()),
                    (SessionGraphActionKind::Withdraw, view.can_withdraw()),
                ]),
                "{context}"
            );
            assert_eq!(
                read.nodes[index].withdraws,
                view.withdrawal_preview()
                    .filter(|_| view.can_withdraw())
                    .map_or_default(|preview| preview.taken()),
                "{context}"
            );
            assert_eq!(read.outputs.len(), view.outputs.len(), "{context}");
            for (output_index, output) in read.outputs.iter().enumerate() {
                view.selected_output = output_index;
                assert_eq!(
                    output.actions,
                    offered([(SessionGraphActionKind::Accept, view.can_accept())]),
                    "{context}"
                );
            }
        }
    }
}

#[tokio::test]
async fn graph_reads_name_the_actions_each_part_of_a_graph_takes() {
    // Arrange
    let (mut app, _directory) = new_test_app().await;
    let (graph, progress) = graph_variant("budget");
    serve(&mut app, graph, progress, |_| {});

    // Act
    let read = read_graph(&mut app, "first").await;

    // Assert
    // Without a live driver the graph reads as paused, so it also resumes.
    assert_eq!(
        read.actions,
        [
            SessionGraphActionKind::Cancel,
            SessionGraphActionKind::ExtendBudget,
            SessionGraphActionKind::Resume,
        ]
    );
    assert_eq!(read.exhausted_budget.as_deref(), Some("calls"));
    assert_eq!(read.nodes[0].actions, [SessionGraphActionKind::Reply]);
    // `second` never started, so it can be withdrawn, and nothing waits for it.
    assert_eq!(read.nodes[1].actions, [SessionGraphActionKind::Withdraw]);
    assert_eq!(read.nodes[1].withdraws, Vec::<String>::new());
    assert_eq!(read.outputs[0].actions, [SessionGraphActionKind::Accept]);
}

#[tokio::test]
async fn each_offered_action_admits_the_mutation_the_terminal_inspector_admits() {
    for name in [
        "accept",
        "cancel",
        "extend_budget",
        "reply",
        "resume",
        "retry",
        "retry_commit",
    ] {
        // Arrange
        let (mut app, _directory) = new_test_app().await;
        let (graph, progress) = graph_variant(match name {
            "extend_budget" => "budget",
            "retry" => "failed",
            "retry_commit" => "uncommitted",
            _ => "gated",
        });
        serve(&mut app, graph, progress, |repository| match name {
            "accept" => {
                repository
                    .expect_accept_result()
                    .once()
                    .withf(|reference, _| reference.id == "result" && reference.node_id == "first")
                    .return_once(|_, _| Ok(true));
            }
            "cancel" => {
                repository
                    .expect_cancel()
                    .once()
                    .withf(|request| request.graph_id == "graph")
                    .return_once(|_| Ok(()));
            }
            "extend_budget" => {
                repository
                    .expect_extend_budget()
                    .once()
                    .withf(|request| {
                        request.budget_id == "calls"
                            && request.additional_calls == 4
                            && request.graph.graph_id == "graph"
                    })
                    .return_once(|_| Ok(true));
            }
            "resume" => {
                // The graph went away after the snapshot was read, which
                // only the resume path reads it for.
                repository
                    .expect_load_graph()
                    .once()
                    .return_once(|_, _| Ok(None));
            }
            _ => {
                repository
                    .expect_continue_node()
                    .once()
                    .withf(move |request| {
                        request.node_id == "first"
                            && match &request.kind {
                                GraphNodeContinuation::Retry => name == "retry",
                                GraphNodeContinuation::RetryCommit => name == "retry_commit",
                                GraphNodeContinuation::Reply { message, .. } => {
                                    name == "reply" && message == "Shorter, please"
                                }
                                GraphNodeContinuation::Answer { .. }
                                | GraphNodeContinuation::OrchestratorReply { .. } => false,
                            }
                    })
                    .return_once(|_| Ok(true));
            }
        });
        let snapshot = read_graph(&mut app, "first").await.snapshot;
        let action = match name {
            "accept" => SessionGraphAction::Accept {
                node_id: "first".into(),
                output_id: "result".into(),
            },
            "cancel" => SessionGraphAction::Cancel,
            "extend_budget" => SessionGraphAction::ExtendBudget {
                additional_calls: 4,
                budget_id: "calls".into(),
            },
            "reply" => SessionGraphAction::Reply {
                message: "  Shorter, please \n".into(),
                node_id: "first".into(),
            },
            "resume" => SessionGraphAction::Resume,
            _ => SessionGraphAction::Retry {
                node_id: "first".into(),
            },
        };

        // Act
        let result = act(&mut app, "graph", action, &snapshot).await;

        // Assert
        if name == "resume" {
            assert_eq!(
                result,
                Err(SessionError::Operation("Missing or stale graph".into()))
            );
        } else {
            assert_eq!(result, Ok(()), "{name}");
        }
    }
}

#[tokio::test]
async fn graph_reads_name_the_selected_nodes_spent_budget_and_extensions_extend_the_named_one() {
    for budget_id in ["calls", "other"] {
        // Arrange
        let (mut app, _directory) = new_test_app().await;
        let (mut graph, progress) = graph_variant("budgets");
        // `first` shares a budget that is not spent.
        graph.nodes[0].execution.shared_budget_id = Some("idle".into());
        let expected = budget_id.to_string();
        serve(&mut app, graph, progress, move |repository| {
            repository
                .expect_extend_budget()
                .once()
                .withf(move |request| {
                    request.budget_id == expected
                        && request.additional_calls == 4
                        && request.graph.graph_id == "graph"
                })
                .return_once(|_| Ok(true));
        });
        // The read with `first` selected names the first spent budget.
        let snapshot = read_graph(&mut app, "first").await.snapshot;
        let extend = |additional_calls: usize, budget_id: &str| SessionGraphAction::ExtendBudget {
            additional_calls,
            budget_id: budget_id.into(),
        };
        let max = ExtendGraphBudgetRequest::MAX_ADDITIONAL_CALLS;

        // Act
        let selected = [
            read_graph(&mut app, "first").await.exhausted_budget,
            read_graph(&mut app, "second").await.exhausted_budget,
            read_graph(&mut app, "third").await.exhausted_budget,
        ];
        let mut refused = Vec::new();
        for action in [
            extend(0, budget_id),
            extend(max + 1, budget_id),
            extend(4, "missing"),
            extend(4, "idle"),
        ] {
            refused.push(act(&mut app, "graph", action, &snapshot).await);
        }
        let extended = act(&mut app, "graph", extend(4, budget_id), &snapshot).await;

        // Assert
        assert_eq!(
            selected,
            [
                Some("calls".to_string()),
                Some("calls".to_string()),
                Some("other".to_string()),
            ]
        );
        let out_of_range = format!("Enter a whole number of provider calls from 1 to {max}");
        let unavailable = "Action unavailable for this snapshot".to_string();
        assert_eq!(
            refused,
            [
                out_of_range.clone(),
                out_of_range,
                unavailable.clone(),
                unavailable
            ]
            .map(|message| Err(SessionError::Operation(message))),
            "{budget_id}"
        );
        assert_eq!(extended, Ok(()), "{budget_id}");
    }
}

#[tokio::test]
async fn graph_actions_refuse_foreign_graphs_stale_snapshots_and_what_is_not_offered() {
    // Arrange
    let (mut app, _directory) = new_test_app().await;
    let (graph, progress) = graph_variant("budget");
    // Every case is refused before it reaches the repository.
    serve(&mut app, graph, progress, |repository| {
        repository.expect_accept_result().never();
        repository.expect_continue_node().never();
        repository.expect_extend_budget().never();
    });
    let snapshot = read_graph(&mut app, "first").await.snapshot;
    let retry = |node_id: &str| SessionGraphAction::Retry {
        node_id: node_id.into(),
    };
    let cases = [
        (
            "other-session-graph",
            SessionGraphAction::Cancel,
            snapshot.as_str(),
            "Graph does not belong to this session".to_string(),
        ),
        (
            "graph",
            SessionGraphAction::Cancel,
            "stale",
            "Graph changed; refresh the view and inspect it before acting again.".to_string(),
        ),
        // Stale snapshots are refused before the action is checked.
        (
            "graph",
            retry("first"),
            "stale",
            "Graph changed; refresh the view and inspect it before acting again.".to_string(),
        ),
        (
            "graph",
            retry("first"),
            snapshot.as_str(),
            "Action unavailable for this snapshot".to_string(),
        ),
        // An unknown node never falls back to `first`, which takes both.
        (
            "graph",
            SessionGraphAction::Reply {
                message: "Look again".into(),
                node_id: "missing".into(),
            },
            snapshot.as_str(),
            "Action unavailable for this snapshot".to_string(),
        ),
        (
            "graph",
            SessionGraphAction::Accept {
                node_id: "missing".into(),
                output_id: "result".into(),
            },
            snapshot.as_str(),
            "Action unavailable for this snapshot".to_string(),
        ),
        (
            "graph",
            SessionGraphAction::Accept {
                node_id: "first".into(),
                output_id: "missing".into(),
            },
            snapshot.as_str(),
            "Action unavailable for this snapshot".to_string(),
        ),
        // `second` produced no output to accept.
        (
            "graph",
            SessionGraphAction::Accept {
                node_id: "second".into(),
                output_id: "result".into(),
            },
            snapshot.as_str(),
            "Action unavailable for this snapshot".to_string(),
        ),
        // No node of this snapshot waits for `other`.
        (
            "graph",
            SessionGraphAction::ExtendBudget {
                additional_calls: 4,
                budget_id: "other".into(),
            },
            snapshot.as_str(),
            "Action unavailable for this snapshot".to_string(),
        ),
        (
            "graph",
            SessionGraphAction::Reply {
                message: " \n ".into(),
                node_id: "first".into(),
            },
            snapshot.as_str(),
            "Enter a reply".to_string(),
        ),
    ];

    for (graph_id, action, token, expected) in cases {
        // Act
        let context = format!("{action:?} on {graph_id} at {token}");
        let result = act(&mut app, graph_id, action, token).await;

        // Assert
        // The repository expects no mutation, so none was admitted.
        assert_eq!(result, Err(SessionError::Operation(expected)), "{context}");
    }
}

#[tokio::test]
async fn focused_review_graphs_take_only_cancellation_of_the_generic_actions() {
    // Arrange
    let (mut app, _directory) = new_test_app().await;
    let (graph, mut progress) = graph_variant("focused-review");
    progress.nodes[0].status = GraphNodeStatus::Failed;
    serve(&mut app, graph, progress, |repository| {
        repository
            .expect_cancel()
            .once()
            .withf(|request| request.graph_id == "graph")
            .return_once(|_| Ok(()));
    });
    let read = read_graph(&mut app, "first").await;
    let refused = [
        SessionGraphAction::Resume,
        SessionGraphAction::Retry {
            node_id: "first".into(),
        },
        SessionGraphAction::Reply {
            message: "Look again".into(),
            node_id: "first".into(),
        },
    ];

    // Act
    let mut results = Vec::new();
    for action in refused {
        results.push(act(&mut app, "graph", action, &read.snapshot).await);
    }
    let cancelled = act(
        &mut app,
        "graph",
        SessionGraphAction::Cancel,
        &read.snapshot,
    )
    .await;

    // Assert
    assert_eq!(read.actions, [SessionGraphActionKind::Cancel]);
    assert_eq!(read.nodes[0].actions, Vec::new());
    assert_eq!(
        results,
        vec![
            Err(SessionError::Operation(
                "Action unavailable for this snapshot".into()
            ));
            3
        ]
    );
    assert_eq!(cancelled, Ok(()));
}

/// Sends `action` on `graph` of `sess` as a paired device does, through the
/// remote-control service, bound to `snapshot`.
async fn act_remotely(
    app: &mut App,
    action: SessionGraphAction,
    snapshot: &str,
) -> Result<(), SessionError> {
    let service = app.remote_session_service();
    let request = SessionGraphActionRequest {
        action,
        graph_id: "graph".to_string(),
        session_id: SessionId::from("sess"),
        snapshot: snapshot.to_string(),
    };

    app.drive_session_request(async move { service.act_on_session_graph(request).await })
        .await
}

/// The call pool of `sess`: its limit, and whether its orchestrator is on.
async fn pool_of(app: &App) -> (u64, bool) {
    let orchestration = app
        .services
        .db()
        .session_orchestration()
        .load_session_orchestration("sess")
        .await
        .expect("orchestration read")
        .expect("orchestration");

    (
        orchestration.provider_call_pool_limit,
        orchestration.is_enabled,
    )
}

#[tokio::test]
async fn a_pending_node_is_withdrawn_with_what_waits_for_it_as_the_terminal_withdraws_it() {
    // Arrange
    let (mut app, _directory) = new_test_app().await;
    let (graph, progress) = graph_variant("chain");
    let loaded = graph.clone();
    serve(&mut app, graph, progress, move |repository| {
        repository
            .expect_load_graph()
            .returning(move |_, _| Ok(Some(loaded.clone())));
        repository
            .expect_withdraw_node()
            .once()
            .withf(|request| {
                request.node_id == "second"
                    && request.actor == "user"
                    && request.graph.graph_id == "graph"
                    && !request.action_id.is_empty()
            })
            .return_once(|_| {
                Ok(ag_store::WithdrawnGraphNodes {
                    is_recorded: true,
                    node_ids: vec!["second".into(), "third".into()],
                })
            });
    });
    let read = read_graph(&mut app, "second").await;

    // Act
    let withdrawn = act(
        &mut app,
        "graph",
        SessionGraphAction::Withdraw {
            node_id: "second".into(),
        },
        &read.snapshot,
    )
    .await;

    // Assert
    assert_eq!(read.nodes[1].actions, [SessionGraphActionKind::Withdraw]);
    assert_eq!(read.nodes[1].withdraws, ["third"]);
    assert_eq!(read.nodes[2].actions, [SessionGraphActionKind::Withdraw]);
    assert_eq!(read.nodes[2].withdraws, Vec::<String>::new());
    assert_eq!(withdrawn, Ok(()));
}

#[tokio::test]
async fn withdrawals_are_refused_for_stale_snapshots_started_or_unknown_nodes_and_graphs_that_cannot_run()
 {
    let unavailable = "Action unavailable for this snapshot";
    let changed = "Graph changed; refresh the view and inspect it before acting again.";
    for (variant, node_id, is_stale, expected) in [
        ("gated", "second", true, changed),
        // `first` succeeded, so it started.
        ("gated", "first", false, unavailable),
        ("gated", "missing", false, unavailable),
        ("cancelled", "second", false, unavailable),
        ("focused-review", "second", false, unavailable),
    ] {
        // Arrange
        let (mut app, _directory) = new_test_app().await;
        let (graph, progress) = graph_variant(variant);
        // Every case is refused before it reaches the repository.
        serve(&mut app, graph, progress, |repository| {
            repository.expect_withdraw_node().never();
        });
        let snapshot = read_graph(&mut app, "first").await.snapshot;

        // Act
        let result = act(
            &mut app,
            "graph",
            SessionGraphAction::Withdraw {
                node_id: node_id.into(),
            },
            if is_stale { "stale" } else { &snapshot },
        )
        .await;

        // Assert
        assert_eq!(
            result,
            Err(SessionError::Operation(expected.into())),
            "{variant}: {node_id}"
        );
    }
}

#[tokio::test]
async fn the_pool_and_the_orchestrator_are_offered_as_the_terminal_header_offers_them() {
    // Arrange
    let (mut never, _never_directory) = new_test_app().await;
    let (mut on, _on_directory) = orchestrated_app(None).await;
    let (mut off, _off_directory) = orchestrated_app(None).await;
    off.services
        .db()
        .session_orchestration()
        .set_session_orchestration_enabled("sess", false)
        .await
        .expect("switched off");
    let (mut spent, _spent_directory) = orchestrated_app(None).await;
    for (app, variant) in [
        (&mut never, "gated"),
        (&mut on, "gated"),
        (&mut off, "gated"),
        (&mut spent, "budget"),
    ] {
        let (graph, progress) = graph_variant(variant);
        serve(app, graph, progress, |_| {});
    }

    // Act
    let mut offered = Vec::new();
    for app in [&mut never, &mut on, &mut off, &mut spent] {
        offered.push(read_graph(app, "first").await.actions);
    }

    // Assert
    // Without a live driver the graph reads as paused, so it also resumes.
    assert_eq!(
        offered,
        [
            // The session never orchestrated, so there is nothing to raise
            // or switch.
            vec![
                SessionGraphActionKind::Cancel,
                SessionGraphActionKind::Resume
            ],
            vec![
                SessionGraphActionKind::Cancel,
                SessionGraphActionKind::ExtendPool,
                SessionGraphActionKind::Resume,
                SessionGraphActionKind::SetOrchestrator,
            ],
            // Switched off, it shows no pool but can be switched on.
            vec![
                SessionGraphActionKind::Cancel,
                SessionGraphActionKind::Resume,
                SessionGraphActionKind::SetOrchestrator,
            ],
            // A spent budget takes the calls the pool would.
            vec![
                SessionGraphActionKind::Cancel,
                SessionGraphActionKind::ExtendBudget,
                SessionGraphActionKind::Resume,
                SessionGraphActionKind::SetOrchestrator,
            ],
        ]
    );
}

#[tokio::test]
async fn pool_extensions_and_orchestrator_switches_admit_what_the_terminal_admits() {
    // Arrange
    let (mut app, _directory) = orchestrated_app(None).await;
    let (graph, progress) = graph_variant("gated");
    serve(&mut app, graph, progress, |_| {});
    let snapshot = read_graph(&mut app, "first").await.snapshot;
    let max = ExtendGraphBudgetRequest::MAX_ADDITIONAL_CALLS;
    let extend = |additional_calls: usize| SessionGraphAction::ExtendPool { additional_calls };
    let switch = |is_enabled: bool| SessionGraphAction::SetOrchestrator { is_enabled };

    // Act
    let before = pool_of(&app).await;
    let extended = act(&mut app, "graph", extend(25), &snapshot).await;
    let raised = pool_of(&app).await;
    // The same request sent again, as after a lost reply, adds nothing.
    let repeated = act(&mut app, "graph", extend(25), &snapshot).await;
    let after_repeat = pool_of(&app).await;
    let snapshot = read_graph(&mut app, "first").await.snapshot;
    let mut out_of_range = Vec::new();
    for calls in [0, max + 1] {
        out_of_range.push(act(&mut app, "graph", extend(calls), &snapshot).await);
    }
    let switched_off = act(&mut app, "graph", switch(false), &snapshot).await;
    let off = pool_of(&app).await;
    let snapshot = read_graph(&mut app, "first").await.snapshot;
    // A switched-off orchestrator has no pool to raise.
    let raised_while_off = act(&mut app, "graph", extend(5), &snapshot).await;
    let switched_on = act(&mut app, "graph", switch(true), &snapshot).await;
    let on = pool_of(&app).await;
    let stale = act(&mut app, "graph", switch(false), "stale").await;

    // Assert
    assert_eq!(before, (200, true));
    assert_eq!(extended, Ok(()));
    assert_eq!(raised, (225, true));
    assert_eq!(
        repeated,
        Err(SessionError::Operation(
            "Graph changed; refresh the view and inspect it before acting again.".into()
        ))
    );
    assert_eq!(after_repeat, (225, true));
    let range = format!("Enter a whole number of provider calls from 1 to {max}");
    assert_eq!(out_of_range, vec![Err(SessionError::Operation(range)); 2]);
    assert_eq!(switched_off, Ok(()));
    assert_eq!(off, (225, false));
    assert_eq!(
        raised_while_off,
        Err(SessionError::Operation(
            "Action unavailable for this snapshot".into()
        ))
    );
    assert_eq!(switched_on, Ok(()));
    assert_eq!(on, (225, true));
    assert_eq!(
        stale,
        Err(SessionError::Operation(
            "Graph changed; refresh the view and inspect it before acting again.".into()
        ))
    );
}

#[tokio::test]
async fn pool_and_orchestrator_actions_are_refused_where_the_terminal_offers_neither() {
    // Arrange
    let (mut spent, _spent_directory) = orchestrated_app(None).await;
    let mut results = Vec::new();

    // Act
    // The session never orchestrated, so it has neither.
    for action in [
        SessionGraphAction::SetOrchestrator { is_enabled: true },
        SessionGraphAction::ExtendPool {
            additional_calls: 5,
        },
    ] {
        let (mut never, _never_directory) = new_test_app().await;
        let (graph, progress) = graph_variant("gated");
        serve(&mut never, graph, progress, |_| {});
        let snapshot = read_graph(&mut never, "first").await.snapshot;
        results.push(act(&mut never, "graph", action, &snapshot).await);
    }
    // A spent budget takes the extension instead of the pool.
    let (graph, progress) = graph_variant("budget");
    serve(&mut spent, graph, progress, |_| {});
    let snapshot = read_graph(&mut spent, "first").await.snapshot;
    let extension = SessionGraphAction::ExtendPool {
        additional_calls: 5,
    };
    results.push(act(&mut spent, "graph", extension, &snapshot).await);

    // Assert
    assert_eq!(
        results,
        vec![
            Err(SessionError::Operation(
                "Action unavailable for this snapshot".into()
            ));
            3
        ]
    );
    assert_eq!(pool_of(&spent).await, (200, true));
}

#[tokio::test]
async fn a_paired_device_reaches_the_node_actions_of_the_session_the_host_lists() {
    // Arrange
    let (mut app, _directory) = orchestrated_app(None).await;
    let (graph, progress) = graph_variant("chain");
    let loaded = graph.clone();
    serve(&mut app, graph, progress, move |repository| {
        repository
            .expect_load_graph()
            .returning(move |_, _| Ok(Some(loaded.clone())));
        repository
            .expect_withdraw_node()
            .once()
            .withf(|request| request.node_id == "third")
            .return_once(|_| {
                Ok(ag_store::WithdrawnGraphNodes {
                    is_recorded: true,
                    node_ids: vec!["third".into()],
                })
            });
    });
    let snapshot = read_graph(&mut app, "first").await.snapshot;

    // Act
    let withdrawn = act_remotely(
        &mut app,
        SessionGraphAction::Withdraw {
            node_id: "third".into(),
        },
        &snapshot,
    )
    .await;
    let extended = act_remotely(
        &mut app,
        SessionGraphAction::ExtendPool {
            additional_calls: 10,
        },
        &snapshot,
    )
    .await;
    // Raising the pool changed what the snapshot covers.
    let snapshot = read_graph(&mut app, "first").await.snapshot;
    let switched = act_remotely(
        &mut app,
        SessionGraphAction::SetOrchestrator { is_enabled: false },
        &snapshot,
    )
    .await;

    // Assert
    assert_eq!(withdrawn, Ok(()));
    assert_eq!(extended, Ok(()));
    assert_eq!(switched, Ok(()));
    assert_eq!(pool_of(&app).await, (210, false));
}
