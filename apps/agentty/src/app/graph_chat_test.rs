//! Graph sidebar loading unit tests for the visible session.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use ag_session::{ExecutionGraphStatus, GraphNodeStatus, GraphProposalApproval, test_support};
use ag_store::{DbError, MockGraphProposalRepository, MockGraphRepository};

use crate::domain::session::SessionId;
use crate::presentation::app_mode::AppMode;
use crate::presentation::execution_graph::outputs_awaiting_acceptance;
use crate::presentation::execution_graph::tests::{acceptance_gated_view, graph_view};
use crate::presentation::graph_chat::{GraphChatRead, GraphChatSnapshot};
use crate::test_support::new_test_app;

#[tokio::test]
async fn graph_sidebar_loads_saved_proposals_only_for_the_visible_session() {
    // Arrange
    let (mut app, _directory) = new_test_app().await;
    let session_id = SessionId::from("graph-chat");
    app.services
        .db()
        .sessions()
        .insert_session(
            &session_id,
            "gpt-6.1-sol",
            "main",
            "Review",
            app.active_project_id(),
        )
        .await
        .expect("session");
    let proposal = test_support::graph_proposal_state("proposal", &session_id);
    app.services
        .db()
        .graph_proposals()
        .create(&proposal)
        .await
        .expect("proposal");
    app.mode = AppMode::View {
        session_id: session_id.clone(),
        scroll_offset: None,
    };

    // Act / Assert
    assert!(app.refresh_graph_chat_if_needed().await);
    assert_eq!(
        app.graph_chat
            .snapshot(&session_id)
            .expect("graph snapshot")
            .proposal,
        proposal
    );
    assert!(!app.refresh_graph_chat_if_needed().await);
    app.mode = AppMode::List;
    assert!(!app.refresh_graph_chat_if_needed().await);
    app.mode = AppMode::View {
        session_id: "other".into(),
        scroll_offset: None,
    };
    assert!(!app.refresh_graph_chat_if_needed().await);
    assert!(app.graph_chat.snapshot("other").is_none());
}

#[tokio::test]
async fn generating_graph_sidebar_drives_periodic_redraws_for_its_session() {
    // Arrange
    let (mut app, _directory) = new_test_app().await;
    let mut snapshot = GraphChatSnapshot {
        error: None,
        graphs: Vec::new(),
        progress: None,
        proposal: test_support::graph_proposal_state("proposal", "session"),
    };
    app.mode = AppMode::View {
        session_id: "session".into(),
        scroll_offset: None,
    };
    let now = app.services.clock().now_instant();
    app.graph_chat
        .complete("session".into(), 1, now, Ok(read(snapshot.clone())));

    // Act
    let generating_ticks = app.has_visible_tick_driven_ui();
    snapshot.proposal.version.is_cancelled = true;
    app.graph_chat
        .complete("session".into(), 1, now, Ok(read(snapshot)));
    let cancelled_ticks = app.has_visible_tick_driven_ui();

    // Assert
    assert!(generating_ticks);
    assert!(!cancelled_ticks);
}

/// A read with the sidebar `snapshot` and no waiting items.
fn read(snapshot: GraphChatSnapshot) -> GraphChatRead {
    GraphChatRead {
        confirmation: None,
        is_orchestrated: false,
        replies: Vec::new(),
        snapshot: Some(snapshot),
    }
}

/// A graph repository listing the inspector fixture's graph, unlabeled,
/// whose progress reads return `progress`.
fn listed_graph(
    progress: fn() -> Result<Option<ag_session::ExecutionGraphProgress>, DbError>,
) -> MockGraphRepository {
    let graph = graph_view().graphs[0].clone();
    let mut graphs = MockGraphRepository::new();
    graphs
        .expect_list_graphs()
        .returning(move |_| Ok(vec![graph.clone()]));
    graphs
        .expect_graph_labels()
        .returning(|_| Ok(BTreeMap::new()));
    graphs.expect_progress().returning(move |_| progress());

    graphs
}

#[tokio::test]
async fn graph_sidebar_reads_launched_graphs_and_reports_repository_failures() {
    // Arrange
    let (mut app, _directory) = new_test_app().await;
    let mut proposal = test_support::graph_proposal_state("proposal", "session");
    proposal.version.approval = Some(GraphProposalApproval {
        graph_id: "graph".into(),
        limits: proposal.limits.clone(),
        version: 1,
    });
    let mut proposals = MockGraphProposalRepository::new();
    let latest = proposal.clone();
    proposals
        .expect_latest()
        .returning(move |_| Ok(Some(latest.clone())));
    proposals
        .expect_list()
        .returning(move |_| Ok(vec![proposal.clone()]));
    app.services
        .set_graph_proposal_repository(Arc::new(proposals));
    app.services
        .set_graph_repository(Arc::new(listed_graph(|| Ok(None))));

    // Act / Assert
    let read = app
        .load_graph_chat(&"session".into())
        .await
        .expect("graph load");
    let snapshot = read.snapshot.expect("proposal");
    assert_eq!(read.replies, Vec::new());
    assert!(snapshot.proposal.version.approval.is_some());
    assert!(snapshot.progress.is_none());
    assert_eq!(snapshot.graphs.len(), 1);
    assert_eq!(snapshot.graphs[0].graph.id, "graph");

    // Arrange
    app.services.set_graph_repository(Arc::new(listed_graph(|| {
        Err(DbError::InvalidData {
            entity: "graph",
            reason: "offline".into(),
        })
    })));

    // Act / Assert
    assert!(
        app.load_graph_chat(&"session".into())
            .await
            .expect_err("failed progress read")
            .contains("offline")
    );

    // Arrange
    app.services
        .set_graph_repository(Arc::new(listed_graph(|| Ok(None))));
    let mut proposals = MockGraphProposalRepository::new();
    proposals.expect_latest().times(1).returning(|_| {
        Err(DbError::InvalidData {
            entity: "proposal",
            reason: "offline".into(),
        })
    });
    app.services
        .set_graph_proposal_repository(Arc::new(proposals));

    // Act / Assert
    assert!(
        app.load_graph_chat(&"session".into())
            .await
            .expect_err("failed proposal read")
            .contains("offline")
    );
}

/// The repository failure every failing read in these tests reports.
fn offline() -> DbError {
    DbError::InvalidData {
        entity: "graph",
        reason: "offline".into(),
    }
}

/// Whether the next call of read `name` fails: only when `name` is the
/// `failing` read and it already answered `ok` calls.
fn fails_after(
    failing: &'static str,
    name: &'static str,
    ok: usize,
) -> impl Fn() -> bool + Send + 'static {
    let calls = AtomicUsize::new(0);

    move || failing == name && calls.fetch_add(1, Ordering::SeqCst) >= ok
}

#[tokio::test]
async fn graph_sidebar_reports_each_failed_read() {
    // Arrange: the waiting items and the sidebar share one read of the
    // latest proposal, the graph list, and the graph's progress. Naming the
    // waiting items reads the proposal list and the labels once before the
    // sidebar reads them again, so those two fail only on the second read.
    let mut proposal = test_support::graph_proposal_state("proposal", "session");
    proposal.version.approval = Some(GraphProposalApproval {
        graph_id: "graph".into(),
        limits: proposal.limits.clone(),
        version: 1,
    });
    let graph = graph_view().graphs[0].clone();
    for (failing, read) in [
        ("latest", "latest proposal"),
        ("list", "proposal list"),
        ("labels", "labels"),
        ("graphs", "graph list"),
        ("progress", "progress"),
    ] {
        let (mut app, _directory) = new_test_app().await;
        let mut proposals = MockGraphProposalRepository::new();
        let (latest, listed) = (proposal.clone(), proposal.clone());
        let fails = fails_after(failing, "latest", 0);
        proposals.expect_latest().returning(move |_| {
            if fails() {
                return Err(offline());
            }

            Ok(Some(latest.clone()))
        });
        let fails = fails_after(failing, "list", 1);
        proposals.expect_list().returning(move |_| {
            if fails() {
                return Err(offline());
            }

            Ok(vec![listed.clone()])
        });
        let mut graphs = MockGraphRepository::new();
        let listed_graph = graph.clone();
        let fails = fails_after(failing, "graphs", 0);
        graphs.expect_list_graphs().returning(move |_| {
            if fails() {
                return Err(offline());
            }

            Ok(vec![listed_graph.clone()])
        });
        let fails = fails_after(failing, "labels", 1);
        graphs.expect_graph_labels().returning(move |_| {
            if fails() {
                return Err(offline());
            }

            Ok(BTreeMap::new())
        });
        let fails = fails_after(failing, "progress", 0);
        graphs.expect_progress().returning(move |_| {
            if fails() {
                return Err(offline());
            }

            Ok(None)
        });
        app.services
            .set_graph_proposal_repository(Arc::new(proposals));
        app.services.set_graph_repository(Arc::new(graphs));

        // Act
        let error = app
            .load_graph_chat(&"session".into())
            .await
            .expect_err(read);

        // Assert
        assert!(error.contains("offline"), "{read}: {error}");
        assert_eq!(
            error.starts_with("Graph proposal: "),
            failing == "latest",
            "{read}: {error}"
        );
    }
}

/// The store settles a node while the sidebar loads: every progress read
/// after the first finds its output awaiting acceptance.
#[tokio::test]
async fn a_node_settling_during_a_refresh_never_shows_an_output_that_n_cannot_reach() {
    // Arrange
    let (mut app, _directory) = new_test_app().await;
    let session_id = SessionId::from("session");
    let view = acceptance_gated_view();
    let graph = view.graphs[0].clone();
    let settled = view.progress.expect("progress");
    let mut running = settled.clone();
    running.status = ExecutionGraphStatus::Running;
    running.nodes[0].status = GraphNodeStatus::Running;
    running.nodes[0].results.clear();
    let mut proposal = test_support::graph_proposal_state("proposal", &session_id);
    proposal.version.approval = Some(GraphProposalApproval {
        graph_id: graph.id.clone(),
        limits: proposal.limits.clone(),
        version: 1,
    });
    let mut proposals = MockGraphProposalRepository::new();
    let (latest, listed) = (proposal.clone(), proposal);
    proposals
        .expect_latest()
        .returning(move |_| Ok(Some(latest.clone())));
    proposals
        .expect_list()
        .returning(move |_| Ok(vec![listed.clone()]));
    let mut graphs = MockGraphRepository::new();
    graphs
        .expect_list_graphs()
        .returning(move |_| Ok(vec![graph.clone()]));
    graphs
        .expect_graph_labels()
        .returning(|_| Ok(BTreeMap::new()));
    graphs.expect_load_result().returning(|_| Ok(None));
    let reads = AtomicUsize::new(0);
    graphs.expect_progress().returning(move |_| {
        if reads.fetch_add(1, Ordering::SeqCst) == 0 {
            return Ok(Some(running.clone()));
        }

        Ok(Some(settled.clone()))
    });
    app.services
        .set_graph_proposal_repository(Arc::new(proposals));
    app.services.set_graph_repository(Arc::new(graphs));

    // Act
    let mut shown = Vec::new();
    for _ in 0..2 {
        let mut read = app.load_graph_chat(&session_id).await.expect("graph load");
        read.is_orchestrated = true;
        let progress = read
            .snapshot
            .as_ref()
            .and_then(|snapshot| snapshot.progress.as_ref())
            .expect("progress");
        let awaiting = outputs_awaiting_acceptance(progress).len();
        let now = app.services.clock().now_instant();
        app.graph_chat
            .complete(session_id.clone(), 1, now, Ok(read));
        shown.push((awaiting, app.graph_chat.choose_next_reply(&session_id)));
    }

    // Assert: `n` moves the reply exactly when the sidebar shows the output.
    assert_eq!(shown, [(0, false), (1, true)]);
}

#[tokio::test]
async fn graph_sidebar_lists_only_launched_graphs_and_says_whose_outputs_take_replies() {
    // Arrange: a proposal launched `graph`, which is paused, and a newer
    // graph started without one also exists.
    let (mut app, _directory) = new_test_app().await;
    let mut proposal = test_support::graph_proposal_state("proposal", "session");
    proposal.version.approval = Some(GraphProposalApproval {
        graph_id: "graph".into(),
        limits: proposal.limits.clone(),
        version: 1,
    });
    let mut proposals = MockGraphProposalRepository::new();
    let (latest, listed) = (proposal.clone(), proposal);
    proposals
        .expect_latest()
        .returning(move |_| Ok(Some(latest.clone())));
    proposals
        .expect_list()
        .returning(move |_| Ok(vec![listed.clone()]));
    let view = graph_view();
    let launched = view.graphs[0].clone();
    let mut started = launched.clone();
    started.id = "started".into();
    let mut paused = view.progress.expect("progress");
    paused.status = ag_session::ExecutionGraphStatus::Paused;
    let mut graphs = MockGraphRepository::new();
    graphs
        .expect_list_graphs()
        .returning(move |_| Ok(vec![launched.clone(), started.clone()]));
    graphs
        .expect_graph_labels()
        .returning(|_| Ok(BTreeMap::new()));
    graphs
        .expect_progress()
        .returning(move |_| Ok(Some(paused.clone())));
    graphs
        .expect_task_question_message()
        .returning(|_| Ok(None));
    graphs.expect_load_result().returning(|_| Ok(None));
    app.services
        .set_graph_proposal_repository(Arc::new(proposals));
    app.services.set_graph_repository(Arc::new(graphs));

    // Act
    let read = app
        .load_graph_chat(&"session".into())
        .await
        .expect("graph load");

    // Assert: `graph` is an older paused graph, so its outputs need a resume.
    let snapshot = read.snapshot.expect("proposal");
    assert_eq!(snapshot.graphs.len(), 1);
    assert_eq!(snapshot.graphs[0].name, "graph 1");
    assert!(!snapshot.graphs[0].outputs_reachable);
}

#[tokio::test]
async fn notices_name_a_graph_by_its_identity_when_the_names_cannot_be_read() {
    // Arrange
    let (mut app, _directory) = new_test_app().await;
    let mut graphs = MockGraphRepository::new();
    graphs
        .expect_list_graphs()
        .times(1)
        .returning(|_| Err(offline()));
    graphs.expect_list_graphs().returning(|_| Ok(Vec::new()));
    graphs.expect_graph_labels().returning(|_| Err(offline()));
    app.services.set_graph_repository(Arc::new(graphs));

    // Act: the graph list fails, then the labels do.
    let unlisted = app.services.graph_name("session", "graph").await;
    let unlabeled = app.services.graph_name("session", "graph").await;

    // Assert
    assert_eq!(unlisted, "graph");
    assert_eq!(unlabeled, "graph");
}
