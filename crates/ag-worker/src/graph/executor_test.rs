//! Graph executor tests for capacity, Env leases and resolution, budgets,
//! waves, and panic cleanup.

use std::collections::HashMap;
use std::future::Future;
use std::num::{NonZeroU64, NonZeroUsize};
use std::sync::{Arc, Mutex, OnceLock};
use std::task::{Context, Waker};

use ag_contracts::{OneShotError, PermissionMode, ProviderCallBudget};
use tokio::sync::Notify;

use super::UnsettledExecutions;
use crate::graph::model::{MockGraphDispatchRepository, MockGraphEnvResolver, MockGraphNodeRunner};
use crate::graph::support_test::{dispatch, environments, graph};
use crate::graph::{
    GraphAdmission, GraphEnvLocation, GraphEnvResolver, GraphExecutor, GraphResources,
};

#[test]
fn budget_progress_observes_shared_credit_without_reserving_it() {
    // Arrange
    let budget = ProviderCallBudget::new(1);
    let executor = GraphExecutor::new(
        Arc::new(MockGraphDispatchRepository::new()),
        Arc::new(GraphResources::new(
            NonZeroUsize::MIN,
            HashMap::from([("calls".into(), budget.clone())]),
        )),
        Arc::new(MockGraphNodeRunner::new()),
    );

    // Act / Assert
    assert_eq!(executor.remaining_provider_calls("missing"), None);
    assert_eq!(executor.remaining_provider_calls("calls"), Some(1));
    budget.consume().expect("consume");
    assert_eq!(executor.remaining_provider_calls("calls"), Some(0));
}

#[test]
fn extending_a_live_budget_credits_the_shared_pool_and_ignores_unknown_ids() {
    // Arrange
    let budget = ProviderCallBudget::new(1);
    budget.consume().expect("consume");
    let executor = GraphExecutor::new(
        Arc::new(MockGraphDispatchRepository::new()),
        Arc::new(GraphResources::new(
            NonZeroUsize::MIN,
            HashMap::from([("calls".into(), budget.clone())]),
        )),
        Arc::new(MockGraphNodeRunner::new()),
    );

    // Act
    executor.extend_provider_calls("calls", 2);
    executor.extend_provider_calls("missing", 2);

    // Assert
    assert_eq!(executor.remaining_provider_calls("missing"), None);
    assert_eq!(budget.remaining(), 2);
    assert_eq!(executor.remaining_provider_calls("calls"), Some(2));
}

#[tokio::test]
async fn capacity_releases_notify_only_registered_waiters_once() {
    // Arrange
    let resources = GraphResources::new(NonZeroUsize::MIN, HashMap::new());
    let owner = Arc::new(Notify::new());
    let waiting = Arc::new(Notify::new());
    let canceled = Arc::new(Notify::new());
    let permit = resources.try_capacity(&owner).expect("initial permit");
    assert!(resources.try_capacity(&canceled).is_none());
    drop(canceled);
    assert!(resources.try_capacity(&waiting).is_none());
    assert!(resources.try_capacity(&waiting).is_none());

    // Act: return before the contending coordinator starts waiting.
    drop(permit);
    waiting.notified().await;
    let permit = resources.try_capacity(&waiting).expect("capacity returned");
    drop(permit);

    // Assert: idle and duplicate scans cannot keep waking one another.
    let another_wake = tokio::select! {
        biased;
        () = waiting.notified() => true,
        () = owner.notified() => true,
        () = std::future::ready(()) => false,
    };
    assert!(!another_wake);
    assert_eq!(resources.capacity.available_permits(), 1);
}

#[tokio::test]
async fn environment_releases_notify_only_registered_contenders_once() {
    // Arrange
    let resources = Arc::new(GraphResources::new(NonZeroUsize::MIN, HashMap::new()));
    let executor = || {
        GraphExecutor::new(
            Arc::new(MockGraphDispatchRepository::new()),
            resources.clone(),
            Arc::new(MockGraphNodeRunner::new()),
        )
    };
    let owner = executor();
    let waiting = executor();
    let canceled = executor();
    let mut writer = graph().nodes.remove(0);
    writer.execution.workspace_access = ag_session::GraphWorkspaceAccess::ExclusiveWrite;
    let lease = owner.try_environment(&writer).expect("owner lease");
    assert!(canceled.try_environment(&writer).is_err());
    assert!(waiting.try_environment(&writer).is_err());
    assert!(waiting.try_environment(&writer).is_err());
    drop(canceled);

    // Act: release before the competing driver starts waiting.
    drop(lease);
    waiting.environment_released().await;
    let lease = waiting.try_environment(&writer).expect("returned Env");
    drop(lease);

    // Assert: idle scans and duplicate registrations do not broadcast.
    let another_wake = tokio::select! {
        biased;
        () = waiting.environment_released() => true,
        () = owner.environment_released() => true,
        () = std::future::ready(()) => false,
    };
    assert!(!another_wake);
}

#[tokio::test]
async fn environment_waiters_ignore_releases_until_the_conflicting_gate_is_available() {
    for background_blocks in [false, true] {
        // Arrange
        let resources = Arc::new(GraphResources::new(NonZeroUsize::MIN, HashMap::new()));
        let executor = || {
            GraphExecutor::new(
                Arc::new(MockGraphDispatchRepository::new()),
                resources.clone(),
                Arc::new(MockGraphNodeRunner::new()),
            )
        };
        let owner = executor();
        let waiting = executor();
        let node = graph().nodes.remove(0);
        let first = owner.try_environment(&node).expect("first reader");
        let second = owner.try_environment(&node).expect("second reader");
        let background = if background_blocks {
            Some(
                resources
                    .background_readers(&node.env_id)
                    .read_owned()
                    .await,
            )
        } else {
            None
        };
        let mut writer = node.clone();
        writer.execution.workspace_access = ag_session::GraphWorkspaceAccess::ExclusiveWrite;
        assert!(waiting.try_environment(&writer).is_err());

        // Act / Assert: partial or unrelated releases cannot cause idle loops.
        drop(first);
        let premature = tokio::select! {
            biased;
            () = waiting.environment_released() => true,
            () = std::future::ready(()) => false,
        };
        assert!(!premature);
        drop(second);
        let notified = tokio::select! {
            biased;
            () = waiting.environment_released() => true,
            () = std::future::ready(()) => false,
        };
        assert_eq!(notified, !background_blocks);
        drop(background);
        assert!(waiting.try_environment(&writer).is_ok());
    }
}

#[tokio::test]
async fn idle_scans_finish_before_waking_capacity_waiters() {
    // Arrange
    let mut graph = graph();
    let mut second = graph.nodes[0].clone();
    second.id = "second".into();
    graph.nodes.push(second);
    let resources = Arc::new(GraphResources::new(NonZeroUsize::MIN, HashMap::new()));
    let waiting = Arc::new(Notify::new());
    let mut repository = MockGraphDispatchRepository::new();
    repository.expect_graph().return_const(Ok(graph));
    let checked_resources = resources.clone();
    let checked_waiting = waiting.clone();
    let mut claims = 0;
    repository
        .expect_claim()
        .times(2)
        .returning(move |_, _, _, _, _| {
            claims += 1;
            if claims == 1 {
                assert!(checked_resources.try_capacity(&checked_waiting).is_none());
            } else {
                let mut notified = std::pin::pin!(checked_waiting.notified());
                assert!(
                    notified
                        .as_mut()
                        .poll(&mut Context::from_waker(Waker::noop()))
                        .is_pending(),
                    "an idle prefix must not repeatedly wake competing scans"
                );
            }

            Ok(GraphAdmission::Blocked)
        });
    let mut runner = MockGraphNodeRunner::new();
    runner.expect_supports().times(2).return_const(true);
    let executor = GraphExecutor::new(Arc::new(repository), resources, Arc::new(runner));

    // Act
    let receipts = executor
        .run_ready(
            "graph",
            NonZeroU64::MIN,
            &environments(),
            PermissionMode::ReadOnly,
        )
        .await
        .expect("idle scan");

    // Assert
    assert_eq!(receipts.len(), 0);
    waiting.notified().await;
}

#[tokio::test]
async fn session_adapters_acquire_their_environment_after_serial_selection() {
    // Arrange
    let mut graph = graph();
    graph.nodes[0].execution.context = ag_session::GraphContext::TaskConversation {
        task_id: "task".into(),
    };
    graph.nodes[0].execution.response_profile = ag_protocol::ProtocolRequestProfile::SessionTurn;
    let resources = Arc::new(GraphResources::new(NonZeroUsize::MIN, HashMap::new()));
    let child_resources = Arc::new(resources.with_budgets(HashMap::new()));
    let env = resources.environment(&graph.nodes[0].env_id);
    assert!(Arc::ptr_eq(
        &env,
        &child_resources.environment(&graph.nodes[0].env_id)
    ));
    let _earlier_writer = env.write_owned().await;
    let mut repository = MockGraphDispatchRepository::new();
    repository.expect_graph().return_const(Ok(graph.clone()));
    let mut dispatch = dispatch();
    dispatch.node = graph.nodes[0].clone();
    let mut claims = 0;
    repository.expect_claim().returning(move |_, _, _, _, _| {
        claims += 1;
        if claims == 1 {
            Ok(GraphAdmission::Claimed(Box::new(dispatch.clone())))
        } else {
            Ok(GraphAdmission::Blocked)
        }
    });
    repository.expect_finish().once().return_const(Ok(()));
    let mut runner = MockGraphNodeRunner::new();
    runner.expect_supports().return_const(true);
    runner.expect_manages_environment().return_const(true);
    runner
        .expect_run()
        .once()
        .returning(|_| Ok("response".into()));
    let executor = GraphExecutor::new(Arc::new(repository), child_resources, Arc::new(runner));

    // Act
    let receipts = executor
        .run_ready(
            "graph",
            graph.revision,
            &environments(),
            PermissionMode::ReadOnly,
        )
        .await
        .expect("serial handoff");

    // Assert
    assert_eq!(
        receipts.len(),
        1,
        "the queued command must not hold the lease needed by earlier work"
    );
}

#[tokio::test]
async fn unclaimed_admissions_refund_the_initial_provider_call() {
    for admission in [
        Ok(GraphAdmission::Blocked),
        Ok(GraphAdmission::Existing(dispatch().record)),
        Err(OneShotError::new("claim failed")),
    ] {
        // Arrange
        let fails = admission.is_err();
        let mut graph = graph();
        graph.nodes[0].execution.shared_budget_id = Some("budget".into());
        let budget = ProviderCallBudget::new(1);
        let resources = Arc::new(GraphResources::new(
            NonZeroUsize::MIN,
            HashMap::from([("budget".into(), budget.clone())]),
        ));
        let mut repository = MockGraphDispatchRepository::new();
        repository.expect_graph().return_const(Ok(graph));
        let claimed_budget = budget.clone();
        repository
            .expect_claim()
            .once()
            .returning(move |_, _, _, _, _| {
                assert_eq!(claimed_budget.remaining(), 0, "reserved before claim");
                admission.clone()
            });
        let mut runner = MockGraphNodeRunner::new();
        runner.expect_supports().once().return_const(true);
        let releases = resources.subscribe_releases();
        let executor = GraphExecutor::new(Arc::new(repository), resources, Arc::new(runner));

        // Act
        let result = executor
            .run_ready(
                "graph",
                NonZeroU64::MIN,
                &environments(),
                PermissionMode::ReadOnly,
            )
            .await;

        // Assert
        assert_eq!(result.is_err(), fails);
        if let Ok(receipts) = result {
            assert_eq!(receipts.len(), 0);
        }
        assert_eq!(budget.remaining(), 1, "unused reservation is refunded");
        assert!(
            !releases
                .has_changed()
                .expect("unclaimed scans do not wake drivers")
        );
    }
}

#[tokio::test]
async fn exhausted_budget_defers_admission_and_releases_resource_leases() {
    // Arrange
    let mut graph = graph();
    graph.nodes[0].execution.shared_budget_id = Some("budget".into());
    let resources = Arc::new(GraphResources::new(
        NonZeroUsize::MIN,
        HashMap::from([("budget".into(), ProviderCallBudget::new(0))]),
    ));
    let environment = resources.environment(&graph.nodes[0].env_id);
    let mut repository = MockGraphDispatchRepository::new();
    repository.expect_graph().return_const(Ok(graph));
    let mut runner = MockGraphNodeRunner::new();
    runner.expect_supports().once().return_const(true);
    let executor = GraphExecutor::new(Arc::new(repository), resources.clone(), Arc::new(runner));

    // Act
    let receipts = executor
        .run_ready(
            "graph",
            NonZeroU64::MIN,
            &environments(),
            PermissionMode::ReadOnly,
        )
        .await
        .expect("exhausted budget defers work");

    // Assert
    assert_eq!(receipts.len(), 0);
    assert_eq!(resources.capacity.available_permits(), 1);
    assert!(environment.try_write_owned().is_ok());
}

#[tokio::test]
async fn env_writer_blocks_read_admission_without_consuming_capacity() {
    // Arrange
    let graph = graph();
    let resources = Arc::new(GraphResources::new(NonZeroUsize::MIN, HashMap::new()));
    let environment = resources.environment(&graph.nodes[0].env_id);
    let writer = environment.clone().try_write_owned().expect("writer lease");
    let mut repository = MockGraphDispatchRepository::new();
    repository.expect_graph().return_const(Ok(graph));
    let mut runner = MockGraphNodeRunner::new();
    runner.expect_supports().once().return_const(true);
    let executor = GraphExecutor::new(Arc::new(repository), resources.clone(), Arc::new(runner));

    // Act
    let receipts = executor
        .run_ready(
            "graph",
            NonZeroU64::MIN,
            &environments(),
            PermissionMode::ReadOnly,
        )
        .await
        .expect("blocked wave");

    // Assert
    assert_eq!(receipts.len(), 0);
    assert_eq!(resources.capacity.available_permits(), 1);
    drop(writer);
    assert!(environment.try_read_owned().is_ok());
}

#[tokio::test]
async fn graph_writers_exclude_background_readers_and_release_partial_leases() {
    for access in [
        ag_session::GraphWorkspaceAccess::SharedRead,
        ag_session::GraphWorkspaceAccess::ExclusiveWrite,
    ] {
        // Arrange
        let mut node = graph().nodes.remove(0);
        node.execution.workspace_access = access;
        let resources = Arc::new(GraphResources::new(NonZeroUsize::MIN, HashMap::new()));
        let child_resources = Arc::new(resources.with_budgets(HashMap::new()));
        let background = resources.background_readers(&node.env_id);
        assert!(Arc::ptr_eq(
            &background,
            &child_resources.background_readers(&node.env_id)
        ));
        let environment = resources.environment(&node.env_id);
        let executor = GraphExecutor::new(
            Arc::new(MockGraphDispatchRepository::new()),
            child_resources,
            Arc::new(MockGraphNodeRunner::new()),
        );
        let background_reader = background.clone().read_owned().await;

        // Act / Assert: legacy readers overlap host writers and graph readers.
        assert!(environment.clone().try_write_owned().is_ok());
        let lease = executor.try_environment(&node);
        assert_eq!(
            lease.is_ok(),
            access == ag_session::GraphWorkspaceAccess::SharedRead
        );
        drop(lease);
        drop(background_reader);

        // A failed second acquire must release the first graph writer gate.
        let host_writer = environment.clone().write_owned().await;
        assert!(executor.try_environment(&node).is_err());
        assert!(background.clone().try_read_owned().is_ok());
        drop(host_writer);
        let lease = executor.try_environment(&node).expect("graph lease");
        assert!(environment.try_write_owned().is_err());
        assert_eq!(
            background.clone().try_read_owned().is_ok(),
            access == ag_session::GraphWorkspaceAccess::SharedRead
        );
        drop(lease);
        assert!(background.try_write_owned().is_ok());
    }
}

#[tokio::test]
async fn background_graph_readers_overlap_host_writers_but_not_graph_writers() {
    // Arrange
    let mut node = graph().nodes.remove(0);
    node.execution.workspace_access = ag_session::GraphWorkspaceAccess::BackgroundRead;
    let mut writer = node.clone();
    writer.execution.workspace_access = ag_session::GraphWorkspaceAccess::ExclusiveWrite;
    let resources = Arc::new(GraphResources::new(NonZeroUsize::MIN, HashMap::new()));
    let executor = || {
        GraphExecutor::new(
            Arc::new(MockGraphDispatchRepository::new()),
            resources.clone(),
            Arc::new(MockGraphNodeRunner::new()),
        )
    };
    let (reviewer, waiting) = (executor(), executor());
    let environment = resources.environment(&node.env_id);
    let host_writer = environment.clone().write_owned().await;

    // Act: ordinary session work keeps the Env writer while a reader runs.
    let first = reviewer.try_environment(&node).expect("background reader");
    let second = reviewer.try_environment(&node).expect("peer reader");

    // Assert
    assert!(waiting.try_environment(&writer).is_err());
    drop(host_writer);
    drop(first);
    drop(second);
    waiting.environment_released().await;
    let graph_writer = waiting.try_environment(&writer).expect("graph writer");
    assert!(reviewer.try_environment(&node).is_err());
    drop(graph_writer);
    reviewer.environment_released().await;
    assert!(reviewer.try_environment(&node).is_ok());
}

#[tokio::test]
async fn wave_limit_settles_each_wave_before_admitting_more_ready_nodes() {
    // Arrange
    let mut graph = graph();
    for id in ["second", "third"] {
        let mut node = graph.nodes[0].clone();
        node.id = id.into();
        graph.nodes.push(node);
    }
    let mut repository = MockGraphDispatchRepository::new();
    repository.expect_graph().return_const(Ok(graph.clone()));
    let scans = Arc::new(std::sync::Mutex::new(Vec::new()));
    let observed = scans.clone();
    repository
        .expect_claim()
        .returning(move |_, _, node_id, _, _| {
            let mut scans = observed.lock().expect("claims");
            let existing = scans.iter().any(|(claimed, _)| claimed == node_id);
            scans.push((node_id.to_string(), !existing));
            if existing {
                return Ok(GraphAdmission::Existing(dispatch().record));
            }
            let mut admitted = dispatch();
            admitted.node.id = node_id.into();
            admitted.record.node_id = node_id.into();

            Ok(GraphAdmission::Claimed(Box::new(admitted)))
        });
    repository.expect_finish().times(3).return_const(Ok(()));
    let mut runner = MockGraphNodeRunner::new();
    runner.expect_supports().return_const(true);
    runner
        .expect_run()
        .times(3)
        .returning(|_| Ok("response".into()));
    let executor = GraphExecutor::new(
        Arc::new(repository),
        Arc::new(GraphResources::new(
            NonZeroUsize::new(3).expect("capacity"),
            HashMap::new(),
        )),
        Arc::new(runner),
    )
    .with_wave_limit(NonZeroUsize::MIN);

    // Act
    let receipts = executor
        .run_ready(
            "graph",
            graph.revision,
            &environments(),
            PermissionMode::ReadOnly,
        )
        .await
        .expect("waves");

    // Assert: each wave stops after one claim, settles, then rescans.
    assert_eq!(
        receipts
            .iter()
            .map(|receipt| receipt.node_id.as_str())
            .collect::<Vec<_>>(),
        ["reader", "second", "third"]
    );
    let claims: Vec<_> = scans
        .lock()
        .expect("claims")
        .iter()
        .map(|(node, claimed)| (node.clone(), *claimed))
        .collect();
    let expected: Vec<_> = [
        ("reader", true),
        ("reader", false),
        ("second", true),
        ("reader", false),
        ("second", false),
        ("third", true),
        ("reader", false),
        ("second", false),
        ("third", false),
    ]
    .into_iter()
    .map(|(node, claimed)| (node.to_string(), claimed))
    .collect();
    assert_eq!(claims, expected);
}

#[tokio::test]
async fn an_admission_hold_starts_no_more_nodes_while_admitted_ones_settle() {
    // Arrange: the hold starts while the first wave's node runs.
    let mut graph = graph();
    let mut second = graph.nodes[0].clone();
    second.id = "second".into();
    graph.nodes.push(second);
    let mut repository = MockGraphDispatchRepository::new();
    repository.expect_graph().return_const(Ok(graph.clone()));
    let claims = Arc::new(Mutex::new(Vec::new()));
    let observed = claims.clone();
    repository
        .expect_claim()
        .returning(move |_, _, node_id, _, _| {
            observed.lock().expect("claims").push(node_id.to_string());
            let mut admitted = dispatch();
            admitted.node.id = node_id.into();
            admitted.record.node_id = node_id.into();

            Ok(GraphAdmission::Claimed(Box::new(admitted)))
        });
    repository.expect_finish().once().return_const(Ok(()));
    let held = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let holds = held.clone();
    let mut runner = MockGraphNodeRunner::new();
    runner.expect_supports().return_const(true);
    runner.expect_run().once().returning(move |_| {
        holds.store(true, std::sync::atomic::Ordering::SeqCst);

        Ok("response".into())
    });
    let is_held = held.clone();
    let executor = GraphExecutor::new(
        Arc::new(repository),
        Arc::new(GraphResources::new(
            NonZeroUsize::new(2).expect("capacity"),
            HashMap::new(),
        )),
        Arc::new(runner),
    )
    .with_wave_limit(NonZeroUsize::MIN)
    .with_admission_hold(move || is_held.load(std::sync::atomic::Ordering::SeqCst));

    // Act
    let receipts = executor
        .run_ready(
            "graph",
            graph.revision,
            &environments(),
            PermissionMode::ReadOnly,
        )
        .await
        .expect("held pass");

    // Assert: the admitted node settled, and the held scan claimed nothing.
    assert_eq!(
        receipts
            .iter()
            .map(|receipt| receipt.node_id.as_str())
            .collect::<Vec<_>>(),
        ["reader"]
    );
    assert_eq!(*claims.lock().expect("claims"), ["reader"]);
}

#[tokio::test]
async fn an_admission_hold_that_starts_during_a_scan_admits_no_later_node() {
    // Arrange: both nodes are ready in one scan; the hold starts when the
    // first is claimed, before the scan reaches the second. A runner would
    // start only after the scan moved on, so it cannot order the hold.
    let mut graph = graph();
    let mut second = graph.nodes[0].clone();
    second.id = "second".into();
    graph.nodes.push(second);
    let held = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let holds = held.clone();
    let mut repository = MockGraphDispatchRepository::new();
    repository.expect_graph().return_const(Ok(graph.clone()));
    let claims = Arc::new(Mutex::new(Vec::new()));
    let observed = claims.clone();
    repository
        .expect_claim()
        .returning(move |_, _, node_id, _, _| {
            observed.lock().expect("claims").push(node_id.to_string());
            holds.store(true, std::sync::atomic::Ordering::SeqCst);
            let mut admitted = dispatch();
            admitted.node.id = node_id.into();
            admitted.record.node_id = node_id.into();

            Ok(GraphAdmission::Claimed(Box::new(admitted)))
        });
    repository.expect_finish().once().return_const(Ok(()));
    let mut runner = MockGraphNodeRunner::new();
    runner.expect_supports().return_const(true);
    runner
        .expect_run()
        .once()
        .returning(|_| Ok("response".into()));
    let is_held = held.clone();
    let executor = GraphExecutor::new(
        Arc::new(repository),
        Arc::new(GraphResources::new(
            NonZeroUsize::new(2).expect("capacity"),
            HashMap::new(),
        )),
        Arc::new(runner),
    )
    .with_admission_hold(move || is_held.load(std::sync::atomic::Ordering::SeqCst));

    // Act
    let receipts = executor
        .run_ready(
            "graph",
            graph.revision,
            &environments(),
            PermissionMode::ReadOnly,
        )
        .await
        .expect("held scan");

    // Assert: the scan stopped at the second node, which was never claimed.
    assert_eq!(
        receipts
            .iter()
            .map(|receipt| receipt.node_id.as_str())
            .collect::<Vec<_>>(),
        ["reader"]
    );
    assert_eq!(*claims.lock().expect("claims"), ["reader"]);
}

#[tokio::test]
async fn panicked_node_settles_failure_before_releasing_resource_leases() {
    for settlement_fails in [false, true] {
        // Arrange
        let graph = graph();
        let resources = Arc::new(GraphResources::new(NonZeroUsize::MIN, HashMap::new()));
        let environment = resources.environment(&graph.nodes[0].env_id);
        let mut repository = MockGraphDispatchRepository::new();
        repository.expect_graph().return_const(Ok(graph));
        repository
            .expect_claim()
            .once()
            .return_const(Ok(GraphAdmission::Claimed(Box::new(dispatch()))));
        let settlement_resources = resources.clone();
        let settlement_environment = environment.clone();
        let releases = resources.subscribe_releases();
        let settlement_releases = releases.clone();
        repository
            .expect_fail()
            .once()
            .returning(move |record, error| {
                assert_eq!(record, &dispatch().record);
                assert_eq!(error, "Graph node runner panicked");
                assert_eq!(settlement_resources.capacity.available_permits(), 0);
                assert!(settlement_environment.try_write().is_err());
                assert!(
                    !settlement_releases
                        .has_changed()
                        .expect("no wake before settlement")
                );

                if settlement_fails {
                    Err(OneShotError::new("settlement failed"))
                } else {
                    Ok(())
                }
            });
        let mut runner = MockGraphNodeRunner::new();
        runner.expect_supports().once().return_const(true);
        runner.expect_run().once().returning(|_| {
            std::panic::resume_unwind(Box::new("graph worker panicked"));
        });
        let executor =
            GraphExecutor::new(Arc::new(repository), resources.clone(), Arc::new(runner));

        // Act
        let result = executor
            .run_ready(
                "graph",
                NonZeroU64::MIN,
                &environments(),
                PermissionMode::ReadOnly,
            )
            .await;

        // Assert
        assert_eq!(
            result.expect_err("runner failure").to_string(),
            if settlement_fails {
                "settlement failed"
            } else {
                "Graph node runner panicked"
            }
        );
        assert_eq!(resources.capacity.available_permits(), 1);
        assert!(environment.try_write_owned().is_ok());
        assert!(
            releases
                .has_changed()
                .expect("failed node wakes drivers after releasing leases")
        );
    }
}

#[tokio::test]
async fn nodes_appended_between_waves_dispatch_in_the_same_call() {
    // Arrange
    let original = graph();
    let mut expanded = original.clone();
    let mut appended = dispatch();
    appended.node.id = "appended".into();
    appended.record.node_id = "appended".into();
    appended.record.execution = ag_session::GraphExecutionRef::UtilityRun {
        run_id: "appended-run".into(),
    };
    appended.record.graph_revision = NonZeroU64::new(2).expect("revision");
    expanded.nodes.push(appended.node.clone());
    expanded.revision = appended.record.graph_revision;
    let mut repository = MockGraphDispatchRepository::new();
    let mut loads = 0;
    repository.expect_graph().returning(move |_, revision| {
        assert_eq!(revision, NonZeroU64::MIN);
        loads += 1;

        Ok(if loads == 1 {
            original.clone()
        } else {
            expanded.clone()
        })
    });
    let claimed = Arc::new(Mutex::new(Vec::new()));
    let observed = claimed.clone();
    repository
        .expect_claim()
        .returning(move |_, revision, node_id, _, _| {
            let mut claimed = observed.lock().expect("claims");
            if claimed.iter().any(|(claimed, _)| claimed == node_id) {
                return Ok(GraphAdmission::Existing(dispatch().record));
            }
            claimed.push((node_id.to_string(), revision));

            Ok(GraphAdmission::Claimed(Box::new(
                if node_id == "appended" {
                    appended.clone()
                } else {
                    dispatch()
                },
            )))
        });
    repository.expect_finish().times(2).returning(|_, _| Ok(()));
    let mut runner = MockGraphNodeRunner::new();
    runner.expect_supports().return_const(true);
    runner
        .expect_run()
        .times(2)
        .returning(|_| Ok("response".into()));
    let executor = GraphExecutor::new(
        Arc::new(repository),
        Arc::new(GraphResources::new(NonZeroUsize::MIN, HashMap::new())),
        Arc::new(runner),
    );

    // Act
    let receipts = executor
        .run_ready(
            "graph",
            NonZeroU64::MIN,
            &environments(),
            PermissionMode::ReadOnly,
        )
        .await
        .expect("dispatch");

    // Assert
    assert_eq!(
        receipts
            .iter()
            .map(|record| record.node_id.as_str())
            .collect::<Vec<_>>(),
        ["reader", "appended"]
    );
    assert_eq!(
        claimed.lock().expect("claims").as_slice(),
        [
            ("reader".to_string(), NonZeroU64::MIN),
            (
                "appended".to_string(),
                NonZeroU64::new(2).expect("revision")
            ),
        ]
    );
}

#[tokio::test]
async fn admitted_execution_stays_unsettled_until_its_settlement_returns() {
    for settles in [true, false] {
        // Arrange
        let unsettled = Arc::new(OnceLock::<UnsettledExecutions>::new());
        let mut repository = MockGraphDispatchRepository::new();
        repository.expect_graph().return_const(Ok(graph()));
        let mut claims = 0;
        repository.expect_claim().returning(move |_, _, _, _, _| {
            claims += 1;
            if claims == 1 {
                Ok(GraphAdmission::Claimed(Box::new(dispatch())))
            } else {
                Ok(GraphAdmission::Blocked)
            }
        });
        let observed = Arc::new(Mutex::new(Vec::new()));
        let observe = {
            let unsettled = unsettled.clone();
            let observed = observed.clone();
            move || {
                let listed = unsettled
                    .get()
                    .expect("executor tracking")
                    .lock()
                    .expect("unsettled list")
                    .contains(&dispatch().record.execution);
                observed.lock().expect("observations").push(listed);
            }
        };
        if settles {
            repository.expect_finish().once().returning(move |_, _| {
                observe();

                Ok(())
            });
        } else {
            repository.expect_fail().once().returning(move |_, _| {
                observe();

                Ok(())
            });
        }
        let mut runner = MockGraphNodeRunner::new();
        runner.expect_supports().return_const(true);
        runner.expect_run().once().returning(move |_| {
            if settles {
                Ok("response".into())
            } else {
                Err(OneShotError::new("run failed"))
            }
        });
        let executor = GraphExecutor::new(
            Arc::new(repository),
            Arc::new(GraphResources::new(NonZeroUsize::MIN, HashMap::new())),
            Arc::new(runner),
        );
        unsettled
            .set(executor.unsettled.clone())
            .expect("track once");

        // Act
        let result = executor
            .run_ready(
                "graph",
                NonZeroU64::MIN,
                &environments(),
                PermissionMode::ReadOnly,
            )
            .await;

        // Assert
        assert_eq!(result.is_ok(), settles);
        assert_eq!(*observed.lock().expect("observations"), [true]);
        assert_eq!(executor.unsettled_executions(), []);
    }
}

#[tokio::test]
async fn admission_panic_returns_a_worker_error_and_releases_resource_leases() {
    // Arrange
    let graph = graph();
    let resources = Arc::new(GraphResources::new(NonZeroUsize::MIN, HashMap::new()));
    let environment = resources.environment(&graph.nodes[0].env_id);
    let mut repository = MockGraphDispatchRepository::new();
    repository.expect_graph().return_const(Ok(graph));
    repository
        .expect_claim()
        .once()
        .returning(|_, _, _, _, _| std::panic::resume_unwind(Box::new("admission panicked")));
    let mut runner = MockGraphNodeRunner::new();
    runner.expect_supports().once().return_const(true);
    let executor = GraphExecutor::new(Arc::new(repository), resources.clone(), Arc::new(runner));

    // Act
    let result = executor
        .run_ready(
            "graph",
            NonZeroU64::MIN,
            &environments(),
            PermissionMode::ReadOnly,
        )
        .await;

    // Assert
    assert!(
        result
            .expect_err("worker panic")
            .to_string()
            .contains("panicked")
    );
    assert_eq!(resources.capacity.available_permits(), 1);
    assert!(environment.try_write_owned().is_ok());
}

#[tokio::test]
async fn env_locations_precede_claims_and_unclaimed_nodes_refund_their_call() {
    let located = || GraphEnvLocation::Folder("node-env".into());
    let cases = [
        (Ok(None), None),
        (Err(OneShotError::new("location failed")), None),
        (Ok(Some(located())), Some(Ok(GraphAdmission::Blocked))),
        (
            Ok(Some(located())),
            Some(Ok(GraphAdmission::Existing(dispatch().record))),
        ),
        (
            Ok(Some(located())),
            Some(Err(OneShotError::new("claim failed"))),
        ),
    ];
    for (location, admission) in cases {
        // Arrange
        let failure = location
            .as_ref()
            .err()
            .or_else(|| {
                admission
                    .as_ref()
                    .and_then(|admission| admission.as_ref().err())
            })
            .map(ToString::to_string);
        let claims = usize::from(admission.is_some());
        let mut graph = graph();
        graph.nodes[0].execution.shared_budget_id = Some("budget".into());
        let budget = ProviderCallBudget::new(1);
        let resources = Arc::new(GraphResources::new(
            NonZeroUsize::MIN,
            HashMap::from([("budget".into(), budget.clone())]),
        ));
        let mut environments = MockGraphEnvResolver::new();
        let reserved_budget = budget.clone();
        environments
            .expect_locate()
            .once()
            .return_once(move |graph_id, node| {
                assert_eq!((graph_id, node.id.as_str()), ("graph", "reader"));
                assert_eq!(reserved_budget.remaining(), 0, "the call is reserved first");

                location
            });
        environments.expect_prepare().never();
        let mut repository = MockGraphDispatchRepository::new();
        repository.expect_graph().return_const(Ok(graph));
        repository
            .expect_claim()
            .times(claims)
            .returning(move |_, _, _, _, location| {
                assert_eq!(location, &located(), "the claim receives the location");

                admission.clone().expect("claimed only after a location")
            });
        let mut runner = MockGraphNodeRunner::new();
        runner.expect_supports().once().return_const(true);
        let releases = resources.subscribe_releases();
        let executor = GraphExecutor::new(Arc::new(repository), resources, Arc::new(runner));
        let environments: Arc<dyn GraphEnvResolver> = Arc::new(environments);

        // Act
        let result = executor
            .run_ready(
                "graph",
                NonZeroU64::MIN,
                &environments,
                PermissionMode::ReadOnly,
            )
            .await;

        // Assert
        assert_eq!(
            result
                .map(|receipts| receipts.len())
                .map_err(|error| error.to_string()),
            failure.map_or(Ok(0), Err)
        );
        assert_eq!(budget.remaining(), 1, "unused reservation is refunded");
        assert!(
            !releases
                .has_changed()
                .expect("unclaimed scans do not wake drivers")
        );
    }
}

#[tokio::test]
async fn a_refused_env_leaves_its_shared_call_to_a_later_node() {
    // Arrange: both nodes share one call; the first node's Env is refused.
    let mut graph = graph();
    graph.nodes[0].id = "refused".into();
    graph.nodes[0].execution.shared_budget_id = Some("budget".into());
    let mut later = graph.nodes[0].clone();
    later.id = "reader".into();
    graph.nodes.push(later);
    let budget = ProviderCallBudget::new(1);
    let resources = Arc::new(GraphResources::new(
        NonZeroUsize::MIN,
        HashMap::from([("budget".into(), budget.clone())]),
    ));
    let mut environments = MockGraphEnvResolver::new();
    environments.expect_locate().returning(|_, node| {
        Ok((node.id == "reader").then(|| GraphEnvLocation::Folder("workspace".into())))
    });
    environments.expect_prepare().once().return_const(Ok(()));
    let mut repository = MockGraphDispatchRepository::new();
    repository.expect_graph().return_const(Ok(graph));
    let mut claims = 0;
    repository
        .expect_claim()
        .times(2)
        .returning(move |_, _, node_id, _, _| {
            assert_eq!(node_id, "reader");
            claims += 1;

            Ok(if claims == 1 {
                GraphAdmission::Claimed(Box::new(dispatch()))
            } else {
                GraphAdmission::Existing(dispatch().record)
            })
        });
    repository.expect_finish().once().return_const(Ok(()));
    let mut runner = MockGraphNodeRunner::new();
    runner.expect_supports().return_const(true);
    runner
        .expect_run()
        .once()
        .returning(|_| Ok("response".into()));
    let executor = GraphExecutor::new(Arc::new(repository), resources, Arc::new(runner));
    let environments: Arc<dyn GraphEnvResolver> = Arc::new(environments);

    // Act
    let receipts = executor
        .run_ready(
            "graph",
            NonZeroU64::MIN,
            &environments,
            PermissionMode::ReadOnly,
        )
        .await
        .expect("dispatch pass");

    // Assert
    assert_eq!(receipts, [dispatch().record]);
    assert_eq!(budget.remaining(), 1);
}

#[tokio::test]
async fn env_preparation_runs_at_most_once_per_claim_and_its_failure_fails_the_claim() {
    for outcome in ["prepares", "fails", "panics"] {
        // Arrange
        let prepares = outcome == "prepares";
        let failure = match outcome {
            "fails" => "worktree creation failed",
            _ => "Graph node Env preparation panicked",
        };
        let located = || GraphEnvLocation::Folder("node-env".into());
        let mut graph = graph();
        graph.nodes[0].execution.shared_budget_id = Some("budget".into());
        let budget = ProviderCallBudget::new(1);
        let resources = Arc::new(GraphResources::new(
            NonZeroUsize::MIN,
            HashMap::from([("budget".into(), budget.clone())]),
        ));
        let environment = resources.environment(&graph.nodes[0].env_id);
        // A successful node is rescanned once and found admitted already.
        let scans = if prepares { 2 } else { 1 };
        let mut environments = MockGraphEnvResolver::new();
        environments
            .expect_locate()
            .times(scans)
            .returning(move |_, _| Ok(Some(located())));
        let prepared_environment = environment.clone();
        environments
            .expect_prepare()
            .once()
            .returning(move |admitted, location| {
                assert_eq!(admitted, &dispatch());
                assert_eq!(location, &located());
                assert!(
                    prepared_environment.try_write().is_err(),
                    "the Env lease is held while preparing"
                );

                match outcome {
                    "prepares" => Ok(()),
                    "fails" => Err(OneShotError::new("worktree creation failed")),
                    _ => std::panic::resume_unwind(Box::new("preparation panicked")),
                }
            });
        let mut repository = MockGraphDispatchRepository::new();
        repository.expect_graph().return_const(Ok(graph));
        let mut claims = 0;
        repository
            .expect_claim()
            .times(scans)
            .returning(move |_, _, _, _, _| {
                claims += 1;

                Ok(if claims == 1 {
                    GraphAdmission::Claimed(Box::new(dispatch()))
                } else {
                    GraphAdmission::Existing(dispatch().record)
                })
            });
        repository
            .expect_finish()
            .times(usize::from(prepares))
            .return_const(Ok(()));
        repository
            .expect_fail()
            .times(usize::from(!prepares))
            .returning(move |record, error| {
                assert_eq!(record, &dispatch().record);
                assert_eq!(error, failure);

                Ok(())
            });
        let mut runner = MockGraphNodeRunner::new();
        runner.expect_supports().return_const(true);
        runner
            .expect_run()
            .times(usize::from(prepares))
            .returning(move |request| {
                assert_eq!(request.location, located());
                assert!(request.provider_call_budget.is_some());

                Ok("response".into())
            });
        let executor =
            GraphExecutor::new(Arc::new(repository), resources.clone(), Arc::new(runner));
        let environments: Arc<dyn GraphEnvResolver> = Arc::new(environments);

        // Act
        let result = executor
            .run_ready(
                "graph",
                NonZeroU64::MIN,
                &environments,
                PermissionMode::ReadOnly,
            )
            .await;

        // Assert
        assert_eq!(
            result
                .map(|receipts| receipts.len())
                .map_err(|error| error.to_string()),
            if prepares { Ok(1) } else { Err(failure.into()) }
        );
        assert_eq!(budget.remaining(), 1, "the runner spent no call");
        assert_eq!(resources.capacity.available_permits(), 1);
        assert!(environment.try_write_owned().is_ok());
        assert_eq!(executor.unsettled_executions(), []);
    }
}

#[tokio::test]
async fn unsupported_profiles_and_unknown_budgets_are_rejected_before_admission() {
    // Arrange
    let mut unknown_budget = graph();
    unknown_budget.nodes[0].execution.shared_budget_id = Some("missing".into());
    let cases = [
        (
            graph(),
            false,
            "Unsupported graph execution profile: reader",
        ),
        (
            unknown_budget,
            true,
            "Unknown graph provider budget: missing",
        ),
    ];

    for (graph, is_supported, expected_error) in cases {
        let resources = Arc::new(GraphResources::new(NonZeroUsize::MIN, HashMap::new()));
        let mut repository = MockGraphDispatchRepository::new();
        repository.expect_graph().return_const(Ok(graph));
        let mut runner = MockGraphNodeRunner::new();
        runner.expect_supports().once().return_const(is_supported);
        let executor = GraphExecutor::new(Arc::new(repository), resources, Arc::new(runner));

        // Act
        let result = executor
            .run_ready(
                "graph",
                NonZeroU64::MIN,
                &environments(),
                PermissionMode::ReadOnly,
            )
            .await;

        // Assert
        assert_eq!(
            result.expect_err("graph must be rejected").to_string(),
            expected_error
        );
    }
}

#[tokio::test]
async fn full_capacity_defers_admission_until_a_permit_returns() {
    // Arrange
    let resources = Arc::new(GraphResources::new(NonZeroUsize::MIN, HashMap::new()));
    let holder = Arc::new(Notify::new());
    let permit = resources.try_capacity(&holder).expect("held permit");
    let mut repository = MockGraphDispatchRepository::new();
    repository.expect_graph().return_const(Ok(graph()));
    let mut runner = MockGraphNodeRunner::new();
    runner.expect_supports().once().return_const(true);
    let executor = GraphExecutor::new(Arc::new(repository), resources.clone(), Arc::new(runner));

    // Act
    let receipts = executor
        .run_ready(
            "graph",
            NonZeroU64::MIN,
            &environments(),
            PermissionMode::ReadOnly,
        )
        .await
        .expect("full capacity defers work");
    drop(permit);
    executor.capacity_released().await;

    // Assert
    assert_eq!(receipts.len(), 0);
    assert_eq!(resources.capacity.available_permits(), 1);
}
