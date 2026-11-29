//! Worktree space tests against real throwaway repositories: sizes with
//! attempt directories, and removing only the attempt directories a later
//! settled attempt of the same node of the same graph and session, or the
//! worktree's removal, made disposable.

use std::path::PathBuf;

use ag_session::{ContinueGraphNodeRequest, GraphExecutionRef, GraphNodeContinuation};

use super::super::task_worktree::tests::{Fixture, SESSION};
use super::super::task_worktree_removal::tests::{claim, discarded, standalone_graph};
use crate::app::{AGENTTY_HARNESS_DIR, SessionManager};
use crate::infra::db::TaskWorktreeRetirementCheck;
use crate::infra::fs::{FsClient, RealFsClient};

#[tokio::test]
async fn sizes_count_the_worktree_and_the_attempt_directories_of_its_nodes() {
    // Arrange: `api` ran once in its worktree, which holds a build file,
    // and its attempt left a cache.
    let fixture = Fixture::new(None).await;
    let graph = saved_graph(&fixture, &["api"]).await;
    let dispatch = claim(&fixture, &graph, "api").await;
    let id = super::super::task_worktree::tests::worktree("api");
    std::fs::write(fixture.folder(&id).join("build.bin"), vec![0_u8; 4096]).expect("build");
    let cache = attempt_directory(&fixture, &dispatch);
    std::fs::create_dir_all(&cache).expect("cache");
    std::fs::write(cache.join("crate.tar"), vec![0_u8; 1000]).expect("cache file");
    fail(&fixture, &dispatch).await;
    let folder = RealFsClient
        .directory_size(fixture.folder(&id), 1000)
        .await
        .expect("folder size");

    // Act: a second request while the first runs joins it.
    SessionManager::measure_task_worktrees(&fixture.services, SESSION);
    SessionManager::measure_task_worktrees(&fixture.services, SESSION);
    fixture.services.wait_for_cleanup_tasks(None).await;
    let usage = SessionManager::task_worktree_usage(&fixture.services, SESSION).await;
    let utility = super::attempt_id(&GraphExecutionRef::UtilityRun {
        run_id: "run".into(),
    });

    // Assert
    assert_eq!(utility, None, "a utility run keeps no harness directory");
    let measured = usage.size_of(&id).expect("measured");
    assert_eq!(measured.bytes, folder.bytes + 1000);
    assert!(!measured.is_lower_bound);
    assert_eq!(usage.total(), Some(measured));
}

#[tokio::test]
async fn attempt_directories_go_once_superseded_or_once_their_worktree_goes() {
    // Arrange: `api` failed, was retried, and its retry settled; a link
    // stands in place of the first attempt's directory.
    let fixture = Fixture::new(None).await;
    let graph = saved_graph(&fixture, &["api"]).await;
    let first = claim(&fixture, &graph, "api").await;
    fail(&fixture, &first).await;
    let outside = fixture.base.join("outside");
    std::fs::create_dir_all(&outside).expect("outside");
    std::fs::write(outside.join("keep.txt"), "keep").expect("outside file");
    let first_directory = attempt_directory(&fixture, &first);
    std::fs::create_dir_all(first_directory.parent().expect("harness base")).expect("base");
    std::os::unix::fs::symlink(&outside, &first_directory).expect("link");
    let retried = retry(&fixture, &graph, &first).await;
    let latest_directory = attempt_directory(&fixture, &retried);
    std::fs::create_dir_all(&latest_directory).expect("latest cache");
    fail(&fixture, &retried).await;

    // Act
    SessionManager::remove_superseded_attempt_directories(&fixture.services, SESSION, "graph")
        .await;
    let after_retry = (
        first_directory.symlink_metadata().is_ok(),
        latest_directory.exists(),
    );
    let removal = SessionManager::remove_task_worktree(
        &fixture.services,
        &super::super::task_worktree::tests::worktree("api"),
        discarded(true),
        &TaskWorktreeRetirementCheck::Unconditional,
    )
    .await
    .expect("removed");

    // Assert
    assert_eq!(after_retry, (false, true));
    assert!(outside.join("keep.txt").exists(), "a link is not followed");
    assert!(matches!(
        removal,
        super::super::task_worktree_removal::TaskWorktreeRemoval::Removed
    ));
    assert!(!latest_directory.exists());
}

#[tokio::test]
async fn sizes_skip_worktrees_being_created_and_count_a_lost_folder_as_empty() {
    // Arrange: `api` is still being created, and `docs` lost its folder.
    let fixture = Fixture::new(None).await;
    fixture.reserve("api", "main").await;
    let graph = saved_graph(&fixture, &["ui", "docs"]).await;
    let ui = claim(&fixture, &graph, "ui").await;
    fail(&fixture, &ui).await;
    let gone = super::super::task_worktree::tests::worktree("docs");
    let docs = claim(&fixture, &graph, "docs").await;
    fail(&fixture, &docs).await;
    std::fs::remove_dir_all(fixture.folder(&gone)).expect("folder gone");

    // Act
    SessionManager::measure_task_worktrees(&fixture.services, SESSION);
    fixture.services.wait_for_cleanup_tasks(None).await;
    let usage = SessionManager::task_worktree_usage(&fixture.services, SESSION).await;

    // Assert
    assert_eq!(usage.used(), 3);
    assert!(
        usage
            .size_of(&super::super::task_worktree::tests::worktree("ui"))
            .is_some(),
        "the ready worktree is measured"
    );
    assert_eq!(
        usage.size_of(&gone).map(|size| size.bytes),
        Some(0),
        "a missing folder takes nothing"
    );
}

#[tokio::test]
async fn a_running_retry_keeps_the_earlier_attempts_directory() {
    // Arrange: `api` failed and its retry is claimed but has not settled.
    let fixture = Fixture::new(None).await;
    let graph = saved_graph(&fixture, &["api"]).await;
    let first = claim(&fixture, &graph, "api").await;
    fail(&fixture, &first).await;
    let first_directory = attempt_directory(&fixture, &first);
    std::fs::create_dir_all(&first_directory).expect("first cache");
    let retried = retry(&fixture, &graph, &first).await;

    // Act
    SessionManager::remove_superseded_attempt_directories(&fixture.services, SESSION, "graph")
        .await;

    // Assert
    assert!(
        first_directory.exists(),
        "a node in flight keeps everything"
    );
    assert_ne!(first.record.execution, retried.record.execution);
}

#[tokio::test]
async fn only_the_settled_graphs_superseded_attempts_of_its_own_session_go() {
    // Arrange: `api` and `ui` each failed, were retried, and settled again,
    // in graphs `graph` and `other`; another session's attempt directory
    // sits beside them.
    let fixture = Fixture::new(None).await;
    let graph = saved_graph(&fixture, &["api"]).await;
    let mut other = standalone_graph(&["ui"]);
    other.id = "other".into();
    other.nodes[0].env_id = ag_session::EnvId::TaskWorktree(ag_session::TaskWorktreeId::for_node(
        &SESSION.into(),
        "other",
        "ui",
    ));
    fixture
        .services
        .db()
        .graphs()
        .save_graph(&other, None)
        .await
        .expect("graph");
    let mut earlier = Vec::new();
    for (graph, node_id) in [(&graph, "api"), (&other, "ui")] {
        let first = claim_unprepared(&fixture, graph, node_id).await;
        fail(&fixture, &first).await;
        let directory = attempt_directory(&fixture, &first);
        std::fs::create_dir_all(&directory).expect("cache");
        earlier.push(directory);
        let retried = retry_unprepared(&fixture, graph, &first).await;
        fail(&fixture, &retried).await;
    }
    let foreign = fixture
        .base
        .parent()
        .expect("fixture root")
        .join(AGENTTY_HARNESS_DIR)
        .join(format!("task-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&foreign).expect("foreign cache");

    // Act
    SessionManager::remove_superseded_attempt_directories(&fixture.services, SESSION, "graph")
        .await;
    SessionManager::remove_superseded_attempt_directories(
        &fixture.services,
        "other-session",
        "other",
    )
    .await;

    // Assert
    assert!(
        !earlier[0].exists(),
        "the settled graph's earlier attempt goes"
    );
    assert!(earlier[1].exists(), "another graph's attempt stays");
    assert!(foreign.exists(), "another session's attempt stays");
}

/// Saves the standalone graph of `node_ids` for the fixture's session.
async fn saved_graph(fixture: &Fixture, node_ids: &[&str]) -> ag_session::ExecutionGraph {
    let graph = standalone_graph(node_ids);
    fixture
        .services
        .db()
        .graphs()
        .save_graph(&graph, None)
        .await
        .expect("graph");

    graph
}

/// The harness directory of `dispatch`'s task attempt.
fn attempt_directory(fixture: &Fixture, dispatch: &ag_worker::GraphDispatch) -> PathBuf {
    let attempt_id = match &dispatch.record.execution {
        GraphExecutionRef::TaskAttempt { attempt_id, .. } => Some(attempt_id),
        GraphExecutionRef::UtilityRun { .. } => None,
    }
    .expect("task attempt");
    let runtime_id =
        ag_worker::SessionRunClient::isolated_runtime_id(attempt_id).expect("runtime id");

    fixture
        .base
        .parent()
        .expect("fixture root")
        .join(AGENTTY_HARNESS_DIR)
        .join(runtime_id)
}

/// Settles `dispatch` as failed.
async fn fail(fixture: &Fixture, dispatch: &ag_worker::GraphDispatch) {
    fixture
        .services
        .db()
        .graph_dispatch()
        .fail(&dispatch.record, "failed")
        .await
        .expect("failed");
}

/// Retries `first`'s node and claims the retry.
async fn retry(
    fixture: &Fixture,
    graph: &ag_session::ExecutionGraph,
    first: &ag_worker::GraphDispatch,
) -> ag_worker::GraphDispatch {
    record_retry(fixture, graph, first).await;

    claim(fixture, graph, &first.record.node_id).await
}

/// Claims node `node_id` of `graph` without creating its worktree.
async fn claim_unprepared(
    fixture: &Fixture,
    graph: &ag_session::ExecutionGraph,
    node_id: &str,
) -> ag_worker::GraphDispatch {
    let admission = fixture
        .services
        .db()
        .graph_dispatch()
        .claim(
            &graph.id,
            graph.revision,
            node_id,
            &uuid::Uuid::new_v4().to_string(),
            &ag_worker::GraphEnvLocation::Folder(fixture.session_folder.clone()),
        )
        .await
        .expect("claim");

    match admission {
        ag_worker::GraphAdmission::Claimed(dispatch) => Some(*dispatch),
        _ => None,
    }
    .expect("claimed")
}

/// Retries `first`'s node and claims the retry without preparing it.
async fn retry_unprepared(
    fixture: &Fixture,
    graph: &ag_session::ExecutionGraph,
    first: &ag_worker::GraphDispatch,
) -> ag_worker::GraphDispatch {
    record_retry(fixture, graph, first).await;

    claim_unprepared(fixture, graph, &first.record.node_id).await
}

/// Records an explicit retry of `first`'s execution.
async fn record_retry(
    fixture: &Fixture,
    graph: &ag_session::ExecutionGraph,
    first: &ag_worker::GraphDispatch,
) {
    fixture
        .services
        .db()
        .graphs()
        .continue_node(&ContinueGraphNodeRequest {
            action_id: uuid::Uuid::new_v4().to_string(),
            execution: first.record.execution.clone(),
            graph_id: graph.id.clone(),
            kind: GraphNodeContinuation::Retry,
            node_id: first.record.node_id.clone(),
            revision: graph.revision,
        })
        .await
        .expect("retry");
}
