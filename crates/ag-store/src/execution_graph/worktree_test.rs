//! Task worktree admission decisions: bases, ownership conflicts, and
//! graphs no host validated.

use std::num::NonZeroU64;

use ag_protocol::ProtocolRequestProfile;
use ag_session::{
    EnvId, ExecutionGraph, GraphBlockedReason, GraphCompletionGate, GraphContext, GraphDependency,
    GraphNode, GraphPostProcessing, GraphWorkspaceAccess, TaskWorktreeId,
};

use super::WorktreeAdmission;
use crate::Database;
use crate::execution_graph::SqliteGraphRepository;
use crate::execution_graph::support_test::reader;
use crate::task_worktree::TaskWorktreeOwner;
use crate::test_support::task_database_fixture;

#[tokio::test]
async fn owners_reserve_from_the_branch_their_dependencies_left_work_on() {
    // Arrange
    let database = task_database_fixture().await;
    let base = graph(vec![standalone("api")]);
    let session = graph(vec![writer("plan"), depends(standalone("api"), "plan")]);
    let stacked = graph(vec![standalone("api"), depends(standalone("ui"), "api")]);

    // Act
    let admissions = [
        admission(&database, &base, "api").await,
        admission(&database, &session, "plan").await,
        admission(&database, &session, "api").await,
        admission(&database, &stacked, "ui").await,
    ];

    // Assert
    assert_eq!(
        admissions,
        [
            reserve("api", "main"),
            WorktreeAdmission::Ready,
            reserve("api", "wt/session"),
            reserve("ui", &worktree("api").branch()),
        ]
    );
}

#[tokio::test]
async fn graphs_no_host_validated_conflict_instead_of_reserving() {
    // Arrange
    let database = task_database_fixture().await;
    let mut orphan = standalone("tests");
    orphan.parent_id = Some("api".into());
    let ownerless = graph(vec![orphan]);
    let two_branches = graph(vec![
        standalone("api"),
        standalone("ui"),
        depends(depends(standalone("docs"), "api"), "ui"),
    ]);

    // Act
    let orphaned = admission(&database, &ownerless, "tests").await;
    let refused = admission(&database, &two_branches, "docs").await;

    // Assert
    assert_eq!(
        orphaned,
        WorktreeAdmission::Conflict(
            "Graph node `tests` works in a standalone worktree that no top-level node owns".into()
        )
    );
    assert_eq!(
        refused,
        WorktreeAdmission::Conflict(
            ag_session::GraphContractError::MultipleBases {
                bases: vec!["api".into(), "ui".into()],
                node: "docs".into(),
            }
            .to_string()
        )
    );
    assert!(!refused.lets_claim_proceed());
}

#[test]
fn unclaimed_nodes_say_why_they_wait() {
    // Arrange
    let admissions = [
        WorktreeAdmission::Ready,
        reserve("api", "main"),
        WorktreeAdmission::AwaitingOwner,
        WorktreeAdmission::Removing,
        WorktreeAdmission::Restacking,
        WorktreeAdmission::Limit { used: 10 },
        WorktreeAdmission::Conflict("taken".into()),
    ];

    // Act
    let outcomes =
        admissions.map(|admission| (admission.lets_claim_proceed(), admission.blocked_reason()));

    // Assert
    assert_eq!(
        outcomes,
        [
            (true, None),
            (true, None),
            (false, Some(GraphBlockedReason::AwaitingParentWorktree)),
            (false, Some(GraphBlockedReason::EnvironmentBusy)),
            (false, Some(GraphBlockedReason::EnvironmentBusy)),
            (
                false,
                Some(GraphBlockedReason::WorktreeLimit {
                    limit: 10,
                    used: 10
                })
            ),
            (
                false,
                Some(GraphBlockedReason::WorktreeConflict("taken".into()))
            ),
        ]
    );
}

#[tokio::test]
async fn records_of_other_owners_conflict_and_name_them() {
    // Arrange
    let database = task_database_fixture().await;
    let graph = graph(vec![standalone("api"), standalone("ui")]);
    sqlx::query(
        "INSERT INTO task_worktree (session_id, id, base_commit, state, created_at, updated_at) \
         VALUES ('session', ?, 'commit', 'ready', 1, 1)",
    )
    .bind(&worktree("api").worktree_id)
    .execute(database.pool())
    .await
    .expect("record without an owner");
    let alike = TaskWorktreeId {
        session_id: "session".into(),
        worktree_id: format!("{}-alike", &worktree("ui").worktree_id[..8]),
    };
    database
        .task_worktrees()
        .reserve_task_worktree(
            &alike,
            &TaskWorktreeOwner {
                graph_id: "other".into(),
                node_id: "docs".into(),
            },
            "main",
        )
        .await
        .expect("worktree with the same names");

    // Act
    let legacy = admission(&database, &graph, "api").await;
    let named_alike = admission(&database, &graph, "ui").await;

    // Assert
    assert_eq!(
        legacy,
        WorktreeAdmission::Conflict(
            "Graph node `api` of graph `graph` works in a standalone worktree that already \
             belongs to a worktree recorded without an owner"
                .into()
        )
    );
    assert_eq!(
        named_alike,
        WorktreeAdmission::Conflict(
            "Graph node `ui` of graph `graph` and node `docs` of graph `other` derive the same \
             worktree branch and directory"
                .into()
        )
    );
}

async fn admission(
    database: &Database,
    graph: &ExecutionGraph,
    node_id: &str,
) -> WorktreeAdmission {
    let node = graph
        .nodes
        .iter()
        .find(|node| node.id == node_id)
        .expect("node");
    let mut connection = database.pool().acquire().await.expect("connection");

    SqliteGraphRepository::worktree_admission(&mut connection, graph, node)
        .await
        .expect("admission")
}

fn reserve(node_id: &str, base_ref: &str) -> WorktreeAdmission {
    WorktreeAdmission::Reserve {
        base_ref: base_ref.into(),
        space: ag_worker::GraphEnvDemand::default(),
        owner: TaskWorktreeOwner {
            graph_id: "graph".into(),
            node_id: node_id.into(),
        },
        worktree: worktree(node_id),
    }
}

fn worktree(node_id: &str) -> TaskWorktreeId {
    TaskWorktreeId::for_node(&"session".into(), "graph", node_id)
}

fn graph(nodes: Vec<GraphNode>) -> ExecutionGraph {
    ExecutionGraph {
        id: "graph".into(),
        nodes,
        revision: NonZeroU64::MIN,
        session_id: "session".into(),
    }
}

/// A writer task conversation in the session worktree.
fn writer(id: &str) -> GraphNode {
    let mut node = reader(id);
    node.definition.read_only = false;
    node.execution.context = GraphContext::TaskConversation {
        task_id: format!("task-{id}"),
    };
    node.execution.post_processing = GraphPostProcessing::SessionWorkflow;
    node.execution.response_profile = ProtocolRequestProfile::SessionTurn;
    node.execution.workspace_access = GraphWorkspaceAccess::ExclusiveWrite;
    node.outputs[0].schema = ProtocolRequestProfile::SessionTurn;

    node
}

/// A writer in its own task worktree.
fn standalone(id: &str) -> GraphNode {
    let mut node = writer(id);
    node.env_id = EnvId::TaskWorktree(worktree(id));

    node
}

fn depends(mut node: GraphNode, on: &str) -> GraphNode {
    node.dependencies.push(GraphDependency {
        gate: GraphCompletionGate::ExecutionSucceeded,
        node_id: on.into(),
    });

    node
}

#[test]
fn only_work_in_a_task_worktree_or_of_an_unknown_node_uses_it() {
    // Arrange
    let env = EnvId::TaskWorktree(worktree("api"));
    let work = [
        crate::execution_graph::dispatch::ActiveWork::Session,
        crate::execution_graph::dispatch::ActiveWork::Node(
            env.clone(),
            GraphWorkspaceAccess::ExclusiveWrite,
        ),
        crate::execution_graph::dispatch::ActiveWork::Node(
            EnvId::TaskWorktree(worktree("ui")),
            GraphWorkspaceAccess::ExclusiveWrite,
        ),
        crate::execution_graph::dispatch::ActiveWork::Unknown,
    ];

    // Act
    let uses = work.map(|work| work.uses_task_worktree(&env));

    // Assert
    assert_eq!(uses, [false, true, false, true]);
}

#[tokio::test]
async fn a_restacking_worktree_admits_only_its_fixer() {
    // Arrange
    let database = task_database_fixture().await;
    let owner = standalone("api");
    let id = worktree("api");
    let mut fixer = depends(standalone("fix-api-1-1"), "api");
    fixer.id = ag_session::fixer_node_id(&id, 1, 1);
    fixer.parent_id = Some("api".into());
    fixer.env_id = EnvId::TaskWorktree(id.clone());
    let mut sibling = depends(standalone("review"), "api");
    sibling.parent_id = Some("api".into());
    sibling.env_id = EnvId::TaskWorktree(id.clone());
    let graph = graph(vec![owner, fixer.clone(), sibling]);
    let worktrees = database.task_worktrees();
    worktrees
        .reserve_task_worktree(
            &id,
            &TaskWorktreeOwner {
                graph_id: "graph".into(),
                node_id: "api".into(),
            },
            "main",
        )
        .await
        .expect("reservation");
    worktrees
        .fix_task_worktree_base(&id, "old-base")
        .await
        .expect("base");
    worktrees
        .mark_task_worktree_ready(&id)
        .await
        .expect("ready");
    let before = [
        admission(&database, &graph, "api").await,
        admission(&database, &graph, "review").await,
    ];

    // Act
    let restack = ag_store_restack("head", "main", "old-base");
    let begun = worktrees
        .begin_task_worktree_restack(&id, &restack, "wt/below", "new-base")
        .await
        .expect("restack");
    let during = [
        admission(&database, &graph, "api").await,
        admission(&database, &graph, &fixer.id).await,
        admission(&database, &graph, "review").await,
    ];
    worktrees
        .finish_task_worktree_restack(&id)
        .await
        .expect("finished");
    let after = admission(&database, &graph, "review").await;

    // Assert
    assert_eq!(before, [WorktreeAdmission::Ready, WorktreeAdmission::Ready]);
    assert!(begun);
    assert_eq!(
        during,
        [
            WorktreeAdmission::Restacking,
            WorktreeAdmission::Ready,
            WorktreeAdmission::Restacking
        ]
    );
    assert_eq!(after, WorktreeAdmission::Ready);
    assert!(!WorktreeAdmission::Restacking.lets_claim_proceed());
    assert_eq!(
        WorktreeAdmission::Restacking.blocked_reason(),
        Some(GraphBlockedReason::EnvironmentBusy)
    );
}

/// The restack of a worktree whose branch held `from_commit` on `base_ref`
/// at `base_commit`.
fn ag_store_restack(
    from_commit: &str,
    base_ref: &str,
    base_commit: &str,
) -> crate::task_worktree::TaskWorktreeRestack {
    crate::task_worktree::TaskWorktreeRestack {
        from_base_commit: base_commit.into(),
        from_base_ref: base_ref.into(),
        from_commit: from_commit.into(),
    }
}
