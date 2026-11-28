//! Writer pool queue: executors refused a slot are served in arrival order,
//! and one that stops waiting leaves the queue.

use std::collections::HashMap;

use tokio::sync::mpsc;

use super::{
    depend, executor, graph, is_woken, jobs, node_ids, run_pass, run_ready, within, writer,
    writer_wait,
};
use crate::graph::GraphResources;

#[tokio::test]
async fn a_waiting_session_is_served_before_the_next_writer_of_a_running_chain() {
    // Arrange: one slot; `chain` runs `first` then `second`, and `other`
    // waits for the slot while `first` runs.
    let resources = GraphResources::new(jobs(8), HashMap::new()).with_writers(jobs(1), jobs(2));
    let (started, mut runs) = mpsc::unbounded_channel();
    let mut chain = graph("chain", &[("first", writer()), ("second", writer())]);
    depend(&mut chain, 1, "first");
    let other = graph("other", &[("other", writer())]);
    let chain_executor = executor(&chain, &resources, &started);
    let other_executor = executor(&other, &resources, &started);
    let chain_pass = run_ready(&chain_executor, "chain");
    let (first, _, finish_first) = within(runs.recv()).await.expect("first runs");
    run_pass(&other_executor, "other").await.expect("queued");

    // Act: `first` settles and the chain's pass at once asks for `second`,
    // before the woken `other` scans again.
    finish_first.send(()).expect("first finishes");
    let chain_receipts = within(chain_pass)
        .await
        .expect("pass")
        .expect("chain scans");
    let chain_wait = chain_executor.resource_waits();
    within(other_executor.capacity_released()).await;
    let other_pass = run_ready(&other_executor, "other");
    let (served, _, finish_other) = within(runs.recv()).await.expect("a writer runs");
    finish_other.send(()).expect("other finishes");
    within(chain_executor.capacity_released()).await;
    let chain_pass = run_ready(&chain_executor, "chain");
    let (second, _, finish_second) = within(runs.recv()).await.expect("second runs");
    finish_second.send(()).expect("second finishes");

    // Assert
    assert_eq!(first, "first");
    assert_eq!(node_ids(&chain_receipts), ["first"]);
    assert_eq!(
        chain_wait,
        writer_wait("second", 1, 0),
        "a free slot is kept for `other`"
    );
    assert_eq!(served, "other", "the earlier waiter is served first");
    assert_eq!(second, "second");
    within(other_pass).await.expect("pass").expect("admitted");
    within(chain_pass).await.expect("pass").expect("admitted");
}

#[tokio::test]
async fn a_waiter_that_scans_again_while_the_pool_is_full_keeps_its_place() {
    // Arrange: `holder` runs; `first` and then `second` wait for the slot.
    let resources = GraphResources::new(jobs(8), HashMap::new()).with_writers(jobs(1), jobs(2));
    let (started, mut runs) = mpsc::unbounded_channel();
    let holder = graph("holder", &[("holder", writer())]);
    let first = graph("first", &[("first", writer())]);
    let second = graph("second", &[("second", writer())]);
    let holder_executor = executor(&holder, &resources, &started);
    let first_executor = executor(&first, &resources, &started);
    let second_executor = executor(&second, &resources, &started);
    let holder_pass = run_ready(&holder_executor, "holder");
    let (_, _, finish_holder) = within(runs.recv()).await.expect("holder runs");
    run_pass(&first_executor, "first")
        .await
        .expect("queued first");
    run_pass(&second_executor, "second")
        .await
        .expect("queued second");

    // Act: `first` scans again before any slot frees, then one frees.
    run_pass(&first_executor, "first")
        .await
        .expect("still queued");
    finish_holder.send(()).expect("holder finishes");
    within(first_executor.capacity_released()).await;
    let first_pass = run_ready(&first_executor, "first");
    let (node, _, finish_first) = within(runs.recv()).await.expect("first runs");
    let second_woken = is_woken(&second_executor);
    finish_first.send(()).expect("first finishes");

    // Assert
    assert_eq!(node, "first");
    assert!(!second_woken, "the pool is full again once `first` runs");
    within(holder_pass).await.expect("pass").expect("admitted");
    within(first_pass).await.expect("pass").expect("admitted");
}

#[tokio::test]
async fn an_executor_that_stops_waiting_leaves_the_queue_to_the_next() {
    // Arrange: `holder` runs; `left` and then `next` wait for the one slot.
    let resources = GraphResources::new(jobs(8), HashMap::new()).with_writers(jobs(1), jobs(2));
    let (started, mut runs) = mpsc::unbounded_channel();
    let holder = graph("holder", &[("holder", writer())]);
    let left = graph("left", &[("left", writer())]);
    let next = graph("next", &[("next", writer())]);
    let holder_executor = executor(&holder, &resources, &started);
    let left_executor = executor(&left, &resources, &started);
    let next_executor = executor(&next, &resources, &started);
    let holder_pass = run_ready(&holder_executor, "holder");
    let (_, _, finish_holder) = within(runs.recv()).await.expect("holder runs");
    run_pass(&left_executor, "left")
        .await
        .expect("queued first");
    run_pass(&next_executor, "next")
        .await
        .expect("queued second");

    // Act
    left_executor.leave_writer_queue();
    finish_holder.send(()).expect("holder finishes");
    within(next_executor.capacity_released()).await;
    let next_pass = run_ready(&next_executor, "next");
    let (node, _, finish_next) = within(runs.recv()).await.expect("next runs");
    finish_next.send(()).expect("next finishes");

    // Assert
    assert_eq!(node, "next");
    assert!(!is_woken(&left_executor));
    within(holder_pass).await.expect("pass").expect("admitted");
    within(next_pass).await.expect("pass").expect("admitted");
}
