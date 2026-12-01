//! SQLite graph dispatch: atomic node admission, input pinning, Env
//! exclusion, and execution settlement.

use std::num::NonZeroU64;
use std::path::Path;
use std::sync::Arc;

use ag_contracts::OneShotError;
use ag_protocol::parse_protocol_response_strict;
use ag_session::{
    DurableMessageVisibility, EnvId, ExecutionGraph, GraphCompletionGate, GraphContext,
    GraphDependency, GraphExecutionRef, GraphNode, GraphResultRef, GraphResultState,
    GraphWorkspaceAccess, SubmitTaskRequest,
};
use ag_worker::{
    GraphAdmission, GraphAdmissionGate, GraphDispatch, GraphDispatchRepository, GraphEnvLocation,
    GraphExecutionRecord, GraphInputValue,
};
use async_trait::async_trait;
use sqlx::SqliteConnection;

use super::{GraphEvidence, SqliteGraphRepository, StoredGraphResult};
use crate::DbError;
use crate::connection::begin_write;
use crate::task::SqliteTaskRepository;

/// One queued or running piece of a session's work, by where it runs.
#[derive(Debug, Eq, PartialEq)]
pub(crate) enum ActiveWork {
    /// Session work that is not a graph node, which runs in the session
    /// worktree.
    Session,
    /// A graph node execution in this Env with this access.
    Node(EnvId, GraphWorkspaceAccess),
    /// A graph node execution whose node no current graph revision
    /// declares, which conflicts with everything.
    Unknown,
}

impl ActiveWork {
    /// Whether this work may use `env`, a task worktree, which only graph
    /// nodes work in.
    pub(crate) fn uses_task_worktree(&self, env: &EnvId) -> bool {
        match self {
            Self::Session => false,
            Self::Node(holder, _) => holder == env,
            Self::Unknown => true,
        }
    }
}

#[async_trait]
impl GraphDispatchRepository for SqliteGraphRepository {
    async fn graph(&self, id: &str, revision: NonZeroU64) -> Result<ExecutionGraph, OneShotError> {
        let mut connection = self.pool.acquire().await.map_err(Self::dispatch_error)?;

        Self::current(&mut connection, id, revision)
            .await
            .map_err(Self::dispatch_error)
    }

    async fn claim(
        &self,
        graph_id: &str,
        revision: NonZeroU64,
        node_id: &str,
        execution_id: &str,
        location: &GraphEnvLocation,
    ) -> Result<GraphAdmission, OneShotError> {
        let GraphEnvLocation::Folder(folder) = location;

        self.claim_node(
            graph_id,
            revision,
            node_id,
            (execution_id, folder.as_path()),
            false,
            None,
        )
        .await
        .map_err(Self::dispatch_error)
    }

    /// Asks `gate` inside the claim transaction, after every check that
    /// could leave the node unclaimed, so a node that cannot run never takes
    /// the resource.
    async fn claim_gated(
        &self,
        graph_id: &str,
        revision: NonZeroU64,
        node_id: &str,
        execution_id: &str,
        location: &GraphEnvLocation,
        gate: Arc<dyn GraphAdmissionGate>,
    ) -> Result<GraphAdmission, OneShotError> {
        let GraphEnvLocation::Folder(folder) = location;

        self.claim_node(
            graph_id,
            revision,
            node_id,
            (execution_id, folder.as_path()),
            false,
            Some(gate.as_ref()),
        )
        .await
        .map_err(Self::dispatch_error)
    }

    async fn finish(&self, dispatch: &GraphDispatch, body: &str) -> Result<(), OneShotError> {
        self.finish_node(dispatch, body)
            .await
            .map_err(Self::dispatch_error)
    }

    async fn fail(&self, record: &GraphExecutionRecord, error: &str) -> Result<(), OneShotError> {
        self.fail_node(record, error)
            .await
            .map_err(Self::dispatch_error)
    }
}

impl SqliteGraphRepository {
    fn dispatch_error(error: impl std::fmt::Display) -> OneShotError {
        OneShotError::new(format!("Graph dispatch failed: {error}"))
    }

    pub(super) async fn claim_node(
        &self,
        graph_id: &str,
        revision: NonZeroU64,
        node_id: &str,
        delivery: (&str, &Path),
        cancel_before_dispatch: bool,
        gate: Option<&dyn GraphAdmissionGate>,
    ) -> Result<GraphAdmission, DbError> {
        let (execution_id, folder) = delivery;
        if execution_id.trim().is_empty() || folder.as_os_str().is_empty() {
            return Err(Self::invalid(
                "Dispatch requires an execution identity and Env folder",
            ));
        }
        let mut transaction = begin_write(&self.pool, "claim graph node").await?;
        let graph = Self::current(&mut transaction, graph_id, revision).await?;
        let node = graph
            .nodes
            .iter()
            .find(|node| node.id == node_id)
            .ok_or_else(|| Self::invalid("Dispatch node does not exist"))?;
        // A withdrawal holds the same writer lock, so it either precedes this
        // claim and blocks it or finds the execution this claim creates.
        if Self::cancelled(&mut transaction, graph_id).await?
            || Self::is_withdrawn(&mut transaction, graph_id, node_id).await?
        {
            return Ok(GraphAdmission::Blocked);
        }
        let previous = Self::node_execution(&mut transaction, &graph, node_id).await?;
        let continuation: Option<String> = sqlx::query_scalar(
            "SELECT id FROM execution_graph_continuation WHERE execution_graph_id = ? AND node_id \
             = ? AND execution_graph_execution_id IS NULL",
        )
        .bind(graph_id)
        .bind(node_id)
        .fetch_optional(&mut *transaction)
        .await?;
        let inputs = if let Some(record) = &previous {
            if continuation.is_none() {
                return Ok(GraphAdmission::Existing(record.clone()));
            }

            Self::pinned_inputs(&mut transaction, record).await?
        } else {
            let Some(inputs) = Self::ready_inputs(&mut transaction, &graph, node).await? else {
                return Ok(GraphAdmission::Blocked);
            };

            inputs
        };
        if !cancel_before_dispatch && Self::env_busy(&mut transaction, &graph, node).await? {
            return Ok(GraphAdmission::Blocked);
        }
        let worktree = Self::worktree_admission(&mut transaction, &graph, node).await?;
        if !worktree.lets_claim_proceed()
            || gate.is_some_and(|gate| !gate.admit(&worktree.claim_demand()))
        {
            return Ok(GraphAdmission::Blocked);
        }
        let now = self.timestamp_source.now_timestamp_seconds();
        Self::record_reservation(&mut transaction, &worktree, now).await?;
        let execution_id = continuation.as_deref().unwrap_or(execution_id);
        if let Some(continuation) = &continuation {
            sqlx::query("UPDATE execution_graph_continuation SET is_admitting = 1 WHERE id = ?")
                .bind(continuation)
                .execute(&mut *transaction)
                .await?;
        }
        let execution = Self::create_node_execution(
            &mut transaction,
            &graph,
            node,
            execution_id,
            folder,
            previous.is_some(),
            now,
        )
        .await?;
        let record = GraphExecutionRecord {
            execution,
            graph_id: graph.id.clone(),
            graph_revision: graph.revision,
            inputs: inputs.iter().map(|input| input.reference.clone()).collect(),
            node_id: node.id.clone(),
        };
        Self::link(&mut transaction, &record, now).await?;
        Self::mark_dispatch_claim(&mut transaction, &record.execution).await?;
        if let Some(continuation) = &continuation {
            let (id, _) = Self::execution(&mut transaction, &record.execution)
                .await?
                .ok_or_else(|| Self::invalid("Continuation execution is missing"))?;
            sqlx::query(
                "UPDATE execution_graph_continuation SET execution_graph_execution_id = ?, \
                 is_admitting = 0 WHERE id = ?",
            )
            .bind(id)
            .bind(continuation)
            .execute(&mut *transaction)
            .await?;
        }
        transaction.commit().await?;

        Ok(GraphAdmission::Claimed(Box::new(GraphDispatch {
            inputs,
            node: node.clone(),
            record,
        })))
    }

    async fn create_node_execution(
        connection: &mut SqliteConnection,
        graph: &ExecutionGraph,
        node: &GraphNode,
        execution_id: &str,
        folder: &Path,
        continuation: bool,
        now: i64,
    ) -> Result<GraphExecutionRef, DbError> {
        let execution = match &node.execution.context {
            GraphContext::Fresh => {
                let purpose = format!("graph:{}", node.id);
                let inserted = sqlx::query(
                    "INSERT INTO agent_run (id, parent_id, session_id, project_id, folder, \
                     purpose, status, queued_at) SELECT ?, ?, ?, (SELECT project_id FROM session \
                     WHERE id = ?), ?, ?, 'queued', ? WHERE NOT EXISTS (SELECT 1 FROM \
                     agent_run_closed_session WHERE session_id = ?)",
                )
                .bind(execution_id)
                .bind(&graph.id)
                .bind(graph.session_id.as_str())
                .bind(graph.session_id.as_str())
                .bind(folder.to_string_lossy().as_ref())
                .bind(purpose)
                .bind(now)
                .bind(graph.session_id.as_str())
                .execute(&mut *connection)
                .await?;
                if inserted.rows_affected() != 1 {
                    return Err(Self::invalid("Session utility admission is closed"));
                }
                GraphExecutionRef::UtilityRun {
                    run_id: execution_id.into(),
                }
            }
            GraphContext::TaskConversation { task_id } => {
                let exists: bool =
                    sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM task WHERE id = ?)")
                        .bind(task_id)
                        .fetch_one(&mut *connection)
                        .await?;
                if exists && !continuation {
                    return Err(Self::invalid("Graph task identity is already in use"));
                }
                let request = SubmitTaskRequest {
                    attempt_id: execution_id.into(),
                    message: serde_json::json!(node.request).to_string(),
                    objective: node.objective.clone(),
                    task_id: task_id.clone(),
                    visibility: DurableMessageVisibility::Hidden,
                };
                SqliteTaskRepository::claim_attempt_in_transaction(
                    connection,
                    graph.session_id.as_str(),
                    &request,
                    "graph_node",
                    None,
                    now,
                )
                .await?;
                GraphExecutionRef::TaskAttempt {
                    attempt_id: execution_id.into(),
                    operation_id: request.operation_id(),
                    task_id: task_id.clone(),
                }
            }
        };

        Ok(execution)
    }

    async fn mark_dispatch_claim(
        connection: &mut SqliteConnection,
        execution: &GraphExecutionRef,
    ) -> Result<(), DbError> {
        let reference = serde_json::json!(execution).to_string();
        sqlx::query(
            "UPDATE execution_graph_execution SET is_dispatch_claimed = 1 WHERE reference = ?",
        )
        .bind(reference)
        .execute(connection)
        .await?;

        Ok(())
    }

    pub(super) async fn node_execution(
        connection: &mut SqliteConnection,
        graph: &ExecutionGraph,
        node_id: &str,
    ) -> Result<Option<GraphExecutionRecord>, DbError> {
        // A node's executions may span revisions that only expansions
        // followed; none of them changed the node.
        let reference: Option<String> = sqlx::query_scalar(
            "SELECT reference FROM execution_graph_execution WHERE execution_graph_id = ? AND \
             node_id = ? ORDER BY id DESC LIMIT 1",
        )
        .bind(&graph.id)
        .bind(node_id)
        .fetch_optional(&mut *connection)
        .await?;
        let Some(reference) = reference else {
            return Ok(None);
        };
        let reference =
            serde_json::from_str(&reference).map_err(|error| Self::invalid(error.to_string()))?;

        Ok(Self::execution(connection, &reference)
            .await?
            .map(|(_, record)| record))
    }

    /// Loads the bodies of the inputs `record` pinned, for a continuation
    /// that reuses them.
    async fn pinned_inputs(
        connection: &mut SqliteConnection,
        record: &GraphExecutionRecord,
    ) -> Result<Vec<GraphInputValue>, DbError> {
        let mut inputs = Vec::new();
        for reference in &record.inputs {
            let result = Self::result(connection, &reference.result.id)
                .await?
                .ok_or_else(|| Self::invalid("Pinned input is missing"))?;
            inputs.push(GraphInputValue {
                body: result.body,
                reference: reference.clone(),
            });
        }

        Ok(inputs)
    }

    pub(super) async fn ready_inputs(
        connection: &mut SqliteConnection,
        graph: &ExecutionGraph,
        node: &GraphNode,
    ) -> Result<Option<Vec<GraphInputValue>>, DbError> {
        for dependency in &node.dependencies {
            if !Self::dependency_satisfied(connection, graph, dependency).await? {
                return Ok(None);
            }
        }
        let mut inputs = Vec::new();
        for input in &node.inputs {
            let accepted = node.dependencies.iter().any(|dependency| {
                dependency.node_id == input.producer_node_id && matches!(
                    &dependency.gate, GraphCompletionGate::ResultAccepted { output_name } if output_name == &input.output_name
                )
            });
            let Some(result) = Self::eligible_result(
                connection,
                graph,
                &input.producer_node_id,
                &input.output_name,
                accepted,
            )
            .await?
            else {
                return Ok(None);
            };
            let reference = graph
                .bind_input(&node.id, &input.name, &result.result)
                .map_err(|error| Self::invalid(error.to_string()))?;
            inputs.push(GraphInputValue {
                body: result.body,
                reference,
            });
        }

        Ok(Some(inputs))
    }

    pub(super) async fn dependency_satisfied(
        connection: &mut SqliteConnection,
        graph: &ExecutionGraph,
        dependency: &GraphDependency,
    ) -> Result<bool, DbError> {
        let Some(record) = Self::node_execution(connection, graph, &dependency.node_id).await?
        else {
            return Ok(false);
        };
        match &dependency.gate {
            GraphCompletionGate::ExecutionSucceeded => {
                Self::settled_response(connection, graph, &record).await
            }
            GraphCompletionGate::ResultValidated { output_name }
            | GraphCompletionGate::ResultAccepted { output_name } => {
                let accepted =
                    matches!(dependency.gate, GraphCompletionGate::ResultAccepted { .. });

                Ok(Self::eligible_result(
                    connection,
                    graph,
                    &dependency.node_id,
                    output_name,
                    accepted,
                )
                .await?
                .is_some())
            }
        }
    }

    pub(super) async fn settled_response(
        connection: &mut SqliteConnection,
        graph: &ExecutionGraph,
        record: &GraphExecutionRecord,
    ) -> Result<bool, DbError> {
        if !Self::authority(connection, &record.execution, graph.session_id.as_str()).await? {
            return Ok(false);
        }
        let (id, _) = Self::execution(connection, &record.execution)
            .await?
            .ok_or_else(|| Self::invalid("Missing execution"))?;
        let body: Option<String> = sqlx::query_scalar(
            "SELECT body FROM execution_graph_response WHERE execution_graph_execution_id = ?",
        )
        .bind(id)
        .fetch_optional(connection)
        .await?;
        let Some(body) = body else { return Ok(false) };
        let node = graph
            .nodes
            .iter()
            .find(|node| node.id == record.node_id)
            .ok_or_else(|| Self::invalid("Missing node"))?;
        let response = parse_protocol_response_strict(&body, node.execution.response_profile)
            .map_err(|error| Self::invalid(error.to_string()))?;

        Ok(response.questions.is_empty())
    }

    pub(super) async fn eligible_result(
        connection: &mut SqliteConnection,
        graph: &ExecutionGraph,
        node_id: &str,
        output: &str,
        accepted: bool,
    ) -> Result<Option<StoredGraphResult>, DbError> {
        let rows = sqlx::query_as::<_, (String, String, String)>(
            "SELECT r.id, r.reference, r.body FROM execution_graph_result r JOIN \
             execution_graph_execution e ON e.id = r.execution_graph_execution_id WHERE \
             e.execution_graph_id = ? AND e.node_id = ? AND r.output_name = ? ORDER BY r.version \
             DESC",
        )
        .bind(&graph.id)
        .bind(node_id)
        .bind(output)
        .fetch_all(&mut *connection)
        .await?;
        for (id, reference, body) in rows {
            let result = Self::decode_result(connection, &id, &reference, body).await?;
            if (result.result.state == GraphResultState::Accepted
                || (!accepted && result.result.state == GraphResultState::Validated))
                && Self::authority(
                    connection,
                    &result.result.reference.execution,
                    graph.session_id.as_str(),
                )
                .await?
            {
                return Ok(Some(result));
            }
        }

        Ok(None)
    }

    /// Durable graph claims exclude conflicting active work in the node's Env
    /// across graphs; work in another Env never conflicts. Other host work
    /// must also use the shared `GraphResources` Env lease. Session work that
    /// is not a graph node, such as chat turns, sync, merges, publication,
    /// and session utilities, runs in the session worktree; a graph node's
    /// execution runs in its node's Env. Graph node activity markers stand
    /// for executions counted here already.
    pub(super) async fn env_busy(
        connection: &mut SqliteConnection,
        graph: &ExecutionGraph,
        node: &GraphNode,
    ) -> Result<bool, DbError> {
        let session_env = EnvId::SessionWorktree(graph.session_id.clone());
        let active = Self::active_work(connection, graph.session_id.as_str()).await?;

        Ok(active.iter().any(|work| match work {
            ActiveWork::Session => Self::env_conflict(node, &session_env, None),
            ActiveWork::Node(env, access) => Self::env_conflict(node, env, Some(*access)),
            ActiveWork::Unknown => true,
        }))
    }

    /// Lists the queued and running work of `session_id`: session work that
    /// is not a graph node, and graph node executions with their node's Env
    /// and access. Graph node activity markers stand for executions listed
    /// already. An orchestrator turn reads the session worktree as a shared
    /// reader; every other kind of session work holds it.
    pub(crate) async fn active_work(
        connection: &mut SqliteConnection,
        session_id: &str,
    ) -> Result<Vec<ActiveWork>, DbError> {
        let references: Vec<(Option<String>, Option<String>)> = sqlx::query_as(
            "SELECT e.reference, o.kind FROM session_operation o LEFT JOIN task_attempt a ON \
             a.session_operation_id = o.id LEFT JOIN execution_graph_execution e ON \
             e.task_attempt_id = a.id WHERE o.session_id = ? AND o.kind != ? AND o.status IN \
             ('queued', 'running') UNION ALL SELECT e.reference, NULL FROM agent_run r LEFT JOIN \
             execution_graph_execution e ON e.agent_run_id = r.id WHERE r.session_id = ? AND \
             r.status IN ('queued', 'running')",
        )
        .bind(session_id)
        .bind(super::GRAPH_NODE_ACTIVITY_OPERATION_KIND)
        .bind(session_id)
        .fetch_all(&mut *connection)
        .await?;
        let mut active = Vec::with_capacity(references.len());
        for (reference, kind) in references {
            let Some(reference) = reference else {
                active.push(
                    if kind.as_deref() == Some(super::ORCHESTRATOR_TURN_OPERATION_KIND) {
                        ActiveWork::Node(
                            EnvId::SessionWorktree(session_id.into()),
                            GraphWorkspaceAccess::SharedRead,
                        )
                    } else {
                        ActiveWork::Session
                    },
                );

                continue;
            };
            let execution = serde_json::from_str(&reference)
                .map_err(|error| Self::invalid(error.to_string()))?;
            let (_, record) = Self::execution(connection, &execution)
                .await?
                .ok_or_else(|| Self::invalid("Missing active execution"))?;
            let other = Self::current(connection, &record.graph_id, record.graph_revision).await?;
            // Expansions keep every node, so the active one is always found;
            // an unknown holder fails closed.
            active.push(
                other
                    .nodes
                    .iter()
                    .find(|candidate| candidate.id == record.node_id)
                    .map_or(ActiveWork::Unknown, |holder| {
                        ActiveWork::Node(holder.env_id.clone(), holder.execution.workspace_access)
                    }),
            );
        }

        Ok(active)
    }

    /// Whether `node` conflicts with active work in `env`: a graph node with
    /// `holder` access, or other session work when `holder` is `None`.
    ///
    /// Work in another Env never conflicts. In the same Env, a writer
    /// excludes everything; other session work holds its Env exclusively
    /// except against background readers, which only graph writers exclude.
    pub(super) fn env_conflict(
        node: &GraphNode,
        env: &EnvId,
        holder: Option<GraphWorkspaceAccess>,
    ) -> bool {
        if node.env_id != *env {
            return false;
        }

        match (node.execution.workspace_access, holder) {
            (GraphWorkspaceAccess::ExclusiveWrite, _)
            | (GraphWorkspaceAccess::SharedRead, None)
            | (_, Some(GraphWorkspaceAccess::ExclusiveWrite)) => true,
            (GraphWorkspaceAccess::BackgroundRead, None)
            | (
                GraphWorkspaceAccess::SharedRead | GraphWorkspaceAccess::BackgroundRead,
                Some(GraphWorkspaceAccess::SharedRead | GraphWorkspaceAccess::BackgroundRead),
            ) => false,
        }
    }

    async fn finish_node(&self, dispatch: &GraphDispatch, body: &str) -> Result<(), DbError> {
        let mut transaction = begin_write(&self.pool, "finish graph node").await?;
        let record = &dispatch.record;
        let graph =
            Self::current(&mut transaction, &record.graph_id, record.graph_revision).await?;
        let (id, existing) = Self::execution(&mut transaction, &record.execution)
            .await?
            .ok_or_else(|| Self::invalid("Missing admitted execution"))?;
        if existing != *record || !graph.nodes.iter().any(|node| node == &dispatch.node) {
            return Err(Self::invalid("Settlement differs from admitted execution"));
        }
        Self::ensure_live_execution(&mut transaction, &graph, record).await?;
        if !Self::authority(
            &mut transaction,
            &record.execution,
            graph.session_id.as_str(),
        )
        .await?
        {
            return Err(Self::invalid(
                "Graph response requires successful authoritative settlement",
            ));
        }
        let response =
            parse_protocol_response_strict(body, dispatch.node.execution.response_profile)
                .map_err(|error| Self::invalid(error.to_string()))?;
        let previous: Option<String> = sqlx::query_scalar(
            "SELECT body FROM execution_graph_response WHERE execution_graph_execution_id = ?",
        )
        .bind(id)
        .fetch_optional(&mut *transaction)
        .await?;
        if let Some(previous) = previous {
            if previous != body {
                return Err(Self::invalid("Execution response is immutable"));
            }
            return Ok(());
        }
        sqlx::query(
            "INSERT INTO execution_graph_response (execution_graph_execution_id, body) VALUES (?, \
             ?)",
        )
        .bind(id)
        .bind(body)
        .execute(&mut *transaction)
        .await?;
        let now = self.timestamp_source.now_timestamp_seconds();
        for output in &dispatch.node.outputs {
            let version: i64 = sqlx::query_scalar(
                "SELECT COALESCE(MAX(version), 0) FROM execution_graph_result WHERE \
                 execution_graph_id = ? AND node_id = ? AND output_name = ?",
            )
            .bind(&record.graph_id)
            .bind(&record.node_id)
            .bind(&output.name)
            .fetch_one(&mut *transaction)
            .await?;
            let reference = GraphResultRef {
                execution: record.execution.clone(),
                graph_id: record.graph_id.clone(),
                graph_revision: record.graph_revision,
                id: format!("graph-response:{id}:{}", output.name),
                node_id: record.node_id.clone(),
                output_name: output.name.clone(),
                schema: output.schema,
                version: version
                    .checked_add(1)
                    .and_then(|version| u64::try_from(version).ok())
                    .and_then(NonZeroU64::new)
                    .ok_or_else(|| Self::invalid("Invalid result version"))?,
            };
            Self::produce(&mut transaction, &reference, body, now).await?;
            if response.questions.is_empty() {
                let evidence = GraphEvidence {
                    actor: "static-graph-executor".into(),
                    reason: "Schema-valid question-free settled response".into(),
                };
                sqlx::query(
                    "INSERT INTO execution_graph_evidence (execution_graph_result_id, kind, \
                     actor, reason, recorded_at) VALUES (?, 'validation', ?, ?, ?)",
                )
                .bind(&reference.id)
                .bind(evidence.actor)
                .bind(evidence.reason)
                .bind(now)
                .execute(&mut *transaction)
                .await?;
            }
        }
        transaction.commit().await?;

        Ok(())
    }

    async fn fail_node(&self, record: &GraphExecutionRecord, error: &str) -> Result<(), DbError> {
        let mut transaction = begin_write(&self.pool, "fail graph node").await?;
        let (_, existing) = Self::execution(&mut transaction, &record.execution)
            .await?
            .ok_or_else(|| Self::invalid("Missing admitted execution"))?;
        if existing != *record {
            return Err(Self::invalid("Failure differs from admitted execution"));
        }
        let now = self.timestamp_source.now_timestamp_seconds();
        match &record.execution {
            GraphExecutionRef::UtilityRun { run_id } => {
                sqlx::query(
                    "UPDATE agent_run SET status = 'failed', finished_at = ?, last_error = ? \
                     WHERE id = ? AND status IN ('queued', 'running')",
                )
                .bind(now)
                .bind(error)
                .bind(run_id)
                .execute(&mut *transaction)
                .await?;
            }
            GraphExecutionRef::TaskAttempt { operation_id, .. } => {
                sqlx::query(
                    "UPDATE session_operation SET status = 'failed', finished_at = ?, last_error \
                     = ? WHERE id = ? AND status IN ('queued', 'running')",
                )
                .bind(now)
                .bind(error)
                .bind(operation_id)
                .execute(&mut *transaction)
                .await?;
            }
        }
        transaction.commit().await?;

        Ok(())
    }
}

#[cfg(test)]
#[path = "dispatch_invariant_test.rs"]
mod tests;
