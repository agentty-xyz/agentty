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
    GraphNodeRunner, GraphRunRequest, RunRepository, RunState,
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
/// completing a utility run first.
struct HeldRunner {
    runs: Arc<dyn RunRepository>,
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
        if let GraphExecutionRef::UtilityRun { run_id } = &request.dispatch.record.execution {
            self.runs
                .transition(run_id, RunState::Completed, None)
                .await?;

            return Ok(serde_json::json!({"answer": "done"}).to_string());
        }

        Ok("response".into())
    }
}

/// Places every node but `unplaceable`, whose placement fails, in a
/// workspace folder, with room for a new Env only while `room` is set;
/// `asked` counts the questions.
#[derive(Default)]
struct RoomEnvs {
    asked: AtomicUsize,
    room: AtomicBool,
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
            runs: app.services.db().runs(),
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
    assert!(!settled);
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
    assert!(!settled);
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
    beside(&mut driver, async {
        for _ in 0..64 {
            tokio::task::yield_now().await;
        }
    })
    .await;
    let idle = environments.asked.load(Ordering::SeqCst);
    let started_more = fixture.runs.try_recv().is_ok();
    finish_long.send(()).expect("long finishes");
    fixture.cancellation.cancel();
    driver.await;

    // Assert
    assert_eq!(asked, [2, 3, 4], "one scan per wake");
    assert_eq!(idle, 4, "no scan without a wake");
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

    // Act: both settle; the pass returns its failure with their receipts.
    for (_, finish) in started.drain() {
        finish.send(()).expect("finishes");
    }
    drive_until(&mut driver, || approval_notices(&fixture.session) > 0).await;
    fixture.cancellation.cancel();
    driver.await;

    // Assert
    assert_eq!(approval_notices(&fixture.session), 1, "announced once");
}
