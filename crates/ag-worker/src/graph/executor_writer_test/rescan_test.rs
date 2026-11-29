//! Scans between settlements: a node that becomes ready starts while its
//! peers still run, and dispatch capacity, the writer pool, Env leases and
//! cancellation still bound what starts; a wave-limited executor still
//! settles each wave first.

use std::collections::{BTreeSet, HashMap, HashSet};
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex};

use ag_contracts::PermissionMode;
use ag_session::{EnvId, GraphWorkspaceAccess};
use tokio::sync::{mpsc, oneshot};
use tokio_util::sync::CancellationToken;

use super::{
    FakeRepository, GatedRunner, StartedRun, depend, executor, graph, jobs, run_ready, within,
    writer,
};
use crate::graph::support_test::environments;
use crate::graph::{GraphExecutor, GraphResources};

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
    let pass = run_ready(&executor, "graph");
    let mut first = vec![next_start(&mut runs).await, next_start(&mut runs).await];
    first.sort_by(|left, right| left.0.cmp(&right.0));
    let [(parent, finish_parent), (sibling, finish_sibling)] =
        <[_; 2]>::try_from(first).expect("two");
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
fn fake_repository(graph: &ag_session::ExecutionGraph) -> FakeRepository {
    FakeRepository {
        claimed: Mutex::default(),
        failing: HashSet::new(),
        graph: graph.clone(),
        settled: Mutex::default(),
        stale: Arc::new(AtomicBool::new(false)),
    }
}
