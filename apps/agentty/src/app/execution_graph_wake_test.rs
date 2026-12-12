//! A running dispatch pass follows the changes its executor cannot observe:
//! a freed worktree place and the disk rescan timer each start one scan,
//! and a node that settles is reported at once, while a long turn keeps the
//! pass running.

use std::future;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::Duration;

use ag_contracts::{OneShotError, PermissionMode};
use ag_protocol::ProtocolRequestProfile;
use ag_session::{
    EnvId, ExecutionGraph, GraphBlockedReason, GraphContext, GraphExecutionRef, GraphNode,
    GraphPostProcessing, GraphWorkspaceAccess, TASK_WORKTREE_LIMIT, TaskWorktreeId,
};
use ag_worker::{
    GraphDispatch, GraphEnvDemand, GraphEnvLocation, GraphEnvResolver, GraphExecutor,
    GraphNodeRunner, GraphRunRequest, RunState,
};
use async_trait::async_trait;
use tokio::sync::{Notify, mpsc, oneshot, watch};
use tokio_util::sync::CancellationToken;

use super::{driver_session, graph, seed_session};
use crate::app::App;
use crate::app::execution_graph::GraphDriverSession;
use crate::test_support::new_test_app;

/// One started run: its node and the gate that lets it finish.
type StartedRun = (String, oneshot::Sender<()>);

/// Runner whose runs report their start and finish once the test lets them,
/// completing their utility run or task attempt first.
struct HeldRunner {
    db: crate::infra::db::AppRepositories,
    started: mpsc::UnboundedSender<StartedRun>,
}

#[async_trait]
impl GraphNodeRunner for HeldRunner {
    fn supports(&self, _node: &GraphNode) -> bool {
        true
    }

    async fn run(&self, request: GraphRunRequest) -> Result<String, OneShotError> {
        let (finish, finished) = oneshot::channel();
        let _ = self
            .started
            .send((request.dispatch.node.id.clone(), finish));
        let _ = finished.await;
        match &request.dispatch.record.execution {
            GraphExecutionRef::UtilityRun { run_id } => {
                self.db
                    .runs()
                    .transition(run_id, RunState::Completed, None)
                    .await?;

                Ok(serde_json::json!({"answer": "done"}).to_string())
            }
            GraphExecutionRef::TaskAttempt { operation_id, .. } => {
                let operations = self.db.operations();
                let settled = async {
                    operations
                        .mark_session_operation_running(operation_id)
                        .await?;
                    operations.mark_session_operation_done(operation_id).await
                };
                settled
                    .await
                    .map_err(|error| OneShotError::new(error.to_string()))?;

                Ok(serde_json::json!({"answer": "done"}).to_string())
            }
        }
    }
}

/// Places every node but `unplaceable`, whose placement fails, in a
/// workspace folder, with room for a new Env only while `room` is set;
/// `asked` counts the questions.
#[derive(Default)]
struct RoomEnvs {
    asked: AtomicUsize,
    room: AtomicBool,
    /// Leaves `api` unplaced once, when set.
    unplaced_once: AtomicBool,
}

#[async_trait]
impl GraphEnvResolver for RoomEnvs {
    async fn locate(
        &self,
        _graph_id: &str,
        node: &GraphNode,
    ) -> Result<Option<GraphEnvLocation>, OneShotError> {
        if node.id == "unplaceable" {
            return Err(OneShotError::new("scripted placement failure"));
        }
        if node.id == "api" && self.unplaced_once.swap(false, Ordering::SeqCst) {
            return Ok(None);
        }

        Ok(Some(GraphEnvLocation::Folder("workspace".into())))
    }

    async fn prepare(
        &self,
        _dispatch: &GraphDispatch,
        _location: &GraphEnvLocation,
    ) -> Result<(), OneShotError> {
        Ok(())
    }

    fn admit_new_env(
        &self,
        _node: &GraphNode,
        _demand: &GraphEnvDemand,
    ) -> Result<(), GraphBlockedReason> {
        self.asked.fetch_add(1, Ordering::SeqCst);
        if self.room.load(Ordering::SeqCst) {
            return Ok(());
        }

        Err(GraphBlockedReason::DiskSpace {
            free: 1,
            needed: 2,
            unmeasured: 0,
        })
    }
}

/// `template` as node `id`, with a task of its own.
fn named(template: &GraphNode, id: &str) -> GraphNode {
    let mut node = template.clone();
    node.id = id.into();
    node.execution.context = GraphContext::TaskConversation {
        task_id: format!("task-{id}"),
    };
    node.execution.shared_budget_id = None;

    node
}

/// Graph `graph_id` of the session: `long`, a reader in the session
/// worktree, and `api`, a writer in a task worktree of its own.
fn long_turn_and_writer(graph_id: &str) -> ExecutionGraph {
    let mut snapshot = graph();
    snapshot.id = graph_id.into();
    let template = snapshot.nodes.remove(0);
    let long = named(&template, "long");
    let mut api = named(&template, "api");
    api.env_id = EnvId::TaskWorktree(TaskWorktreeId::for_node(&"sess".into(), graph_id, "api"));
    api.definition.read_only = false;
    api.execution.workspace_access = GraphWorkspaceAccess::ExclusiveWrite;
    api.execution.post_processing = GraphPostProcessing::SessionWorkflow;
    snapshot.nodes = vec![long, api];

    snapshot
}

/// A saved graph of the seeded session driven by `executor` through
/// `session`, with the runs it starts and the timer ticks the test releases.
struct Driven {
    cancellation: CancellationToken,
    executor: GraphExecutor,
    runs: mpsc::UnboundedReceiver<StartedRun>,
    session: GraphDriverSession,
    snapshot: ExecutionGraph,
    ticks: Arc<Notify>,
}

/// Saves `snapshot` for the seeded session of `app` and composes a driver
/// for it that places nodes through `environments` and rescans for disk
/// only on the returned ticks.
async fn driven(app: &App, snapshot: ExecutionGraph, environments: Arc<RoomEnvs>) -> Driven {
    app.services
        .db()
        .graphs()
        .save_graph(&snapshot, None)
        .await
        .expect("snapshot");
    let (started, runs) = mpsc::unbounded_channel();
    let executor = GraphExecutor::new(
        app.services.db().graph_dispatch(),
        app.services.graph_resources.clone(),
        Arc::new(HeldRunner {
            db: app.services.db().clone(),
            started,
        }),
    );
    let ticks = Arc::new(Notify::new());
    let mut session = driver_session();
    session.environments = environments;
    session.disk_rescan = Arc::new({
        let ticks = Arc::clone(&ticks);
        move || {
            let ticks = Arc::clone(&ticks);
            Box::pin(async move { ticks.notified().await })
        }
    });

    Driven {
        cancellation: CancellationToken::new(),
        executor,
        runs,
        session,
        snapshot,
        ticks,
    }
}

/// Receives the next run, failing the test instead of hanging.
async fn next_run(runs: &mut mpsc::UnboundedReceiver<StartedRun>) -> StartedRun {
    tokio::time::timeout(Duration::from_secs(4), runs.recv())
        .await
        .expect("a node starts in time")
        .expect("runner open")
}

/// Waits for the end of the executor's next scan.
async fn next_scan(scans: &mut watch::Receiver<u64>) {
    tokio::time::timeout(Duration::from_secs(4), scans.changed())
        .await
        .expect("a scan ends in time")
        .expect("executor open");
}

/// Counts the session's disk wait notices.
fn disk_notices(session: &GraphDriverSession) -> usize {
    session
        .transcript
        .lock()
        .expect("transcript")
        .replay_text()
        .unwrap_or_default()
        .matches("waits for disk space")
        .count()
}

#[tokio::test]
async fn a_writer_waiting_for_a_worktree_place_starts_when_one_is_freed_during_a_long_turn() {
    // Arrange: an earlier graph of the session keeps every worktree place.
    let (mut app, _directory) = new_test_app().await;
    seed_session(&mut app.sessions, app.services.db()).await;
    let mut earlier = graph();
    earlier.id = "earlier".into();
    let template = earlier.nodes.remove(0);
    earlier.nodes.clear();
    let mut kept = Vec::new();
    for index in 0..TASK_WORKTREE_LIMIT {
        let mut node = named(&template, &format!("node-{index}"));
        let worktree = TaskWorktreeId::for_node(&"sess".into(), "earlier", &node.id);
        node.env_id = EnvId::TaskWorktree(worktree.clone());
        node.definition.read_only = false;
        node.execution.workspace_access = GraphWorkspaceAccess::ExclusiveWrite;
        node.execution.post_processing = GraphPostProcessing::SessionWorkflow;
        earlier.nodes.push(node);
        kept.push(worktree);
    }
    app.services
        .db()
        .graphs()
        .save_graph(&earlier, None)
        .await
        .expect("earlier graph");
    for (index, node) in earlier.nodes.iter().enumerate() {
        app.services
            .db()
            .graph_dispatch()
            .claim(
                &earlier.id,
                earlier.revision,
                &node.id,
                &uuid::Uuid::from_u128(index as u128 + 1).to_string(),
                &GraphEnvLocation::Folder("workspace".into()),
            )
            .await
            .expect("earlier claim");
    }
    let environments = Arc::new(RoomEnvs {
        room: AtomicBool::new(true),
        ..RoomEnvs::default()
    });
    let mut fixture = driven(&app, long_turn_and_writer("graph"), environments).await;
    let mut scans = fixture.executor.subscribe_scans();
    let driver = app.services.drive_graph(
        &fixture.snapshot,
        &fixture.cancellation,
        &fixture.executor,
        &fixture.session,
        || future::ready(Some(PermissionMode::AutoEdit)),
    );
    tokio::pin!(driver);
    let (long, finish_long) = beside(&mut driver, next_run(&mut fixture.runs)).await;
    beside(&mut driver, next_scan(&mut scans)).await;

    // Act: a worktree of the earlier graph goes, and its removal wakes the
    // session's drivers, while `long` still runs.
    app.services
        .db()
        .task_worktrees()
        .delete_task_worktree(&kept[0])
        .await
        .expect("free a place");
    app.services.wake_graphs();
    let (api, finish_api) = beside(&mut driver, next_run(&mut fixture.runs)).await;
    let long_still_runs = !finish_long.is_closed();
    finish_api.send(()).expect("api finishes");
    finish_long.send(()).expect("long finishes");
    fixture.cancellation.cancel();
    let settled = driver.await;

    // Assert
    assert_eq!(long, "long");
    assert_eq!(api, "api", "the freed place goes to the waiting writer");
    assert!(long_still_runs, "it starts during the long turn");
    let _ = settled;
}

#[tokio::test]
async fn a_writer_waiting_for_disk_starts_on_the_rescan_timer_during_a_long_turn() {
    // Arrange
    let (mut app, _directory) = new_test_app().await;
    seed_session(&mut app.sessions, app.services.db()).await;
    app.services
        .set_git_client(Arc::new(ag_git::MockGitClient::new()));
    let environments = Arc::new(RoomEnvs::default());
    let mut fixture = driven(
        &app,
        long_turn_and_writer("graph"),
        Arc::clone(&environments),
    )
    .await;
    let mut scans = fixture.executor.subscribe_scans();
    let driver = app.services.drive_graph(
        &fixture.snapshot,
        &fixture.cancellation,
        &fixture.executor,
        &fixture.session,
        || future::ready(Some(PermissionMode::AutoEdit)),
    );
    tokio::pin!(driver);
    let (long, finish_long) = beside(&mut driver, next_run(&mut fixture.runs)).await;
    beside(&mut driver, next_scan(&mut scans)).await;
    let refused_waits = fixture.executor.resource_waits();

    // Act: another program frees space; only the timer can tell.
    environments.room.store(true, Ordering::SeqCst);
    fixture.ticks.notify_one();
    let (api, finish_api) = beside(&mut driver, next_run(&mut fixture.runs)).await;
    let long_still_runs = !finish_long.is_closed();
    finish_api.send(()).expect("api finishes");
    finish_long.send(()).expect("long finishes");
    fixture.cancellation.cancel();
    let settled = driver.await;

    // Assert
    assert_eq!(long, "long");
    assert!(matches!(
        refused_waits.as_slice(),
        [(node, GraphBlockedReason::DiskSpace { .. })] if node == "api"
    ));
    assert_eq!(api, "api", "the timer's rescan places the writer again");
    assert!(long_still_runs, "it starts during the long turn");
    assert_eq!(disk_notices(&fixture.session), 1, "told once");
    let _ = settled;
}

#[tokio::test]
async fn wakes_with_nothing_changed_cost_one_scan_each_and_repeat_no_notice() {
    // Arrange
    let (mut app, _directory) = new_test_app().await;
    seed_session(&mut app.sessions, app.services.db()).await;
    app.services
        .set_git_client(Arc::new(ag_git::MockGitClient::new()));
    let environments = Arc::new(RoomEnvs::default());
    let mut fixture = driven(
        &app,
        long_turn_and_writer("graph"),
        Arc::clone(&environments),
    )
    .await;
    let mut scans = fixture.executor.subscribe_scans();
    let driver = app.services.drive_graph(
        &fixture.snapshot,
        &fixture.cancellation,
        &fixture.executor,
        &fixture.session,
        || future::ready(Some(PermissionMode::AutoEdit)),
    );
    tokio::pin!(driver);
    let (_, finish_long) = beside(&mut driver, next_run(&mut fixture.runs)).await;
    beside(&mut driver, next_scan(&mut scans)).await;

    let first_scans = *scans.borrow();

    // Act: gate changes and timer ticks with no room; each one's scan ends
    // before the next.
    let mut asked = Vec::new();
    for round in 0..3 {
        if round % 2 == 0 {
            app.services.wake_graphs();
        } else {
            fixture.ticks.notify_one();
        }
        beside(&mut driver, next_scan(&mut scans)).await;
        asked.push(environments.asked.load(Ordering::SeqCst));
    }
    let woken_scans = *scans.borrow();
    // A spinning pass would scan while these storage round trips run.
    beside(&mut driver, async {
        for _ in 0..20 {
            let _ = app.services.db().graphs().progress("graph").await;
        }
    })
    .await;
    let idle_scans = *scans.borrow();
    beside(&mut driver, app.services.wait_for_cleanup_tasks(None)).await;
    let started_more = fixture.runs.try_recv().is_ok();
    finish_long.send(()).expect("long finishes");
    fixture.cancellation.cancel();
    driver.await;

    // Assert
    assert_eq!(asked, [2, 3, 4], "one question per wake");
    assert_eq!(woken_scans, first_scans + 3, "one scan per wake");
    assert_eq!(idle_scans, woken_scans, "no scan without a wake");
    assert!(!started_more);
    assert_eq!(disk_notices(&fixture.session), 1, "told once");
}

/// Graph `graph` of the session: the utility `first`, whose output `second`
/// takes only once the user accepts it, and the long reader `long`, plus
/// `extra`.
fn approval_graph(extra: &[&str]) -> ExecutionGraph {
    let mut snapshot = graph();
    for node in &mut snapshot.nodes {
        node.execution.shared_budget_id = None;
    }
    let template = snapshot.nodes[0].clone();
    let first = &mut snapshot.nodes[0];
    first.execution.context = GraphContext::Fresh;
    first.execution.response_profile = ProtocolRequestProfile::UtilityPrompt;
    first.request.attachments.clear();
    for output in &mut first.outputs {
        output.schema = ProtocolRequestProfile::UtilityPrompt;
    }
    for id in ["long"].iter().chain(extra) {
        snapshot.nodes.push(named(&template, id));
    }

    snapshot
}

/// Awaits `work` while polling `driver`, failing the test if the driver
/// ends first.
async fn beside<T>(
    driver: &mut std::pin::Pin<&mut impl future::Future<Output = bool>>,
    work: impl future::Future<Output = T>,
) -> T {
    tokio::select! {
        biased;
        _ = driver.as_mut() => None,
        value = work => Some(value),
    }
    .expect("the driver runs while its nodes do")
}

/// Polls `driver`, failing if it ends, until `ready` holds.
async fn drive_until(
    driver: &mut std::pin::Pin<&mut impl future::Future<Output = bool>>,
    mut ready: impl FnMut() -> bool,
) {
    tokio::time::timeout(Duration::from_secs(4), async {
        while !ready() {
            beside(driver, tokio::task::yield_now()).await;
        }
    })
    .await
    .expect("in time");
}

/// Counts the session's approval notices.
fn approval_notices(session: &GraphDriverSession) -> usize {
    session
        .transcript
        .lock()
        .expect("transcript")
        .replay_text()
        .unwrap_or_default()
        .matches("awaits your approval")
        .count()
}

#[tokio::test]
async fn an_output_awaiting_approval_is_announced_while_a_long_turn_still_runs() {
    // Arrange
    let (mut app, _directory) = new_test_app().await;
    seed_session(&mut app.sessions, app.services.db()).await;
    let environments = Arc::new(RoomEnvs::default());
    let mut fixture = driven(&app, approval_graph(&[]), environments).await;
    let driver = app.services.drive_graph(
        &fixture.snapshot,
        &fixture.cancellation,
        &fixture.executor,
        &fixture.session,
        || future::ready(Some(PermissionMode::AutoEdit)),
    );
    tokio::pin!(driver);
    let mut started = std::collections::HashMap::new();
    for _ in 0..2 {
        let (node_id, finish) = beside(&mut driver, next_run(&mut fixture.runs)).await;
        started.insert(node_id, finish);
    }

    // Act: `first` settles while `long` runs.
    started
        .remove("first")
        .expect("first runs")
        .send(())
        .expect("first finishes");
    drive_until(&mut driver, || approval_notices(&fixture.session) > 0).await;
    let finish_long = started.remove("long").expect("long runs");
    let long_still_runs = !finish_long.is_closed();
    finish_long.send(()).expect("long finishes");
    fixture.cancellation.cancel();
    driver.await;

    // Assert
    assert!(long_still_runs, "announced during the long turn");
    assert_eq!(approval_notices(&fixture.session), 1, "announced once");
}

#[tokio::test]
async fn a_failed_pass_still_announces_an_output_awaiting_approval_once() {
    // Arrange: placing `unplaceable` fails the pass, but not the graph,
    // while `first` and `long` run.
    let (mut app, _directory) = new_test_app().await;
    seed_session(&mut app.sessions, app.services.db()).await;
    let environments = Arc::new(RoomEnvs::default());
    let mut fixture = driven(&app, approval_graph(&["unplaceable"]), environments).await;
    let driver = app.services.drive_graph(
        &fixture.snapshot,
        &fixture.cancellation,
        &fixture.executor,
        &fixture.session,
        || future::ready(Some(PermissionMode::AutoEdit)),
    );
    tokio::pin!(driver);
    let mut started = std::collections::HashMap::new();
    for _ in 0..2 {
        let (node_id, finish) = beside(&mut driver, next_run(&mut fixture.runs)).await;
        started.insert(node_id, finish);
    }

    // Act: a gate change reaches the failing pass, then both settle; the
    // pass returns its failure with their receipts, and the driver passes
    // again for the rescan it asked for.
    app.services.wake_graphs();
    for (_, finish) in started.drain() {
        finish.send(()).expect("finishes");
    }
    drive_until(&mut driver, || approval_notices(&fixture.session) > 0).await;
    fixture.cancellation.cancel();
    driver.await;

    // Assert
    assert_eq!(approval_notices(&fixture.session), 1, "announced once");
}

#[tokio::test]
async fn a_disk_wait_interrupted_within_a_pass_is_announced_once() {
    // Arrange
    let (mut app, _directory) = new_test_app().await;
    seed_session(&mut app.sessions, app.services.db()).await;
    let environments = Arc::new(RoomEnvs::default());
    let mut fixture = driven(
        &app,
        long_turn_and_writer("graph"),
        Arc::clone(&environments),
    )
    .await;
    let mut scans = fixture.executor.subscribe_scans();
    let driver = app.services.drive_graph(
        &fixture.snapshot,
        &fixture.cancellation,
        &fixture.executor,
        &fixture.session,
        || future::ready(Some(PermissionMode::AutoEdit)),
    );
    tokio::pin!(driver);
    let (_, finish_long) = beside(&mut driver, next_run(&mut fixture.runs)).await;
    beside(&mut driver, next_scan(&mut scans)).await;

    // Act: one scan leaves `api` unplaced, which drops its disk wait, and
    // the next finds it waiting for disk again.
    environments.unplaced_once.store(true, Ordering::SeqCst);
    app.services.wake_graphs();
    beside(&mut driver, next_scan(&mut scans)).await;
    let interrupted = fixture.executor.resource_waits();
    app.services.wake_graphs();
    beside(&mut driver, next_scan(&mut scans)).await;
    let again = fixture.executor.resource_waits();
    beside(&mut driver, app.services.wait_for_cleanup_tasks(None)).await;
    finish_long.send(()).expect("long finishes");
    fixture.cancellation.cancel();
    driver.await;

    // Assert
    assert_eq!(interrupted, Vec::new());
    assert_eq!(again.len(), 1);
    assert_eq!(disk_notices(&fixture.session), 1, "one wait, one notice");
}

/// Git that finds every task worktree unlocked, branchless, and checked out
/// nowhere, so a removal deletes only its record.
fn removable_git() -> ag_git::MockGitClient {
    let mut git_client = ag_git::MockGitClient::new();
    git_client
        .expect_find_git_repo_root()
        .returning(|_| Box::pin(async { Some(std::path::PathBuf::from("/repo")) }));
    git_client
        .expect_main_repo_root()
        .returning(|_| Box::pin(async { Ok(std::path::PathBuf::from("/repo")) }));
    git_client
        .expect_worktree_lock()
        .returning(|_, _| Box::pin(async { Ok(ag_git::WorktreeLock::Unlocked) }));
    git_client
        .expect_prune_worktrees()
        .returning(|_| Box::pin(async { Ok(()) }));
    git_client.expect_ref_hash().returning(|_, _| {
        Box::pin(async { Err(ag_git::GitError::OutputParse("no such branch".into())) })
    });
    git_client.expect_merge_base().returning(|_, _, _| {
        Box::pin(async { Err(ag_git::GitError::OutputParse("no such branch".into())) })
    });
    git_client
        .expect_branch_checked_out_elsewhere()
        .returning(|_, _, _| Box::pin(async { Ok(false) }));

    git_client
}

/// `template` as a standalone writer `id` in a task worktree of its own.
fn standalone(template: &GraphNode, graph_id: &str, id: &str) -> GraphNode {
    let mut node = named(template, id);
    node.env_id = EnvId::TaskWorktree(TaskWorktreeId::for_node(&"sess".into(), graph_id, id));
    node.definition.read_only = false;
    node.execution.workspace_access = GraphWorkspaceAccess::ExclusiveWrite;
    node.execution.post_processing = GraphPostProcessing::SessionWorkflow;

    node
}

#[tokio::test]
async fn a_fresh_reader_child_of_a_standalone_owner_starts_during_a_long_turn() {
    // Arrange: `owner` writes in its own worktree; its fresh reader child
    // works there once the owner and `gate` succeeded; `long` keeps the
    // pass running. The test holds the worktree cleanup lane, so a
    // reconcile that took the worktree's Env gates keeps them meanwhile.
    let (mut app, _directory) = new_test_app().await;
    seed_session(&mut app.sessions, app.services.db()).await;
    app.services.set_git_client(Arc::new(removable_git()));
    let mut snapshot = graph();
    let template = snapshot.nodes.remove(0);
    let owner = standalone(&template, "graph", "owner");
    let worktree = TaskWorktreeId::for_node(&"sess".into(), "graph", "owner");
    let mut child = named(&template, "child");
    child.env_id = owner.env_id.clone();
    child.parent_id = Some("owner".into());
    child.execution.context = GraphContext::Fresh;
    child.execution.response_profile = ProtocolRequestProfile::UtilityPrompt;
    child.request.attachments.clear();
    for output in &mut child.outputs {
        output.schema = ProtocolRequestProfile::UtilityPrompt;
    }
    for dependency in ["owner", "gate"] {
        child.dependencies.push(ag_session::GraphDependency {
            gate: ag_session::GraphCompletionGate::ExecutionSucceeded,
            node_id: dependency.into(),
        });
    }
    snapshot.nodes = vec![
        named(&template, "long"),
        owner,
        named(&template, "gate"),
        child,
    ];
    let environments = Arc::new(RoomEnvs {
        room: AtomicBool::new(true),
        ..RoomEnvs::default()
    });
    let mut fixture = driven(&app, snapshot, environments).await;
    let lane = app.services.worktree_cleanup_lane();
    let held_lane = lane.lock().await;
    let driver = app.services.drive_graph(
        &fixture.snapshot,
        &fixture.cancellation,
        &fixture.executor,
        &fixture.session,
        || future::ready(Some(PermissionMode::AutoEdit)),
    );
    tokio::pin!(driver);
    let mut started = std::collections::HashMap::new();
    for _ in 0..3 {
        let (node_id, finish) = beside(&mut driver, next_run(&mut fixture.runs)).await;
        started.insert(node_id, finish);
    }
    // Preparing the owner would have created its worktree.
    let records = app.services.db().task_worktrees();
    records
        .fix_task_worktree_base(&worktree, "base-commit")
        .await
        .expect("worktree base");
    records
        .mark_task_worktree_ready(&worktree)
        .await
        .expect("worktree ready");

    // Act: the owner succeeds while `gate` still runs, so its reconcile
    // runs before the child can start; then `gate` succeeds and the lane
    // frees.
    let mut releases = app.services.graph_resources.subscribe_releases();
    started
        .remove("owner")
        .expect("owner runs")
        .send(())
        .expect("owner finishes");
    // The owner's own lease returns first.
    beside(&mut driver, releases.changed())
        .await
        .expect("owner releases");
    // Room for a reconcile that took the worktree's Env gates to reach
    // the held lane.
    beside(&mut driver, async {
        for _ in 0..50 {
            let _ = app.services.db().graphs().progress("graph").await;
        }
    })
    .await;
    started
        .remove("gate")
        .expect("gate runs")
        .send(())
        .expect("gate finishes");
    beside(&mut driver, async {
        for _ in 0..10 {
            let _ = app.services.db().graphs().progress("graph").await;
        }
    })
    .await;
    drop(held_lane);
    let (child_node, finish_child) = beside(&mut driver, next_run(&mut fixture.runs)).await;
    let finish_long = started.remove("long").expect("long runs");
    let long_still_runs = !finish_long.is_closed();
    finish_child.send(()).expect("child finishes");
    finish_long.send(()).expect("long finishes");
    fixture.cancellation.cancel();
    driver.await;

    // Assert
    assert_eq!(child_node, "child", "it is not left waiting for the Env");
    assert!(long_still_runs, "it starts during the long turn");
}

#[tokio::test]
async fn a_settled_writers_worktree_goes_beside_the_pass_and_a_claimed_one_stays() {
    // Arrange: `done` writes in worktree `x` and settles while `long` runs;
    // `next`, a writer in worktree `y`, becomes ready with it.
    let (mut app, _directory) = new_test_app().await;
    seed_session(&mut app.sessions, app.services.db()).await;
    app.services.set_git_client(Arc::new(removable_git()));
    let mut snapshot = graph();
    let template = snapshot.nodes.remove(0);
    let done = standalone(&template, "graph", "done");
    let x = TaskWorktreeId::for_node(&"sess".into(), "graph", "done");
    let y = TaskWorktreeId::for_node(&"sess".into(), "graph", "next");
    let mut next = standalone(&template, "graph", "next");
    next.dependencies.push(ag_session::GraphDependency {
        gate: ag_session::GraphCompletionGate::ExecutionSucceeded,
        node_id: "gate".into(),
    });
    snapshot.nodes = vec![
        named(&template, "long"),
        done,
        named(&template, "gate"),
        next,
    ];
    let environments = Arc::new(RoomEnvs {
        room: AtomicBool::new(true),
        ..RoomEnvs::default()
    });
    let mut fixture = driven(&app, snapshot, environments).await;
    let driver = app.services.drive_graph(
        &fixture.snapshot,
        &fixture.cancellation,
        &fixture.executor,
        &fixture.session,
        || future::ready(Some(PermissionMode::AutoEdit)),
    );
    tokio::pin!(driver);
    let mut started = std::collections::HashMap::new();
    for _ in 0..3 {
        let (node_id, finish) = beside(&mut driver, next_run(&mut fixture.runs)).await;
        started.insert(node_id, finish);
    }
    app.services
        .db()
        .task_worktrees()
        .mark_task_worktree_ready(&x)
        .await
        .expect("worktree ready");

    // Act: `done` and `gate` settle together, so the reconcile of `x` runs
    // while the pass claims `next` in `y`.
    for id in ["done", "gate"] {
        started
            .remove(id)
            .expect("runs")
            .send(())
            .expect("finishes");
    }
    let (claimed, finish_next) = beside(&mut driver, next_run(&mut fixture.runs)).await;
    beside(&mut driver, app.services.wait_for_cleanup_tasks(None)).await;
    let kept = beside(
        &mut driver,
        app.services
            .db()
            .task_worktrees()
            .list_task_worktrees("sess"),
    )
    .await
    .expect("worktrees")
    .into_iter()
    .map(|row| row.id)
    .collect::<Vec<_>>();
    let finish_long = started.remove("long").expect("long runs");
    let long_still_runs = !finish_long.is_closed();
    finish_next.send(()).expect("next finishes");
    finish_long.send(()).expect("long finishes");
    fixture.cancellation.cancel();
    driver.await;

    // Assert
    assert_eq!(claimed, "next");
    assert!(long_still_runs, "reconciled while the pass still runs");
    assert!(!kept.contains(&x), "the settled writer's worktree went");
    assert!(kept.contains(&y), "the claimed writer's worktree stayed");
}
