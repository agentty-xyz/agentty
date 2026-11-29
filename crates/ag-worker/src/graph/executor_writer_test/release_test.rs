//! Writer pool queue places: an executor keeps one only while it will scan
//! again on its own, and a scan that stops short keeps the waits of the
//! nodes it did not reach.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::sync::atomic::Ordering;

use ag_session::GraphWorkspaceAccess;
use tokio::sync::mpsc;

use super::{
    GatedRunner, executor, graph, is_queued, is_woken, jobs, node_ids, run_pass, run_ready,
    stalling_executor, until_unqueued, within, writer, writer_wait,
};
use crate::graph::GraphResources;

#[tokio::test]
async fn an_executor_awaiting_a_claimed_turn_keeps_its_place_and_takes_the_freed_slot() {
    // Arrange: `holder` takes the one slot; `mixed` is refused its writer
    // but claims its reader, whose turn its pass then awaits; `other`
    // queues behind it.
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

    // Act: the slot frees while `mixed` still awaits its reader's turn; it
    // scans again on the pool's wakeup, before `other`, which is not woken
    // until that writer settles.
    finish_holder.send(()).expect("holder finishes");
    let (served, _, finish_served) = within(runs.recv()).await.expect("a writer runs");
    let other_woken_early = is_woken(&other_executor);
    finish_served.send(()).expect("w finishes");
    within(other_executor.capacity_released()).await;
    let other_pass = run_ready(&other_executor, "other");
    let (last, _, finish_last) = within(runs.recv()).await.expect("other runs");
    finish_last.send(()).expect("other finishes");
    finish_reader.send(()).expect("reader finishes");

    // Assert
    assert_eq!(reader, "r");
    assert_eq!(served, "w", "the first in the queue takes the freed slot");
    assert!(!other_woken_early, "the next waits while no slot is free");
    assert_eq!(last, "other");
    within(holder_pass).await.expect("pass").expect("admitted");
    within(other_pass).await.expect("pass").expect("admitted");
    within(mixed_pass).await.expect("pass").expect("admitted");
}

#[tokio::test]
async fn a_head_awaiting_only_a_long_turn_takes_the_freed_slot_then_serves_the_next() {
    // Arrange: `holder` takes the one slot; `head` claims its long reader
    // and is refused its writer, the only node it has waiting, so it heads
    // the queue; `other` queues behind it.
    let resources = GraphResources::new(jobs(8), HashMap::new()).with_writers(jobs(1), jobs(2));
    let (started, mut runs) = mpsc::unbounded_channel();
    let holder = graph("holder", &[("holder", writer())]);
    let head = graph(
        "head",
        &[("long", GraphWorkspaceAccess::SharedRead), ("w", writer())],
    );
    let other = graph("other", &[("other", writer())]);
    let holder_executor = executor(&holder, &resources, &started);
    let head_executor = executor(&head, &resources, &started);
    let other_executor = executor(&other, &resources, &started);
    let holder_pass = run_ready(&holder_executor, "holder");
    let (_, _, finish_holder) = within(runs.recv()).await.expect("holder runs");
    let head_pass = run_ready(&head_executor, "head");
    let (long, _, finish_long) = within(runs.recv()).await.expect("long turn runs");
    run_pass(&other_executor, "other").await.expect("queued");
    let head_wait = head_executor.resource_waits();

    // Act: the slot frees; the head, still awaiting its long turn, takes it
    // on the pool's wakeup, and `other` is not woken while it is taken.
    finish_holder.send(()).expect("holder finishes");
    let (served, _, finish_served) = within(runs.recv()).await.expect("a writer runs");
    let other_woken_early = is_woken(&other_executor);
    let head_waits_after = head_executor.resource_waits();

    // Act: the head's writer settles while its long turn still runs; the
    // slot goes to `other` at once.
    finish_served.send(()).expect("w finishes");
    within(other_executor.capacity_released()).await;
    let other_pass = run_ready(&other_executor, "other");
    let (last, _, finish_last) = within(runs.recv()).await.expect("other runs");
    let head_still_running = !head_pass.is_finished();
    finish_last.send(()).expect("other finishes");
    finish_long.send(()).expect("long turn finishes");

    // Assert
    assert_eq!(long, "long");
    assert_eq!(head_wait, writer_wait("w", 1, 1));
    assert_eq!(served, "w", "the head of the queue takes the freed slot");
    assert!(!other_woken_early, "the next waits while no slot is free");
    assert_eq!(head_waits_after, Vec::new());
    assert_eq!(last, "other");
    assert!(
        head_still_running,
        "the next is served during the long turn"
    );
    within(holder_pass).await.expect("pass").expect("admitted");
    within(other_pass).await.expect("pass").expect("admitted");
    let head_receipts = within(head_pass).await.expect("pass").expect("admitted");
    assert_eq!(node_ids(&head_receipts), ["long", "w"]);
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
async fn a_scan_cut_short_by_dispatch_capacity_keeps_the_wait_it_did_not_reach() {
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

    // Assert: the writer still waits; only a scan that reaches it may
    // drop its wait.
    assert_eq!(refused, writer_wait("waiting", 1, 1));
    assert_eq!(waiting_executor.resource_waits(), refused);
    finish_reader.send(()).expect("reader finishes");
    finish_holder.send(()).expect("holder finishes");
    within(reader_pass).await.expect("pass").expect("admitted");
    within(holder_pass).await.expect("pass").expect("admitted");
}

#[tokio::test]
async fn a_head_whose_node_fails_leaves_the_queue_before_its_long_reader_drains() {
    // Arrange: `holder` takes the one slot; `head` claims a long reader and
    // a reader that fails, and is refused its writer after reaching every
    // node, so it heads the queue.
    let resources = GraphResources::new(jobs(8), HashMap::new()).with_writers(jobs(1), jobs(2));
    let (started, mut runs) = mpsc::unbounded_channel();
    let holder = graph("holder", &[("holder", writer())]);
    let head = graph(
        "head",
        &[
            ("long", GraphWorkspaceAccess::SharedRead),
            ("panics", GraphWorkspaceAccess::SharedRead),
            ("w", writer()),
        ],
    );
    let other = graph("other", &[("other", writer())]);
    let holder_executor = executor(&holder, &resources, &started);
    let head_executor = executor(&head, &resources, &started);
    let other_executor = executor(&other, &resources, &started);
    let holder_pass = run_ready(&holder_executor, "holder");
    let (_, _, finish_holder) = within(runs.recv()).await.expect("holder runs");
    let mut scans = head_executor.subscribe_scans();
    let head_pass = run_ready(&head_executor, "head");
    let (long, _, finish_long) = within(runs.recv()).await.expect("long reader runs");
    within(scans.changed()).await.expect("the head's scan ends");

    // Act: the failure ends the head's starts while `long` drains.
    until_unqueued(&head_executor).await;
    run_pass(&other_executor, "other").await.expect("queued");
    finish_holder.send(()).expect("holder finishes");
    within(other_executor.capacity_released()).await;
    let other_pass = run_ready(&other_executor, "other");
    let (served, _, finish_other) = within(runs.recv()).await.expect("other runs");
    let head_still_drains = !head_pass.is_finished();
    finish_other.send(()).expect("other finishes");
    finish_long.send(()).expect("long finishes");

    // Assert
    assert_eq!(long, "long");
    assert_eq!(served, "other", "the freed slot reaches the next session");
    assert!(head_still_drains, "while the long reader still runs");
    let failed = within(head_pass).await.expect("pass task");
    assert_eq!(
        failed.expect_err("the reader failed").to_string(),
        "Graph node runner panicked"
    );
    within(holder_pass).await.expect("pass").expect("admitted");
    within(other_pass).await.expect("pass").expect("admitted");
}

#[tokio::test]
async fn a_head_canceled_while_a_slow_node_stops_leaves_the_queue_at_once() {
    // Arrange: `holder` takes the one slot; `head` runs a slow reader and
    // heads the queue with its refused writer.
    let resources = GraphResources::new(jobs(8), HashMap::new()).with_writers(jobs(1), jobs(2));
    let (started, mut runs) = mpsc::unbounded_channel();
    let holder = graph("holder", &[("holder", writer())]);
    let head = graph(
        "head",
        &[("slow", GraphWorkspaceAccess::SharedRead), ("w", writer())],
    );
    let other = graph("other", &[("other", writer())]);
    let holder_executor = executor(&holder, &resources, &started);
    let head_executor = executor(&head, &resources, &started);
    let other_executor = executor(&other, &resources, &started);
    let holder_pass = run_ready(&holder_executor, "holder");
    let (_, _, finish_holder) = within(runs.recv()).await.expect("holder runs");
    let cancellation = tokio_util::sync::CancellationToken::new();
    let mut scans = head_executor.subscribe_scans();
    let head_pass = tokio::spawn(crate::in_scope(
        crate::RunScope {
            cancellation: Some(cancellation.clone()),
            ..crate::RunScope::default()
        },
        {
            let head_executor = Arc::clone(&head_executor);
            async move {
                head_executor
                    .run_ready(
                        "head",
                        std::num::NonZeroU64::MIN,
                        &crate::graph::support_test::environments(),
                        ag_contracts::PermissionMode::AutoEdit,
                    )
                    .await
            }
        },
    ));
    let (slow, _, finish_slow) = within(runs.recv()).await.expect("slow reader runs");
    within(scans.changed()).await.expect("a scan ends");
    let queued_before = is_queued(&head_executor);

    // Act: the stop is the only thing that wakes the head; the slow reader
    // keeps running.
    cancellation.cancel();
    until_unqueued(&head_executor).await;
    run_pass(&other_executor, "other").await.expect("queued");
    finish_holder.send(()).expect("holder finishes");
    within(other_executor.capacity_released()).await;
    let other_pass = run_ready(&other_executor, "other");
    let (served, _, finish_other) = within(runs.recv()).await.expect("other runs");
    let head_still_drains = !head_pass.is_finished();
    finish_other.send(()).expect("other finishes");
    finish_slow.send(()).expect("slow finishes");

    // Assert
    assert_eq!(slow, "slow");
    assert!(queued_before, "the head held its place while awaiting");
    assert_eq!(served, "other");
    assert!(head_still_drains, "the slow node still runs");
    let receipts = within(head_pass)
        .await
        .expect("pass task")
        .expect("canceled");
    assert_eq!(node_ids(&receipts), ["slow"]);
    within(holder_pass).await.expect("pass").expect("admitted");
    within(other_pass).await.expect("pass").expect("admitted");
}

#[tokio::test]
async fn a_wave_that_admitted_a_node_and_was_refused_a_writer_gives_its_place_up() {
    // Arrange: `holder` takes the one slot; the wave admits `r` and is
    // refused `w`, then awaits `r` without following the pool's wakeup.
    let resources = GraphResources::new(jobs(8), HashMap::new()).with_writers(jobs(1), jobs(2));
    let (started, mut runs) = mpsc::unbounded_channel();
    let holder = graph("holder", &[("holder", writer())]);
    let wave = graph(
        "wave",
        &[("r", GraphWorkspaceAccess::SharedRead), ("w", writer())],
    );
    let other = graph("other", &[("other", writer())]);
    let holder_executor = executor(&holder, &resources, &started);
    let wave_executor = Arc::new(
        crate::graph::GraphExecutor::new(
            Arc::new(super::rescan::fake_repository(&wave)),
            Arc::new(resources.with_budgets(HashMap::new())),
            Arc::new(GatedRunner(started.clone())),
        )
        .with_wave_limit(jobs(2)),
    );
    let other_executor = executor(&other, &resources, &started);
    let holder_pass = run_ready(&holder_executor, "holder");
    let (_, _, finish_holder) = within(runs.recv()).await.expect("holder runs");
    let mut scans = wave_executor.subscribe_scans();
    let wave_pass = run_ready(&wave_executor, "wave");
    let (reader, _, finish_reader) = within(runs.recv()).await.expect("r runs");
    within(scans.changed()).await.expect("the wave's scan ends");
    let wave_queued = is_queued(&wave_executor);

    // Act: `other` queues and takes the freed slot while the wave awaits.
    run_pass(&other_executor, "other").await.expect("queued");
    finish_holder.send(()).expect("holder finishes");
    within(other_executor.capacity_released()).await;
    let other_pass = run_ready(&other_executor, "other");
    let (served, _, finish_other) = within(runs.recv()).await.expect("other runs");
    finish_other.send(()).expect("other finishes");
    within(other_pass).await.expect("pass").expect("admitted");
    finish_reader.send(()).expect("r finishes");
    let (next_wave, _, finish_w) = within(runs.recv()).await.expect("w runs");
    finish_w.send(()).expect("w finishes");

    // Assert
    assert_eq!(reader, "r");
    assert!(!wave_queued, "a wave that admitted a node leaves the queue");
    assert_eq!(served, "other");
    assert_eq!(next_wave, "w", "its next wave takes the slot");
    let receipts = within(wave_pass).await.expect("pass").expect("admitted");
    assert_eq!(node_ids(&receipts), ["r", "w"]);
    within(holder_pass).await.expect("pass").expect("admitted");
}
