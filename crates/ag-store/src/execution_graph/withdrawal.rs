//! Node withdrawal: a tombstone for nodes that never started, recorded with
//! their unstarted dependents beside the immutable snapshots.

use std::collections::{BTreeMap, BTreeSet};

use ag_session::{
    ExecutionGraph, ExecutionGraphStatus, GraphNode, GraphNodeWithdrawal, GraphWithdrawalStep,
    WithdrawGraphNodeRequest,
};
use sqlx::SqliteConnection;

use super::{SqliteGraphRepository, WithdrawnGraphNodes};
use crate::DbError;
use crate::connection::begin_write;

impl SqliteGraphRepository {
    /// Withdraws the requested node, its children when it is a parent, and
    /// every node that depends on any of them in one writer transaction, the
    /// same lock a claim takes, so a node is either claimed or withdrawn,
    /// never both. Any of them having started refuses the whole withdrawal.
    ///
    /// Redelivering an action returns the nodes it took without recording
    /// anything; reusing its identity for another withdrawal is rejected.
    pub(super) async fn record_withdrawal(
        &self,
        request: &WithdrawGraphNodeRequest,
    ) -> Result<WithdrawnGraphNodes, DbError> {
        if request.action_id.trim().is_empty() || request.actor.trim().is_empty() {
            return Err(Self::invalid(
                "Node withdrawal requires an action identity and an actor",
            ));
        }
        let graph_id = &request.graph.graph_id;
        let mut transaction = begin_write(&self.pool, "withdraw graph node").await?;
        let recorded = sqlx::query!(
            "SELECT execution_graph_id, node_id, actor, requested_node_id FROM \
             execution_graph_node_withdrawal WHERE action_id = ? ORDER BY rowid",
            request.action_id
        )
        .fetch_all(&mut *transaction)
        .await?;
        if !recorded.is_empty() {
            if recorded.iter().any(|row| {
                row.execution_graph_id != *graph_id
                    || row.actor != request.actor
                    || row.requested_node_id != request.node_id
            }) {
                return Err(Self::invalid(
                    "Node withdrawal identity was used for a different withdrawal",
                ));
            }

            return Ok(WithdrawnGraphNodes {
                is_recorded: false,
                node_ids: recorded.into_iter().map(|row| row.node_id).collect(),
            });
        }
        let graph = Self::current(&mut transaction, graph_id, request.graph.revision).await?;
        if Self::cancelled(&mut transaction, graph_id).await? {
            return Err(Self::invalid("Canceled graphs cannot withdraw nodes"));
        }
        if Self::progress_in(&mut transaction, &graph).await?.status
            == ExecutionGraphStatus::Completed
        {
            return Err(Self::invalid("Completed graphs cannot withdraw nodes"));
        }
        if !graph.nodes.iter().any(|node| node.id == request.node_id) {
            return Err(Self::invalid(format!(
                "Graph has no node {}",
                request.node_id
            )));
        }
        let withdrawn = Self::withdrawals(&mut transaction, graph_id).await?;
        if withdrawn.contains_key(&request.node_id) {
            return Err(Self::invalid(format!(
                "Node {} is already withdrawn",
                request.node_id
            )));
        }
        let closure = graph.withdrawal_closure(&request.node_id);
        let mut taken = Vec::new();
        for step in &closure {
            // A dependent withdrawn earlier took its own dependents with it.
            if withdrawn.contains_key(&step.node_id) {
                continue;
            }
            // Only work that never ran can be withdrawn; a started node, a
            // child of the same deliverable, or a dependent linked to an
            // execution of its own, stays.
            if Self::node_execution(&mut transaction, &graph, &step.node_id)
                .await?
                .is_some()
            {
                return Err(Self::invalid(Self::started_refusal(
                    &request.node_id,
                    &step.node_id,
                    &closure,
                )));
            }
            taken.push(step.node_id.clone());
        }
        let now = self.timestamp_source.now_timestamp_seconds();
        for node_id in &taken {
            sqlx::query!(
                "INSERT INTO execution_graph_node_withdrawal (execution_graph_id, node_id, \
                 action_id, actor, requested_node_id, recorded_at) VALUES (?, ?, ?, ?, ?, ?)",
                graph_id,
                node_id,
                request.action_id,
                request.actor,
                request.node_id,
                now
            )
            .execute(&mut *transaction)
            .await?;
        }
        transaction.commit().await?;

        Ok(WithdrawnGraphNodes {
            is_recorded: true,
            node_ids: taken,
        })
    }

    /// The withdrawn nodes of `graph_id` with who withdrew each.
    pub(super) async fn withdrawals(
        connection: &mut SqliteConnection,
        graph_id: &str,
    ) -> Result<BTreeMap<String, GraphNodeWithdrawal>, DbError> {
        let rows = sqlx::query!(
            "SELECT node_id, actor, requested_node_id FROM execution_graph_node_withdrawal WHERE \
             execution_graph_id = ?",
            graph_id
        )
        .fetch_all(connection)
        .await?;

        Ok(rows
            .into_iter()
            .map(|row| {
                (
                    row.node_id,
                    GraphNodeWithdrawal {
                        actor: row.actor,
                        requested_node_id: row.requested_node_id,
                    },
                )
            })
            .collect())
    }

    /// Whether node `node_id` of `graph_id` was withdrawn.
    pub(super) async fn is_withdrawn(
        connection: &mut SqliteConnection,
        graph_id: &str,
        node_id: &str,
    ) -> Result<bool, DbError> {
        let row = sqlx::query!(
            "SELECT node_id FROM execution_graph_node_withdrawal WHERE execution_graph_id = ? AND \
             node_id = ?",
            graph_id,
            node_id
        )
        .fetch_optional(connection)
        .await?;

        Ok(row.is_some())
    }

    /// Refuses `nodes` an expansion appends when one depends on, or is a
    /// child of, a withdrawn node of `graph_id`: a withdrawn node never runs,
    /// so a node waiting for it never could, and its deliverable is gone.
    pub(super) async fn ensure_no_withdrawn_dependency(
        connection: &mut SqliteConnection,
        graph_id: &str,
        nodes: &[GraphNode],
    ) -> Result<(), DbError> {
        let withdrawn = Self::withdrawals(connection, graph_id)
            .await?
            .into_keys()
            .collect::<BTreeSet<_>>();

        ExecutionGraph::refuse_withdrawn_references(nodes, &withdrawn)
            .map_err(|error| Self::invalid(error.to_string()))
    }

    /// Why withdrawing `requested` is refused once `started`, a node of its
    /// `closure`, has started, naming the nodes that link the two.
    fn started_refusal(requested: &str, started: &str, closure: &[GraphWithdrawalStep]) -> String {
        let link = |node_id: &str| {
            closure
                .iter()
                .find(|step| step.node_id == node_id)
                .and_then(|step| step.link.as_ref())
        };
        match link(started) {
            Some(first) if first.via == requested && first.is_child => {
                format!("Cannot withdraw {requested}: its child {started} has started")
            }
            Some(first) if first.via != requested => {
                let mut path = started.to_string();
                let mut current = started;
                while let Some(step) = link(current) {
                    let relation = if step.is_child {
                        "is a child of"
                    } else {
                        "depends on"
                    };
                    let joiner = if current == started { " " } else { ", which " };
                    path = format!("{path}{joiner}{relation} {}", step.via);
                    current = &step.via;
                }

                format!("Cannot withdraw {requested}: node {started} has started; {path}")
            }
            _ => format!("Cannot withdraw {requested}: node {started} has started"),
        }
    }
}
