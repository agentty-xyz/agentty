//! Task worktree admission shared by graph claims and progress: who may
//! start in a worktree, who reserves it, and the per-session limit.

use ag_session::{
    EnvId, ExecutionGraph, GraphBlockedReason, GraphExecutionRef, GraphNode, TASK_WORKTREE_LIMIT,
    TaskWorktreeBase, TaskWorktreeId, is_fixer_node, session_branch,
};
use ag_worker::{GraphClaimDemand, GraphEnvDemand};
use sqlx::SqliteConnection;

use super::SqliteGraphRepository;
use crate::DbError;
use crate::task_worktree::{
    SqliteTaskWorktreeRepository, TaskWorktreeOwner, TaskWorktreeReservation,
    TaskWorktreeRetirement, TaskWorktreeRow, TaskWorktreeState,
};

/// Whether a node's Env lets a claim start it now.
#[derive(Debug, Eq, PartialEq)]
pub(super) enum WorktreeAdmission {
    /// The node may start: it works in the session worktree, its task
    /// worktree is ready, or it owns the worktree it is still creating and
    /// is retried.
    Ready,
    /// The node owns a task worktree without a record; its claim reserves
    /// it, to be created from `base_ref`.
    Reserve {
        /// Branch the worktree starts from.
        base_ref: String,
        /// What the project's other worktrees take, which a new one may
        /// grow to.
        space: GraphEnvDemand,
        /// The claiming node, the worktree's only creator.
        owner: TaskWorktreeOwner,
        /// Worktree to reserve.
        worktree: TaskWorktreeId,
    },
    /// A child waits for its parent to create their worktree.
    AwaitingOwner,
    /// The worktree is being removed.
    Removing,
    /// The host moves the worktree's branch onto a new base, which only its
    /// fixer node may work in until the restack ends.
    Restacking,
    /// The session keeps `used` task worktrees, its limit.
    Limit {
        /// Task worktrees the session keeps, in any state.
        used: usize,
    },
    /// The worktree's record belongs to another node, or another worktree
    /// of the session derives the same names; the message names both. The
    /// node stays unclaimed, and its progress shows the message, until the
    /// record goes.
    Conflict(String),
}

impl WorktreeAdmission {
    /// What the claim would take besides its execution: a new worktree when
    /// it reserves one.
    pub(super) fn claim_demand(&self) -> GraphClaimDemand {
        GraphClaimDemand {
            new_env: match self {
                Self::Reserve { space, .. } => Some(*space),
                _ => None,
            },
        }
    }

    /// Whether a claim may go on; otherwise the node stays unclaimed and
    /// its progress says why.
    pub(super) fn lets_claim_proceed(&self) -> bool {
        matches!(self, Self::Ready | Self::Reserve { .. })
    }

    /// Why a node that a claim leaves unclaimed waits, or `None` when the
    /// claim may go on.
    pub(super) fn blocked_reason(self) -> Option<GraphBlockedReason> {
        match self {
            Self::Ready | Self::Reserve { .. } => None,
            Self::AwaitingOwner => Some(GraphBlockedReason::AwaitingParentWorktree),
            Self::Removing | Self::Restacking => Some(GraphBlockedReason::EnvironmentBusy),
            Self::Limit { used } => Some(GraphBlockedReason::WorktreeLimit {
                limit: TASK_WORKTREE_LIMIT,
                used,
            }),
            Self::Conflict(message) => Some(GraphBlockedReason::WorktreeConflict(message)),
        }
    }
}

impl SqliteGraphRepository {
    /// Records the worktree `admission` reserves, if any, inside the claim's
    /// transaction, so a refused or failed claim writes nothing.
    pub(super) async fn record_reservation(
        connection: &mut SqliteConnection,
        admission: &WorktreeAdmission,
        now: i64,
    ) -> Result<(), DbError> {
        if let WorktreeAdmission::Reserve {
            base_ref,
            owner,
            worktree,
            ..
        } = admission
        {
            SqliteTaskWorktreeRepository::insert_reserved(
                connection, worktree, owner, base_ref, now,
            )
            .await?;
        }

        Ok(())
    }

    /// Decides inside the caller's transaction whether `node` of `graph`
    /// may start in its Env. Only a worktree's top-level node reserves it,
    /// and children wait until it is ready, so a worktree has one creator.
    pub(super) async fn worktree_admission(
        connection: &mut SqliteConnection,
        graph: &ExecutionGraph,
        node: &GraphNode,
    ) -> Result<WorktreeAdmission, DbError> {
        let EnvId::TaskWorktree(worktree) = &node.env_id else {
            return Ok(WorktreeAdmission::Ready);
        };
        let Some(owner) = graph
            .nodes
            .iter()
            .find(|candidate| candidate.env_id == node.env_id && candidate.parent_id.is_none())
        else {
            return Ok(WorktreeAdmission::Conflict(format!(
                "Graph node `{}` works in a standalone worktree that no top-level node owns",
                node.id
            )));
        };
        let is_owner = owner.id == node.id;
        let owner = TaskWorktreeOwner {
            graph_id: graph.id.clone(),
            node_id: owner.id.clone(),
        };
        if let Some(row) = SqliteTaskWorktreeRepository::load_in(connection, worktree).await? {
            if row.owner.as_ref() != Some(&owner) {
                return Ok(WorktreeAdmission::Conflict(format!(
                    "Graph node `{}` of graph `{}` works in a standalone worktree that already \
                     belongs to {}",
                    owner.node_id,
                    owner.graph_id,
                    Self::describe_owner(row.owner.as_ref()),
                )));
            }

            return Ok(match row.state {
                TaskWorktreeState::Ready
                    if row.restack.is_some() && !is_fixer_node(worktree, node) =>
                {
                    WorktreeAdmission::Restacking
                }
                TaskWorktreeState::Ready => WorktreeAdmission::Ready,
                TaskWorktreeState::Creating if is_owner => WorktreeAdmission::Ready,
                TaskWorktreeState::Creating => WorktreeAdmission::AwaitingOwner,
                TaskWorktreeState::Removing => WorktreeAdmission::Removing,
            });
        }
        if !is_owner {
            return Ok(WorktreeAdmission::AwaitingOwner);
        }

        match SqliteTaskWorktreeRepository::check_reservation(connection, worktree).await? {
            TaskWorktreeReservation::Reserved => {}
            TaskWorktreeReservation::LimitReached => {
                let used =
                    SqliteTaskWorktreeRepository::list_in(connection, worktree.session_id.as_str())
                        .await?
                        .len();

                return Ok(WorktreeAdmission::Limit { used });
            }
            TaskWorktreeReservation::NameTaken(taken) => {
                return Ok(WorktreeAdmission::Conflict(format!(
                    "Graph node `{}` of graph `{}` and {} derive the same worktree branch and \
                     directory",
                    owner.node_id,
                    owner.graph_id,
                    Self::describe_owner(taken.owner.as_ref()),
                )));
            }
        }
        let base_ref = match graph.task_worktree_base(worktree) {
            Ok(TaskWorktreeBase::BaseBranch) => {
                sqlx::query_scalar::<_, String>("SELECT base_branch FROM session WHERE id = ?")
                    .bind(graph.session_id.as_str())
                    .fetch_one(&mut *connection)
                    .await?
            }
            Ok(TaskWorktreeBase::SessionBranch) => session_branch(graph.session_id.as_str()),
            Ok(TaskWorktreeBase::TaskWorktree(base)) => base.branch(),
            Err(error) => return Ok(WorktreeAdmission::Conflict(error.to_string())),
        };

        Ok(WorktreeAdmission::Reserve {
            base_ref,
            space: SqliteTaskWorktreeRepository::project_space(
                connection,
                graph.session_id.as_str(),
            )
            .await?,
            owner,
            worktree: worktree.clone(),
        })
    }

    /// Why the worktree of `row` may not retire as a parked owner's, read
    /// inside the caller's transaction from the session's current graph
    /// revisions, or `None` when it may: its owner moved past `execution`,
    /// or unstarted nodes still need it.
    pub(crate) async fn retirement_refusal(
        connection: &mut SqliteConnection,
        row: &TaskWorktreeRow,
        execution: Option<&GraphExecutionRef>,
    ) -> Result<Option<TaskWorktreeRetirement>, DbError> {
        let mut dependents = Vec::new();
        let mut parked = false;
        // A node whose own worktree is ready no longer starts from a base.
        let created = SqliteTaskWorktreeRepository::list_in(connection, row.id.session_id.as_str())
            .await?
            .into_iter()
            .filter(|kept| kept.state == TaskWorktreeState::Ready)
            .map(|kept| kept.id)
            .collect::<Vec<_>>();
        for graph in Self::session_graphs(connection, row.id.session_id.as_str()).await? {
            let progress = Self::progress_in(connection, &graph).await?;
            parked |= row.owner.as_ref().is_some_and(|owner| {
                owner.graph_id == graph.id
                    && progress.nodes.iter().any(|node| {
                        node.node_id == owner.node_id && node.executions.last() == execution
                    })
            });
            dependents.extend(graph.worktree_dependents(&progress, &row.id, &created));
        }

        Ok(if !parked {
            Some(TaskWorktreeRetirement::Changed)
        } else if dependents.is_empty() {
            None
        } else {
            Some(TaskWorktreeRetirement::Needed(dependents))
        })
    }

    /// Names the node that owns a recorded worktree, for a conflict message.
    fn describe_owner(owner: Option<&TaskWorktreeOwner>) -> String {
        owner.map_or_else(
            || "a worktree recorded without an owner".to_string(),
            |owner| format!("node `{}` of graph `{}`", owner.node_id, owner.graph_id),
        )
    }
}

#[cfg(test)]
#[path = "worktree_test.rs"]
mod tests;
