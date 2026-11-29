//! Task worktree reservation inside durable graph claims: one creator per
//! worktree, children after it is ready, and the per-session limit.

use std::error::Error;
use std::num::NonZeroU64;
use std::sync::Arc;

use ag_protocol::{ProtocolRequestProfile, TurnPrompt};
use ag_session::{
    AgentDefinition, AgentKind, AgentModel, AgentSelection, ContinueGraphNodeRequest, EnvId,
    ExecutionGraph, ExecutionGraphStatus, GraphBlockedReason, GraphContext, GraphExecutionProfile,
    GraphNode, GraphNodeContinuation, GraphOutput, GraphPostProcessing, GraphWorkspaceAccess,
    TASK_WORKTREE_LIMIT, TaskWorktreeId,
};
use ag_store::{
    Database, TaskWorktreeOwner, TaskWorktreeReservation, TaskWorktreeRetirement,
    TaskWorktreeRetirementCheck, TaskWorktreeRow, TaskWorktreeState,
};
use ag_worker::{GraphAdmission, GraphAdmissionGate, GraphDispatch};

use super::support::{populate, workspace};

/// Gate that admits or refuses every claim.
struct FixedGate(bool);

impl GraphAdmissionGate for FixedGate {
    fn admit(&self, _demand: &ag_worker::GraphClaimDemand) -> bool {
        self.0
    }
}

#[tokio::test]
async fn an_owner_reserves_its_worktree_with_its_claim_and_a_refusal_writes_nothing()
-> Result<(), Box<dyn Error>> {
    // Arrange
    let database = database(&[standalone("api")]).await?;

    // Act
    let refused = claim(&database, "api", false).await?;
    let after_refusal = database
        .task_worktrees()
        .list_task_worktrees("session")
        .await?;
    let admitted = claim(&database, "api", true).await?;

    // Assert
    assert!(matches!(refused, GraphAdmission::Blocked));
    assert_eq!(after_refusal, Vec::<TaskWorktreeRow>::new());
    assert!(matches!(admitted, GraphAdmission::Claimed(_)));
    let rows = database
        .task_worktrees()
        .list_task_worktrees("session")
        .await?;
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].id, worktree("api"));
    assert_eq!(rows[0].owner, Some(owner("api")));
    assert_eq!(rows[0].base_ref.as_deref(), Some("main"));
    assert_eq!(rows[0].base_commit, None);
    assert_eq!(rows[0].state, TaskWorktreeState::Creating);

    Ok(())
}

#[tokio::test]
async fn a_reserving_claim_asks_for_room_the_size_of_the_largest_sibling()
-> Result<(), Box<dyn Error>> {
    // Arrange: `api` gets its worktree; `tests` works in it; `ui` gets one
    // of its own once `api`'s is measured.
    let mut tests = standalone("tests");
    tests.env_id = EnvId::TaskWorktree(worktree("api"));
    tests.parent_id = Some("api".into());
    let database = database(&[
        standalone("api"),
        tests,
        standalone("ui"),
        standalone("docs"),
    ])
    .await?;

    // Act
    let (admitted, first) = claim_demand(&database, "api").await?;
    database
        .graph_dispatch()
        .fail(&claimed(admitted)?.record, "stopped after creating it")
        .await?;
    let worktrees = database.task_worktrees();
    worktrees
        .fix_task_worktree_base(&worktree("api"), "base-commit")
        .await?;
    worktrees.mark_task_worktree_ready(&worktree("api")).await?;
    worktrees
        .record_task_worktree_size(
            &worktree("api"),
            ag_store::TaskWorktreeSize {
                bytes: 9,
                is_lower_bound: false,
            },
        )
        .await?;
    let (_, in_existing) = claim_demand(&database, "tests").await?;
    let (_, second) = claim_demand(&database, "ui").await?;
    let (_, third) = claim_demand(&database, "docs").await?;

    // Assert
    let room = |largest_sibling_bytes, unmeasured_siblings| {
        Some(ag_worker::GraphClaimDemand {
            new_env: Some(ag_worker::GraphEnvDemand {
                largest_sibling_bytes,
                unmeasured_siblings,
            }),
        })
    };
    assert_eq!(first, room(0, 0));
    assert_eq!(in_existing, Some(ag_worker::GraphClaimDemand::default()));
    assert_eq!(second, room(9, 0));
    assert_eq!(third, room(9, 1), "`ui`'s worktree is being created");

    Ok(())
}

#[tokio::test]
async fn a_child_waits_until_its_parents_worktree_is_ready() -> Result<(), Box<dyn Error>> {
    // Arrange
    let mut tests = standalone("tests");
    tests.env_id = EnvId::TaskWorktree(worktree("api"));
    tests.parent_id = Some("api".into());
    let database = database(&[standalone("api"), tests]).await?;

    // Act
    let before_owner = claim(&database, "tests", true).await?;
    let waiting = blocked(&database, "tests").await?;
    let owner = claimed(claim(&database, "api", true).await?)?;
    database
        .graph_dispatch()
        .fail(&owner.record, "stopped before the turn")
        .await?;
    let while_created = claim(&database, "tests", true).await?;
    let worktrees = database.task_worktrees();
    worktrees
        .fix_task_worktree_base(&worktree("api"), "base-commit")
        .await?;
    worktrees.mark_task_worktree_ready(&worktree("api")).await?;
    let once_ready = claim(&database, "tests", true).await?;

    // Assert
    assert!(matches!(before_owner, GraphAdmission::Blocked));
    assert_eq!(waiting, [GraphBlockedReason::AwaitingParentWorktree]);
    assert!(matches!(while_created, GraphAdmission::Blocked));
    assert!(matches!(once_ready, GraphAdmission::Claimed(_)));
    assert_eq!(worktrees.list_task_worktrees("session").await?.len(), 1);

    Ok(())
}

#[tokio::test]
async fn an_owner_retry_reuses_its_worktree_until_removal_begins() -> Result<(), Box<dyn Error>> {
    // Arrange
    let database = database(&[standalone("api")]).await?;
    let first = claimed(claim(&database, "api", true).await?)?;
    database
        .graph_dispatch()
        .fail(&first.record, "creation failed")
        .await?;
    retry(&database, &first).await?;

    // Act
    let retried = claimed(claim(&database, "api", true).await?)?;
    database
        .graph_dispatch()
        .fail(&retried.record, "creation failed again")
        .await?;
    retry(&database, &retried).await?;
    database
        .task_worktrees()
        .begin_task_worktree_removal(&worktree("api"))
        .await?;
    let while_removed = claim(&database, "api", true).await?;
    let waiting = blocked(&database, "api").await?;

    // Assert
    assert_ne!(retried.record.execution, first.record.execution);
    assert!(matches!(while_removed, GraphAdmission::Blocked));
    assert_eq!(waiting, [GraphBlockedReason::EnvironmentBusy]);
    assert_eq!(
        database
            .task_worktrees()
            .list_task_worktrees("session")
            .await?
            .len(),
        1
    );

    Ok(())
}

#[tokio::test]
async fn an_owner_waits_at_the_session_limit_until_a_worktree_goes() -> Result<(), Box<dyn Error>> {
    // Arrange
    let database = database(&[standalone("api")]).await?;
    let kept = (0..TASK_WORKTREE_LIMIT)
        .map(|index| TaskWorktreeId {
            session_id: "session".into(),
            worktree_id: format!("{index:02}-kept"),
        })
        .collect::<Vec<_>>();
    for id in &kept {
        let reservation = database
            .task_worktrees()
            .reserve_task_worktree(id, &owner("earlier"), "main")
            .await?;
        assert_eq!(reservation, TaskWorktreeReservation::Reserved);
    }

    // Act
    let at_limit = claim(&database, "api", true).await?;
    let progress = database.graphs().progress("graph").await?.ok_or("graph")?;
    database
        .task_worktrees()
        .delete_task_worktree(&kept[0])
        .await?;
    let freed = claim(&database, "api", true).await?;

    // Assert
    assert!(matches!(at_limit, GraphAdmission::Blocked));
    assert_eq!(
        progress.nodes[0].blocked,
        [GraphBlockedReason::WorktreeLimit {
            limit: TASK_WORKTREE_LIMIT,
            used: TASK_WORKTREE_LIMIT,
        }]
    );
    assert_eq!(progress.status, ExecutionGraphStatus::Blocked);
    assert!(matches!(freed, GraphAdmission::Claimed(_)));

    Ok(())
}

#[tokio::test]
async fn a_claim_refuses_a_worktree_another_node_owns() -> Result<(), Box<dyn Error>> {
    // Arrange: a graph started through the session API can name any
    // worktree, including one another graph's node reserved.
    let database = database(&[standalone("api")]).await?;
    let taken = TaskWorktreeOwner {
        graph_id: "other-graph".into(),
        node_id: "ui".into(),
    };
    database
        .task_worktrees()
        .reserve_task_worktree(&worktree("api"), &taken, "main")
        .await?;

    // Act
    let refused = claim(&database, "api", true).await?;
    let progress = database.graphs().progress("graph").await?.ok_or("graph")?;

    // Assert: the node waits with the conflict, which progress shows.
    assert!(matches!(refused, GraphAdmission::Blocked));
    assert_eq!(
        progress.nodes[0].blocked,
        [GraphBlockedReason::WorktreeConflict(
            "Graph node `api` of graph `graph` works in a standalone worktree that already \
             belongs to node `ui` of graph `other-graph`"
                .into()
        )]
    );
    assert_eq!(progress.status, ExecutionGraphStatus::Blocked);

    Ok(())
}

#[tokio::test]
async fn retirement_waits_until_no_execution_works_in_the_worktree() -> Result<(), Box<dyn Error>> {
    // Arrange: the claim comes first, so retirement finds its execution.
    let database = database(&[standalone("api"), standalone("ui")]).await?;
    let api = claimed(claim(&database, "api", true).await?)?;
    claimed(claim(&database, "ui", true).await?)?;
    let worktrees = database.task_worktrees();

    // Act
    let while_running = worktrees
        .retire_task_worktree(
            &worktree("api"),
            &TaskWorktreeRetirementCheck::Unconditional,
        )
        .await?;
    database
        .graph_dispatch()
        .fail(&api.record, "stopped")
        .await?;
    let settled = worktrees
        .retire_task_worktree(
            &worktree("api"),
            &TaskWorktreeRetirementCheck::Unconditional,
        )
        .await?;
    let again = worktrees
        .retire_task_worktree(
            &worktree("api"),
            &TaskWorktreeRetirementCheck::Unconditional,
        )
        .await?;
    let missing = worktrees
        .retire_task_worktree(
            &worktree("docs"),
            &TaskWorktreeRetirementCheck::Unconditional,
        )
        .await?;

    // Assert: work in another worktree never keeps this one.
    assert_eq!(while_running, TaskWorktreeRetirement::Busy);
    let TaskWorktreeRetirement::Retired(before) = settled else {
        return Err("expected a retirement".into());
    };
    assert_eq!(before.state, TaskWorktreeState::Creating);
    assert!(matches!(
        again,
        TaskWorktreeRetirement::Retired(row) if row.state == TaskWorktreeState::Removing
    ));
    assert_eq!(missing, TaskWorktreeRetirement::Missing);

    Ok(())
}

#[tokio::test]
async fn a_claim_after_retirement_waits_until_the_worktree_returns() -> Result<(), Box<dyn Error>> {
    // Arrange: retirement comes first, so the child's claim finds the
    // worktree being removed.
    let mut tests = standalone("tests");
    tests.env_id = EnvId::TaskWorktree(worktree("api"));
    tests.parent_id = Some("api".into());
    let database = database(&[standalone("api"), tests]).await?;
    let owner = claimed(claim(&database, "api", true).await?)?;
    let worktrees = database.task_worktrees();
    worktrees
        .fix_task_worktree_base(&worktree("api"), "base-commit")
        .await?;
    worktrees.mark_task_worktree_ready(&worktree("api")).await?;
    database
        .graph_dispatch()
        .fail(&owner.record, "stopped")
        .await?;
    let TaskWorktreeRetirement::Retired(before) = worktrees
        .retire_task_worktree(
            &worktree("api"),
            &TaskWorktreeRetirementCheck::Unconditional,
        )
        .await?
    else {
        return Err("expected a retirement".into());
    };

    // Act
    let while_retired = claim(&database, "tests", true).await?;
    let waiting = blocked(&database, "tests").await?;
    let reinstated = worktrees.reinstate_task_worktree(&before).await?;
    let once_back = claim(&database, "tests", true).await?;

    // Assert
    assert!(matches!(while_retired, GraphAdmission::Blocked));
    assert_eq!(waiting, [GraphBlockedReason::EnvironmentBusy]);
    assert!(reinstated);
    assert!(matches!(once_back, GraphAdmission::Claimed(_)));

    Ok(())
}

#[tokio::test]
async fn a_parked_owners_worktree_retires_only_while_its_graph_still_leaves_it_unneeded()
-> Result<(), Box<dyn Error>> {
    // Arrange: `api` failed in its worktree, which `ui` starts from.
    let mut ui = standalone("ui");
    ui.dependencies.push(ag_session::GraphDependency {
        gate: ag_session::GraphCompletionGate::ExecutionSucceeded,
        node_id: "api".into(),
    });
    let database = database(&[standalone("api"), ui]).await?;
    let api = claimed(claim(&database, "api", true).await?)?;
    let worktrees = database.task_worktrees();
    worktrees
        .fix_task_worktree_base(&worktree("api"), "base-commit")
        .await?;
    worktrees.mark_task_worktree_ready(&worktree("api")).await?;
    database
        .graph_dispatch()
        .fail(&api.record, "stopped")
        .await?;
    let parked = TaskWorktreeRetirementCheck::OwnerParked {
        execution: Some(api.record.execution.clone()),
    };
    let control = ag_session::GraphControlRequest {
        graph_id: "graph".into(),
        revision: NonZeroU64::MIN,
    };

    // Act: the owner moved on, then `ui` needs the worktree, then an
    // expansion adds a child that will work in it.
    let moved_on = worktrees
        .retire_task_worktree(
            &worktree("api"),
            &TaskWorktreeRetirementCheck::OwnerParked { execution: None },
        )
        .await?;
    let needed_by_dependent = worktrees
        .retire_task_worktree(&worktree("api"), &parked)
        .await?;
    database
        .graphs()
        .withdraw_node(&ag_session::WithdrawGraphNodeRequest {
            action_id: uuid::Uuid::new_v4().to_string(),
            actor: "user".into(),
            graph: control.clone(),
            node_id: "ui".into(),
        })
        .await?;
    let mut tests = standalone("tests");
    tests.env_id = EnvId::TaskWorktree(worktree("api"));
    tests.parent_id = Some("api".into());
    database
        .graphs()
        .expand_graph(&ag_session::ExpandExecutionGraphRequest {
            graph: control,
            id: "add-tests".into(),
            nodes: vec![tests],
        })
        .await?;
    let needed_by_expansion = worktrees
        .retire_task_worktree(&worktree("api"), &parked)
        .await?;

    // Assert
    assert_eq!(moved_on, TaskWorktreeRetirement::Changed);
    assert_eq!(
        needed_by_dependent,
        TaskWorktreeRetirement::Needed(vec!["ui".into()])
    );
    assert_eq!(
        needed_by_expansion,
        TaskWorktreeRetirement::Needed(vec!["tests".into()])
    );
    assert_eq!(
        worktrees
            .load_task_worktree(&worktree("api"))
            .await?
            .ok_or("record")?
            .state,
        TaskWorktreeState::Ready
    );

    Ok(())
}

/// Opens a database whose `session` runs the one-revision graph `graph` of
/// `nodes`.
async fn database(nodes: &[GraphNode]) -> Result<Database, Box<dyn Error>> {
    let database = Database::in_memory().await?;
    populate(&database).await?;
    let graph = ExecutionGraph {
        id: "graph".into(),
        nodes: nodes.to_vec(),
        revision: NonZeroU64::MIN,
        session_id: "session".into(),
    };
    database.graphs().save_graph(&graph, None).await?;

    Ok(database)
}

async fn claim(
    database: &Database,
    node_id: &str,
    admits: bool,
) -> Result<GraphAdmission, ag_contracts::OneShotError> {
    database
        .graph_dispatch()
        .claim_gated(
            "graph",
            NonZeroU64::MIN,
            node_id,
            &uuid::Uuid::new_v4().to_string(),
            &workspace(),
            Arc::new(FixedGate(admits)),
        )
        .await
}

/// Gate that admits every claim and keeps the demand each one handed it.
#[derive(Default)]
struct RecordingGate(std::sync::Mutex<Vec<ag_worker::GraphClaimDemand>>);

impl GraphAdmissionGate for RecordingGate {
    fn admit(&self, demand: &ag_worker::GraphClaimDemand) -> bool {
        if let Ok(mut demands) = self.0.lock() {
            demands.push(demand.clone());
        }

        true
    }
}

/// Claims `node_id` through a [`RecordingGate`], returning the admission
/// and the demand the claim handed the gate, if it asked.
async fn claim_demand(
    database: &Database,
    node_id: &str,
) -> Result<(GraphAdmission, Option<ag_worker::GraphClaimDemand>), Box<dyn Error>> {
    let gate = Arc::new(RecordingGate::default());
    let admission = database
        .graph_dispatch()
        .claim_gated(
            "graph",
            NonZeroU64::MIN,
            node_id,
            &uuid::Uuid::new_v4().to_string(),
            &workspace(),
            Arc::clone(&gate) as Arc<dyn GraphAdmissionGate>,
        )
        .await?;
    let demand = gate.0.lock().map_err(|_| "poisoned demands")?.pop();

    Ok((admission, demand))
}

fn claimed(admission: GraphAdmission) -> Result<GraphDispatch, Box<dyn Error>> {
    match admission {
        GraphAdmission::Claimed(dispatch) => Ok(*dispatch),
        _ => Err("expected a claim".into()),
    }
}

/// Records an explicit retry of `dispatch`'s execution.
async fn retry(database: &Database, dispatch: &GraphDispatch) -> Result<(), Box<dyn Error>> {
    database
        .graphs()
        .continue_node(&ContinueGraphNodeRequest {
            action_id: uuid::Uuid::new_v4().to_string(),
            execution: dispatch.record.execution.clone(),
            graph_id: "graph".into(),
            kind: GraphNodeContinuation::Retry,
            node_id: dispatch.node.id.clone(),
            revision: NonZeroU64::MIN,
        })
        .await?;

    Ok(())
}

/// Returns why node `node_id` of `graph` is pending.
async fn blocked(
    database: &Database,
    node_id: &str,
) -> Result<Vec<GraphBlockedReason>, Box<dyn Error>> {
    let progress = database.graphs().progress("graph").await?.ok_or("graph")?;

    Ok(progress
        .nodes
        .into_iter()
        .find(|node| node.node_id == node_id)
        .ok_or("node")?
        .blocked)
}

fn worktree(node_id: &str) -> TaskWorktreeId {
    TaskWorktreeId::for_node(&"session".into(), "graph", node_id)
}

fn owner(node_id: &str) -> TaskWorktreeOwner {
    TaskWorktreeOwner {
        graph_id: "graph".into(),
        node_id: node_id.into(),
    }
}

/// A top-level writer task conversation in its own task worktree.
fn standalone(id: &str) -> GraphNode {
    GraphNode {
        agent: AgentSelection::new(AgentKind::Codex, AgentModel::Gpt61Sol),
        definition: AgentDefinition {
            description: "Implement".into(),
            id: "implementer".into(),
            name: "Implementer".into(),
            prompt: "Change the code".into(),
            read_only: false,
        },
        dependencies: Vec::new(),
        env_id: EnvId::TaskWorktree(worktree(id)),
        execution: GraphExecutionProfile {
            context: GraphContext::TaskConversation {
                task_id: format!("task-{id}"),
            },
            post_processing: GraphPostProcessing::SessionWorkflow,
            response_profile: ProtocolRequestProfile::SessionTurn,
            shared_budget_id: Some("budget".into()),
            workspace_access: GraphWorkspaceAccess::ExclusiveWrite,
        },
        id: id.into(),
        inputs: Vec::new(),
        objective: format!("Implement {id}"),
        outputs: vec![GraphOutput {
            name: "response".into(),
            schema: ProtocolRequestProfile::SessionTurn,
        }],
        parent_id: None,
        request: TurnPrompt::from_agent_data(id.into()),
    }
}
