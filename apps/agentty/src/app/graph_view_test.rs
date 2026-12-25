//! Graph inspector read, action, and navigation unit tests.

use std::collections::{BTreeMap, HashSet};
use std::sync::{Arc, Mutex};

use ag_session::{GraphNodeContinuation, GraphNodeStatus};
use ag_store::{DbError, MockGraphRepository, StoredGraphResult};
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

use super::{GraphNodeChoice, GraphViewAction};
use crate::app::graph_node_reply::tests::with_graph_defaults;
use crate::app::node_commit::NodeCommitSteps;
use crate::domain::session_message::SessionTranscript;
use crate::presentation::app_mode::AppMode;
use crate::presentation::execution_graph::tests::{budget_exhausted_view, graph_view};
use crate::runtime::mode::execution_graph;
use crate::test_support::new_test_app;
use crate::ui::style::ColorSupport;

#[path = "graph_view_draft_test.rs"]
mod draft;
#[path = "graph_view_pull_request_test.rs"]
mod pull_request;

#[tokio::test]
async fn the_open_inspector_follows_its_sessions_worktree_use() {
    // Arrange
    let (mut app, _directory) = new_test_app().await;
    crate::app::execution_graph::tests::seed_session(&mut app.sessions, app.services.db()).await;
    app.mode = AppMode::ExecutionGraph(Box::new(graph_view()));
    app.services
        .db()
        .task_worktrees()
        .reserve_task_worktree(
            &ag_session::TaskWorktreeId::for_node(&"sess".into(), "graph", "api"),
            &crate::infra::db::TaskWorktreeOwner {
                graph_id: "graph".into(),
                node_id: "api".into(),
            },
            "main",
        )
        .await
        .expect("reservation");
    let worktree_use = |app: &crate::app::App| match &app.mode {
        AppMode::ExecutionGraph(view) => Some(view.task_worktrees.used()),
        _ => None,
    };

    // Act
    app.refresh_graph_worktree_use(&HashSet::from(["other".into()]))
        .await;
    let other_session = worktree_use(&app);
    app.refresh_graph_worktree_use(&HashSet::from(["sess".into()]))
        .await;
    let own_session = worktree_use(&app);
    app.mode = AppMode::List;
    app.refresh_graph_worktree_use(&HashSet::from(["sess".into()]))
        .await;

    // Assert
    assert_eq!(other_session, Some(0));
    assert_eq!(own_session, Some(1));
    assert!(matches!(app.mode, AppMode::List));
}

#[tokio::test]
async fn the_open_inspector_follows_the_commits_of_its_graphs_nodes() {
    // Arrange
    let (mut app, _directory) = new_test_app().await;
    app.mode = AppMode::ExecutionGraph(Box::new(graph_view()));
    let registry = app.services.graph_activity.node_commits();
    let commit_of = |graph_id: &str| {
        NodeCommitSteps::new(
            registry.clone(),
            ("sess", graph_id, "first"),
            (app.services.event_sender(), Arc::default()),
            (
                app.services.db().clone(),
                Arc::new(Mutex::new(SessionTranscript::default())),
            ),
        )
    };
    let commits = |app: &crate::app::App| match &app.mode {
        AppMode::ExecutionGraph(view) => view.commits.keys().cloned().collect::<Vec<_>>(),
        _ => Vec::new(),
    };
    let own = commit_of("graph");
    let other_graph = commit_of("other-graph");

    // Act
    own.committing();
    other_graph.committing();
    app.refresh_graph_worktree_use(&HashSet::from(["other".into()]))
        .await;
    let before_its_session_updates = commits(&app);
    app.refresh_graph_worktree_use(&HashSet::from(["sess".into()]))
        .await;
    let while_committing = commits(&app);
    drop(own.settle_on_drop());
    app.refresh_graph_worktree_use(&HashSet::from(["sess".into()]))
        .await;
    let settled = commits(&app);

    // Assert
    assert_eq!(before_its_session_updates, Vec::<String>::new());
    assert_eq!(while_committing, ["first"]);
    assert_eq!(settled, Vec::<String>::new());
}

#[tokio::test]
async fn proposal_inspector_admits_no_actions_for_the_displayed_proposal() {
    // Arrange
    let (mut app, _directory) = new_test_app().await;
    crate::app::execution_graph::tests::seed_session(&mut app.sessions, app.services.db()).await;
    let state = ag_session::test_support::graph_proposal_state("preview", "sess");
    app.services
        .db()
        .graph_proposals()
        .create(&state)
        .await
        .expect("create");
    let mut view = graph_view();
    view.graphs.clear();
    view.progress = None;
    app.load_graph_view(&mut view).await.expect("load proposal");

    // Act
    let result = app
        .apply_graph_view_action(&view, GraphViewAction::Cancel)
        .await;

    // Assert
    assert_eq!(view.selected_proposal(), Some(&state));
    assert_eq!(result, Err("No graph selected".into()));
    let stored = app
        .services
        .db()
        .graph_proposals()
        .get("preview", None)
        .await
        .expect("read")
        .expect("proposal");
    assert_eq!(stored, state);
}

#[tokio::test]
async fn inspector_selects_the_approved_graph_and_preserves_failed_proposal_reads() {
    // Arrange
    let (mut app, _directory) = new_test_app().await;
    let mut view = graph_view();
    let mut state = ag_session::test_support::graph_proposal_state("preview", "sess");
    state.version.approval = Some(ag_session::GraphProposalApproval {
        graph_id: "graph".into(),
        limits: state.limits.clone(),
        version: 1,
    });
    let saved = state.clone();
    let listed = state.clone();
    let mut proposals = ag_store::MockGraphProposalRepository::new();
    proposals
        .expect_list()
        .returning(move |_| Ok(vec![listed.clone()]));
    proposals
        .expect_latest()
        .once()
        .return_once(move |_| Ok(Some(saved)));
    proposals.expect_latest().once().return_once(|_| {
        Err(DbError::InvalidData {
            entity: "proposal",
            reason: "unavailable".into(),
        })
    });
    app.services
        .set_graph_proposal_repository(Arc::new(proposals));

    // Act / Assert
    app.load_graph_view(&mut view)
        .await
        .expect("approved proposal");
    assert!(!view.is_proposal_selected);
    assert_eq!(view.proposal, Some(state));
    let original = view.clone();
    assert!(app.load_graph_view(&mut view).await.is_err());
    assert_eq!(view, original);
}

#[tokio::test]
async fn inspector_reads_are_atomic_and_missing_results_are_not_actionable() {
    for fault in [
        "progress",
        "result",
        "missing-result",
        "empty",
        "no-progress",
    ] {
        // Arrange
        let (mut app, _directory) = new_test_app().await;
        let mut view = graph_view();
        let original = view.clone();
        let graph = view.graphs[0].clone();
        let progress = view.progress.clone();
        let mut repository = MockGraphRepository::new();
        repository.expect_list_graphs().return_once(move |_| {
            Ok(if fault == "empty" {
                Vec::new()
            } else {
                vec![graph]
            })
        });
        if fault != "empty" {
            repository.expect_progress().return_once(move |_| {
                if fault == "progress" {
                    Err(unavailable())
                } else if fault == "no-progress" {
                    Ok(None)
                } else {
                    Ok(progress)
                }
            });
        }
        if matches!(fault, "result" | "missing-result") {
            repository.expect_load_result().return_once(move |_| {
                if fault == "result" {
                    Err(unavailable())
                } else {
                    Ok(None)
                }
            });
        }
        app.services
            .set_graph_repository(Arc::new(with_graph_defaults(repository)));

        // Act
        let result = app.load_graph_view(&mut view).await;

        // Assert
        if matches!(fault, "progress" | "result") {
            assert!(result.is_err());
            assert_eq!(view, original);
        } else {
            assert_eq!(result, Ok(()));
            assert_eq!(view.outputs, []);
            assert!(!view.can_accept());
        }
    }
}

#[tokio::test]
async fn inspector_key_actions_show_admission_and_refresh_failures() {
    for fault in ["none", "action", "refresh"] {
        // Arrange
        let (mut app, _directory) = new_test_app().await;
        let mut view = graph_view();
        view.graphs[0].nodes.truncate(1);
        view.progress.as_mut().expect("progress").nodes.truncate(1);
        let graph = view.graphs[0].clone();
        let progress = view.progress.clone();
        let result = view.outputs[0].result.clone();
        let mut repository = MockGraphRepository::new();
        repository
            .expect_progress()
            .returning(move |_| Ok(progress.clone()));
        repository.expect_cancel().once().return_once(move |_| {
            if fault == "action" {
                Err(unavailable())
            } else {
                Ok(())
            }
        });
        if fault != "action" {
            repository
                .expect_list_graphs()
                .once()
                .return_once(move |_| {
                    if fault == "refresh" {
                        Err(unavailable())
                    } else {
                        Ok(vec![graph])
                    }
                });
        }
        if fault == "none" {
            repository.expect_load_result().return_once(move |_| {
                Ok(Some(StoredGraphResult {
                    acceptance: None,
                    validation: None,
                    result,
                    body: "output".into(),
                }))
            });
        }
        app.services
            .set_graph_repository(Arc::new(with_graph_defaults(repository)));
        view.editor = Some(crate::presentation::execution_graph::GraphEditor {
            input: crate::domain::input::InputState::with_text("cancel".into()),
            kind: crate::presentation::execution_graph::GraphEditKind::Cancel,
            needs_reconciliation: false,
        });
        app.mode = AppMode::ExecutionGraph(Box::new(view));

        // Act
        execution_graph::handle(&mut app, KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE)).await;

        // Assert
        let view = match &app.mode {
            AppMode::ExecutionGraph(view) => Some(view),
            _ => None,
        }
        .expect("inspector");
        assert_eq!(view.editor.is_some(), fault == "action");
        if let Some(editor) = &view.editor {
            assert!(editor.needs_reconciliation);
            assert_eq!(editor.input.text(), "cancel");
        }
        assert!(view.notice.contains(if fault == "none" {
            "Action admitted"
        } else {
            "Read failed"
        }));
        assert!(!app.has_visible_tick_driven_ui());
    }
}

#[tokio::test]
async fn inspector_resume_enters_the_existing_host_boundary() {
    // Arrange
    let (mut app, _directory) = new_test_app().await;
    let mut view = graph_view();
    view.graphs[0].nodes.truncate(1);
    view.progress.as_mut().expect("progress").nodes.truncate(1);
    let graph = view.graphs[0].clone();
    let progress = view.progress.clone();
    let mut repository = MockGraphRepository::new();
    repository
        .expect_progress()
        .returning(move |_| Ok(progress.clone()));
    repository
        .expect_load_graph()
        .once()
        .return_once(move |_, _| Ok(Some(graph)));
    repository
        .expect_budget_limits()
        .once()
        .return_once(|_| Ok(BTreeMap::from([("calls".into(), 3)])));
    app.services
        .set_graph_repository(Arc::new(with_graph_defaults(repository)));

    // Act
    let result = app
        .apply_graph_view_action(&view, GraphViewAction::Resume)
        .await;

    // Assert
    assert!(result.is_err()); // Host denies dispatch without a prepared owning session.
}

#[tokio::test]
async fn inspector_budget_extension_records_calls_for_the_spent_budget() {
    for is_exhausted in [true, false] {
        // Arrange
        let (mut app, _directory) = new_test_app().await;
        let mut view = if is_exhausted {
            budget_exhausted_view()
        } else {
            graph_view()
        };
        let progress = view.progress.clone();
        let mut repository = MockGraphRepository::new();
        repository
            .expect_progress()
            .returning(move |_| Ok(progress.clone()));
        repository
            .expect_extend_budget()
            .times(usize::from(is_exhausted))
            .withf(|request| {
                request.budget_id == "calls"
                    && request.additional_calls == 4
                    && request.graph.graph_id == "graph"
                    && !request.action_id.is_empty()
            })
            .returning(|_| Ok(true));
        app.services
            .set_graph_repository(Arc::new(with_graph_defaults(repository)));
        // The inspected snapshot is the projection the app shows.
        view.progress = app
            .services
            .execution_graph_progress("graph")
            .await
            .expect("projection");

        // Act
        let result = app
            .apply_graph_view_action(&view, GraphViewAction::ExtendBudget(4))
            .await;

        // Assert
        if is_exhausted {
            assert_eq!(result, Ok(()));
        } else {
            assert_eq!(
                result,
                Err("Action unavailable for this snapshot".to_string())
            );
        }
    }
}

#[tokio::test]
async fn inspector_withdraws_unstarted_nodes_and_cancels_running_ones() {
    for scenario in [
        "withdraw",
        "withdraw-refused",
        "withdraw-settled",
        "withdraw-unreadable",
        "withdraw-missing",
        "cancel-node",
        "cancel-node-refused",
    ] {
        // Arrange: `first` succeeded, or runs when cancelled; `second` never
        // started.
        let (mut app, _directory) = new_test_app().await;
        let mut view = graph_view();
        let is_cancel = scenario.starts_with("cancel-node");
        if is_cancel {
            view.progress.as_mut().expect("progress").nodes[0].status = GraphNodeStatus::Running;
        } else if scenario != "withdraw-settled" {
            view.selected_node = 1;
        }
        let progress = view.progress.clone();
        let execution = view.progress.as_ref().expect("progress").nodes[0].executions[0].clone();
        let graph = view.graphs[0].clone();
        let mut repository = MockGraphRepository::new();
        repository
            .expect_progress()
            .returning(move |_| Ok(progress.clone()));
        repository
            .expect_load_graph()
            .returning(move |_, _| match scenario {
                "withdraw-unreadable" => Err(unavailable()),
                "withdraw-missing" => Ok(None),
                _ => Ok(Some(graph.clone())),
            });
        repository
            .expect_withdraw_node()
            .times(usize::from(matches!(
                scenario,
                "withdraw" | "withdraw-refused"
            )))
            .withf(|request| {
                request.node_id == "second"
                    && request.actor == "user"
                    && request.graph.graph_id == "graph"
                    && !request.action_id.is_empty()
            })
            .returning(move |_| {
                if scenario == "withdraw-refused" {
                    return Err(unavailable());
                }

                Ok(ag_store::WithdrawnGraphNodes {
                    is_recorded: true,
                    node_ids: vec!["second".into()],
                })
            });
        repository
            .expect_cancel_node()
            .times(usize::from(is_cancel))
            .withf(move |request| request.node_id == "first" && request.execution == execution)
            .returning(move |_| {
                if scenario == "cancel-node-refused" {
                    return Err(unavailable());
                }

                Ok(Some("operation".into()))
            });
        app.services.set_graph_repository(Arc::new(repository));
        // The inspected snapshot is the projection the app shows.
        view.progress = app
            .services
            .execution_graph_progress("graph")
            .await
            .expect("projection");
        let action = if is_cancel {
            GraphViewAction::CancelNode
        } else {
            GraphViewAction::Withdraw
        };

        // Act
        let result = app.apply_graph_view_action(&view, action).await;

        // Assert
        match scenario {
            "withdraw" | "cancel-node" => assert_eq!(result, Ok(()), "{scenario}"),
            "withdraw-refused" | "cancel-node-refused" | "withdraw-unreadable" => {
                assert!(result.expect_err("refused").contains("Read failed"));
            }
            "withdraw-missing" => {
                assert_eq!(result, Err("Graph does not exist".to_string()));
            }
            _ => assert_eq!(
                result,
                Err("Action unavailable for this snapshot".to_string())
            ),
        }
    }
}

fn unavailable() -> DbError {
    DbError::InvalidData {
        entity: "graph",
        reason: "Read failed".into(),
    }
}

#[tokio::test]
async fn session_graph_shortcut_opens_and_renders_a_session_scoped_snapshot() {
    // Arrange
    let (mut app, _directory) = new_test_app().await;
    app.sessions.state_mut().replace_sessions(vec![
        crate::test_support::SessionFixtureBuilder::new()
            .id("sess")
            .build(),
    ]);
    app.mode = AppMode::View {
        session_id: "sess".into(),
        scroll_offset: Some(4),
    };
    let mut terminal =
        ratatui::Terminal::new(ratatui::backend::TestBackend::new(120, 40)).expect("terminal");
    let cache = crate::ui::RenderCacheStore::default();

    // Act
    crate::runtime::mode::session_view::handle_with_cache(
        &mut app,
        &cache,
        &mut terminal,
        KeyEvent::new(KeyCode::Char('w'), KeyModifiers::NONE),
    )
    .await
    .expect("shortcut");
    let mut project_table = ratatui::widgets::TableState::default();
    let mut session_table = ratatui::widgets::TableState::default();
    terminal
        .draw(|frame| {
            crate::ui::render_app(
                &app.view_snapshot(),
                frame,
                ColorSupport::Enabled,
                &mut project_table,
                &cache,
                &mut session_table,
            );
        })
        .expect("render");

    // Assert
    assert!(
        matches!(&app.mode, AppMode::ExecutionGraph(view) if view.restore.session_id == "sess" && view.restore.scroll_offset == Some(4))
    );
    let text: String = terminal
        .backend()
        .buffer()
        .content()
        .iter()
        .map(ratatui::buffer::Cell::symbol)
        .collect();
    assert!(text.contains("No saved execution graphs"));
}

#[tokio::test]
async fn failed_graph_navigation_restores_the_inspected_selection() {
    // Arrange
    let (mut app, _directory) = new_test_app().await;
    let mut view = graph_view();
    let mut second = view.graphs[0].clone();
    second.id = "other-graph".into();
    view.graphs.push(second);
    view.scroll = 2;
    let listed = view.graphs.clone();
    let mut repository = MockGraphRepository::new();
    repository
        .expect_list_graphs()
        .times(1)
        .return_once(|_| Err(unavailable()));
    repository
        .expect_list_graphs()
        .returning(move |_| Ok(listed.clone()));
    repository
        .expect_graph_labels()
        .times(1)
        .return_once(|_| Err(unavailable()));
    app.services
        .set_graph_repository(Arc::new(with_graph_defaults(repository)));

    // Act / Assert: a failed graph list, then a failed label read.
    for failed in ["graph list", "labels"] {
        app.mode = AppMode::ExecutionGraph(Box::new(view.clone()));
        execution_graph::handle(
            &mut app,
            KeyEvent::new(KeyCode::Char(']'), KeyModifiers::NONE),
        )
        .await;

        assert!(
            matches!(&app.mode, AppMode::ExecutionGraph(view) if view.selected_graph == 0 && view.scroll == 2 && view.outputs[0].body == "Exact output body" && view.notice.contains("Read failed")),
            "{failed}"
        );
    }
}

#[tokio::test]
async fn inspector_loads_exact_result_body_and_dispatches_shared_acceptance() {
    // Arrange
    let (mut app, _directory) = new_test_app().await;
    let mut view = graph_view();
    let graph = view.graphs[0].clone();
    let progress = view.progress.clone();
    let result = view.outputs[0].result.clone();
    let expected = result.reference.clone();
    let mut repository = MockGraphRepository::new();
    repository
        .expect_list_graphs()
        .once()
        .return_once(move |_| Ok(vec![graph]));
    repository
        .expect_progress()
        .returning(move |_| Ok(progress.clone()));
    repository
        .expect_load_result()
        .once()
        .return_once(move |_| {
            Ok(Some(StoredGraphResult {
                result,
                body: r#"{"answer":"**Persisted**\n\noutput"}"#.into(),
                acceptance: None,
                validation: None,
            }))
        });
    repository
        .expect_accept_result()
        .once()
        .withf(move |reference, _| reference == &expected)
        .return_once(|_, _| Ok(true));
    app.services
        .set_graph_repository(Arc::new(with_graph_defaults(repository)));

    // Act
    app.load_graph_view(&mut view).await.expect("load");
    let accepted = app
        .apply_graph_view_action(&view, GraphViewAction::Accept)
        .await;

    // Assert
    assert_eq!(
        view.outputs[0].body,
        r#"{"answer":"**Persisted**\n\noutput"}"#
    );
    assert_eq!(view.outputs[0].display(), "**Persisted**\n\noutput");
    assert_eq!(accepted, Ok(()));
}

#[tokio::test]
async fn inspector_routes_cancellation_continuation_and_rejects_stale_actions() {
    for scenario in [
        "cancel",
        "reply",
        "retry",
        "retry-uncommitted",
        "retry-succeeded",
        "stale",
        "unavailable",
        "missing",
        "progress-error",
    ] {
        // Arrange
        let (mut app, _directory) = new_test_app().await;
        let mut view = graph_view();
        view.graphs[0].nodes.truncate(1);
        let mut progress = view.progress.clone().expect("progress");
        progress.nodes.truncate(1);
        if scenario == "retry" {
            progress.nodes[0].status = GraphNodeStatus::Failed;
        }
        if scenario == "retry-uncommitted" {
            progress.nodes[0].status = GraphNodeStatus::Uncommitted;
        }
        if scenario == "unavailable" {
            progress.status = ag_session::ExecutionGraphStatus::Completed;
        }
        view.progress = Some(progress.clone());
        if scenario == "stale" {
            progress.nodes[0].last_error = Some("new event".into());
        }
        let mut repository = MockGraphRepository::new();
        repository.expect_progress().returning(move |_| {
            if scenario == "progress-error" {
                return Err(unavailable());
            }

            Ok(if scenario == "missing" {
                None
            } else {
                Some(progress.clone())
            })
        });
        if scenario == "cancel" {
            repository
                .expect_cancel()
                .once()
                .withf(|request| request.graph_id == "graph")
                .return_once(|_| Ok(()));
        }
        if matches!(scenario, "reply" | "retry" | "retry-uncommitted") {
            repository.expect_continue_node().once().withf(move |request| {
                request.node_id == "first" && request.execution == graph_view().node().expect("node").executions[0] && if scenario == "retry" { request.kind == GraphNodeContinuation::Retry } else if scenario == "retry-uncommitted" { request.kind == GraphNodeContinuation::RetryCommit } else { matches!(&request.kind, GraphNodeContinuation::Reply { message, .. } if message == "Rework output") }
            }).return_once(|_| Ok(true));
        }
        app.services
            .set_graph_repository(Arc::new(with_graph_defaults(repository)));
        let action = match scenario {
            "reply" => GraphViewAction::Continue(GraphNodeContinuation::Reply {
                attachments: Vec::new(),
                message: "Rework output".into(),
            }),
            "retry" | "retry-uncommitted" | "retry-succeeded" => {
                GraphViewAction::Continue(GraphNodeContinuation::Retry)
            }
            "unavailable" => GraphViewAction::Resume,
            _ => GraphViewAction::Cancel,
        };
        if scenario == "unavailable" {
            view.progress.as_mut().expect("progress").status =
                ag_session::ExecutionGraphStatus::Completed;
        }

        // Act
        let result = app.apply_graph_view_action(&view, action).await;

        // Assert
        assert_eq!(
            result.is_ok(),
            matches!(scenario, "cancel" | "reply" | "retry" | "retry-uncommitted"),
            "{scenario}: {result:?}"
        );
        if scenario == "progress-error" {
            assert!(result.expect_err("failed read").contains("Read failed"));
        } else if scenario == "retry-succeeded" {
            assert_eq!(result, Err(super::ACTION_UNAVAILABLE.to_string()));
        }
    }
}

#[tokio::test]
async fn inspector_refresh_and_exit_keep_errors_visible_and_restore_session() {
    for fail_read in [false, true] {
        // Arrange
        let (mut app, _directory) = new_test_app().await;
        let mut repository = MockGraphRepository::new();
        repository.expect_list_graphs().returning(move |_| {
            if fail_read {
                Err(unavailable())
            } else {
                Ok(Vec::new())
            }
        });
        app.services
            .set_graph_repository(Arc::new(with_graph_defaults(repository)));
        let restore = graph_view().restore;

        // Act: a stale dispatch after the inspector closes is harmless.
        execution_graph::handle(&mut app, KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE)).await;

        // Assert
        assert!(matches!(app.mode, AppMode::List));

        // Act
        app.open_graph_view(restore.clone()).await;
        execution_graph::handle(
            &mut app,
            KeyEvent::new(KeyCode::Char('r'), KeyModifiers::NONE),
        )
        .await;

        // Assert
        assert!(matches!(&app.mode, AppMode::ExecutionGraph(view)
            if view.notice.contains(if fail_read { "Read failed" } else { "View refreshed" })));

        // Act
        execution_graph::handle(&mut app, KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE)).await;

        // Assert
        assert!(
            matches!(app.mode, AppMode::View { session_id, scroll_offset }
            if session_id == restore.session_id && scroll_offset == restore.scroll_offset)
        );
    }
}

#[test]
fn first_node_choice_selects_the_first_listed_row_even_after_a_child() {
    // Arrange: `first` is a child of `second`, declared before it.
    let mut view = graph_view();
    view.graphs[0].nodes[0].parent_id = Some("second".into());
    let graph = view.graphs[0].clone();
    let progress = view.progress.clone();

    // Act
    let first = GraphNodeChoice::First.index(Some(&graph), progress.as_ref());
    let without_graph = GraphNodeChoice::First.index(None, progress.as_ref());
    let without_progress = GraphNodeChoice::First.index(Some(&graph), None);

    // Assert
    assert_eq!((first, without_graph, without_progress), (1, 0, 0));
}

#[tokio::test]
async fn d_reports_in_chat_why_a_parked_owners_worktree_stays() {
    // Arrange: `first` failed in its own worktree, which `second` starts
    // from; the project is a throwaway repository.
    let (mut app, directory) = new_test_app().await;
    let (repository, worktree, graph) = seed_parked_owner(&mut app, directory.path()).await;
    let db = app.services.db().clone();
    let mut view = inspector(&app).await;
    let offered = view.kept_worktree.clone();
    let transcript = session_transcript(&app);

    // Act: each discard returns at once; the chat hears how it ended.
    let mut admitted = vec![app.apply_graph_view_action(&view, discard(true)).await];
    app.services.wait_for_cleanup_tasks(None).await;
    let needed = replay(&transcript);
    withdraw_second(&db, &graph).await;
    app.load_graph_view(&mut view).await.expect("reload");
    branch_with_work(&repository, &worktree);
    // A retry of `first` works in the worktree while it runs, and then
    // leaves the owner parked on another execution than the one seen before.
    let before_retry = db
        .graphs()
        .progress("graph")
        .await
        .expect("progress")
        .expect("graph");
    let retried = retry_first(&db, &graph).await;
    admitted.push(
        app.discard_api_task_worktree(discard_request(&worktree, "first", &graph))
            .await
            .map_err(|error| error.to_string()),
    );
    app.services.wait_for_cleanup_tasks(None).await;
    let busy = replay(&transcript);
    db.graph_dispatch()
        .fail(&retried.record, "stopped again")
        .await
        .expect("failed");
    let stale = crate::app::SessionManager::discard_check(
        &app.services,
        &before_retry,
        &discard_request(&worktree, "first", &graph),
    )
    .await
    .expect("still its owner");
    crate::app::SessionManager::spawn_task_worktree_discard(
        &app.services,
        "sess".into(),
        (discard_request(&worktree, "first", &graph), stale),
        Some(std::sync::Arc::clone(&transcript)),
    );
    app.services.wait_for_cleanup_tasks(None).await;
    let moved_on = replay(&transcript);

    // Assert
    assert_eq!(
        offered,
        Some(crate::presentation::execution_graph::KeptWorktree {
            holds_commits: false,
            holds_uncommitted: false,
            id: worktree.clone(),
            session_ended: false,
        })
    );
    assert!(
        admitted.iter().all(Result::is_ok),
        "every discard was admitted"
    );
    assert!(
        needed.contains("need it: second; withdraw them or cancel the graph first"),
        "needed"
    );
    assert!(busy.contains("it is in use"), "busy");
    assert!(moved_on.contains("node first ran again"), "moved on");
}

#[tokio::test]
async fn d_discards_a_parked_owners_worktree_once_its_work_is_confirmed() {
    // Arrange: nothing needs `first`'s worktree, whose branch holds work.
    let (mut app, directory) = new_test_app().await;
    let (repository, worktree, graph) = seed_parked_owner(&mut app, directory.path()).await;
    let db = app.services.db().clone();
    withdraw_second(&db, &graph).await;
    branch_with_work(&repository, &worktree);
    let view = inspector(&app).await;
    let transcript = session_transcript(&app);

    // Act
    let mut admitted = Vec::new();
    for confirmed in [false, true] {
        admitted.push(app.apply_graph_view_action(&view, discard(confirmed)).await);
        app.services.wait_for_cleanup_tasks(None).await;
    }
    let decided = replay(&transcript);
    // Without the session's handles there is no chat to report to.
    record_ready(&db, &worktree).await;
    let sessions = std::mem::replace(
        &mut app.sessions,
        crate::test_support::session_manager_with_handles(
            Vec::new(),
            std::collections::HashMap::new(),
        )
        .into(),
    );
    admitted.push(app.apply_graph_view_action(&view, discard(true)).await);
    app.services.wait_for_cleanup_tasks(None).await;
    let removed_without_chat = db
        .task_worktrees()
        .load_task_worktree(&worktree)
        .await
        .expect("read")
        .is_none();
    app.sessions = sessions;
    admitted.push(app.apply_graph_view_action(&view, discard(true)).await);
    app.services.wait_for_cleanup_tasks(None).await;
    let gone = replay(&transcript);
    let foreign = app
        .discard_api_task_worktree(discard_request(&worktree, "second", &graph))
        .await;

    // Assert
    assert_eq!(
        view.kept_worktree
            .map(|kept| (kept.holds_commits, kept.holds_uncommitted)),
        Some((true, false))
    );
    assert!(
        admitted.iter().all(Result::is_ok),
        "every discard was admitted"
    );
    assert!(
        decided.contains("press d again and type discard"),
        "unconfirmed"
    );
    assert!(
        decided.contains("of node first (0 of 10 worktrees in use)"),
        "discarded"
    );
    assert!(removed_without_chat, "discarded without a chat");
    assert!(gone.contains("is already gone"), "gone");
    assert!(
        foreign
            .expect_err("not its owner")
            .to_string()
            .contains("Graph changed"),
        "not its owner"
    );
}

fn discard(confirmed: bool) -> GraphViewAction {
    GraphViewAction::DiscardWorktree { confirmed }
}

/// The inspector of `sess`, loaded.
pub(crate) async fn inspector(
    app: &crate::app::App,
) -> crate::presentation::execution_graph::GraphView {
    let mut view = crate::presentation::execution_graph::GraphView::new(
        crate::presentation::app_mode::ConfirmationViewMode {
            scroll_offset: None,
            session_id: "sess".into(),
        },
    );
    app.load_graph_view(&mut view).await.expect("load");

    view
}

pub(crate) fn session_transcript(
    app: &crate::app::App,
) -> std::sync::Arc<std::sync::Mutex<crate::domain::session_message::SessionTranscript>> {
    std::sync::Arc::clone(
        &app.sessions
            .session_handles_or_err("sess")
            .expect("handles")
            .transcript,
    )
}

pub(crate) fn replay(
    transcript: &std::sync::Mutex<crate::domain::session_message::SessionTranscript>,
) -> String {
    transcript
        .lock()
        .expect("transcript")
        .replay_text()
        .unwrap_or_default()
}

/// Seeds `sess` in a throwaway repository under `directory` with the graph
/// `graph` whose standalone `first` failed in its ready worktree, which
/// standalone `second` starts from. Returns the repository, that worktree,
/// and the graph.
pub(crate) async fn seed_parked_owner(
    app: &mut crate::app::App,
    directory: &std::path::Path,
) -> (
    std::path::PathBuf,
    ag_session::TaskWorktreeId,
    ag_session::ExecutionGraph,
) {
    let repository = directory.join("repository");
    crate::test_support::setup_test_git_repo(&repository);
    crate::app::execution_graph::tests::seed_session_in(
        &mut app.sessions,
        app.services.db(),
        repository.to_str().expect("UTF-8 path"),
    )
    .await;
    let worktree = ag_session::TaskWorktreeId::for_node(&"sess".into(), "graph", "first");
    let mut graph = crate::app::execution_graph::tests::graph();
    for node in &mut graph.nodes {
        node.env_id = ag_session::EnvId::TaskWorktree(ag_session::TaskWorktreeId::for_node(
            &"sess".into(),
            "graph",
            &node.id,
        ));
        node.definition.read_only = false;
        node.execution.workspace_access = ag_session::GraphWorkspaceAccess::ExclusiveWrite;
        node.execution.post_processing = ag_session::GraphPostProcessing::SessionWorkflow;
    }
    graph.nodes[1].inputs.clear();
    graph.nodes[1].dependencies[0].gate = ag_session::GraphCompletionGate::ExecutionSucceeded;
    let db = app.services.db().clone();
    db.graphs().save_graph(&graph, None).await.expect("graph");
    let first = crate::app::execution_graph::tests::claimed_dispatch(
        db.graph_dispatch()
            .claim(
                "graph",
                graph.revision,
                "first",
                "first-run",
                &ag_worker::GraphEnvLocation::Folder(directory.join("first")),
            )
            .await
            .expect("claim"),
    );
    db.task_worktrees()
        .fix_task_worktree_base(&worktree, "base-commit")
        .await
        .expect("base");
    db.task_worktrees()
        .mark_task_worktree_ready(&worktree)
        .await
        .expect("ready");
    db.graph_dispatch()
        .fail(&first.record, "stopped")
        .await
        .expect("failed");

    (repository, worktree, graph)
}

/// Records `worktree` of node `first` again as ready at `base-commit`.
async fn record_ready(
    db: &crate::infra::db::AppRepositories,
    worktree: &ag_session::TaskWorktreeId,
) {
    let records = db.task_worktrees();
    records
        .reserve_task_worktree(
            worktree,
            &crate::infra::db::TaskWorktreeOwner {
                graph_id: "graph".into(),
                node_id: "first".into(),
            },
            "main",
        )
        .await
        .expect("kept again");
    records
        .fix_task_worktree_base(worktree, "base-commit")
        .await
        .expect("base");
    records
        .mark_task_worktree_ready(worktree)
        .await
        .expect("ready");
}

/// The inspector's confirmed request to discard `worktree` as node
/// `node_id`'s of `graph`.
fn discard_request(
    worktree: &ag_session::TaskWorktreeId,
    node_id: &str,
    graph: &ag_session::ExecutionGraph,
) -> crate::app::command_gateway::DiscardTaskWorktreeRequest {
    crate::app::command_gateway::DiscardTaskWorktreeRequest {
        confirmed: true,
        graph: ag_session::GraphControlRequest {
            graph_id: graph.id.clone(),
            revision: graph.revision,
        },
        node_id: node_id.into(),
        worktree: worktree.clone(),
    }
}

/// Records a retry of `first`, the failed node of `graph`, and claims it.
async fn retry_first(
    db: &crate::infra::db::AppRepositories,
    graph: &ag_session::ExecutionGraph,
) -> ag_worker::GraphDispatch {
    let progress = db
        .graphs()
        .progress(&graph.id)
        .await
        .expect("progress")
        .expect("graph");
    db.graphs()
        .continue_node(&ag_session::ContinueGraphNodeRequest {
            action_id: uuid::Uuid::new_v4().to_string(),
            execution: progress.nodes[0].executions[0].clone(),
            graph_id: graph.id.clone(),
            kind: GraphNodeContinuation::Retry,
            node_id: "first".into(),
            revision: graph.revision,
        })
        .await
        .expect("retry");

    crate::app::execution_graph::tests::claimed_dispatch(
        db.graph_dispatch()
            .claim(
                &graph.id,
                graph.revision,
                "first",
                &uuid::Uuid::new_v4().to_string(),
                &ag_worker::GraphEnvLocation::Folder("first".into()),
            )
            .await
            .expect("claim"),
    )
}

/// Withdraws `second`, the unstarted node of `graph`.
async fn withdraw_second(
    db: &crate::infra::db::AppRepositories,
    graph: &ag_session::ExecutionGraph,
) {
    db.graphs()
        .withdraw_node(&ag_session::WithdrawGraphNodeRequest {
            action_id: "withdraw-second".into(),
            actor: "user".into(),
            graph: ag_session::GraphControlRequest {
                graph_id: "graph".into(),
                revision: graph.revision,
            },
            node_id: "second".into(),
        })
        .await
        .expect("withdrawn");
}

/// Creates the branch of `worktree` at the head of `repository`, which is
/// not the worktree's recorded base commit, so it holds work.
fn branch_with_work(repository: &std::path::Path, worktree: &ag_session::TaskWorktreeId) {
    let status = std::process::Command::new("git")
        .args(["branch", &worktree.branch()])
        .current_dir(repository)
        .status()
        .expect("git runs");
    assert!(status.success(), "git exited with {status}");
}

#[tokio::test]
async fn confirmed_cancels_record_the_running_standalone_owners_they_stop() {
    // Arrange: `first`, a standalone owner, runs; a proposal-only view has
    // no graph to cancel.
    let (app, _directory) = new_test_app().await;
    let mut view = crate::presentation::execution_graph::tests::parked_owner_view(false);
    view.progress.as_mut().expect("progress").nodes[0].status = GraphNodeStatus::Running;
    let mut node_cancel = view.clone();
    node_cancel.selected_node = 1;
    node_cancel.editor = Some(crate::presentation::execution_graph::GraphEditor {
        input: crate::domain::input::InputState::default(),
        kind: crate::presentation::execution_graph::GraphEditKind::CancelNode,
        needs_reconciliation: false,
    });
    let mut empty = view.clone();
    empty.graphs.clear();
    let kept = view.kept_worktree.clone().expect("kept").id;
    let execution = view.progress.as_ref().expect("progress").nodes[0].executions[0].clone();

    // Act: a node cancel of another node, then a graph cancel.
    app.confirm_worktree_cancels(&empty);
    app.confirm_worktree_cancels(&node_cancel);
    let after_other_node = app
        .services
        .task_worktree_ledger
        .confirms_cancel(&kept, &execution);
    app.confirm_worktree_cancels(&view);
    let after_graph = app
        .services
        .task_worktree_ledger
        .confirms_cancel(&kept, &execution);

    // Assert
    assert!(
        !after_other_node,
        "another node's cancel confirms nothing here"
    );
    assert!(after_graph, "the graph cancel confirms the running owner");
}

#[tokio::test]
async fn d_discards_a_kept_worktree_of_a_canceled_session_that_unstarted_nodes_named() {
    // Arrange: the session was canceled while `second`, which starts from
    // `first`'s worktree, never started; the branch holds work.
    let (mut app, directory) = new_test_app().await;
    let (repository, worktree, _graph) = seed_parked_owner(&mut app, directory.path()).await;
    let db = app.services.db().clone();
    branch_with_work(&repository, &worktree);
    db.sessions()
        .update_session_status_with_timing_at(
            "sess",
            &crate::domain::session::Status::Canceled.to_string(),
            0,
        )
        .await
        .expect("canceled");
    let view = inspector(&app).await;
    let transcript = session_transcript(&app);

    // Act
    let offered = view.can_discard_worktree();
    let admitted = app.apply_graph_view_action(&view, discard(true)).await;
    app.services.wait_for_cleanup_tasks(None).await;

    // Assert
    assert!(offered, "d is offered");
    assert!(admitted.is_ok(), "admitted");
    assert!(replay(&transcript).contains("Discarded"), "discarded");
    assert!(
        db.task_worktrees()
            .load_task_worktree(&worktree)
            .await
            .expect("read")
            .is_none(),
        "its place is free"
    );
}

#[tokio::test]
async fn the_inspector_lists_what_it_would_free_and_frees_it_once_confirmed() {
    // Arrange: one parked worktree whose tracked rules ignore a 2 MiB
    // `target/`, which Git then removes.
    let (mut app, _directory) = crate::test_support::new_test_app().await;
    crate::app::execution_graph::tests::seed_session(&mut app.sessions, app.services.db()).await;
    let worktree = ag_session::TaskWorktreeId::for_node(&"sess".into(), "graph", "first");
    let records = app.services.db().task_worktrees();
    records
        .reserve_task_worktree(
            &worktree,
            &crate::infra::db::TaskWorktreeOwner {
                graph_id: "graph".into(),
                node_id: "first".into(),
            },
            "main",
        )
        .await
        .expect("reservation");
    records
        .fix_task_worktree_base(&worktree, "base")
        .await
        .expect("base");
    records
        .mark_task_worktree_ready(&worktree)
        .await
        .expect("ready");
    let (fs_client, git_client) = parked_worktree_clients(&worktree);
    app.services.set_fs_client(std::sync::Arc::new(fs_client));
    app.services.set_git_client(std::sync::Arc::new(git_client));
    let mut view = crate::presentation::execution_graph::GraphView::new(
        crate::presentation::app_mode::ConfirmationViewMode {
            scroll_offset: None,
            session_id: "sess".into(),
        },
    );
    app.load_graph_view(&mut view).await.expect("load");
    let mut empty = view.clone();
    empty.restore.session_id = "missing".into();
    let wake = app.services.graph_wake.subscribe();

    // Act: `f` measures in the background, then a typo, then the word.
    app.mode = crate::presentation::app_mode::AppMode::ExecutionGraph(Box::new(empty));
    press(&mut app, crossterm::event::KeyCode::Char('f')).await;
    let measuring = inspector_notice(&app);
    apply_reclaim_offer_event(&mut app).await;
    let nothing = inspector_notice(&app);
    app.mode = crate::presentation::app_mode::AppMode::ExecutionGraph(Box::new(view));
    press(&mut app, crossterm::event::KeyCode::Char('f')).await;
    apply_reclaim_offer_event(&mut app).await;
    let listing = render_inspector(&app);
    type_text(&mut app, "reclain").await;
    press(&mut app, crossterm::event::KeyCode::Enter).await;
    let after_typo = render_inspector(&app);
    press(&mut app, crossterm::event::KeyCode::Backspace).await;
    type_text(&mut app, "m").await;
    press(&mut app, crossterm::event::KeyCode::Enter).await;
    app.services.wait_for_cleanup_tasks(None).await;
    let admitted = inspector_notice(&app);
    let offer = crate::domain::graph_resource::ReclaimOffer {
        omitted: 0,
        targets: vec![crate::domain::graph_resource::ReclaimTarget {
            directories: vec![crate::domain::graph_resource::ReclaimDirectory {
                path: "target/".into(),
                size: crate::domain::graph_resource::MeasuredSize {
                    bytes: 2 << 20,
                    is_lower_bound: false,
                },
            }],
            worktree: worktree.clone(),
        }],
    };
    crate::app::SessionManager::spawn_reclaim(&app.services, "sess", offer, None);
    app.services.wait_for_cleanup_tasks(None).await;

    // Assert
    assert_eq!(measuring, "Measuring what can be freed...");
    assert!(nothing.starts_with("Nothing to free"), "nothing to list");
    assert!(listing.contains("target/ 2 MiB") && listing.contains("Total: 2 MiB"));
    assert!(listing.contains("delete the 1 directory in 1 worktree listed below"));
    assert!(after_typo.contains("Type reclaim to confirm deleting the directories listed"));
    assert!(
        after_typo.contains("target/ 2 MiB"),
        "a typo keeps the listing on screen"
    );
    assert_eq!(
        admitted,
        "Freeing the listed directories; the chat says what went."
    );
    assert!(wake.has_changed().expect("wake channel"), "graphs wake");
}

/// Presses `code` in the inspector of `app`.
pub(crate) async fn press(app: &mut crate::app::App, code: crossterm::event::KeyCode) {
    crate::runtime::mode::execution_graph::handle(
        app,
        crossterm::event::KeyEvent::new(code, crossterm::event::KeyModifiers::NONE),
    )
    .await;
}

/// Types `text` into the inspector of `app`.
async fn type_text(app: &mut crate::app::App, text: &str) {
    for character in text.chars() {
        press(app, crossterm::event::KeyCode::Char(character)).await;
    }
}

/// Applies app events until the background listing of what can be freed
/// arrives.
async fn apply_reclaim_offer_event(app: &mut crate::app::App) {
    loop {
        let event = app.next_app_event().await.expect("app event");
        let is_offer = matches!(event, crate::app::AppEvent::ReclaimOfferLoaded(..));
        app.apply_single_app_event(event).await;
        if is_offer {
            return;
        }
    }
}

/// Draws the inspector of `app` as the terminal would, returning its text.
pub(crate) fn render_inspector(app: &crate::app::App) -> String {
    let crate::presentation::app_mode::AppMode::ExecutionGraph(view) = &app.mode else {
        return String::new();
    };
    let markdown = crate::ui::markdown::MarkdownRenderCache::default();
    let mut terminal =
        ratatui::Terminal::new(ratatui::backend::TestBackend::new(200, 40)).expect("terminal");
    terminal
        .draw(|frame| {
            crate::ui::page::execution_graph::render(frame, frame.area(), view, &markdown);
        })
        .expect("render");

    terminal
        .backend()
        .buffer()
        .content
        .iter()
        .map(ratatui::buffer::Cell::symbol)
        .collect()
}

/// The inspector's notice in `app`'s mode.
pub(crate) fn inspector_notice(app: &crate::app::App) -> String {
    match &app.mode {
        crate::presentation::app_mode::AppMode::ExecutionGraph(view) => view.notice.clone(),
        _ => String::new(),
    }
}

/// Filesystem and Git that show `worktree` parked and clean, with a 2 MiB
/// `target/` its tracked rules ignore, which Git removes once asked.
fn parked_worktree_clients(
    worktree: &ag_session::TaskWorktreeId,
) -> (crate::infra::fs::MockFsClient, ag_git::MockGitClient) {
    let mut fs_client = crate::infra::fs::MockFsClient::new();
    fs_client.expect_is_dir().returning(|_| true);
    fs_client.expect_is_symlink().returning(|_| false);
    fs_client.expect_directory_size().returning(|_, _| {
        Box::pin(async {
            Ok(crate::infra::fs::DirectorySize {
                holds_repository: false,
                bytes: 2 << 20,
                is_lower_bound: false,
            })
        })
    });
    let mut git_client = ag_git::MockGitClient::new();
    let branch = worktree.branch();
    git_client
        .expect_detect_git_info()
        .returning(move |_| Box::pin(std::future::ready(Some(branch.clone()))));
    git_client
        .expect_main_checkout_working_tree()
        .returning(|_| Box::pin(async { Ok(None) }));
    git_client
        .expect_is_worktree_clean()
        .returning(|_| Box::pin(async { Ok(true) }));
    git_client
        .expect_tracked_rule_ignored_directories()
        .returning(|_| Box::pin(async { Ok(vec!["target/".to_string()]) }));
    // Git removes what it is asked the first time, and stops early with
    // nothing removed after that.
    let cleans = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    git_client
        .expect_clean_ignored()
        .returning(move |_, paths| {
            let first = cleans.fetch_add(1, std::sync::atomic::Ordering::SeqCst) == 0;
            Box::pin(async move {
                ag_git::IgnoredClean {
                    is_complete: first,
                    // A nested repository kept the directory, so Git reports
                    // only an entry inside it.
                    removed: if first {
                        paths
                    } else {
                        vec!["target/child".to_string()]
                    },
                }
            })
        });

    (fs_client, git_client)
}

#[tokio::test]
async fn a_listing_reaches_only_the_inspector_still_waiting_for_it() {
    // Arrange: an offer for `sess`, while the list shows, then while an
    // inspector of `sess` is not measuring, then one of another session.
    let (mut app, _directory) = new_test_app().await;
    let offer = crate::domain::graph_resource::ReclaimOffer::default();
    let mut idle = graph_view();
    idle.restore.session_id = "sess".into();
    let mut other = idle.clone();
    other.restore.session_id = "other".into();
    other.reclaim_loading = true;

    // Act
    app.mode = AppMode::List;
    app.apply_reclaim_offer(&"sess".into(), offer.clone());
    let list_left = matches!(app.mode, AppMode::List);
    app.mode = AppMode::ExecutionGraph(Box::new(idle));
    app.apply_reclaim_offer(&"sess".into(), offer.clone());
    let idle_notice = match &app.mode {
        AppMode::ExecutionGraph(view) => view.notice.clone(),
        _ => "changed".into(),
    };
    app.mode = AppMode::ExecutionGraph(Box::new(other));
    app.apply_reclaim_offer(&"sess".into(), offer);
    let other_waits = match &app.mode {
        AppMode::ExecutionGraph(view) => view.reclaim_loading,
        _ => false,
    };

    // Assert
    assert!(list_left);
    assert_eq!(idle_notice, "");
    assert!(other_waits, "another session's inspector keeps waiting");
}

#[tokio::test]
async fn a_confirmation_never_drawn_whole_deletes_nothing_and_keeps_its_listing() {
    // Arrange: the confirmation is open, but no frame drew its listing.
    let (mut app, _directory) = new_test_app().await;
    let wake = app.services.graph_wake.subscribe();
    let mut view = graph_view();
    view.task_worktrees.worktrees = vec![(
        ag_session::TaskWorktreeId::for_node(&"sess".into(), "graph", "first"),
        None,
    )];
    view.reclaim_offer = Some(single_reclaim_offer());
    view.editor = Some(crate::presentation::execution_graph::GraphEditor {
        input: crate::domain::input::InputState::with_text("reclaim".into()),
        kind: crate::presentation::execution_graph::GraphEditKind::ReclaimSpace,
        needs_reconciliation: false,
    });
    app.mode = AppMode::ExecutionGraph(Box::new(view));

    // Act
    press(&mut app, crossterm::event::KeyCode::Enter).await;
    app.services.wait_for_cleanup_tasks(None).await;

    // Assert
    let view = match &app.mode {
        AppMode::ExecutionGraph(view) => Some(view),
        _ => None,
    }
    .expect("inspector");
    assert!(view.notice.starts_with("Make the terminal taller"));
    assert_eq!(
        view.editor.as_ref().map(|editor| editor.kind),
        Some(crate::presentation::execution_graph::GraphEditKind::ReclaimSpace),
        "the confirmation stays open"
    );
    assert!(view.reclaim_offer.is_some(), "the listing stays armed");
    assert!(
        !wake.has_changed().expect("wake channel"),
        "nothing was freed"
    );
}

#[tokio::test]
async fn freeing_stops_quietly_once_a_worktree_made_room_and_lists_largest_first() {
    // Arrange: two parked worktrees each list `target/` and a larger
    // `dist/`; the volume has the room once the first is freed.
    let (mut app, _directory) = new_test_app().await;
    crate::app::execution_graph::tests::seed_session(&mut app.sessions, app.services.db()).await;
    let first = ready_task_worktree(&app, "first").await;
    let second = ready_task_worktree(&app, "second").await;
    let (mut fs_client, mut git_client) = parked_worktree_clients(&first);
    let checks = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    fs_client.checkpoint();
    fs_client.expect_is_dir().returning(|_| true);
    fs_client.expect_is_symlink().returning(|_| false);
    fs_client.expect_directory_size().returning(|path, _| {
        let bytes = if path.ends_with("dist") {
            3 << 20
        } else {
            2 << 20
        };
        Box::pin(async move {
            Ok(crate::infra::fs::DirectorySize {
                bytes,
                holds_repository: false,
                is_lower_bound: false,
            })
        })
    });
    let room_checks = std::sync::Arc::clone(&checks);
    fs_client.expect_available_space().returning(move |_| {
        let check = room_checks.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        Box::pin(async move { Ok(if check == 0 { 0 } else { u64::MAX }) })
    });
    git_client.checkpoint();
    let branches = [first.branch(), second.branch()];
    git_client
        .expect_detect_git_info()
        .returning(move |folder| {
            let branch = branches
                .iter()
                .find(|branch| folder.to_string_lossy().ends_with(&branch[3..]))
                .cloned();
            Box::pin(std::future::ready(branch))
        });
    git_client
        .expect_main_checkout_working_tree()
        .returning(|_| Box::pin(async { Ok(None) }));
    git_client
        .expect_is_worktree_clean()
        .returning(|_| Box::pin(async { Ok(true) }));
    git_client
        .expect_tracked_rule_ignored_directories()
        .returning(|_| Box::pin(async { Ok(vec!["target/".to_string(), "dist/".to_string()]) }));
    let cleans = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let clean_count = std::sync::Arc::clone(&cleans);
    git_client
        .expect_clean_ignored()
        .returning(move |_, paths| {
            clean_count.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            Box::pin(async move {
                ag_git::IgnoredClean {
                    is_complete: true,
                    removed: paths,
                }
            })
        });
    app.services.set_fs_client(std::sync::Arc::new(fs_client));
    app.services.set_git_client(std::sync::Arc::new(git_client));

    // Act
    let offer = crate::app::SessionManager::reclaim_offer(&app.services, "sess").await;
    crate::app::SessionManager::spawn_reclaim(&app.services, "sess", offer.clone(), Some(1));
    app.services.wait_for_cleanup_tasks(None).await;

    // Assert
    let first_paths = offer.targets[0]
        .directories
        .iter()
        .map(|directory| directory.path.as_str())
        .collect::<Vec<_>>();
    assert_eq!(first_paths, ["dist/", "target/"], "largest first");
    assert_eq!(offer.targets.len(), 2);
    assert_eq!(
        cleans.load(std::sync::atomic::Ordering::SeqCst),
        1,
        "the second worktree stays once there is room"
    );
}

/// Records the ready worktree of node `node_id` of `sess`.
async fn ready_task_worktree(app: &crate::app::App, node_id: &str) -> ag_session::TaskWorktreeId {
    let worktree = ag_session::TaskWorktreeId::for_node(&"sess".into(), "graph", node_id);
    let records = app.services.db().task_worktrees();
    records
        .reserve_task_worktree(
            &worktree,
            &crate::infra::db::TaskWorktreeOwner {
                graph_id: "graph".into(),
                node_id: node_id.into(),
            },
            "main",
        )
        .await
        .expect("reservation");
    records
        .fix_task_worktree_base(&worktree, "base")
        .await
        .expect("base");
    records
        .mark_task_worktree_ready(&worktree)
        .await
        .expect("ready");

    worktree
}

/// An offer of one 2 MiB `target/` in the worktree of node `first`.
fn single_reclaim_offer() -> crate::domain::graph_resource::ReclaimOffer {
    crate::domain::graph_resource::ReclaimOffer {
        omitted: 0,
        targets: vec![crate::domain::graph_resource::ReclaimTarget {
            directories: vec![crate::domain::graph_resource::ReclaimDirectory {
                path: "target/".into(),
                size: crate::domain::graph_resource::MeasuredSize {
                    bytes: 2 << 20,
                    is_lower_bound: false,
                },
            }],
            worktree: ag_session::TaskWorktreeId::for_node(&"sess".into(), "graph", "first"),
        }],
    }
}

#[tokio::test]
async fn a_worktree_that_cannot_be_read_keeps_its_last_size() {
    // Arrange: a ready worktree whose folder cannot be inspected.
    let (mut app, _directory) = new_test_app().await;
    crate::app::execution_graph::tests::seed_session(&mut app.sessions, app.services.db()).await;
    let worktree = ready_task_worktree(&app, "first").await;
    let mut fs_client = crate::infra::fs::MockFsClient::new();
    fs_client.expect_directory_size().returning(|_, _| {
        Box::pin(async {
            Err(crate::infra::fs::FsError::Io(std::io::Error::from(
                std::io::ErrorKind::PermissionDenied,
            )))
        })
    });
    app.services.set_fs_client(std::sync::Arc::new(fs_client));

    // Act
    crate::app::SessionManager::measure_task_worktrees(&app.services, "sess");
    app.services.wait_for_cleanup_tasks(None).await;
    let usage = crate::app::SessionManager::task_worktree_usage(&app.services, "sess").await;

    // Assert
    assert_eq!(usage.used(), 1);
    assert_eq!(
        usage.size_of(&worktree),
        None,
        "an unreadable folder stays unmeasured"
    );
}
