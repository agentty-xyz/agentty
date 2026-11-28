//! Writer pool queue places: an executor keeps one only while it will scan
//! again on its own, and a scan that stops short leaves no stale wait.

use std::collections::{HashMap, HashSet};
use std::sync::atomic::Ordering;

use ag_session::GraphWorkspaceAccess;
use tokio::sync::mpsc;

use super::{
    executor, graph, jobs, run_pass, run_ready, stalling_executor, within, writer, writer_wait,
};
use crate::graph::GraphResources;

#[tokio::test]
async fn an_executor_awaiting_a_claimed_turn_leaves_the_queue_to_the_next() {
    // Arrange: `holder` takes the one slot; `mixed` is refused its writer
    // but claims its reader, whose turn its pass then awaits.
    let resources = GraphResources::new(jobs(8), HashMap::new()).with_writers(jobs(1), jobs(2));
    let (started, mut runs) = mpsc::unbounded_channel();
    let holder = graph("holder", &[("holder", writer())]);
    let mixed = graph(
        "mixed",
        &[("w", writer()), ("r", GraphWorkspaceAccess::SharedRead)],
    );
    let other = graph("other", &[("other", writer())]);
    let holder_executor = executor(&holder, &resources, &started);
    let mixed_executor = executor(&mixed, &resources, &started);
    let other_executor = executor(&other, &resources, &started);
    let holder_pass = run_ready(&holder_executor, "holder");
    let (_, _, finish_holder) = within(runs.recv()).await.expect("holder runs");
    let mixed_pass = run_ready(&mixed_executor, "mixed");
    let (reader, _, finish_reader) = within(runs.recv()).await.expect("reader runs");
    run_pass(&other_executor, "other").await.expect("queued");

    // Act: the slot frees while `mixed` still awaits its reader's turn.
    finish_holder.send(()).expect("holder finishes");
    within(other_executor.capacity_released()).await;
    let other_pass = run_ready(&other_executor, "other");
    let (served, _, finish_other) = within(runs.recv()).await.expect("a writer runs");
    finish_other.send(()).expect("other finishes");
    finish_reader.send(()).expect("reader finishes");
    let (last, _, finish_last) = within(runs.recv()).await.expect("w runs");
    finish_last.send(()).expect("w finishes");

    // Assert
    assert_eq!(reader, "r");
    assert_eq!(served, "other");
    assert_eq!(last, "w");
    within(holder_pass).await.expect("pass").expect("admitted");
    within(other_pass).await.expect("pass").expect("admitted");
    within(mixed_pass).await.expect("pass").expect("admitted");
}

#[tokio::test]
async fn an_executor_whose_scan_fails_leaves_the_queue_to_the_next() {
    // Arrange: `holder` takes the one slot; `stale` and then `other` wait.
    let resources = GraphResources::new(jobs(8), HashMap::new()).with_writers(jobs(1), jobs(2));
    let (started, mut runs) = mpsc::unbounded_channel();
    let holder = graph("holder", &[("holder", writer())]);
    let stale = graph("stale", &[("stale", writer())]);
    let other = graph("other", &[("other", writer())]);
    let holder_executor = executor(&holder, &resources, &started);
    let (stale_executor, stale_revision) =
        stalling_executor(&stale, &resources, &started, &[], HashSet::new());
    let other_executor = executor(&other, &resources, &started);
    let holder_pass = run_ready(&holder_executor, "holder");
    let (_, _, finish_holder) = within(runs.recv()).await.expect("holder runs");
    run_pass(&stale_executor, "stale")
        .await
        .expect("queued first");
    run_pass(&other_executor, "other")
        .await
        .expect("queued second");

    // Act: the first waiter's graph goes stale, so its next scan fails.
    stale_revision.store(true, Ordering::SeqCst);
    finish_holder.send(()).expect("holder finishes");
    within(stale_executor.capacity_released()).await;
    let failed = run_pass(&stale_executor, "stale").await;
    within(other_executor.capacity_released()).await;
    let other_pass = run_ready(&other_executor, "other");
    let (served, _, finish_other) = within(runs.recv()).await.expect("other runs");
    finish_other.send(()).expect("other finishes");

    // Assert
    assert_eq!(
        failed.expect_err("stale graph").to_string(),
        "Stale graph revision"
    );
    assert_eq!(served, "other");
    within(holder_pass).await.expect("pass").expect("admitted");
    within(other_pass).await.expect("pass").expect("admitted");
}

#[tokio::test]
async fn a_scan_cut_short_by_dispatch_capacity_drops_the_writer_wait() {
    // Arrange: two dispatch permits and one writer slot; `holder` takes the
    // slot, and `waiting` records that its writer waits for it.
    let resources = GraphResources::new(jobs(2), HashMap::new()).with_writers(jobs(1), jobs(2));
    let (started, mut runs) = mpsc::unbounded_channel();
    let holder = graph("holder", &[("holder", writer())]);
    let waiting = graph("waiting", &[("waiting", writer())]);
    let reader = graph("reader", &[("reader", GraphWorkspaceAccess::SharedRead)]);
    let holder_executor = executor(&holder, &resources, &started);
    let waiting_executor = executor(&waiting, &resources, &started);
    let reader_executor = executor(&reader, &resources, &started);
    let holder_pass = run_ready(&holder_executor, "holder");
    let (_, _, finish_holder) = within(runs.recv()).await.expect("holder runs");
    run_pass(&waiting_executor, "waiting")
        .await
        .expect("refused");
    let refused = waiting_executor.resource_waits();
    let reader_pass = run_ready(&reader_executor, "reader");
    let (_, _, finish_reader) = within(runs.recv()).await.expect("reader runs");

    // Act: with no dispatch permit left, the scan stops before the writer.
    run_pass(&waiting_executor, "waiting")
        .await
        .expect("cut short");

    // Assert
    assert_eq!(refused, writer_wait("waiting", 1, 1));
    assert_eq!(waiting_executor.resource_waits(), Vec::new());
    finish_reader.send(()).expect("reader finishes");
    finish_holder.send(()).expect("holder finishes");
    within(reader_pass).await.expect("pass").expect("admitted");
    within(holder_pass).await.expect("pass").expect("admitted");
}
