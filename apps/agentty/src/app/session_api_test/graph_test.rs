//! Session API graph tests: the graph summary a session snapshot carries.

use std::sync::Arc;

use ag_protocol::{GraphProposalOutcome, GraphProposalResponse};
use ag_session::{
    ExecutionGraph, ExecutionGraphProgress, ExecutionGraphStatus, ForgeKind, GraphProposalApproval,
    GraphProposalState, GraphProposalVersionOutcome, NodePullRequestState,
    SessionGraphProposalPhase, SessionId, StartExecutionGraphRequest, TaskWorktreeId,
};
use ag_store::{
    DbError, MockGraphProposalRepository, MockGraphRepository, NodePublishIntent,
    NodePullRequestFound,
};

use super::support::request_session;
use crate::app::App;
use crate::app::execution_graph::tests::seed_session;
use crate::app::graph_node_reply::tests::with_graph_defaults;
use crate::presentation::execution_graph::tests::acceptance_gated_view;
use crate::test_support::new_test_app;

const COMMIT: &str = "1111111111111111111111111111111111111111";
const PULL_REQUEST: &str = "https://github.com/acme/repo/pull/12";

/// The acceptance-gated graph `graph` of `sess`: `first` succeeded with a
/// validated `response` that `second` waits to see accepted.
fn gated_graph() -> (ExecutionGraph, ExecutionGraphProgress) {
    let view = acceptance_gated_view();

    (
        view.graphs[0].clone(),
        view.progress.expect("gated progress"),
    )
}

/// The latest proposal of `sess`, resolved to `graph` and approved.
fn approved_proposal(graph: &ExecutionGraph) -> GraphProposalState {
    let mut state = ag_session::test_support::graph_proposal_state("preview", "sess");
    state.version.outcome = GraphProposalVersionOutcome::Generated {
        launch: Some(Box::new(StartExecutionGraphRequest {
            graph: graph.clone(),
            provider_call_limits: std::collections::BTreeMap::new(),
        })),
        response: GraphProposalResponse {
            outcome: GraphProposalOutcome::Proposal {
                proposal: ag_session::test_support::graph_proposal(),
            },
        },
    };
    state.version.approval = Some(GraphProposalApproval {
        graph_id: graph.id.clone(),
        limits: state.limits.clone(),
        version: 1,
    });

    state
}

/// Serves `proposal` as the latest and only proposal of every session.
fn serve_proposal(app: &mut App, proposal: Option<GraphProposalState>) {
    let mut proposals = MockGraphProposalRepository::new();
    let listed = proposal.clone().into_iter().collect::<Vec<_>>();
    proposals
        .expect_latest()
        .returning(move |_| Ok(proposal.clone()));
    proposals
        .expect_list()
        .returning(move |_| Ok(listed.clone()));
    app.services
        .set_graph_proposal_repository(Arc::new(proposals));
}

/// Serves `graphs` for every session, each with the progress `progress`
/// returns.
fn serve_graphs(
    app: &mut App,
    graphs: Vec<ExecutionGraph>,
    progress: impl Fn(&str) -> Option<ExecutionGraphProgress> + Send + Sync + 'static,
) {
    let mut repository = MockGraphRepository::new();
    repository
        .expect_list_graphs()
        .returning(move |_| Ok(graphs.clone()));
    repository
        .expect_progress()
        .returning(move |graph_id| Ok(progress(graph_id)));
    app.services
        .set_graph_repository(Arc::new(with_graph_defaults(repository)));
}

/// Records that the host published the worktree of `node` as `#12`, an open
/// draft, and then what `state` says: still open, or merged.
async fn publish(app: &App, node: &str, state: NodePullRequestState) {
    let worktree = TaskWorktreeId::for_node(&"sess".into(), "graph", node);
    let records = app.services.db().node_pull_requests();
    records
        .begin_node_publish(
            &NodePublishIntent {
                worktree: worktree.clone(),
                generation: 1,
                graph_id: "graph".into(),
                node_id: node.into(),
                remote_name: "origin".into(),
                head_branch: worktree.branch(),
                base_branch: "main".into(),
                base_worktree: None,
                intended_commit: COMMIT.into(),
            },
            None,
        )
        .await
        .expect("intent");
    records
        .record_node_pushed(&worktree, 1, COMMIT)
        .await
        .expect("pushed");
    records
        .record_node_pull_request_found(
            &worktree,
            1,
            &NodePullRequestFound {
                display_id: "#12".into(),
                forge_kind: ForgeKind::GitHub,
                web_url: PULL_REQUEST.into(),
                title: "Add first".into(),
                is_draft: true,
            },
            NodePullRequestState::Open,
        )
        .await
        .expect("found");
    if state == NodePullRequestState::Merged {
        records
            .record_node_pull_request_finished(&worktree, 1, state)
            .await
            .expect("finished");
    }
}

#[tokio::test]
async fn runtime_backend_reports_no_graph_for_a_session_without_proposals() {
    // Arrange
    let (mut app, _directory) = new_test_app().await;
    seed_session(&mut app.sessions, app.services.db()).await;

    // Act
    let session = request_session(&mut app, SessionId::from("sess"))
        .await
        .expect("session should load")
        .expect("session should exist");

    // Assert
    assert_eq!(session.graph, None);
}

#[tokio::test]
async fn runtime_backend_summarizes_the_approved_graph_in_the_session_snapshot() {
    // Arrange
    let (mut app, _directory) = new_test_app().await;
    seed_session(&mut app.sessions, app.services.db()).await;
    let (graph, progress) = gated_graph();
    serve_proposal(&mut app, Some(approved_proposal(&graph)));
    serve_graphs(&mut app, vec![graph], move |_| Some(progress.clone()));

    // Act
    let session = request_session(&mut app, SessionId::from("sess"))
        .await
        .expect("session should load")
        .expect("session should exist");

    // Assert
    // Without a live driver the gated graph reads as paused, as in the
    // terminal's sidebar.
    let summary = session.graph.expect("graph summary");
    assert_eq!(summary.phase, SessionGraphProposalPhase::Approved);
    assert_eq!(summary.status, Some(ExecutionGraphStatus::Paused));
    assert_eq!(summary.label, "Paused");
    assert_eq!((summary.done, summary.total), (1, 2));
    assert_eq!(
        summary
            .awaiting_approval
            .iter()
            .map(|approval| approval.text.as_str())
            .collect::<Vec<_>>(),
        ["first awaits your approval; reply in chat to accept or revise it and resume the graph"]
    );
}

#[tokio::test]
async fn runtime_backend_summarizes_a_generating_proposal_without_reading_a_graph() {
    // Arrange
    let (mut app, _directory) = new_test_app().await;
    seed_session(&mut app.sessions, app.services.db()).await;
    serve_proposal(
        &mut app,
        Some(ag_session::test_support::graph_proposal_state(
            "preview", "sess",
        )),
    );
    // Any graph read fails the test: an unapproved proposal has no graph.
    app.services
        .set_graph_repository(Arc::new(MockGraphRepository::new()));

    // Act
    let session = request_session(&mut app, SessionId::from("sess"))
        .await
        .expect("session should load")
        .expect("session should exist");

    // Assert
    let summary = session.graph.expect("graph summary");
    assert_eq!(summary.phase, SessionGraphProposalPhase::Generating);
    assert_eq!(summary.label, "Generating preview...");
    assert_eq!(summary.status, None);
    assert_eq!((summary.done, summary.total), (0, 0));
}

#[tokio::test]
async fn runtime_backend_keeps_a_snapshot_whose_proposal_cannot_be_read() {
    // Arrange
    let (mut app, _directory) = new_test_app().await;
    seed_session(&mut app.sessions, app.services.db()).await;
    let mut proposals = MockGraphProposalRepository::new();
    proposals.expect_latest().returning(|_| {
        Err(DbError::InvalidData {
            entity: "proposal",
            reason: "unavailable".into(),
        })
    });
    app.services
        .set_graph_proposal_repository(Arc::new(proposals));

    // Act
    let session = request_session(&mut app, SessionId::from("sess")).await;

    // Assert
    // The transcript stays readable without the summary.
    let session = session
        .expect("session should load")
        .expect("session should exist");
    assert_eq!(session.graph, None);
}

#[tokio::test]
async fn runtime_backend_summarizes_unreadable_progress_as_unavailable() {
    // Arrange
    let (mut app, _directory) = new_test_app().await;
    seed_session(&mut app.sessions, app.services.db()).await;
    let (graph, _) = gated_graph();
    serve_proposal(&mut app, Some(approved_proposal(&graph)));
    let mut repository = MockGraphRepository::new();
    repository.expect_progress().returning(|_| {
        Err(DbError::InvalidData {
            entity: "graph",
            reason: "unavailable".into(),
        })
    });
    app.services
        .set_graph_repository(Arc::new(with_graph_defaults(repository)));

    // Act
    let session = request_session(&mut app, SessionId::from("sess"))
        .await
        .expect("session should load")
        .expect("session should exist");

    // Assert
    let summary = session.graph.expect("graph summary");
    assert_eq!(summary.phase, SessionGraphProposalPhase::Approved);
    assert_eq!(summary.label, "Unavailable");
    assert_eq!(summary.status, None);
    assert_eq!((summary.done, summary.total), (0, 2));
}

#[tokio::test]
async fn the_session_summary_counts_the_open_pull_requests_of_the_whole_session() {
    // Arrange
    let (mut app, _directory) = new_test_app().await;
    seed_session(&mut app.sessions, app.services.db()).await;
    let (graph, progress) = gated_graph();
    serve_proposal(&mut app, Some(approved_proposal(&graph)));
    serve_graphs(&mut app, vec![graph], move |_| Some(progress.clone()));
    let before = request_session(&mut app, SessionId::from("sess"))
        .await
        .expect("session should load")
        .expect("session should exist");
    publish(&app, "first", NodePullRequestState::Open).await;
    publish(&app, "gone", NodePullRequestState::Open).await;
    publish(&app, "second", NodePullRequestState::Merged).await;

    // Act
    let after = request_session(&mut app, SessionId::from("sess"))
        .await
        .expect("session should load")
        .expect("session should exist");

    // Assert
    assert_eq!(before.graph.expect("summary").open_node_pull_requests, 0);
    assert_eq!(after.graph.expect("summary").open_node_pull_requests, 2);
}
