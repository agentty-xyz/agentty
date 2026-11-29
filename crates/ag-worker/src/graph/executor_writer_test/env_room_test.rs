//! Room for a new Env: the resolver decides inside the claim, before the
//! writer pool, so a node waiting for room takes no slot and holds no place
//! in the writer queue.

use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use ag_contracts::OneShotError;
use ag_session::{GraphBlockedReason, GraphNode, GraphWorkspaceAccess};
use async_trait::async_trait;
use tokio::sync::mpsc;

use super::{executor, graph, is_woken, jobs, node_ids, run_ready, run_ready_in, within, writer};
use crate::graph::support_test::workspace;
use crate::graph::{
    GraphDispatch, GraphEnvDemand, GraphEnvLocation, GraphEnvResolver, GraphResources,
};

/// Places every node in the workspace and has room for a new Env only
/// while `room` is set, refusing for disk space with the sibling it was
/// asked about; `asked` counts the questions.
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
        _node: &GraphNode,
    ) -> Result<Option<GraphEnvLocation>, OneShotError> {
        Ok(Some(workspace()))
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
        demand: &GraphEnvDemand,
    ) -> Result<(), GraphBlockedReason> {
        self.asked.fetch_add(1, Ordering::SeqCst);
        if self.room.load(Ordering::SeqCst) {
            return Ok(());
        }

        Err(GraphBlockedReason::DiskSpace {
            free: 1,
            needed: demand.largest_sibling_bytes * 2,
            unmeasured: 0,
        })
    }
}

#[tokio::test]
async fn a_writer_without_room_for_its_env_takes_no_slot_and_no_queue_place() {
    // Arrange: one writer slot; `new-api` would create its Env.
    let resources = GraphResources::new(jobs(8), HashMap::new()).with_writers(jobs(1), jobs(4));
    let (started, mut runs) = mpsc::unbounded_channel();
    let waiting = graph("waiting", &[("new-api", writer())]);
    let other = graph("other", &[("ui", writer())]);
    let waiting_executor = executor(&waiting, &resources, &started);
    let other_executor = executor(&other, &resources, &started);
    let envs = Arc::new(RoomEnvs::default());

    // Act
    let refused = run_ready_in(&waiting_executor, "waiting", envs.clone())
        .await
        .expect("pass task")
        .expect("refusal defers the writer");
    let other_pass = run_ready(&other_executor, "other");
    let (other_node, _, finish_other) = runs.recv().await.expect("the slot is free");
    finish_other.send(()).expect("other writer runs");
    let other_receipts = other_pass.await.expect("pass").expect("admitted");

    // Assert
    assert_eq!(node_ids(&refused), Vec::<&str>::new());
    assert_eq!(
        waiting_executor.resource_waits(),
        vec![(
            "new-api".to_string(),
            GraphBlockedReason::DiskSpace {
                free: 1,
                needed: 14,
                unmeasured: 0,
            }
        )]
    );
    assert_eq!(other_node, "ui");
    assert_eq!(node_ids(&other_receipts), ["ui"]);
    assert!(!is_woken(&waiting_executor), "no queue place to wake");

    // Act: room frees, so the next pass creates the Env.
    envs.room.store(true, Ordering::SeqCst);
    let pass = run_ready_in(&waiting_executor, "waiting", envs);
    let (admitted_node, _, finish) = runs.recv().await.expect("writer runs");
    finish.send(()).expect("finished");
    let receipts = pass.await.expect("pass").expect("admitted");

    // Assert
    assert_eq!(admitted_node, "new-api");
    assert_eq!(node_ids(&receipts), ["new-api"]);
    assert_eq!(waiting_executor.resource_waits(), Vec::new());
}

#[tokio::test]
async fn a_node_in_an_existing_env_is_not_asked_about_room() {
    // Arrange
    let resources = GraphResources::new(jobs(8), HashMap::new()).with_writers(jobs(1), jobs(4));
    let (started, mut runs) = mpsc::unbounded_channel();
    let existing = graph("existing", &[("api", writer())]);
    let existing_executor = executor(&existing, &resources, &started);
    let envs: Arc<dyn GraphEnvResolver> = Arc::new(RoomEnvs::default());

    // Act
    let pass = run_ready_in(&existing_executor, "existing", envs);
    let (node, _, finish) = runs.recv().await.expect("writer runs");
    finish.send(()).expect("finished");
    let receipts = pass.await.expect("pass").expect("admitted");
    let default_room = crate::graph::support_test::environments()
        .admit_new_env(&existing.nodes[0], &GraphEnvDemand::default());

    // Assert
    assert_eq!(node, "api");
    assert_eq!(node_ids(&receipts), ["api"]);
    assert_eq!(default_room, Ok(()));
}

#[tokio::test]
async fn a_writer_without_room_beside_a_long_turn_waits_without_spinning_until_it_settles() {
    // Arrange: `long` runs while `new-api` finds no room for its Env.
    let resources = GraphResources::new(jobs(8), HashMap::new()).with_writers(jobs(1), jobs(4));
    let (started, mut runs) = mpsc::unbounded_channel();
    let waiting = graph(
        "waiting",
        &[
            ("long", GraphWorkspaceAccess::SharedRead),
            ("new-api", writer()),
        ],
    );
    let other = graph("other", &[("ui", writer())]);
    let waiting_executor = executor(&waiting, &resources, &started);
    let other_executor = executor(&other, &resources, &started);
    let envs = Arc::new(RoomEnvs::default());
    let pass = run_ready_in(&waiting_executor, "waiting", envs.clone());
    let (long, _, finish_long) = within(runs.recv()).await.expect("long turn runs");

    // Act: the call idles beside the long turn; another session's writer
    // takes the slot, since the refused writer holds no queue place.
    for _ in 0..64 {
        tokio::task::yield_now().await;
    }
    let asked_while_idle = envs.asked.load(Ordering::SeqCst);
    let other_pass = run_ready(&other_executor, "other");
    let (other_node, _, finish_other) = within(runs.recv()).await.expect("the slot is free");
    finish_other.send(()).expect("other writer runs");
    within(other_pass).await.expect("pass").expect("admitted");
    for _ in 0..64 {
        tokio::task::yield_now().await;
    }
    let asked_after_other = envs.asked.load(Ordering::SeqCst);
    let waits = waiting_executor.resource_waits();

    // Act: the long turn settles, so the next scan asks again and, still
    // without room, the call ends.
    finish_long.send(()).expect("long turn finishes");
    let receipts = within(pass).await.expect("pass").expect("admitted");

    // Assert
    assert_eq!(long, "long");
    assert_eq!(asked_while_idle, 1, "one question, then no rescan");
    assert_eq!(other_node, "ui");
    assert_eq!(asked_after_other, 1, "a slot freeing does not wake it");
    assert!(matches!(
        waits.as_slice(),
        [(node, GraphBlockedReason::DiskSpace { .. })] if node == "new-api"
    ));
    assert_eq!(
        envs.asked.load(Ordering::SeqCst),
        2,
        "the settlement wakes it"
    );
    assert_eq!(node_ids(&receipts), ["long"]);
    assert!(!is_woken(&waiting_executor), "no queue place to wake");
}

#[tokio::test]
async fn a_rescan_request_places_a_writer_without_room_again_while_a_long_turn_runs() {
    // Arrange: `long` runs while `new-api` finds no room for its Env.
    let resources = GraphResources::new(jobs(8), HashMap::new()).with_writers(jobs(1), jobs(4));
    let (started, mut runs) = mpsc::unbounded_channel();
    let waiting = graph(
        "waiting",
        &[
            ("long", GraphWorkspaceAccess::SharedRead),
            ("new-api", writer()),
        ],
    );
    let executor = executor(&waiting, &resources, &started);
    let envs = Arc::new(RoomEnvs::default());
    let mut scans = executor.subscribe_scans();
    let pass = run_ready_in(&executor, "waiting", envs.clone());
    let (long, _, finish_long) = within(runs.recv()).await.expect("long turn runs");
    within(scans.changed()).await.expect("the first scan ends");

    // Act: room frees, which only the host can tell it.
    envs.room.store(true, Ordering::SeqCst);
    executor.rescan();
    let (writer_node, _, finish_writer) = within(runs.recv()).await.expect("writer runs");
    let long_still_runs = !finish_long.is_closed();
    finish_writer.send(()).expect("writer finishes");
    finish_long.send(()).expect("long finishes");
    let receipts = within(pass).await.expect("pass").expect("admitted");

    // Assert
    assert_eq!(long, "long");
    assert_eq!(writer_node, "new-api");
    assert!(long_still_runs, "it starts during the long turn");
    assert_eq!(node_ids(&receipts), ["long", "new-api"]);
}

#[tokio::test]
async fn rescan_requests_with_nothing_changed_cost_one_scan_each_and_register_nothing() {
    // Arrange
    let resources = GraphResources::new(jobs(8), HashMap::new()).with_writers(jobs(1), jobs(4));
    let (started, mut runs) = mpsc::unbounded_channel();
    let waiting = graph(
        "waiting",
        &[
            ("long", GraphWorkspaceAccess::SharedRead),
            ("new-api", writer()),
        ],
    );
    let executor = executor(&waiting, &resources, &started);
    let envs = Arc::new(RoomEnvs::default());
    let mut scans = executor.subscribe_scans();
    let pass = run_ready_in(&executor, "waiting", envs.clone());
    let (_, _, finish_long) = within(runs.recv()).await.expect("long turn runs");
    within(scans.changed()).await.expect("the first scan ends");

    // Act
    let mut asked = Vec::new();
    for _ in 0..3 {
        executor.rescan();
        within(scans.changed()).await.expect("a scan ends");
        asked.push(envs.asked.load(Ordering::SeqCst));
    }
    for _ in 0..64 {
        tokio::task::yield_now().await;
    }
    let idle = envs.asked.load(Ordering::SeqCst);
    let woken = is_woken(&executor);
    finish_long.send(()).expect("long finishes");
    let receipts = within(pass).await.expect("pass").expect("admitted");

    // Assert
    assert_eq!(asked, [2, 3, 4], "one scan per request");
    assert_eq!(idle, 4, "no scan without a request");
    assert!(!woken, "no queue place, no wakeup");
    assert!(runs.try_recv().is_err());
    assert_eq!(node_ids(&receipts), ["long"]);
}

/// Places every node in the workspace and, the first time it is asked
/// about room, refuses it but asks the executor to scan again and makes
/// room, as a host that saw space free during that scan would.
#[derive(Default)]
struct RescanningEnvs {
    executor: std::sync::OnceLock<std::sync::Weak<crate::graph::GraphExecutor>>,
    room: AtomicBool,
}

#[async_trait]
impl GraphEnvResolver for RescanningEnvs {
    async fn locate(
        &self,
        _graph_id: &str,
        _node: &GraphNode,
    ) -> Result<Option<GraphEnvLocation>, OneShotError> {
        Ok(Some(workspace()))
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
        if self.room.swap(true, Ordering::SeqCst) {
            return Ok(());
        }
        if let Some(executor) = self.executor.get().and_then(std::sync::Weak::upgrade) {
            executor.rescan();
        }

        Err(GraphBlockedReason::DiskSpace {
            free: 1,
            needed: 2,
            unmeasured: 0,
        })
    }
}

#[tokio::test]
async fn a_rescan_requested_during_the_last_scan_scans_again_before_returning() {
    // Arrange: nothing else runs, so the refusing scan would end the call.
    let resources = GraphResources::new(jobs(8), HashMap::new()).with_writers(jobs(1), jobs(4));
    let (started, mut runs) = mpsc::unbounded_channel();
    let waiting = graph("waiting", &[("new-api", writer())]);
    let executor = executor(&waiting, &resources, &started);
    let envs = Arc::new(RescanningEnvs::default());
    let _ = envs.executor.set(Arc::downgrade(&executor));

    // Act
    let pass = run_ready_in(&executor, "waiting", envs);
    let (writer_node, _, finish) = within(runs.recv()).await.expect("writer runs");
    finish.send(()).expect("writer finishes");
    let receipts = within(pass).await.expect("pass").expect("admitted");

    // Assert
    assert_eq!(writer_node, "new-api");
    assert_eq!(node_ids(&receipts), ["new-api"]);
}
