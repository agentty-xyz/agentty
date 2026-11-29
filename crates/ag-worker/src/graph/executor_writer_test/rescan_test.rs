//! Scans between settlements: a node that becomes ready starts while its
//! peers still run, and dispatch capacity, the writer pool, Env leases and
//! cancellation still bound what starts; a wave-limited executor still
//! settles each wave first.

use std::collections::{BTreeSet, HashMap, HashSet};
use std::num::NonZeroU64;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use ag_contracts::{OneShotError, PermissionMode};
use ag_session::{EnvId, ExecutionGraph, GraphWorkspaceAccess};
use async_trait::async_trait;
use tokio::sync::{Notify, mpsc, oneshot};
use tokio_util::sync::CancellationToken;

use super::{
    FakeRepository, GatedRunner, StartedRun, depend, executor, executor_with, graph, jobs,
    node_ids, run_ready, within, writer, writer_wait,
};
use crate::graph::support_test::environments;
use crate::graph::{
    GraphAdmission, GraphAdmissionGate, GraphDispatch, GraphDispatchRepository, GraphEnvLocation,
    GraphExecutionRecord, GraphExecutor, GraphResources,
};

/// A reader node, which takes no writer slot.
fn reader() -> GraphWorkspaceAccess {
    GraphWorkspaceAccess::SharedRead
}

/// Receives the next run start, failing instead of hanging.
async fn next_start(
    runs: &mut mpsc::UnboundedReceiver<StartedRun>,
) -> (String, oneshot::Sender<()>) {
    let (node_id, _, finish) = within(runs.recv()).await.expect("a node starts");

    (node_id, finish)
}

#[tokio::test]
async fn a_dependent_of_a_fast_node_starts_while_a_slow_sibling_still_runs() {
    // Arrange
    let resources = GraphResources::new(jobs(8), HashMap::new());
    let (started, mut runs) = mpsc::unbounded_channel();
    let mut graph = graph(
        "graph",
        &[
            ("fast", reader()),
            ("slow", reader()),
            ("dependent", reader()),
        ],
    );
    depend(&mut graph, 2, "fast");
    let executor = executor(&graph, &resources, &started);
    let pass = run_ready(&executor, "graph");
    let mut first = vec![next_start(&mut runs).await, next_start(&mut runs).await];
    first.sort_by(|left, right| left.0.cmp(&right.0));
    let [(fast, finish_fast), (slow, finish_slow)] = <[_; 2]>::try_from(first).expect("two");

    // Act: the fast node settles while the slow one still runs.
    finish_fast.send(()).expect("fast finishes");
    let (dependent, finish_dependent) = next_start(&mut runs).await;
    finish_dependent.send(()).expect("dependent finishes");
    finish_slow.send(()).expect("slow finishes");
    let receipts = within(pass).await.expect("pass").expect("admitted");

    // Assert
    assert_eq!((fast.as_str(), slow.as_str()), ("fast", "slow"));
    assert_eq!(dependent, "dependent", "it starts before the slow one ends");
    assert_eq!(receipts.len(), 3);
}

#[tokio::test]
async fn a_writer_refused_a_slot_starts_once_a_writer_of_its_graph_settles() {
    // Arrange: one writer slot; `first` takes it, `second` is refused, and
    // the reader keeps the pass running.
    let resources = GraphResources::new(jobs(8), HashMap::new()).with_writers(jobs(1), jobs(2));
    let (started, mut runs) = mpsc::unbounded_channel();
    let graph = graph(
        "graph",
        &[
            ("first", writer()),
            ("second", writer()),
            ("reader", reader()),
        ],
    );
    let executor = executor(&graph, &resources, &started);
    let pass = run_ready(&executor, "graph");
    let mut started_first = vec![next_start(&mut runs).await, next_start(&mut runs).await];
    started_first.sort_by(|left, right| left.0.cmp(&right.0));
    let [(first, finish_first), (reader_id, finish_reader)] =
        <[_; 2]>::try_from(started_first).expect("two");

    // Act
    finish_first.send(()).expect("first finishes");
    let (second, finish_second) = next_start(&mut runs).await;
    finish_second.send(()).expect("second finishes");
    finish_reader.send(()).expect("reader finishes");
    let receipts = within(pass).await.expect("pass").expect("admitted");

    // Assert
    assert_eq!((first.as_str(), reader_id.as_str()), ("first", "reader"));
    assert_eq!(second, "second", "it starts while the reader still runs");
    assert_eq!(receipts.len(), 3);
}

#[tokio::test]
async fn a_node_waiting_for_its_parents_env_starts_once_the_parent_settles() {
    // Arrange: `parent` writes in Env `shared`, where `child` works too;
    // `sibling` runs elsewhere and keeps the pass running.
    let resources = GraphResources::new(jobs(8), HashMap::new());
    let (started, mut runs) = mpsc::unbounded_channel();
    let mut graph = graph(
        "graph",
        &[
            ("parent", writer()),
            ("sibling", reader()),
            ("child", writer()),
        ],
    );
    graph.nodes[0].env_id = EnvId::SessionWorktree("shared".into());
    graph.nodes[2].env_id = EnvId::SessionWorktree("shared".into());
    let executor = executor(&graph, &resources, &started);
    let mut scans = executor.subscribe_scans();
    let pass = run_ready(&executor, "graph");
    let mut first = vec![next_start(&mut runs).await, next_start(&mut runs).await];
    first.sort_by(|left, right| left.0.cmp(&right.0));
    let [(parent, finish_parent), (sibling, finish_sibling)] =
        <[_; 2]>::try_from(first).expect("two");
    // The scan has reached `child` once it ended.
    within(scans.changed()).await.expect("the first scan ends");
    let child_early = runs.try_recv().is_ok();

    // Act
    finish_parent.send(()).expect("parent finishes");
    let (child, finish_child) = next_start(&mut runs).await;
    finish_child.send(()).expect("child finishes");
    finish_sibling.send(()).expect("sibling finishes");
    let receipts = within(pass).await.expect("pass").expect("admitted");

    // Assert
    assert_eq!((parent.as_str(), sibling.as_str()), ("parent", "sibling"));
    assert!(!child_early, "never two nodes writing in one Env");
    assert_eq!(child, "child", "it starts while the sibling still runs");
    assert_eq!(receipts.len(), 3);
}

#[tokio::test]
async fn a_wave_limited_executor_settles_each_wave_before_the_next() {
    // Arrange
    let resources = GraphResources::new(jobs(8), HashMap::new());
    let (started, mut runs) = mpsc::unbounded_channel();
    let graph = graph(
        "graph",
        &[("a", reader()), ("b", reader()), ("c", reader())],
    );
    let executor = Arc::new(
        GraphExecutor::new(
            Arc::new(fake_repository(&graph)),
            Arc::new(resources.with_budgets(HashMap::new())),
            Arc::new(GatedRunner(started.clone())),
        )
        .with_wave_limit(jobs(1)),
    );
    let pass = run_ready(&executor, "graph");

    // Act: waves of one node: each finishes before the next may start.
    let mut order = Vec::new();
    let mut alone = true;
    for _ in 0..3 {
        let (node_id, finish) = next_start(&mut runs).await;
        alone &= runs.try_recv().is_err();
        order.push(node_id);
        finish.send(()).expect("finishes");
    }
    let receipts = within(pass).await.expect("pass").expect("admitted");

    // Assert
    assert_eq!(order, ["a", "b", "c"]);
    assert!(alone, "one node runs at a time");
    assert_eq!(receipts.len(), 3);
}

#[tokio::test]
async fn nothing_starts_once_the_run_scope_is_canceled() {
    // Arrange: one capacity slot; `first` runs and `second` waits for it.
    let resources = GraphResources::new(jobs(1), HashMap::new());
    let (started, mut runs) = mpsc::unbounded_channel();
    let graph = graph("graph", &[("first", reader()), ("second", reader())]);
    let executor = executor(&graph, &resources, &started);
    let cancellation = CancellationToken::new();
    let scoped = Arc::clone(&executor);
    let scope = crate::RunScope {
        cancellation: Some(cancellation.clone()),
        ..crate::RunScope::default()
    };
    let pass = tokio::spawn(crate::in_scope(scope, async move {
        scoped
            .run_ready(
                "graph",
                std::num::NonZeroU64::MIN,
                &environments(),
                PermissionMode::AutoEdit,
            )
            .await
    }));
    let (first, finish_first) = next_start(&mut runs).await;

    // Act: the stop comes while `first` runs; it then settles.
    cancellation.cancel();
    finish_first.send(()).expect("first finishes");
    let receipts = within(pass).await.expect("pass").expect("settled");

    // Assert
    assert_eq!(first, "first");
    assert_eq!(receipts.len(), 1, "only the running node settled");
    assert!(runs.try_recv().is_err(), "nothing started after the stop");
}

#[tokio::test]
async fn capacity_and_the_writer_pool_hold_under_any_settle_order() {
    // Arrange: three capacity slots and two writer slots for ten nodes,
    // settled in an order a fixed seed picks.
    for seed in [7_u64, 42, 1_234_567] {
        let resources = GraphResources::new(jobs(3), HashMap::new()).with_writers(jobs(2), jobs(4));
        let (started, mut runs) = mpsc::unbounded_channel();
        let nodes = (0..10)
            .map(|index| {
                let access = if index % 3 == 0 { reader() } else { writer() };
                (format!("node-{index}"), access)
            })
            .collect::<Vec<_>>();
        let named = nodes
            .iter()
            .map(|(id, access)| (id.as_str(), *access))
            .collect::<Vec<_>>();
        let graph = graph("graph", &named);
        let executor = executor(&graph, &resources, &started);
        let pass = run_ready(&executor, "graph");
        let mut model = Model::new(&nodes);
        let mut running = HashMap::new();
        let mut rng = seed;

        // Act: after every settlement, exactly what the model expects starts.
        let mut expected = model.admit();
        loop {
            let mut observed = BTreeSet::new();
            for _ in 0..expected.len() {
                let (node_id, finish) = next_start(&mut runs).await;
                observed.insert(node_id.clone());
                running.insert(node_id, finish);
            }
            assert_eq!(observed, expected, "the scan starts what may run");
            assert!(running.len() <= 3, "capacity holds");
            assert!(model.writers_running() <= 2, "the writer pool holds");
            if running.is_empty() {
                break;
            }
            rng = rng.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1);
            let mut ids = running.keys().cloned().collect::<Vec<_>>();
            ids.sort();
            let chosen = ids[usize::try_from(rng >> 33).unwrap_or_default() % ids.len()].clone();
            running
                .remove(&chosen)
                .expect("running")
                .send(())
                .expect("finishes");
            model.settle(&chosen);
            expected = model.admit();
        }
        let receipts = within(pass).await.expect("pass").expect("admitted");

        // Assert
        assert_eq!(receipts.len(), 10, "seed {seed} ran every node");
        assert!(runs.try_recv().is_err());
    }
}

/// What the executor admits, modeled: in declaration order, a node starts
/// while a capacity slot is free, and a writer only while a writer slot is.
struct Model {
    nodes: Vec<(String, bool)>,
    running: HashSet<String>,
    started: HashSet<String>,
}

impl Model {
    fn new(nodes: &[(String, GraphWorkspaceAccess)]) -> Self {
        Self {
            nodes: nodes
                .iter()
                .map(|(id, access)| (id.clone(), *access == GraphWorkspaceAccess::ExclusiveWrite))
                .collect(),
            running: HashSet::new(),
            started: HashSet::new(),
        }
    }

    fn writers_running(&self) -> usize {
        self.nodes
            .iter()
            .filter(|(id, is_writer)| *is_writer && self.running.contains(id))
            .count()
    }

    /// Starts and returns what a scan now admits.
    fn admit(&mut self) -> BTreeSet<String> {
        let mut admitted = BTreeSet::new();
        for (id, is_writer) in self.nodes.clone() {
            if self.running.len() >= 3 {
                break;
            }
            if self.started.contains(&id) || (is_writer && self.writers_running() >= 2) {
                continue;
            }
            self.started.insert(id.clone());
            self.running.insert(id.clone());
            admitted.insert(id);
        }

        admitted
    }

    fn settle(&mut self, id: &str) {
        self.running.remove(id);
    }
}

/// A fake repository for `graph` with nothing claimed.
pub(super) fn fake_repository(graph: &ag_session::ExecutionGraph) -> FakeRepository {
    FakeRepository {
        claimed: Mutex::default(),
        failing: HashSet::new(),
        graph: graph.clone(),
        settled: Mutex::default(),
        stale: Arc::new(AtomicBool::new(false)),
    }
}

/// [`FakeRepository`] whose second claim of `hooked` decides first, then
/// tells the test and holds its answer until the test resumes it.
struct HookedRepository {
    claims: AtomicUsize,
    entered: Mutex<Option<oneshot::Sender<()>>>,
    hooked: &'static str,
    inner: FakeRepository,
    resume: Notify,
}

impl HookedRepository {
    async fn hold(
        &self,
        node_id: &str,
        admission: Result<GraphAdmission, OneShotError>,
    ) -> Result<GraphAdmission, OneShotError> {
        if node_id == self.hooked && self.claims.fetch_add(1, Ordering::SeqCst) == 1 {
            if let Some(entered) = self.entered.lock().expect("entered").take() {
                let _ = entered.send(());
            }
            self.resume.notified().await;
        }

        admission
    }
}

#[async_trait]
impl GraphDispatchRepository for HookedRepository {
    async fn graph(&self, id: &str, revision: NonZeroU64) -> Result<ExecutionGraph, OneShotError> {
        self.inner.graph(id, revision).await
    }

    async fn claim(
        &self,
        _graph_id: &str,
        _revision: NonZeroU64,
        node_id: &str,
        _execution_id: &str,
        _location: &GraphEnvLocation,
    ) -> Result<GraphAdmission, OneShotError> {
        let admission = self.inner.claim_node(node_id, None);

        self.hold(node_id, admission).await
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
        let admission = self.inner.claim_node(node_id, Some(gate.as_ref()));

        self.hold(node_id, admission).await
    }

    async fn finish(&self, dispatch: &GraphDispatch, body: &str) -> Result<(), OneShotError> {
        self.inner.finish(dispatch, body).await
    }

    async fn fail(&self, record: &GraphExecutionRecord, error: &str) -> Result<(), OneShotError> {
        self.inner.fail(record, error).await
    }
}

#[tokio::test]
async fn a_node_settling_during_the_last_scan_starts_its_dependent_in_the_same_call() {
    // Arrange: `a` and `c` run; `b` waits for `a`. `c` settling starts a
    // scan, during which `a` settles after `b` was found blocked.
    let resources = GraphResources::new(jobs(8), HashMap::new());
    let (started, mut runs) = mpsc::unbounded_channel();
    let mut graph = graph(
        "graph",
        &[("a", reader()), ("c", reader()), ("b", reader())],
    );
    depend(&mut graph, 2, "a");
    let (entered, entered_rx) = oneshot::channel();
    let repository = Arc::new(HookedRepository {
        claims: AtomicUsize::new(0),
        entered: Mutex::new(Some(entered)),
        hooked: "b",
        inner: fake_repository(&graph),
        resume: Notify::new(),
    });
    let executor = Arc::new(GraphExecutor::new(
        repository.clone(),
        Arc::new(resources.with_budgets(HashMap::new())),
        Arc::new(GatedRunner(started.clone())),
    ));
    let pass = run_ready(&executor, "graph");
    let mut first = vec![next_start(&mut runs).await, next_start(&mut runs).await];
    first.sort_by(|left, right| left.0.cmp(&right.0));
    let [(_, finish_a), (_, finish_c)] = <[_; 2]>::try_from(first).expect("two");

    // Act: `c` settles; while the scan it starts holds `b`'s blocked
    // answer, `a` settles completely, and only then the scan ends.
    finish_c.send(()).expect("c finishes");
    within(entered_rx).await.expect("b's second claim is held");
    finish_a.send(()).expect("a finishes");
    within(async {
        while executor.running_count() > 0 {
            tokio::task::yield_now().await;
        }
    })
    .await;
    repository.resume.notify_one();
    let (dependent, finish_b) = next_start(&mut runs).await;
    finish_b.send(()).expect("b finishes");
    let receipts = within(pass).await.expect("pass").expect("admitted");

    // Assert
    assert_eq!(dependent, "b", "the call starts it before returning");
    assert_eq!(node_ids(&receipts), ["a", "c", "b"]);
}

#[tokio::test]
async fn a_scan_stopped_by_a_failed_claim_keeps_the_waits_it_did_not_reach() {
    // Arrange: one writer slot, held elsewhere; `late` fails its claim once
    // `dep` settled, before the scan reaches `w`, which waits for a slot.
    let resources = GraphResources::new(jobs(8), HashMap::new()).with_writers(jobs(1), jobs(2));
    let (started, mut runs) = mpsc::unbounded_channel();
    let holder = graph("holder", &[("holder", writer())]);
    let mut waiting = graph(
        "waiting",
        &[("dep", reader()), ("late", reader()), ("w", writer())],
    );
    depend(&mut waiting, 1, "dep");
    let holder_executor = executor(&holder, &resources, &started);
    let waiting_executor = executor_with(
        &waiting,
        &resources,
        &started,
        &[],
        HashSet::from(["late".to_string()]),
    );
    let holder_pass = run_ready(&holder_executor, "holder");
    let (_, finish_holder) = next_start(&mut runs).await;
    let mut scans = waiting_executor.subscribe_scans();
    let pass = run_ready(&waiting_executor, "waiting");
    let (dep, finish_dep) = next_start(&mut runs).await;
    within(scans.changed()).await.expect("the first scan ends");
    let refused = waiting_executor.resource_waits();

    // Act
    finish_dep.send(()).expect("dep finishes");
    let failed = within(pass).await.expect("pass task");

    // Assert
    assert_eq!(dep, "dep");
    assert_eq!(refused, writer_wait("w", 1, 1));
    assert_eq!(
        failed.expect_err("the claim failed").to_string(),
        "claim failed"
    );
    assert_eq!(
        waiting_executor.resource_waits(),
        refused,
        "w was not reached"
    );
    finish_holder.send(()).expect("holder finishes");
    within(holder_pass).await.expect("pass").expect("admitted");
}

/// Runs `executor`'s graph as a host would: again on each pool wakeup
/// after a call that admitted nothing, until a call fails or admits nothing
/// while none of its writers waits.
fn host(
    executor: &Arc<GraphExecutor>,
    graph_id: &'static str,
) -> tokio::task::JoinHandle<(Vec<String>, Result<(), OneShotError>)> {
    let executor = Arc::clone(executor);

    tokio::spawn(async move {
        let mut admitted = Vec::new();
        loop {
            let pass = executor
                .run_ready_pass(
                    graph_id,
                    NonZeroU64::MIN,
                    &environments(),
                    PermissionMode::AutoEdit,
                )
                .await;
            admitted.extend(pass.receipts.iter().map(|receipt| receipt.node_id.clone()));
            if pass.result.is_err() || executor.resource_waits().is_empty() {
                return (admitted, pass.result);
            }
            executor.capacity_released().await;
        }
    })
}

/// Starts [`host`] for `executor`'s graph once its first scan ended, so it
/// waits in the writer queue, if at all, before the caller goes on.
async fn queue_in(executor: &Arc<GraphExecutor>, graph_id: &'static str) -> Hosted {
    let mut scans = executor.subscribe_scans();
    let host = host(executor, graph_id);
    within(scans.changed()).await.expect("its first scan ends");

    Hosted(host)
}

/// A running [`host`].
struct Hosted(tokio::task::JoinHandle<(Vec<String>, Result<(), OneShotError>)>);

/// Receives starts until exactly `expected` started, in any order.
async fn starts(
    runs: &mut mpsc::UnboundedReceiver<StartedRun>,
    expected: &[&str],
) -> HashMap<String, oneshot::Sender<()>> {
    let mut started = HashMap::new();
    for _ in expected {
        let (node_id, finish) = next_start(runs).await;
        started.insert(node_id, finish);
    }
    let mut ids = started.keys().cloned().collect::<Vec<_>>();
    ids.sort();
    let mut wanted = expected.iter().map(ToString::to_string).collect::<Vec<_>>();
    wanted.sort();
    assert_eq!(ids, wanted, "exactly these start");

    started
}

#[tokio::test]
async fn two_sessions_with_dependencies_shared_envs_and_a_failure_are_served_in_arrival_order() {
    for one_first in [true, false] {
        // Arrange: one writer slot, held by `holder`. Session `one` runs a
        // long reader in Env `shared`, waits for a slot for `w1`, and then
        // starts `after1` there and `panics`, which fails; session `two`
        // waits for a slot for `w2` and then starts `after2` in `shared`.
        let resources = GraphResources::new(jobs(8), HashMap::new()).with_writers(jobs(1), jobs(2));
        let (started, mut runs) = mpsc::unbounded_channel();
        let holder = graph("holder", &[("holder", writer())]);
        let mut one = graph(
            "one",
            &[
                ("long", reader()),
                ("w1", writer()),
                ("after1", reader()),
                ("panics", reader()),
            ],
        );
        depend(&mut one, 2, "w1");
        depend(&mut one, 3, "w1");
        let mut two = graph("two", &[("w2", writer()), ("after2", reader())]);
        depend(&mut two, 1, "w2");
        for node in one.nodes.iter_mut().chain(two.nodes.iter_mut()) {
            if node.execution.workspace_access == GraphWorkspaceAccess::SharedRead {
                node.env_id = EnvId::SessionWorktree("shared".into());
            }
        }
        let holder_executor = executor(&holder, &resources, &started);
        let one_executor = executor(&one, &resources, &started);
        let two_executor = executor(&two, &resources, &started);
        let holder_pass = run_ready(&holder_executor, "holder");
        let (_, finish_holder) = next_start(&mut runs).await;
        let (first, second, one_host, two_host);
        let mut long = None;
        if one_first {
            one_host = queue_in(&one_executor, "one").await;
            long = Some(starts(&mut runs, &["long"]).await);
            two_host = queue_in(&two_executor, "two").await;
            (first, second) = ("w1", "w2");
        } else {
            two_host = queue_in(&two_executor, "two").await;
            one_host = queue_in(&one_executor, "one").await;
            (first, second) = ("w2", "w1");
        }
        let mut running = long.unwrap_or_else(HashMap::new);
        if !one_first {
            running.extend(starts(&mut runs, &["long"]).await);
        }

        // Act: each freed slot goes to the first session still waiting.
        finish_holder.send(()).expect("holder finishes");
        let mut order = Vec::new();
        let mut served = starts(&mut runs, &[first]).await;
        order.push(first);
        let after_first = if first == "w1" { "after1" } else { "after2" };
        served
            .remove(first)
            .expect("first writer")
            .send(())
            .expect("finishes");
        let mut next = starts(&mut runs, &[second, after_first]).await;
        order.push(second);
        let after_second = if second == "w1" { "after1" } else { "after2" };
        next.remove(second)
            .expect("second writer")
            .send(())
            .expect("finishes");
        running.extend(next);
        running.extend(starts(&mut runs, &[after_second]).await);
        for (_, finish) in running.drain() {
            finish.send(()).expect("finishes");
        }
        let (one_admitted, one_result) = within(one_host.0).await.expect("one's host");
        let (two_admitted, two_result) = within(two_host.0).await.expect("two's host");

        // Assert
        assert_eq!(order, [first, second], "served in arrival order");
        assert_eq!(
            one_result.expect_err("panics failed").to_string(),
            "Graph node runner panicked"
        );
        let mut one_admitted = one_admitted;
        one_admitted.sort();
        assert_eq!(one_admitted, ["after1", "long", "panics", "w1"]);
        assert!(two_result.is_ok(), "the other session is not stranded");
        assert_eq!(two_admitted, ["w2", "after2"]);
        within(holder_pass).await.expect("pass").expect("admitted");
        assert!(runs.try_recv().is_err());
    }
}

#[tokio::test]
async fn a_failed_pass_keeps_the_receipts_of_the_nodes_it_admitted() {
    // Arrange
    let resources = GraphResources::new(jobs(8), HashMap::new());
    let (started, mut runs) = mpsc::unbounded_channel();
    let graph = graph("graph", &[("ok", reader()), ("panics", reader())]);
    let executor = executor(&graph, &resources, &started);
    let pass = {
        let executor = Arc::clone(&executor);
        tokio::spawn(async move {
            executor
                .run_ready_pass(
                    "graph",
                    NonZeroU64::MIN,
                    &environments(),
                    PermissionMode::AutoEdit,
                )
                .await
        })
    };
    let (ok, finish_ok) = next_start(&mut runs).await;

    // Act
    finish_ok.send(()).expect("ok finishes");
    let pass = within(pass).await.expect("pass task");

    // Assert
    assert_eq!(ok, "ok");
    assert_eq!(node_ids(&pass.receipts), ["ok", "panics"]);
    assert_eq!(
        pass.result.expect_err("panics failed").to_string(),
        "Graph node runner panicked"
    );
}

#[tokio::test]
async fn a_host_env_lease_wakes_a_node_that_found_the_env_taken() {
    // Arrange: a host step holds Env `w`, where `child` works, while
    // `long` keeps the call running elsewhere.
    let resources = GraphResources::new(jobs(8), HashMap::new());
    let (started, mut runs) = mpsc::unbounded_channel();
    let mut graph = graph("graph", &[("long", reader()), ("child", reader())]);
    let env = EnvId::SessionWorktree("w".into());
    graph.nodes[1].env_id = env.clone();
    let executor = executor(&graph, &resources, &started);
    let host_step = executor.resources.write_environment(&env).await;
    let mut scans = executor.subscribe_scans();
    let pass = run_ready(&executor, "graph");
    let (long, finish_long) = next_start(&mut runs).await;
    within(scans.changed()).await.expect("the first scan ends");
    let child_early = runs.try_recv().is_ok();

    // Act: the host step ends.
    drop(host_step);
    let (child, finish_child) = next_start(&mut runs).await;
    let long_still_runs = !finish_long.is_closed();
    finish_child.send(()).expect("child finishes");
    finish_long.send(()).expect("long finishes");
    let receipts = within(pass).await.expect("pass").expect("admitted");

    // Assert
    assert_eq!(long, "long");
    assert!(!child_early, "the Env was taken");
    assert_eq!(child, "child", "the release places it again");
    assert!(long_still_runs);
    assert_eq!(node_ids(&receipts), ["long", "child"]);
}

#[tokio::test]
async fn a_queue_head_that_fails_hands_the_slot_to_the_next_session_in_arrival_order() {
    // Arrange: one writer slot, held by `holder`. Session `one` runs a long
    // reader in Env `shared` and `trigger`, and heads the queue with `w1`;
    // session `two` queues `w2` behind it, then starts `after2` in
    // `shared`. `panics` fails once `trigger` settles.
    let resources = GraphResources::new(jobs(8), HashMap::new()).with_writers(jobs(1), jobs(2));
    let (started, mut runs) = mpsc::unbounded_channel();
    let holder = graph("holder", &[("holder", writer())]);
    let mut one = graph(
        "one",
        &[
            ("long", reader()),
            ("trigger", reader()),
            ("w1", writer()),
            ("panics", reader()),
        ],
    );
    depend(&mut one, 3, "trigger");
    let mut two = graph("two", &[("w2", writer()), ("after2", reader())]);
    depend(&mut two, 1, "w2");
    for node in one.nodes.iter_mut().chain(two.nodes.iter_mut()) {
        if node.execution.workspace_access == GraphWorkspaceAccess::SharedRead {
            node.env_id = EnvId::SessionWorktree("shared".into());
        }
    }
    let holder_executor = executor(&holder, &resources, &started);
    let one_executor = executor(&one, &resources, &started);
    let two_executor = executor(&two, &resources, &started);
    let holder_pass = run_ready(&holder_executor, "holder");
    let (_, finish_holder) = next_start(&mut runs).await;
    let one_host = queue_in(&one_executor, "one").await;
    let mut running = starts(&mut runs, &["long", "trigger"]).await;
    let two_host = queue_in(&two_executor, "two").await;
    let one_was_head = super::is_queued(&one_executor);

    // Act: `one` fails while it heads the queue, then the slot frees.
    running
        .remove("trigger")
        .expect("trigger")
        .send(())
        .expect("finishes");
    super::until_unqueued(&one_executor).await;
    finish_holder.send(()).expect("holder finishes");
    let mut served = starts(&mut runs, &["w2"]).await;
    served.remove("w2").expect("w2").send(()).expect("finishes");
    running.extend(starts(&mut runs, &["after2"]).await);
    let long_still_runs = running.contains_key("long");
    for (_, finish) in running.drain() {
        finish.send(()).expect("finishes");
    }
    let (one_admitted, one_result) = within(one_host.0).await.expect("one's host");
    let (two_admitted, two_result) = within(two_host.0).await.expect("two's host");

    // Assert
    assert!(one_was_head);
    assert!(long_still_runs, "served while the failed head drained");
    assert!(one_result.is_err());
    let mut one_admitted = one_admitted;
    one_admitted.sort();
    assert_eq!(
        one_admitted,
        ["long", "panics", "trigger"],
        "its writer never ran"
    );
    assert!(two_result.is_ok(), "the next session is not stranded");
    assert_eq!(two_admitted, ["w2", "after2"]);
    within(holder_pass).await.expect("pass").expect("admitted");
    assert!(runs.try_recv().is_err());
}

#[tokio::test]
async fn a_node_failing_while_the_call_awaits_its_peers_stops_further_starts() {
    // Arrange: `fails` and `slow` run; `after` waits for `fails`.
    let resources = GraphResources::new(jobs(8), HashMap::new());
    let (started, mut runs) = mpsc::unbounded_channel();
    let mut graph = graph(
        "graph",
        &[("fails", reader()), ("slow", reader()), ("after", reader())],
    );
    depend(&mut graph, 2, "fails");
    let executor = executor(&graph, &resources, &started);
    let pass = run_ready(&executor, "graph");
    let mut first = vec![next_start(&mut runs).await, next_start(&mut runs).await];
    first.sort_by(|left, right| left.0.cmp(&right.0));
    let [(_, finish_fails), (_, finish_slow)] = <[_; 2]>::try_from(first).expect("two");

    // Act: `fails` fails while the call awaits both; `slow` then settles.
    finish_fails.send(()).expect("fails finishes");
    tokio::task::yield_now().await;
    finish_slow.send(()).expect("slow finishes");
    let failed = within(pass).await.expect("pass task");

    // Assert
    assert_eq!(
        failed.expect_err("fails failed").to_string(),
        "scripted failure"
    );
    assert!(runs.try_recv().is_err(), "its dependent never started");
}
