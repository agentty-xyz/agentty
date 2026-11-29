//! Writer pool admission: slots across executors, readers, nodes that
//! cannot run, released slots, resizing, and build job caps.

use std::collections::{HashMap, HashSet};

use ag_session::GraphWorkspaceAccess;
use tokio::sync::mpsc;

use super::{
    depend, executor, executor_with, graph, is_woken, jobs, node_ids, run_pass, run_ready, writer,
    writer_wait,
};
use crate::graph::{GraphResources, GraphWriterUse};

#[tokio::test]
async fn a_third_writer_waits_for_a_slot_from_another_session_and_runs_once_one_frees() {
    // Arrange
    let resources = GraphResources::new(jobs(8), HashMap::new()).with_writers(jobs(2), jobs(9));
    let (started, mut runs) = mpsc::unbounded_channel();
    let first = graph("first", &[("first-a", writer()), ("first-b", writer())]);
    let second = graph("second", &[("second-a", writer())]);
    let first_executor = executor(&first, &resources, &started);
    let second_executor = executor(&second, &resources, &started);
    let first_pass = run_ready(&first_executor, "first");
    let (first_a, first_a_jobs, finish_first_a) = runs.recv().await.expect("first writer");
    let (first_b, _, finish_first_b) = runs.recv().await.expect("second writer");

    // Act: both slots are taken, so the other session's writer waits.
    let waiting = run_pass(&second_executor, "second")
        .await
        .expect("full pool defers the writer");

    // Assert
    assert_eq!([first_a.as_str(), first_b.as_str()], ["first-a", "first-b"]);
    assert_eq!(
        resources.writer_use(),
        GraphWriterUse {
            limit: 2,
            running: 2
        }
    );
    assert_eq!(first_a_jobs, Some(jobs(4)), "9 cores across 2 writers");
    assert_eq!(node_ids(&waiting), Vec::<&str>::new());
    assert_eq!(
        second_executor.resource_waits(),
        writer_wait("second-a", 2, 2)
    );

    // Act: one writer settles, which wakes the waiting driver.
    finish_first_a.send(()).expect("first writer runs");
    second_executor.capacity_released().await;
    let second_pass = run_ready(&second_executor, "second");
    let (second_a, second_a_jobs, finish_second_a) = runs.recv().await.expect("third writer");
    finish_second_a.send(()).expect("third writer runs");
    finish_first_b.send(()).expect("second writer runs");

    // Assert
    assert_eq!(second_a, "second-a");
    assert_eq!(second_a_jobs, Some(jobs(4)));
    let admitted = second_pass.await.expect("pass").expect("admitted");
    assert_eq!(node_ids(&admitted), ["second-a"]);
    assert_eq!(second_executor.resource_waits(), Vec::new());
    let first_receipts = first_pass.await.expect("pass").expect("admitted");
    assert_eq!(node_ids(&first_receipts), ["first-a", "first-b"]);
}

#[tokio::test]
async fn readers_never_wait_for_writer_slots_or_receive_build_job_caps() {
    // Arrange
    let resources = GraphResources::new(jobs(8), HashMap::new()).with_writers(jobs(1), jobs(4));
    let (started, mut runs) = mpsc::unbounded_channel();
    let writers = graph("writers", &[("writer", writer())]);
    let readers = graph(
        "readers",
        &[
            ("shared", GraphWorkspaceAccess::SharedRead),
            ("background", GraphWorkspaceAccess::BackgroundRead),
        ],
    );
    let writer_executor = executor(&writers, &resources, &started);
    let reader_executor = executor(&readers, &resources, &started);
    let writer_pass = run_ready(&writer_executor, "writers");
    let (_, writer_jobs, finish_writer) = runs.recv().await.expect("writer runs");

    // Act
    let reader_pass = run_ready(&reader_executor, "readers");
    let mut reader_runs = Vec::new();
    for _ in 0..2 {
        let (node, build_jobs, finish) = runs.recv().await.expect("reader runs");
        reader_runs.push((node, build_jobs));
        finish.send(()).expect("reader finishes");
    }

    // Assert
    assert_eq!(writer_jobs, Some(jobs(4)));
    assert_eq!(
        reader_runs,
        [
            ("shared".to_string(), None),
            ("background".to_string(), None)
        ]
    );
    let admitted = reader_pass.await.expect("pass").expect("admitted");
    assert_eq!(node_ids(&admitted), ["shared", "background"]);
    assert_eq!(reader_executor.resource_waits(), Vec::new());
    finish_writer.send(()).expect("writer finishes");
    writer_pass.await.expect("pass").expect("admitted");
}

#[tokio::test]
async fn writers_that_cannot_run_never_take_a_slot() {
    // Arrange: a settled writer, one waiting for a dependency, and one whose
    // budget is spent, while a pool of one serves another session.
    let resources = GraphResources::new(jobs(8), HashMap::new()).with_writers(jobs(1), jobs(2));
    let (started, mut runs) = mpsc::unbounded_channel();
    let mut stuck = graph(
        "stuck",
        &[
            ("settled", writer()),
            ("gated", writer()),
            ("broke", writer()),
        ],
    );
    depend(&mut stuck, 1, "elsewhere");
    stuck.nodes[2].execution.shared_budget_id = Some("spent".into());
    let ready = graph("ready", &[("ready", writer())]);
    let stuck_executor = executor_with(&stuck, &resources, &started, &["settled"], HashSet::new());
    let ready_executor = executor(&ready, &resources, &started);

    // Act
    let stuck_receipts = run_pass(&stuck_executor, "stuck").await.expect("scan");
    let ready_pass = run_ready(&ready_executor, "ready");
    let (node, _, finish) = runs.recv().await.expect("ready writer runs");
    finish.send(()).expect("ready writer finishes");

    // Assert
    assert_eq!(node_ids(&stuck_receipts), Vec::<&str>::new());
    assert_eq!(stuck_executor.resource_waits(), Vec::new());
    assert_eq!(node, "ready");
    let admitted = ready_pass.await.expect("pass").expect("admitted");
    assert_eq!(node_ids(&admitted), ["ready"]);
}

#[tokio::test]
async fn failed_claims_and_panicking_writers_return_their_slots() {
    // Arrange
    let resources = GraphResources::new(jobs(8), HashMap::new()).with_writers(jobs(1), jobs(2));
    let (started, mut runs) = mpsc::unbounded_channel();
    let broken = graph("broken", &[("broken", writer())]);
    let panicking = graph("panicking", &[("panics", writer())]);
    let ready = graph("ready", &[("ready", writer())]);
    let broken_executor = executor_with(
        &broken,
        &resources,
        &started,
        &[],
        HashSet::from(["broken".to_string()]),
    );
    let panicking_executor = executor(&panicking, &resources, &started);
    let ready_executor = executor(&ready, &resources, &started);

    // Act
    let claim_failure = run_pass(&broken_executor, "broken").await;
    let runner_failure = run_pass(&panicking_executor, "panicking").await;
    let ready_pass = run_ready(&ready_executor, "ready");
    let (node, _, finish) = runs.recv().await.expect("ready writer runs");
    finish.send(()).expect("ready writer finishes");

    // Assert
    assert_eq!(
        claim_failure.expect_err("claim fails").to_string(),
        "claim failed"
    );
    assert_eq!(
        runner_failure.expect_err("runner panics").to_string(),
        "Graph node runner panicked"
    );
    assert_eq!(node, "ready");
    ready_pass.await.expect("pass").expect("admitted");
}

#[tokio::test]
async fn a_dropped_driver_keeps_its_writer_slot_until_the_node_settles() {
    // Arrange
    let resources = GraphResources::new(jobs(8), HashMap::new()).with_writers(jobs(1), jobs(2));
    let (started, mut runs) = mpsc::unbounded_channel();
    let dropped = graph("dropped", &[("dropped", writer())]);
    let waiting = graph("waiting", &[("waiting", writer())]);
    let dropped_executor = executor(&dropped, &resources, &started);
    let waiting_executor = executor(&waiting, &resources, &started);
    let dropped_pass = run_ready(&dropped_executor, "dropped");
    let (_, _, finish_dropped) = runs.recv().await.expect("writer runs");

    // Act: the driver goes away while its admitted node still runs.
    dropped_pass.abort();
    let _ = dropped_pass.await;
    let deferred = run_pass(&waiting_executor, "waiting")
        .await
        .expect("slot still held");
    finish_dropped.send(()).expect("orphaned node settles");
    waiting_executor.capacity_released().await;
    let waiting_pass = run_ready(&waiting_executor, "waiting");
    let (node, build_jobs, finish_waiting) = runs.recv().await.expect("waiting writer runs");
    finish_waiting.send(()).expect("waiting writer finishes");

    // Assert
    assert_eq!(node_ids(&deferred), Vec::<&str>::new());
    assert_eq!(node, "waiting");
    assert_eq!(build_jobs, Some(jobs(2)));
    let admitted = waiting_pass.await.expect("pass").expect("admitted");
    assert_eq!(node_ids(&admitted), ["waiting"]);
}

#[tokio::test]
async fn growing_the_pool_wakes_a_waiting_driver_and_resizes_build_job_caps() {
    // Arrange
    let resources = GraphResources::new(jobs(8), HashMap::new()).with_writers(jobs(1), jobs(6));
    let (started, mut runs) = mpsc::unbounded_channel();
    let running = graph("running", &[("running", writer())]);
    let waiting = graph("waiting", &[("waiting", writer())]);
    let running_executor = executor(&running, &resources, &started);
    let waiting_executor = executor(&waiting, &resources, &started);
    let running_pass = run_ready(&running_executor, "running");
    let (_, _, finish_running) = runs.recv().await.expect("writer runs");
    let deferred = run_pass(&waiting_executor, "waiting")
        .await
        .expect("full pool");

    // Act
    resources.set_writer_limit(jobs(2));
    waiting_executor.capacity_released().await;
    let waiting_pass = run_ready(&waiting_executor, "waiting");
    let (_, build_jobs, finish_waiting) = runs.recv().await.expect("waiting writer runs");

    // Assert
    assert_eq!(node_ids(&deferred), Vec::<&str>::new());
    assert_eq!(build_jobs, Some(jobs(3)), "6 cores across 2 writers");
    finish_waiting.send(()).expect("waiting writer finishes");
    finish_running.send(()).expect("running writer finishes");
    waiting_pass.await.expect("pass").expect("admitted");
    running_pass.await.expect("pass").expect("admitted");
}

#[tokio::test]
async fn a_smaller_pool_admits_no_writer_until_enough_running_ones_settle() {
    // Arrange
    let resources = GraphResources::new(jobs(8), HashMap::new()).with_writers(jobs(2), jobs(4));
    let (started, mut runs) = mpsc::unbounded_channel();
    let running = graph("running", &[("first", writer()), ("second", writer())]);
    let waiting = graph("waiting", &[("waiting", writer())]);
    let running_executor = executor(&running, &resources, &started);
    let waiting_executor = executor(&waiting, &resources, &started);
    let running_pass = run_ready(&running_executor, "running");
    let (_, _, finish_first) = runs.recv().await.expect("first runs");
    let (_, _, finish_second) = runs.recv().await.expect("second runs");

    // Act
    resources.set_writer_limit(jobs(1));
    run_pass(&waiting_executor, "waiting").await.expect("scan");
    let while_two_run = waiting_executor.resource_waits();
    finish_first.send(()).expect("first finishes");
    // Settling one leaves the pool full, so nothing wakes the waiter.
    while running_executor.unsettled_executions().len() > 1 {
        tokio::task::yield_now().await;
    }
    let woken_while_one_runs = is_woken(&waiting_executor);
    finish_second.send(()).expect("second finishes");
    waiting_executor.capacity_released().await;
    let waiting_pass = run_ready(&waiting_executor, "waiting");
    let (node, build_jobs, finish_waiting) = runs.recv().await.expect("waiting runs");
    finish_waiting.send(()).expect("waiting finishes");

    // Assert
    assert_eq!(while_two_run, writer_wait("waiting", 1, 2));
    assert!(!woken_while_one_runs);
    assert_eq!(node, "waiting");
    assert_eq!(build_jobs, Some(jobs(4)), "4 cores across 1 writer");
    waiting_pass.await.expect("pass").expect("admitted");
    running_pass.await.expect("pass").expect("admitted");
}

#[tokio::test]
async fn writers_without_host_cores_run_uncapped_in_a_pool_of_the_graph_capacity() {
    // Arrange
    let resources = GraphResources::new(jobs(2), HashMap::new());
    let (started, mut runs) = mpsc::unbounded_channel();
    let writers = graph("writers", &[("first", writer()), ("second", writer())]);
    let executor = executor(&writers, &resources, &started);

    // Act
    let pass = run_ready(&executor, "writers");
    let mut build_jobs = Vec::new();
    for _ in 0..2 {
        let (_, jobs, finish) = runs.recv().await.expect("writer runs");
        build_jobs.push(jobs);
        finish.send(()).expect("writer finishes");
    }

    // Assert
    assert_eq!(build_jobs, [None, None]);
    let admitted = pass.await.expect("pass").expect("admitted");
    assert_eq!(node_ids(&admitted), ["first", "second"]);
}
