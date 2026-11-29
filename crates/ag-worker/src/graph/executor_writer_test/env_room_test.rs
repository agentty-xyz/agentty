//! Room for a new Env: the resolver decides inside the claim, before the
//! writer pool, so a node waiting for room takes no slot and holds no place
//! in the writer queue.

use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use ag_contracts::OneShotError;
use ag_session::{GraphBlockedReason, GraphNode};
use async_trait::async_trait;
use tokio::sync::mpsc;

use super::{executor, graph, is_woken, jobs, node_ids, run_ready, run_ready_in, writer};
use crate::graph::support_test::workspace;
use crate::graph::{
    GraphDispatch, GraphEnvDemand, GraphEnvLocation, GraphEnvResolver, GraphResources,
};

/// Places every node in the workspace and has room for a new Env only
/// while `room` is set, refusing for disk space with the sibling it was
/// asked about.
struct RoomEnvs {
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
    let envs = Arc::new(RoomEnvs {
        room: AtomicBool::new(false),
    });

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
    let envs: Arc<dyn GraphEnvResolver> = Arc::new(RoomEnvs {
        room: AtomicBool::new(false),
    });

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
