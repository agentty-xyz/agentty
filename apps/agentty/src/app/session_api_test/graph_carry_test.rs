//! What a session API graph read carries beyond the graph itself: each
//! node's pull request, hierarchy, and withdrawal, the session's open pull
//! requests, and the resources its inspector header shows.

use ag_session::{
    ForgeKind, GraphNodeStatus, NodePullRequestLine, NodePullRequestState, NodeStackPlace,
    SessionGraphCalls, SessionGraphResources, SessionGraphs, SessionId, SessionNodePublish,
    TASK_WORKTREE_LIMIT, TaskWorktreeId,
};
use ag_store::{NodePublishIntent, NodePullRequestFound};

use super::{
    approved_proposal, gated_graph, graph_repository, request_graphs, request_session,
    serve_graphs, serve_proposal,
};
use crate::app::App;
use crate::app::orchestrator::tests::orchestrated_app;
use crate::test_support::new_test_app;

const COMMIT: &str = "1111111111111111111111111111111111111111";
const PULL_REQUEST: &str = "https://github.com/acme/repo/pull/12";

fn worktree(node: &str) -> TaskWorktreeId {
    TaskWorktreeId::for_node(&"sess".into(), "graph", node)
}

/// Records that the host published the worktree of `node` as `#12`, an open
/// draft, and then what `state` says: still open, or merged.
async fn publish(app: &App, node: &str, state: NodePullRequestState) {
    let worktree = worktree(node);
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

/// Records that the forge linked the pull request of `node` into stack 3.
async fn link_stack(app: &App, node: &str) {
    app.services
        .db()
        .node_pull_requests()
        .record_node_pull_request_stack(&worktree(node), 1, Some(3))
        .await
        .expect("stack");
}

/// `#12` linked into stack 3.
fn stacked_line() -> NodePullRequestLine {
    NodePullRequestLine {
        stack: NodeStackPlace::Stack(3),
        text: "PR #12 draft · stack 3".into(),
        ..line(false)
    }
}

/// The line of `#12` as the host shows it, open or `merged`.
fn line(is_merged: bool) -> NodePullRequestLine {
    NodePullRequestLine {
        base: "main".into(),
        display_id: Some("#12".into()),
        forge: Some(ForgeKind::GitHub),
        is_draft: true,
        problem: None,
        stack: NodeStackPlace::Alone,
        state: if is_merged {
            NodePullRequestState::Merged
        } else {
            NodePullRequestState::Open
        },
        text: if is_merged {
            "PR #12 merged".into()
        } else {
            "PR #12 draft".into()
        },
        url: Some(PULL_REQUEST.into()),
    }
}

/// Records the decision `is_enabled` of `sess`'s user about publishing,
/// under an identity or none.
async fn decide(app: &App, is_enabled: bool, has_identity: bool) {
    app.services
        .db()
        .node_pull_requests()
        .record_session_node_publish(&SessionNodePublish {
            session_id: SessionId::from("sess"),
            remote_name: "origin".into(),
            repository_url: "https://github.com/acme/repo".into(),
            is_enabled,
            identity: has_identity.then(|| ag_session::CommitIdentity {
                name: "Dev".into(),
                email: "dev@example.com".into(),
            }),
            decided_at: 1,
        })
        .await
        .expect("decision");
}

/// An app of the session `sess` that serves the acceptance-gated graph.
async fn gated_app() -> (App, tempfile::TempDir) {
    let (mut app, directory) = new_test_app().await;
    crate::app::execution_graph::tests::seed_session(&mut app.sessions, app.services.db()).await;
    let (graph, progress) = gated_graph();
    serve_graphs(&mut app, vec![graph], move |_| Some(progress.clone()));

    (app, directory)
}

#[tokio::test]
async fn a_node_with_an_open_draft_carries_its_pull_request_and_the_session_lists_it() {
    // Arrange
    let (mut app, _directory) = gated_app().await;
    publish(&app, "first", NodePullRequestState::Open).await;

    // Act
    let graphs = request_graphs(&mut app, None, None)
        .await
        .expect("graphs should load");

    // Assert
    let graph = graphs.graph.expect("selected graph");
    assert_eq!(graph.nodes[0].pull_request, Some(line(false)));
    assert_eq!(graph.nodes[1].pull_request, None);
    assert_eq!(graphs.open_pull_requests, [line(false)]);
}

#[tokio::test]
async fn a_merged_pull_request_stays_on_its_node_but_is_no_open_one() {
    // Arrange
    let (mut app, _directory) = gated_app().await;
    publish(&app, "first", NodePullRequestState::Merged).await;

    // Act
    let graphs = request_graphs(&mut app, None, None)
        .await
        .expect("graphs should load");

    // Assert
    let graph = graphs.graph.expect("selected graph");
    assert_eq!(graph.nodes[0].pull_request, Some(line(true)));
    assert_eq!(graphs.open_pull_requests, Vec::new());
}

#[tokio::test]
async fn an_open_pull_request_of_a_node_no_graph_lists_is_still_an_open_one() {
    // Arrange
    let (mut app, _directory) = gated_app().await;
    publish(&app, "gone", NodePullRequestState::Open).await;
    link_stack(&app, "gone").await;

    // Act
    let graphs = request_graphs(&mut app, None, None)
        .await
        .expect("graphs should load");

    // Assert
    let graph = graphs.graph.expect("selected graph");
    assert_eq!(graph.nodes[0].pull_request, None);
    assert_eq!(graph.nodes[1].pull_request, None);
    assert_eq!(graphs.open_pull_requests, [stacked_line()]);
}

#[tokio::test]
async fn a_listed_pull_request_shows_the_stack_the_forge_linked_it_into_on_its_node_and_in_the_list()
 {
    // Arrange
    let (mut app, _directory) = gated_app().await;
    publish(&app, "first", NodePullRequestState::Open).await;
    link_stack(&app, "first").await;

    // Act
    let graphs = request_graphs(&mut app, None, None)
        .await
        .expect("graphs should load");

    // Assert
    let graph = graphs.graph.expect("selected graph");
    assert_eq!(graph.nodes[0].pull_request, Some(stacked_line()));
    assert_eq!(graphs.open_pull_requests, [stacked_line()]);
}

#[tokio::test]
async fn the_session_summary_counts_the_open_pull_requests_of_the_whole_session() {
    // Arrange
    let (mut app, _directory) = gated_app().await;
    let (graph, _) = gated_graph();
    serve_proposal(&mut app, Some(approved_proposal(&graph)));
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

#[tokio::test]
async fn a_child_node_carries_its_parent_and_a_withdrawn_node_says_so() {
    // Arrange
    let (mut app, _directory) = new_test_app().await;
    let (mut graph, mut progress) = gated_graph();
    graph.nodes[1].parent_id = Some("first".into());
    progress.nodes[1].status = GraphNodeStatus::Withdrawn;
    serve_graphs(&mut app, vec![graph], move |_| Some(progress.clone()));

    // Act
    let graphs = request_graphs(&mut app, None, None)
        .await
        .expect("graphs should load");

    // Assert
    let nodes = graphs.graph.expect("selected graph").nodes;
    assert_eq!(nodes[0].node.parent_id, None);
    assert!(!nodes[0].is_withdrawn);
    assert_eq!(nodes[1].node.parent_id.as_deref(), Some("first"));
    assert!(nodes[1].is_withdrawn);
}

#[tokio::test]
async fn a_session_without_graphs_shows_no_pull_request_and_no_spending() {
    // Arrange
    let (mut app, _directory) = new_test_app().await;

    // Act
    let graphs = request_graphs(&mut app, None, None)
        .await
        .expect("graphs should load");

    // Assert
    assert_eq!(
        graphs,
        SessionGraphs {
            graph: None,
            graphs: Vec::new(),
            open_pull_requests: Vec::new(),
            proposal: None,
            resources: SessionGraphResources {
                worktrees_limit: TASK_WORKTREE_LIMIT,
                ..SessionGraphResources::default()
            },
        }
    );
}

#[tokio::test]
async fn resources_show_the_worktrees_the_session_keeps_and_its_orchestrator_calls() {
    // Arrange
    let (graph, progress) = gated_graph();
    let (mut app, _directory) = orchestrated_app(Some(graph_repository(vec![graph], move |_| {
        Some(progress.clone())
    })))
    .await;
    app.services
        .db()
        .task_worktrees()
        .reserve_task_worktree(
            &worktree("first"),
            &crate::infra::db::TaskWorktreeOwner {
                graph_id: "graph".into(),
                node_id: "first".into(),
            },
            "main",
        )
        .await
        .expect("reservation");

    // Act
    let graphs = request_graphs(&mut app, None, None)
        .await
        .expect("graphs should load");

    // Assert
    assert_eq!(
        graphs.resources,
        SessionGraphResources {
            calls: Some(SessionGraphCalls {
                allotted: 0,
                limit: 200,
            }),
            is_orchestrated: true,
            is_publishing_allowed: false,
            worktrees_limit: TASK_WORKTREE_LIMIT,
            worktrees_used: 1,
        }
    );
}

#[tokio::test]
async fn resources_show_an_orchestrator_that_was_switched_off_without_its_calls() {
    // Arrange
    let (graph, progress) = gated_graph();
    let (mut app, _directory) = orchestrated_app(Some(graph_repository(vec![graph], move |_| {
        Some(progress.clone())
    })))
    .await;
    app.services
        .db()
        .session_orchestration()
        .set_session_orchestration_enabled("sess", false)
        .await
        .expect("switched off");

    // Act
    let graphs = request_graphs(&mut app, None, None)
        .await
        .expect("graphs should load");

    // Assert
    assert_eq!(graphs.resources.calls, None);
    assert!(!graphs.resources.is_orchestrated);
}

#[tokio::test]
async fn publishing_is_allowed_only_by_an_enabled_decision_with_an_identity() {
    // Arrange
    let (mut app, _directory) = gated_app().await;
    let undecided = request_graphs(&mut app, None, None)
        .await
        .expect("graphs should load")
        .resources
        .is_publishing_allowed;
    let mut decided = Vec::new();

    // Act
    for (is_enabled, has_identity) in [(false, true), (true, false), (true, true)] {
        decide(&app, is_enabled, has_identity).await;
        decided.push(
            request_graphs(&mut app, None, None)
                .await
                .expect("graphs should load")
                .resources
                .is_publishing_allowed,
        );
    }

    // Assert
    assert!(!undecided);
    assert_eq!(decided, [false, false, true]);
}
