//! Graph executor tests for the shared writer pool: admission across
//! executors, arrival order, readers, released slots, wakeups, waits, and
//! build job caps.

use std::collections::{HashMap, HashSet};
use std::future::Future;
use std::num::{NonZeroU64, NonZeroUsize};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll, Waker};

use ag_contracts::{OneShotError, PermissionMode, ProviderCallBudget};
use ag_session::{
    EnvId, ExecutionGraph, GraphBlockedReason, GraphCompletionGate, GraphDependency,
    GraphWorkspaceAccess,
};
use async_trait::async_trait;
use tokio::sync::{mpsc, oneshot};

use crate::graph::support_test::{dispatch, environments};
use crate::graph::{
    GraphAdmission, GraphAdmissionGate, GraphClaimDemand, GraphDispatch, GraphDispatchRepository,
    GraphEnvDemand, GraphEnvLocation, GraphEnvResolver, GraphExecutionRecord, GraphExecutor,
    GraphNodeRunner, GraphResources, GraphRunRequest,
};

/// One started run: its node, its build job cap, and the gate that lets it
/// finish.
type StartedRun = (String, Option<NonZeroUsize>, oneshot::Sender<()>);

/// Runner whose runs report their start and wait until the test lets them
/// finish; a node named `panics` panics instead, and one named `fails`
/// fails once let finish.
struct GatedRunner(mpsc::UnboundedSender<StartedRun>);

#[async_trait]
impl GraphNodeRunner for GatedRunner {
    fn supports(&self, _node: &ag_session::GraphNode) -> bool {
        true
    }

    async fn run(&self, request: GraphRunRequest) -> Result<String, OneShotError> {
        assert_ne!(request.dispatch.node.id, "panics", "scripted runner panic");
        let (finish, finished) = oneshot::channel();
        let _ = self
            .0
            .send((request.dispatch.node.id.clone(), request.build_jobs, finish));
        let _ = finished.await;
        if request.dispatch.node.id == "fails" {
            return Err(OneShotError::new("scripted failure"));
        }

        Ok("response".into())
    }
}

/// Claims like the storage adapter: a claimed node is `Existing`, a node
/// waiting for a dependency is `Blocked`, and only then is the gate asked.
/// Nodes in `failing` fail their claim after the gate admitted them, and
/// every graph load fails once `stale` is set.
struct FakeRepository {
    claimed: Mutex<HashSet<String>>,
    failing: HashSet<String>,
    graph: ExecutionGraph,
    settled: Mutex<HashSet<String>>,
    stale: Arc<AtomicBool>,
}

impl FakeRepository {
    fn claim_node(
        &self,
        node_id: &str,
        gate: Option<&dyn GraphAdmissionGate>,
    ) -> Result<GraphAdmission, OneShotError> {
        let node = self
            .graph
            .nodes
            .iter()
            .find(|node| node.id == node_id)
            .cloned()
            .expect("graph node");
        let record = GraphExecutionRecord {
            graph_id: self.graph.id.clone(),
            node_id: node_id.into(),
            ..dispatch().record
        };
        let mut claimed = self.claimed.lock().expect("claims");
        if claimed.contains(node_id) {
            return Ok(GraphAdmission::Existing(record));
        }
        let settled = self.settled.lock().expect("settled");
        if node
            .dependencies
            .iter()
            .any(|dependency| !settled.contains(&dependency.node_id))
        {
            return Ok(GraphAdmission::Blocked);
        }
        // A node whose name starts with `new` creates its Env in the claim.
        let demand = GraphClaimDemand {
            new_env: node_id.starts_with("new").then_some(GraphEnvDemand {
                largest_sibling_bytes: 7,
                unmeasured_siblings: 0,
            }),
        };
        if gate.is_some_and(|gate| !gate.admit(&demand)) {
            return Ok(GraphAdmission::Blocked);
        }
        if self.failing.contains(node_id) {
            return Err(OneShotError::new("claim failed"));
        }
        claimed.insert(node_id.to_string());

        Ok(GraphAdmission::Claimed(Box::new(GraphDispatch {
            inputs: Vec::new(),
            node,
            record,
        })))
    }
}

#[async_trait]
impl GraphDispatchRepository for FakeRepository {
    async fn graph(
        &self,
        _id: &str,
        _revision: NonZeroU64,
    ) -> Result<ExecutionGraph, OneShotError> {
        if self.stale.load(Ordering::SeqCst) {
            return Err(OneShotError::new("Stale graph revision"));
        }

        Ok(self.graph.clone())
    }

    async fn claim(
        &self,
        _graph_id: &str,
        _revision: NonZeroU64,
        node_id: &str,
        _execution_id: &str,
        _location: &GraphEnvLocation,
    ) -> Result<GraphAdmission, OneShotError> {
        self.claim_node(node_id, None)
    }

    async fn claim_gated(
        &self,
        _graph_id: &str,
        _revision: NonZeroU64,
        node_id: &str,
        _execution_id: &str,
        _location: &GraphEnvLocation,
        gate: Arc<dyn GraphAdmissionGate>,
    ) -> Result<GraphAdmission, OneShotError> {
        self.claim_node(node_id, Some(gate.as_ref()))
    }

    async fn finish(&self, dispatch: &GraphDispatch, _body: &str) -> Result<(), OneShotError> {
        self.settled
            .lock()
            .expect("settled")
            .insert(dispatch.node.id.clone());

        Ok(())
    }

    async fn fail(&self, record: &GraphExecutionRecord, _error: &str) -> Result<(), OneShotError> {
        self.settled
            .lock()
            .expect("settled")
            .insert(record.node_id.clone());

        Ok(())
    }
}

fn jobs(count: usize) -> NonZeroUsize {
    NonZeroUsize::new(count).expect("positive count")
}

fn writer() -> GraphWorkspaceAccess {
    GraphWorkspaceAccess::ExclusiveWrite
}

/// Graph `id` whose nodes, named by `nodes` with their access, each work in
/// an Env of their own, so only the writer pool can make them wait.
fn graph(id: &str, nodes: &[(&str, GraphWorkspaceAccess)]) -> ExecutionGraph {
    ExecutionGraph {
        id: id.into(),
        nodes: nodes
            .iter()
            .map(|(node_id, access)| {
                let mut node = dispatch().node;
                node.id = (*node_id).into();
                node.env_id = EnvId::SessionWorktree((*node_id).into());
                node.execution.workspace_access = *access;

                node
            })
            .collect(),
        revision: NonZeroU64::MIN,
        session_id: id.into(),
    }
}

/// Makes node `index` of `graph` wait for the successful execution of
/// `dependency`.
fn depend(graph: &mut ExecutionGraph, index: usize, dependency: &str) {
    graph.nodes[index].dependencies.push(GraphDependency {
        gate: GraphCompletionGate::ExecutionSucceeded,
        node_id: dependency.into(),
    });
}

/// Executor of `graph` over `resources`, whose runs report to `started`.
fn executor(
    graph: &ExecutionGraph,
    resources: &GraphResources,
    started: &mpsc::UnboundedSender<StartedRun>,
) -> Arc<GraphExecutor> {
    executor_with(graph, resources, started, &[], HashSet::new())
}

/// Like [`executor`], with `claimed` nodes already claimed and `failing`
/// nodes failing their claim, and a spent `spent` budget.
fn executor_with(
    graph: &ExecutionGraph,
    resources: &GraphResources,
    started: &mpsc::UnboundedSender<StartedRun>,
    claimed: &[&str],
    failing: HashSet<String>,
) -> Arc<GraphExecutor> {
    stalling_executor(graph, resources, started, claimed, failing).0
}

/// Like [`executor_with`], also returning the switch that makes every
/// later graph load of the executor fail.
fn stalling_executor(
    graph: &ExecutionGraph,
    resources: &GraphResources,
    started: &mpsc::UnboundedSender<StartedRun>,
    claimed: &[&str],
    failing: HashSet<String>,
) -> (Arc<GraphExecutor>, Arc<AtomicBool>) {
    let stale = Arc::new(AtomicBool::new(false));
    let repository = FakeRepository {
        claimed: Mutex::new(claimed.iter().map(|id| (*id).to_string()).collect()),
        failing,
        graph: graph.clone(),
        settled: Mutex::default(),
        stale: Arc::clone(&stale),
    };

    let executor = Arc::new(GraphExecutor::new(
        Arc::new(repository),
        Arc::new(resources.with_budgets(HashMap::from([(
            "spent".to_string(),
            ProviderCallBudget::new(0),
        )]))),
        Arc::new(GatedRunner(started.clone())),
    ));

    (executor, stale)
}

/// Starts one dispatch pass of `graph_id` on its own task.
fn run_ready(
    executor: &Arc<GraphExecutor>,
    graph_id: &str,
) -> tokio::task::JoinHandle<Result<Vec<GraphExecutionRecord>, OneShotError>> {
    run_ready_in(executor, graph_id, environments())
}

/// Like [`run_ready`], placing the nodes through `environments`.
fn run_ready_in(
    executor: &Arc<GraphExecutor>,
    graph_id: &str,
    environments: Arc<dyn GraphEnvResolver>,
) -> tokio::task::JoinHandle<Result<Vec<GraphExecutionRecord>, OneShotError>> {
    let executor = Arc::clone(executor);
    let graph_id = graph_id.to_string();

    tokio::spawn(async move {
        executor
            .run_ready(
                &graph_id,
                NonZeroU64::MIN,
                &environments,
                PermissionMode::AutoEdit,
            )
            .await
    })
}

/// Runs one dispatch pass of `graph_id` to its end.
async fn run_pass(
    executor: &Arc<GraphExecutor>,
    graph_id: &str,
) -> Result<Vec<GraphExecutionRecord>, OneShotError> {
    run_ready(executor, graph_id).await.expect("pass task")
}

fn node_ids(receipts: &[GraphExecutionRecord]) -> Vec<&str> {
    receipts
        .iter()
        .map(|receipt| receipt.node_id.as_str())
        .collect()
}

fn writer_wait(node_id: &str, limit: usize, running: usize) -> Vec<(String, GraphBlockedReason)> {
    vec![(
        node_id.to_string(),
        GraphBlockedReason::WriterCapacity { limit, running },
    )]
}

/// Awaits `future`, failing the test instead of hanging when the pool never
/// serves it.
async fn within<T>(future: impl Future<Output = T>) -> T {
    tokio::time::timeout(std::time::Duration::from_secs(5), future)
        .await
        .expect("served in time")
}

/// Whether `executor` holds a place in the writer pool's queue.
fn is_queued(executor: &GraphExecutor) -> bool {
    let waiter = Arc::downgrade(&executor.capacity_wake);

    executor
        .resources
        .writers
        .lock()
        .waiters
        .iter()
        .any(|queued| queued.ptr_eq(&waiter))
}

/// Yields until `executor` holds no place in the writer queue, failing the
/// test instead of hanging.
async fn until_unqueued(executor: &GraphExecutor) {
    within(async {
        while is_queued(executor) {
            tokio::task::yield_now().await;
        }
    })
    .await;
}

/// Whether `executor` was woken for a writer slot, without waiting.
fn is_woken(executor: &GraphExecutor) -> bool {
    let mut woken = std::pin::pin!(executor.capacity_released());

    matches!(
        woken.as_mut().poll(&mut Context::from_waker(Waker::noop())),
        Poll::Ready(())
    )
}

#[path = "executor_writer_test/admission_test.rs"]
mod admission;
#[path = "executor_writer_test/env_room_test.rs"]
mod env_room;
#[path = "executor_writer_test/queue_test.rs"]
mod queue;
#[path = "executor_writer_test/release_test.rs"]
mod release;
#[path = "executor_writer_test/rescan_test.rs"]
mod rescan;
