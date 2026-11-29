//! Node withdrawal and single-node cancellation through durable admission:
//! withdrawn nodes and their unstarted dependents never dispatch and never
//! keep a graph from completing.

use std::collections::HashMap;
use std::error::Error;
use std::num::{NonZeroU64, NonZeroUsize};
use std::sync::Arc;

use ag_contracts::{PermissionMode, ProviderCallBudget};
use ag_protocol::ProtocolRequestProfile;
use ag_session::{
    CancelGraphNodeRequest, ExecutionGraphStatus, ExpandExecutionGraphRequest, GraphBlockedReason,
    GraphCompletionGate, GraphContext, GraphControlRequest, GraphDependency, GraphExecutionRef,
    GraphNodeStatus, GraphNodeWithdrawal, WithdrawGraphNodeRequest,
};
use ag_store::{Database, DbError, GraphExecutionRecord, WithdrawnGraphNodes};
use ag_worker::{
    GraphAdmission, GraphDispatch, GraphExecutor, GraphResources, GraphUtilityRunner,
    HeartbeatClock, RunInfo, RunWorker,
};

use super::support::{Provider, environments, graph, populate, workspace};

#[tokio::test]
async fn withdrawal_takes_unstarted_dependents_and_keeps_the_revision() -> Result<(), Box<dyn Error>>
{
    // Arrange
    let database = Database::in_memory().await?;
    populate(&database).await?;
    let snapshot = graph();
    database.graphs().save_graph(&snapshot, None).await?;

    // Act
    let withdrawn = withdraw(&database, "withdraw-second", "second").await?;
    let redelivered = withdraw(&database, "withdraw-second", "second").await?;
    let second = claim(&database, "second").await?;
    let first = claim(&database, "first").await?;

    // Assert
    assert_eq!(
        withdrawn,
        WithdrawnGraphNodes {
            is_recorded: true,
            node_ids: vec!["second".into(), "join".into()],
        }
    );
    assert_eq!(
        redelivered,
        WithdrawnGraphNodes {
            is_recorded: false,
            ..withdrawn
        }
    );
    assert!(matches!(second, GraphAdmission::Blocked));
    assert!(matches!(first, GraphAdmission::Claimed(_)));
    let current = database
        .graphs()
        .load_graph("graph", None)
        .await?
        .ok_or("graph")?;
    assert_eq!(current, snapshot);
    let progress = database.graphs().progress("graph").await?.ok_or("graph")?;
    let withdrawal = GraphNodeWithdrawal {
        actor: "user".into(),
        requested_node_id: "second".into(),
    };
    for node in &progress.nodes[1..] {
        assert_eq!(node.status, GraphNodeStatus::Withdrawn);
        assert_eq!(
            node.blocked,
            [GraphBlockedReason::Withdrawn(withdrawal.clone())]
        );
        assert_eq!(node.executions, Vec::<GraphExecutionRef>::new());
    }
    assert_eq!(progress.nodes[0].status, GraphNodeStatus::Queued);

    Ok(())
}

#[tokio::test]
async fn withdrawal_refuses_started_work_and_conflicting_or_invalid_requests()
-> Result<(), Box<dyn Error>> {
    // Arrange: `join` waits only for `first` to succeed, and an execution is
    // linked to it directly while `first` never ran.
    let database = Database::in_memory().await?;
    populate(&database).await?;
    let mut snapshot = graph();
    snapshot.nodes[2].inputs.clear();
    snapshot.nodes[2].dependencies = vec![GraphDependency {
        node_id: "first".into(),
        gate: GraphCompletionGate::ExecutionSucceeded,
    }];
    database.graphs().save_graph(&snapshot, None).await?;
    link_utility_run(&database, "join", "join-run").await?;
    let GraphAdmission::Claimed(_) = claim(&database, "second").await? else {
        return Err("second was not admitted".into());
    };

    // Act
    let started_dependent = withdraw(&database, "withdraw-first", "first").await;
    let started_node = withdraw(&database, "withdraw-second", "second").await;
    let stale = database
        .graphs()
        .withdraw_node(&WithdrawGraphNodeRequest {
            graph: GraphControlRequest {
                graph_id: "graph".into(),
                revision: NonZeroU64::new(2).ok_or("revision")?,
            },
            ..request("withdraw-stale", "first")
        })
        .await;
    let unknown = withdraw(&database, "withdraw-missing", "missing").await;
    let anonymous = database
        .graphs()
        .withdraw_node(&WithdrawGraphNodeRequest {
            actor: " ".into(),
            ..request("withdraw-anonymous", "first")
        })
        .await;

    // Assert
    assert_refused(
        started_dependent,
        "Cannot withdraw first: node join has started",
    );
    assert_refused(
        started_node,
        "Cannot withdraw second: node second has started",
    );
    assert_refused(stale, "Stale graph revision");
    assert_refused(unknown, "Graph has no node missing");
    assert_refused(anonymous, "requires an action identity and an actor");
    let withdrawals: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM execution_graph_node_withdrawal")
            .fetch_one(database.pool())
            .await?;
    assert_eq!(withdrawals, 0);

    Ok(())
}

#[tokio::test]
async fn withdrawal_identities_and_nodes_are_withdrawn_once() -> Result<(), Box<dyn Error>> {
    // Arrange
    let database = Database::in_memory().await?;
    populate(&database).await?;
    database.graphs().save_graph(&graph(), None).await?;
    let join = withdraw(&database, "withdraw-join", "join").await?;

    // Act: `join` went with nothing; `second` now takes no dependent along.
    let second = withdraw(&database, "withdraw-second", "second").await?;
    let reused = withdraw(&database, "withdraw-join", "first").await;
    let again = withdraw(&database, "withdraw-join-again", "join").await;

    // Assert
    assert_eq!(join.node_ids, ["join"]);
    assert_eq!(second.node_ids, ["second"]);
    assert_refused(reused, "identity was used for a different withdrawal");
    assert_refused(again, "Node join is already withdrawn");
    let progress = database.graphs().progress("graph").await?.ok_or("graph")?;
    assert_eq!(
        progress.nodes[2].blocked,
        [GraphBlockedReason::Withdrawn(GraphNodeWithdrawal {
            actor: "user".into(),
            requested_node_id: "join".into(),
        })]
    );

    Ok(())
}

#[tokio::test]
async fn withdrawal_and_claim_race_so_a_node_is_claimed_or_withdrawn() -> Result<(), Box<dyn Error>>
{
    // Arrange: a third connection holds the writer lock while a driver's
    // claim and the user's withdrawal both wait for it on their own pooled
    // connections; each round starts them in the other order.
    let directory = tempfile::Builder::new()
        .prefix("graph-withdrawal-")
        .tempdir_in(".")?;
    let database = Database::open(&directory.path().join("graph.sqlite")).await?;
    populate(&database).await?;
    let (mut withdrawals_won, mut claims_won) = (0, 0);
    for round in 0..16 {
        let graph_id = format!("graph-{round}");
        let mut snapshot = graph();
        snapshot.id.clone_from(&graph_id);
        database.graphs().save_graph(&snapshot, None).await?;
        let mut lock = database.pool().acquire().await?;
        sqlx::query("BEGIN IMMEDIATE").execute(&mut *lock).await?;
        let graphs = database.graphs();
        let dispatch = database.graph_dispatch();
        let withdrawal = WithdrawGraphNodeRequest {
            graph: control(&graph_id),
            ..request(&format!("withdraw-{round}"), "first")
        };
        let location = workspace();
        let delivery = uuid::Uuid::new_v4().to_string();
        let withdraw = graphs.withdraw_node(&withdrawal);
        let claim = dispatch.claim(&graph_id, NonZeroU64::MIN, "first", &delivery, &location);
        // Polled after both contenders reached the held lock.
        let release = async {
            tokio::task::yield_now().await;
            sqlx::query("COMMIT").execute(&mut *lock).await
        };

        // Act: both contenders wait on the held lock, then race for it; the
        // one polled first started waiting first.
        let (withdrawn, admission, released) = if round % 2 == 0 {
            tokio::join!(withdraw, claim, release)
        } else {
            let (admission, withdrawn, released) = tokio::join!(claim, withdraw, release);

            (withdrawn, admission, released)
        };
        released?;
        drop(lock);

        // Assert: exactly one of them took the node in every round.
        let progress = database
            .graphs()
            .progress(&graph_id)
            .await?
            .ok_or("graph")?;
        match (withdrawn, admission?) {
            (Ok(withdrawn), GraphAdmission::Blocked) => {
                assert_eq!(withdrawn.node_ids, ["first", "join"]);
                assert_eq!(progress.nodes[0].status, GraphNodeStatus::Withdrawn);
                withdrawals_won += 1;
            }
            (Err(error), GraphAdmission::Claimed(_)) => {
                assert!(error.to_string().contains("node first has started"));
                assert_eq!(progress.nodes[0].status, GraphNodeStatus::Queued);
                claims_won += 1;
            }
            (withdrawn, admission) => {
                return Err(format!("round {round}: {withdrawn:?} with {admission:?}").into());
            }
        }
    }
    database.pool().close().await;

    // Assert: the race went both ways.
    assert!(
        withdrawals_won > 0 && claims_won > 0,
        "withdrawals won {withdrawals_won}, claims won {claims_won}"
    );

    Ok(())
}

#[tokio::test]
async fn canceled_and_completed_graphs_refuse_withdrawal() -> Result<(), Box<dyn Error>> {
    // Arrange
    let database = Database::in_memory().await?;
    populate(&database).await?;
    let mut completed = graph();
    completed.id = "completed".into();
    completed.nodes.truncate(1);
    database.graphs().save_graph(&graph(), None).await?;
    database.graphs().save_graph(&completed, None).await?;
    database.graphs().cancel(&control("graph")).await?;
    settle_first(&database, "completed").await?;

    // Act
    let cancelled = withdraw(&database, "withdraw-cancelled", "first").await;
    let finished = database
        .graphs()
        .withdraw_node(&WithdrawGraphNodeRequest {
            graph: control("completed"),
            ..request("withdraw-completed", "first")
        })
        .await;

    // Assert
    assert_refused(cancelled, "Canceled graphs cannot withdraw nodes");
    assert_refused(finished, "Completed graphs cannot withdraw nodes");

    Ok(())
}

#[tokio::test]
async fn withdrawn_nodes_let_a_graph_complete_and_survive_reopening() -> Result<(), Box<dyn Error>>
{
    // Arrange
    let directory = tempfile::Builder::new()
        .prefix("graph-withdrawal-")
        .tempdir_in(".")?;
    let path = directory.path().join("graph.sqlite");
    let database = Database::open(&path).await?;
    populate(&database).await?;
    database.graphs().save_graph(&graph(), None).await?;
    settle_first(&database, "graph").await?;
    withdraw(&database, "withdraw-second", "second").await?;
    database.pool().close().await;
    drop(database);

    // Act
    let reopened = Database::open(&path).await?;
    let progress = reopened.graphs().progress("graph").await?.ok_or("graph")?;
    let mut appended = graph().nodes.remove(2);
    appended.id = "after-second".into();
    appended.execution.context = GraphContext::Fresh;
    let refused = reopened
        .graphs()
        .expand_graph(&ExpandExecutionGraphRequest {
            graph: control("graph"),
            id: "expansion".into(),
            nodes: vec![appended],
        })
        .await;
    reopened.graphs().cancel(&control("graph")).await?;
    let after_cancel = reopened
        .graphs()
        .progress("graph")
        .await?
        .ok_or("graph")?
        .status;
    let mut follow_up = graph().nodes.remove(0);
    follow_up.id = "after-first".into();
    follow_up.dependencies = vec![GraphDependency {
        gate: GraphCompletionGate::ExecutionSucceeded,
        node_id: "first".into(),
    }];
    let expanded = reopened
        .graphs()
        .expand_graph(&ExpandExecutionGraphRequest {
            graph: control("graph"),
            id: "follow-up".into(),
            nodes: vec![follow_up],
        })
        .await?;

    // Assert: the completed graph ignores the late cancellation, refuses
    // nodes that wait for a withdrawn node, and reopens for any other.
    assert_eq!(progress.status, ExecutionGraphStatus::Completed);
    assert_eq!(
        progress
            .nodes
            .iter()
            .map(|node| node.status)
            .collect::<Vec<_>>(),
        [
            GraphNodeStatus::Succeeded,
            GraphNodeStatus::Withdrawn,
            GraphNodeStatus::Withdrawn
        ]
    );
    assert_refused(refused, "withdrawn node `second`");
    assert_eq!(after_cancel, ExecutionGraphStatus::Completed);
    assert!(expanded);
    let reopened_progress = reopened.graphs().progress("graph").await?.ok_or("graph")?;
    assert_ne!(reopened_progress.status, ExecutionGraphStatus::Completed);
    assert_eq!(
        reopened_progress
            .nodes
            .iter()
            .map(|node| (node.node_id.as_str(), node.status))
            .collect::<Vec<_>>(),
        [
            ("first", GraphNodeStatus::Succeeded),
            ("second", GraphNodeStatus::Withdrawn),
            ("join", GraphNodeStatus::Withdrawn),
            ("after-first", GraphNodeStatus::Pending),
        ]
    );
    reopened.pool().close().await;

    Ok(())
}

#[tokio::test]
async fn expansions_cannot_depend_on_or_join_withdrawn_nodes() -> Result<(), Box<dyn Error>> {
    // Arrange
    let database = Database::in_memory().await?;
    populate(&database).await?;
    let snapshot = graph();
    database.graphs().save_graph(&snapshot, None).await?;
    withdraw(&database, "withdraw-join", "join").await?;
    let mut appended = snapshot.nodes[2].clone();
    appended.id = "after-join".into();
    appended.inputs.clear();
    appended.dependencies = vec![GraphDependency {
        node_id: "join".into(),
        gate: GraphCompletionGate::ExecutionSucceeded,
    }];
    let mut child = appended.clone();
    child.id = "join-child".into();
    child.dependencies.clear();
    child.parent_id = Some("join".into());
    let expansion = |id: &str, node| ExpandExecutionGraphRequest {
        graph: control("graph"),
        id: id.into(),
        nodes: vec![node],
    };

    // Act
    let dependent = database
        .graphs()
        .expand_graph(&expansion("dependent", appended))
        .await;
    let adopted = database
        .graphs()
        .expand_graph(&expansion("adopted", child))
        .await;

    // Assert
    assert_refused(
        dependent,
        "graph node `after-join` depends on withdrawn node `join`",
    );
    assert_refused(
        adopted,
        "graph node `join-child` names withdrawn node `join` as its parent",
    );

    Ok(())
}

#[tokio::test]
async fn a_child_its_parent_depends_on_takes_the_parent_and_names_the_link()
-> Result<(), Box<dyn Error>> {
    // Arrange: `first` depends on its child `first-a`, so withdrawing the
    // child takes the parent and through it `first-b`.
    let mut snapshot = family_graph();
    snapshot.nodes[0].dependencies = vec![GraphDependency {
        node_id: "first-a".into(),
        gate: GraphCompletionGate::ExecutionSucceeded,
    }];
    let database = Database::in_memory().await?;
    populate(&database).await?;
    database.graphs().save_graph(&snapshot, None).await?;
    let started = Database::in_memory().await?;
    populate(&started).await?;
    started.graphs().save_graph(&snapshot, None).await?;
    let GraphAdmission::Claimed(_) = claim(&started, "first-b").await? else {
        return Err("first-b was not admitted".into());
    };

    // Act
    let withdrawn = withdraw(&database, "withdraw-first-a", "first-a").await?;
    let refused = withdraw(&started, "withdraw-first-a", "first-a").await;

    // Assert
    assert_eq!(
        withdrawn.node_ids,
        ["first-a", "first", "join", "first-b", "after-a"]
    );
    assert_refused(
        refused,
        "Cannot withdraw first-a: node first-b has started; first-b is a child of first, which \
         depends on first-a",
    );

    Ok(())
}

#[tokio::test]
async fn withdrawals_follow_expansions_and_keep_their_identity_to_one_graph()
-> Result<(), Box<dyn Error>> {
    // Arrange: `after-second`, appended by an expansion, depends on `second`.
    let database = Database::in_memory().await?;
    populate(&database).await?;
    let snapshot = graph();
    database.graphs().save_graph(&snapshot, None).await?;
    let mut other = snapshot.clone();
    other.id = "other".into();
    database.graphs().save_graph(&other, None).await?;
    let mut appended = snapshot.nodes[2].clone();
    appended.id = "after-second".into();
    appended.inputs.clear();
    appended.dependencies = vec![GraphDependency {
        node_id: "second".into(),
        gate: GraphCompletionGate::ExecutionSucceeded,
    }];
    database
        .graphs()
        .expand_graph(&ExpandExecutionGraphRequest {
            graph: control("graph"),
            id: "expansion".into(),
            nodes: vec![appended],
        })
        .await?;

    // Act: the request names revision one, which only an expansion followed.
    let withdrawn = withdraw(&database, "withdraw-second", "second").await?;
    let reused = database
        .graphs()
        .withdraw_node(&WithdrawGraphNodeRequest {
            graph: control("other"),
            ..request("withdraw-second", "second")
        })
        .await;

    // Assert
    assert_eq!(withdrawn.node_ids, ["second", "join", "after-second"]);
    assert_refused(reused, "identity was used for a different withdrawal");
    assert_eq!(
        database
            .graphs()
            .progress("other")
            .await?
            .ok_or("other")?
            .nodes[1]
            .status,
        GraphNodeStatus::Pending
    );

    Ok(())
}

#[tokio::test]
async fn withdrawing_every_node_completes_the_graph_and_links_refuse_it()
-> Result<(), Box<dyn Error>> {
    // Arrange: every node depends on `first`, directly or through `join`.
    let database = Database::in_memory().await?;
    populate(&database).await?;
    let mut snapshot = graph();
    snapshot.nodes[1].dependencies = vec![GraphDependency {
        node_id: "first".into(),
        gate: GraphCompletionGate::ExecutionSucceeded,
    }];
    database.graphs().save_graph(&snapshot, None).await?;

    // Act
    let withdrawn = withdraw(&database, "withdraw-first", "first").await?;
    database.graphs().cancel(&control("graph")).await?;
    let link = link_utility_run(&database, "second", "late-run").await;
    let claim = claim(&database, "second").await?;

    // Assert: the completed graph ignores the late cancellation.
    assert_eq!(withdrawn.node_ids, ["first", "second", "join"]);
    let progress = database.graphs().progress("graph").await?.ok_or("graph")?;
    assert_eq!(progress.status, ExecutionGraphStatus::Completed);
    assert!(link.is_err_and(|error| {
        error
            .to_string()
            .contains("Withdrawn nodes take no executions")
    }));
    assert!(matches!(claim, GraphAdmission::Blocked));

    Ok(())
}

#[tokio::test]
async fn withdrawing_a_parent_takes_its_unstarted_children_and_their_dependents()
-> Result<(), Box<dyn Error>> {
    // Arrange
    let database = Database::in_memory().await?;
    populate(&database).await?;
    database.graphs().save_graph(&family_graph(), None).await?;

    // Act
    let withdrawn = withdraw(&database, "withdraw-first", "first").await?;

    // Assert: children come before the other dependents.
    assert_eq!(
        withdrawn.node_ids,
        ["first", "first-a", "first-b", "join", "after-a"]
    );
    let progress = database.graphs().progress("graph").await?.ok_or("graph")?;
    let statuses = progress
        .nodes
        .iter()
        .map(|node| (node.node_id.as_str(), node.status))
        .collect::<Vec<_>>();
    assert_eq!(
        statuses,
        [
            ("first", GraphNodeStatus::Withdrawn),
            ("second", GraphNodeStatus::Pending),
            ("join", GraphNodeStatus::Withdrawn),
            ("first-a", GraphNodeStatus::Withdrawn),
            ("first-b", GraphNodeStatus::Withdrawn),
            ("after-a", GraphNodeStatus::Withdrawn),
        ]
    );

    Ok(())
}

#[tokio::test]
async fn a_started_child_keeps_its_parent_but_a_child_withdraws_alone() -> Result<(), Box<dyn Error>>
{
    // Arrange
    let database = Database::in_memory().await?;
    populate(&database).await?;
    database.graphs().save_graph(&family_graph(), None).await?;
    let GraphAdmission::Claimed(_) = claim(&database, "first-b").await? else {
        return Err("first-b was not admitted".into());
    };

    // Act
    let parent = withdraw(&database, "withdraw-first", "first").await;
    let child = withdraw(&database, "withdraw-first-a", "first-a").await?;
    let first = claim(&database, "first").await?;

    // Assert: the parent and its other child stay.
    assert_refused(
        parent,
        "Cannot withdraw first: its child first-b has started",
    );
    assert_eq!(child.node_ids, ["first-a", "after-a"]);
    assert!(matches!(first, GraphAdmission::Claimed(_)));
    let progress = database.graphs().progress("graph").await?.ok_or("graph")?;
    assert_eq!(progress.nodes[3].status, GraphNodeStatus::Withdrawn);
    assert_eq!(progress.nodes[4].status, GraphNodeStatus::Queued);

    Ok(())
}

/// [`graph`] where `first` is a parent of `first-a` and `first-b`, and
/// `after-a` waits for `first-a` to succeed.
fn family_graph() -> ag_session::ExecutionGraph {
    let mut family = graph();
    let first = family.nodes[0].clone();
    for id in ["first-a", "first-b", "after-a"] {
        let mut node = first.clone();
        node.id = id.into();
        if id == "after-a" {
            node.dependencies = vec![GraphDependency {
                node_id: "first-a".into(),
                gate: GraphCompletionGate::ExecutionSucceeded,
            }];
        } else {
            node.parent_id = Some("first".into());
        }
        family.nodes.push(node);
    }

    family
}

#[tokio::test]
async fn executor_skips_withdrawn_nodes_and_completes_the_graph() -> Result<(), Box<dyn Error>> {
    // Arrange
    let database = Database::in_memory().await?;
    populate(&database).await?;
    database.graphs().save_graph(&graph(), None).await?;
    withdraw(&database, "withdraw-second", "second").await?;
    let provider = Arc::new(Provider::default());
    let worker = Arc::new(RunWorker::with_client(
        provider.clone(),
        database.runs(),
        Arc::new(HeartbeatClock),
        NonZeroUsize::new(3).ok_or("capacity")?,
    ));
    let budget = ProviderCallBudget::new(3);
    let executor = GraphExecutor::new(
        database.graph_dispatch(),
        Arc::new(GraphResources::new(
            NonZeroUsize::new(3).ok_or("capacity")?,
            HashMap::from([("budget".into(), budget.clone())]),
        )),
        Arc::new(GraphUtilityRunner::new(worker.clone())),
    );

    // Act
    let receipts = executor
        .run_ready(
            "graph",
            NonZeroU64::MIN,
            &environments(),
            PermissionMode::AutoEdit,
        )
        .await?;
    worker.shutdown().await;

    // Assert: unclaimed checks refunded their reserved calls.
    assert_eq!(
        receipts
            .iter()
            .map(|record| record.node_id.as_str())
            .collect::<Vec<_>>(),
        ["first"]
    );
    assert_eq!(provider.requests.lock().map_err(|_| "requests")?.len(), 1);
    assert_eq!(budget.remaining(), 2);
    assert_eq!(
        database
            .graphs()
            .progress("graph")
            .await?
            .ok_or("graph")?
            .status,
        ExecutionGraphStatus::Completed
    );

    Ok(())
}

#[tokio::test]
async fn node_cancellation_flags_only_the_latest_running_task_execution()
-> Result<(), Box<dyn Error>> {
    // Arrange
    let database = Database::in_memory().await?;
    populate(&database).await?;
    let mut snapshot = graph();
    snapshot.id = "tasks".into();
    for node in &mut snapshot.nodes {
        node.execution.context = GraphContext::TaskConversation {
            task_id: format!("task-{}", node.id),
        };
        node.execution.response_profile = ProtocolRequestProfile::SessionTurn;
        node.outputs[0].schema = ProtocolRequestProfile::SessionTurn;
    }
    database.graphs().save_graph(&snapshot, None).await?;
    let first = claim_in(&database, "tasks", "first").await?;
    let second = claim_in(&database, "tasks", "second").await?;
    let GraphExecutionRef::TaskAttempt { operation_id, .. } = &first.record.execution else {
        return Err("first is not a task".into());
    };
    database
        .operations()
        .mark_session_operation_running(operation_id)
        .await?;
    let GraphExecutionRef::TaskAttempt {
        operation_id: second_operation,
        ..
    } = &second.record.execution
    else {
        return Err("second is not a task".into());
    };
    database
        .operations()
        .mark_session_operation_done(second_operation)
        .await?;

    // Act
    let cancelled = cancel_node(&database, &first.record).await?;
    let redelivered = cancel_node(&database, &first.record).await?;
    database
        .operations()
        .mark_session_operation_failed(operation_id, "Stopped by user")
        .await?;
    // Its flag stays, but the canceled execution no longer runs.
    let after_settlement = cancel_node(&database, &first.record).await;
    let settled = cancel_node(&database, &second.record).await;
    let stale = database
        .graphs()
        .cancel_node(&CancelGraphNodeRequest {
            node_id: "second".into(),
            ..cancel_request(&first.record)
        })
        .await;
    let progress = database.graphs().progress("tasks").await?.ok_or("graph")?;
    // A request chosen before a retry never reaches the retry.
    database
        .graphs()
        .continue_node(&ag_session::ContinueGraphNodeRequest {
            action_id: uuid::Uuid::new_v4().to_string(),
            execution: first.record.execution.clone(),
            graph_id: "tasks".into(),
            kind: ag_session::GraphNodeContinuation::Retry,
            node_id: "first".into(),
            revision: NonZeroU64::MIN,
        })
        .await?;
    claim_in(&database, "tasks", "first").await?;
    let before_retry = cancel_node(&database, &first.record).await;

    // Assert: only the canceled node's operation is flagged; `second` settled
    // without a graph response, so it reads as failed.
    assert_eq!(cancelled.as_ref(), Some(operation_id));
    assert_eq!(redelivered, None);
    assert_refused(after_settlement, "Node first is no longer running");
    assert_refused(settled, "Node second is no longer running");
    assert_refused(stale, "must name the node's latest execution");
    assert_refused(before_retry, "must name the node's latest execution");
    assert_eq!(progress.nodes[0].status, GraphNodeStatus::Cancelled);
    assert_eq!(progress.nodes[1].status, GraphNodeStatus::Failed);
    assert_eq!(progress.status, ExecutionGraphStatus::Failed);
    let flags: Vec<i64> =
        sqlx::query_scalar("SELECT cancel_requested FROM session_operation ORDER BY rowid")
            .fetch_all(database.pool())
            .await?;
    assert_eq!(flags, [1, 0, 0]);

    Ok(())
}

#[tokio::test]
async fn node_cancellation_refuses_utility_runs_and_canceled_graphs() -> Result<(), Box<dyn Error>>
{
    // Arrange
    let database = Database::in_memory().await?;
    populate(&database).await?;
    database.graphs().save_graph(&graph(), None).await?;
    let first = claim_in(&database, "graph", "first").await?;

    // Act
    let utility = cancel_node(&database, &first.record).await;
    database.graphs().cancel(&control("graph")).await?;
    let cancelled = cancel_node(&database, &first.record).await;

    // Assert
    assert_refused(utility, "Only task-conversation nodes can be canceled");
    assert_refused(cancelled, "Canceled graphs cannot cancel nodes");

    Ok(())
}

fn control(graph_id: &str) -> GraphControlRequest {
    GraphControlRequest {
        graph_id: graph_id.into(),
        revision: NonZeroU64::MIN,
    }
}

fn request(action_id: &str, node_id: &str) -> WithdrawGraphNodeRequest {
    WithdrawGraphNodeRequest {
        action_id: action_id.into(),
        actor: "user".into(),
        graph: control("graph"),
        node_id: node_id.into(),
    }
}

async fn withdraw(
    database: &Database,
    action_id: &str,
    node_id: &str,
) -> Result<WithdrawnGraphNodes, DbError> {
    database
        .graphs()
        .withdraw_node(&request(action_id, node_id))
        .await
}

async fn claim(database: &Database, node_id: &str) -> Result<GraphAdmission, Box<dyn Error>> {
    Ok(database
        .graph_dispatch()
        .claim(
            "graph",
            NonZeroU64::MIN,
            node_id,
            &uuid::Uuid::new_v4().to_string(),
            &workspace(),
        )
        .await?)
}

async fn claim_in(
    database: &Database,
    graph_id: &str,
    node_id: &str,
) -> Result<GraphDispatch, Box<dyn Error>> {
    let admission = database
        .graph_dispatch()
        .claim(
            graph_id,
            NonZeroU64::MIN,
            node_id,
            &uuid::Uuid::new_v4().to_string(),
            &workspace(),
        )
        .await?;
    let GraphAdmission::Claimed(dispatch) = admission else {
        return Err(format!("{node_id} was not admitted").into());
    };

    Ok(*dispatch)
}

/// Runs `first` of `graph_id` to a successful, question-free settlement.
async fn settle_first(database: &Database, graph_id: &str) -> Result<(), Box<dyn Error>> {
    let dispatch = claim_in(database, graph_id, "first").await?;
    let GraphExecutionRef::UtilityRun { run_id } = &dispatch.record.execution else {
        return Err("first is not a utility run".into());
    };
    for state in [ag_worker::RunState::Running, ag_worker::RunState::Completed] {
        database.runs().transition(run_id, state, None).await?;
    }
    database
        .graph_dispatch()
        .finish(&dispatch, r#"{"answer":"evidence"}"#)
        .await?;

    Ok(())
}

/// Links a utility run of the session to `node_id` outside dispatch.
async fn link_utility_run(
    database: &Database,
    node_id: &str,
    run_id: &str,
) -> Result<(), Box<dyn Error>> {
    database
        .runs()
        .create(&RunInfo {
            folder: "workspace".into(),
            id: run_id.into(),
            parent_id: None,
            project_id: None,
            purpose: "graph".into(),
            session_id: Some("session".into()),
        })
        .await?;
    database
        .graphs()
        .link_execution(&GraphExecutionRecord {
            execution: GraphExecutionRef::UtilityRun {
                run_id: run_id.into(),
            },
            graph_id: "graph".into(),
            graph_revision: NonZeroU64::MIN,
            inputs: Vec::new(),
            node_id: node_id.into(),
        })
        .await?;

    Ok(())
}

fn cancel_request(record: &GraphExecutionRecord) -> CancelGraphNodeRequest {
    CancelGraphNodeRequest {
        execution: record.execution.clone(),
        graph: control(&record.graph_id),
        node_id: record.node_id.clone(),
    }
}

async fn cancel_node(
    database: &Database,
    record: &GraphExecutionRecord,
) -> Result<Option<String>, DbError> {
    database.graphs().cancel_node(&cancel_request(record)).await
}

fn assert_refused<T: std::fmt::Debug>(result: Result<T, DbError>, reason: &str) {
    let outcome = result.map_err(|error| error.to_string());
    assert!(
        matches!(&outcome, Err(error) if error.contains(reason)),
        "{outcome:?} is not refused with {reason}"
    );
}
