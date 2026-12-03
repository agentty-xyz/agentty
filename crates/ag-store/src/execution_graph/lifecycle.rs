//! Graph lifecycle control: cancellation of a graph or one of its nodes,
//! node continuation (retry, answer, reply), and node history.

use std::fmt::Write as _;

use ag_protocol::parse_protocol_response_strict;
use ag_session::{
    CancelGraphNodeRequest, ContinueGraphNodeRequest, ExecutionGraph, GraphContext,
    GraphControlRequest, GraphExecutionRef, GraphNode, GraphNodeContinuation,
};
use sqlx::SqliteConnection;

use super::{GraphExecutionRecord, GraphNodeHistory, SqliteGraphRepository};
use crate::DbError;
use crate::connection::{begin_read, begin_write};

type HistoryRow = (
    i64,
    Option<String>,
    Option<String>,
    Option<String>,
    Option<String>,
);

impl SqliteGraphRepository {
    pub(super) async fn cancelled(
        connection: &mut SqliteConnection,
        graph_id: &str,
    ) -> Result<bool, DbError> {
        Ok(sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM execution_graph_cancellation WHERE execution_graph_id = \
             ?)",
        )
        .bind(graph_id)
        .fetch_one(connection)
        .await?)
    }

    pub(super) async fn ensure_live_execution(
        connection: &mut SqliteConnection,
        graph: &ExecutionGraph,
        record: &GraphExecutionRecord,
    ) -> Result<(), DbError> {
        if Self::cancelled(connection, &graph.id).await?
            || (Self::is_dispatch_claimed(connection, &record.execution).await?
                && Self::node_execution(connection, graph, &record.node_id)
                    .await?
                    .as_ref()
                    != Some(record))
        {
            return Err(Self::invalid("Canceled graph or stale execution"));
        }
        let pending: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM execution_graph_continuation c JOIN \
             execution_graph_execution e ON e.id = c.source_execution_graph_execution_id WHERE \
             e.reference = ? AND c.execution_graph_execution_id IS NULL)",
        )
        .bind(serde_json::json!(record.execution).to_string())
        .fetch_one(connection)
        .await?;
        if pending {
            return Err(Self::invalid(
                "Execution was superseded by explicit continuation intent",
            ));
        }

        Ok(())
    }

    async fn is_dispatch_claimed(
        connection: &mut SqliteConnection,
        execution: &GraphExecutionRef,
    ) -> Result<bool, DbError> {
        Ok(sqlx::query_scalar(
            "SELECT is_dispatch_claimed FROM execution_graph_execution WHERE reference = ?",
        )
        .bind(serde_json::json!(execution).to_string())
        .fetch_one(connection)
        .await?)
    }

    pub(super) async fn cancel_graph(&self, request: &GraphControlRequest) -> Result<(), DbError> {
        let mut transaction = begin_write(&self.pool, "cancel graph").await?;
        let graph = Self::current(&mut transaction, &request.graph_id, request.revision).await?;
        let withdrawn = Self::withdrawals(&mut transaction, &graph.id).await?;
        let mut completed = true;
        for node in &graph.nodes {
            if withdrawn.contains_key(&node.id) {
                continue;
            }
            let Some(record) = Self::node_execution(&mut transaction, &graph, &node.id).await?
            else {
                completed = false;
                break;
            };
            if !Self::settled_response(&mut transaction, &graph, &record).await? {
                completed = false;
                break;
            }
        }
        if completed {
            return Ok(());
        }
        sqlx::query(
            "INSERT INTO execution_graph_cancellation (execution_graph_id, recorded_at) VALUES \
             (?, ?) ON CONFLICT DO NOTHING",
        )
        .bind(&request.graph_id)
        .bind(self.timestamp_source.now_timestamp_seconds())
        .execute(&mut *transaction)
        .await?;
        // Keep running operations owned by their workers until cleanup settles.
        sqlx::query(
            "UPDATE session_operation SET cancel_requested = 1 WHERE id IN (SELECT \
             a.session_operation_id FROM task_attempt a JOIN execution_graph_execution e ON \
             e.task_attempt_id = a.id WHERE e.execution_graph_id = ?) AND status IN ('queued', \
             'running')",
        )
        .bind(&request.graph_id)
        .execute(&mut *transaction)
        .await?;
        transaction.commit().await?;

        Ok(())
    }

    /// Flags the exact running or queued task execution of one node for
    /// cancellation, leaving the rest of the graph open, and returns the
    /// operation the flag stops. The worker that owns the execution settles it
    /// as canceled.
    pub(super) async fn cancel_graph_node(
        &self,
        request: &CancelGraphNodeRequest,
    ) -> Result<Option<String>, DbError> {
        let graph_id = &request.graph.graph_id;
        let mut transaction = begin_write(&self.pool, "cancel graph node").await?;
        let graph = Self::current(&mut transaction, graph_id, request.graph.revision).await?;
        if Self::cancelled(&mut transaction, graph_id).await? {
            return Err(Self::invalid("Canceled graphs cannot cancel nodes"));
        }
        let latest = Self::node_execution(&mut transaction, &graph, &request.node_id).await?;
        if latest.map(|record| record.execution).as_ref() != Some(&request.execution) {
            return Err(Self::invalid(
                "Node cancellation must name the node's latest execution",
            ));
        }
        let GraphExecutionRef::TaskAttempt { operation_id, .. } = &request.execution else {
            return Err(Self::invalid(
                "Only task-conversation nodes can be canceled one at a time; cancel the graph \
                 instead",
            ));
        };
        let operation = sqlx::query!(
            "SELECT status, cancel_requested FROM session_operation WHERE id = ?",
            operation_id
        )
        .fetch_one(&mut *transaction)
        .await?;
        // Startup recovery flags the operations it fails, so a flag alone
        // does not mean the execution still runs.
        if !matches!(operation.status.as_str(), "queued" | "running") {
            return Err(Self::invalid(format!(
                "Node {} is no longer running",
                request.node_id
            )));
        }
        if operation.cancel_requested != 0 {
            return Ok(None);
        }
        sqlx::query!(
            "UPDATE session_operation SET cancel_requested = 1 WHERE id = ?",
            operation_id
        )
        .execute(&mut *transaction)
        .await?;
        transaction.commit().await?;

        Ok(Some(operation_id.clone()))
    }

    pub(super) async fn continue_graph_node(
        &self,
        request: &ContinueGraphNodeRequest,
    ) -> Result<bool, DbError> {
        // Task contexts use the attempt UUID as their runtime identity.
        if uuid::Uuid::parse_str(&request.action_id).is_err() {
            return Err(Self::invalid("Continuation requires a new execution UUID"));
        }
        let mut transaction = begin_write(&self.pool, "continue graph node").await?;
        let graph = Self::current(&mut transaction, &request.graph_id, request.revision).await?;
        let encoded = serde_json::json!(request).to_string();
        let existing: Option<String> =
            sqlx::query_scalar("SELECT request FROM execution_graph_continuation WHERE id = ?")
                .bind(&request.action_id)
                .fetch_optional(&mut *transaction)
                .await?;
        if let Some(existing) = existing {
            if existing != encoded {
                return Err(Self::invalid(
                    "Continuation identity has conflicting inputs",
                ));
            }

            return Ok(false);
        }
        let reused: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM task_attempt WHERE id = ? UNION ALL SELECT 1 FROM \
             agent_run WHERE id = ?)",
        )
        .bind(&request.action_id)
        .bind(&request.action_id)
        .fetch_one(&mut *transaction)
        .await?;
        if reused {
            return Err(Self::invalid(
                "Continuation execution identity is already in use",
            ));
        }
        let (id, record) = Self::execution(&mut transaction, &request.execution)
            .await?
            .ok_or_else(|| Self::invalid("Continuation source is missing"))?;
        // The source may run under an earlier revision that only expansions
        // followed; the node it ran is unchanged.
        if record.graph_id != graph.id || record.node_id != request.node_id {
            return Err(Self::invalid("Continuation source differs from node"));
        }
        if !Self::is_dispatch_claimed(&mut transaction, &record.execution).await? {
            return Err(Self::invalid(
                "Continuation requires an admitted graph execution",
            ));
        }
        Self::ensure_live_execution(&mut transaction, &graph, &record).await?;
        let prompt =
            Self::continuation_prompt(&mut transaction, &graph, &record, id, &request.kind).await?;
        sqlx::query(
            "INSERT INTO execution_graph_continuation (id, execution_graph_id, revision, node_id, \
             source_execution_graph_execution_id, request, prompt) VALUES (?, ?, ?, ?, ?, ?, ?)",
        )
        .bind(&request.action_id)
        .bind(&graph.id)
        .bind(Self::integer(graph.revision)?)
        .bind(&request.node_id)
        .bind(id)
        .bind(encoded)
        .bind(prompt)
        .execute(&mut *transaction)
        .await?;
        transaction.commit().await?;

        Ok(true)
    }

    /// The prompt that commits the saved turn of a failed task execution
    /// `id` of `node` with `status`, or why that is not possible.
    async fn commit_retry_prompt(
        connection: &mut SqliteConnection,
        node: &GraphNode,
        (id, status): (i64, &str),
    ) -> Result<String, DbError> {
        if !matches!(
            node.execution.context,
            GraphContext::TaskConversation { .. }
        ) || status != "failed"
            || Self::saved_turn_id(connection, id).await?.is_none()
        {
            return Err(Self::invalid(
                "Committing again requires a failed task execution whose turn is saved",
            ));
        }

        Ok("Commit the work this node already did, without running its turn again.".to_string())
    }

    async fn continuation_prompt(
        connection: &mut SqliteConnection,
        graph: &ExecutionGraph,
        record: &GraphExecutionRecord,
        id: i64,
        kind: &GraphNodeContinuation,
    ) -> Result<String, DbError> {
        let (status, _) = Self::execution_state(connection, &record.execution).await?;
        let node = graph
            .nodes
            .iter()
            .find(|node| node.id == record.node_id)
            .ok_or_else(|| Self::invalid("Continuation node is missing"))?;
        let prompt = match kind {
            GraphNodeContinuation::Retry => {
                let body = Self::response_body(connection, id).await?;
                if !(matches!(status.as_str(), "failed" | "canceled")
                    || (matches!(status.as_str(), "done" | "completed") && body.is_none()))
                {
                    return Err(Self::invalid(
                        "Retry requires a failed or interrupted execution",
                    ));
                }

                "Explicitly retry this node's original request. Retain its exact bound inputs."
                    .to_string()
            }
            GraphNodeContinuation::RetryCommit => {
                Self::commit_retry_prompt(connection, node, (id, &status)).await?
            }
            GraphNodeContinuation::Answer { answers } => {
                if !matches!(
                    node.execution.context,
                    GraphContext::TaskConversation { .. }
                ) || !Self::authority(connection, &record.execution, graph.session_id.as_str())
                    .await?
                {
                    return Err(Self::invalid(
                        "Clarification requires a settled task conversation",
                    ));
                }
                let body = Self::response_body(connection, id)
                    .await?
                    .ok_or_else(|| Self::invalid("Clarification response is missing"))?;
                let response =
                    parse_protocol_response_strict(&body, node.execution.response_profile)
                        .map_err(|error| Self::invalid(error.to_string()))?;
                if answers.is_empty()
                    || answers.len() != response.questions.len()
                    || answers
                        .iter()
                        .zip(&response.questions)
                        .any(|(answer, question)| {
                            answer.question != question.text || answer.answer.trim().is_empty()
                        })
                {
                    return Err(Self::invalid(
                        "Reply must answer the exact complete ordered question set",
                    ));
                }

                format!(
                    "Explicit clarification answers (JSON data):\n{}",
                    serde_json::json!(answers)
                )
            }
            GraphNodeContinuation::Reply { message, .. }
            | GraphNodeContinuation::OrchestratorReply { message } => {
                if message.trim().is_empty()
                    || !matches!(
                        node.execution.context,
                        GraphContext::TaskConversation { .. }
                    )
                {
                    return Err(Self::invalid(
                        "Reply requires guidance for a task conversation",
                    ));
                }
                if !matches!(
                    status.as_str(),
                    "failed" | "canceled" | "done" | "completed"
                ) {
                    return Err(Self::invalid("Reply requires settled execution"));
                }
                if Self::node_output_final(connection, graph, &node.id).await? {
                    return Err(Self::invalid(
                        "Accepted or consumed output is final; continue its dependents instead",
                    ));
                }

                // The frame says who wrote the guidance, so a node never takes
                // the orchestrator's answer for the user's.
                let frame = if matches!(kind, GraphNodeContinuation::Reply { .. }) {
                    "Explicit user reply (JSON data)"
                } else {
                    "Answer from the session's orchestrator, not the user (JSON data)"
                };
                format!("{frame}:\n{}", serde_json::json!({ "message": message }))
            }
        };
        Ok(prompt)
    }

    /// Whether an output of this node was accepted or a dependent started.
    async fn node_output_final(
        connection: &mut SqliteConnection,
        graph: &ExecutionGraph,
        node_id: &str,
    ) -> Result<bool, DbError> {
        let accepted: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM execution_graph_result r JOIN execution_graph_evidence v \
             ON v.execution_graph_result_id = r.id AND v.kind = 'acceptance' WHERE \
             r.execution_graph_id = ? AND r.node_id = ?)",
        )
        .bind(&graph.id)
        .bind(node_id)
        .fetch_one(&mut *connection)
        .await?;
        if accepted {
            return Ok(true);
        }
        for dependent in graph.nodes.iter().filter(|candidate| {
            candidate
                .dependencies
                .iter()
                .any(|dependency| dependency.node_id == node_id)
        }) {
            if Self::node_execution(&mut *connection, graph, &dependent.id)
                .await?
                .is_some()
            {
                return Ok(true);
            }
        }

        Ok(false)
    }

    pub(super) async fn response_body(
        connection: &mut SqliteConnection,
        execution_id: i64,
    ) -> Result<Option<String>, DbError> {
        Ok(sqlx::query_scalar(
            "SELECT body FROM execution_graph_response WHERE execution_graph_execution_id = ?",
        )
        .bind(execution_id)
        .fetch_optional(connection)
        .await?)
    }

    /// The execution whose saved turn execution `id` stands on: itself when
    /// it saved one, or, for a commit retry, the execution it retries.
    /// `None` when its turn was never saved.
    pub(super) async fn saved_turn_id(
        connection: &mut SqliteConnection,
        id: i64,
    ) -> Result<Option<i64>, DbError> {
        let mut current = id;
        loop {
            let saved: bool = sqlx::query_scalar(
                "SELECT EXISTS(SELECT 1 FROM execution_graph_task_turn WHERE \
                 execution_graph_execution_id = ?)",
            )
            .bind(current)
            .fetch_one(&mut *connection)
            .await?;
            if saved {
                return Ok(Some(current));
            }
            let retried: Option<(i64, String)> = sqlx::query_as(
                "SELECT source_execution_graph_execution_id, request FROM \
                 execution_graph_continuation WHERE execution_graph_execution_id = ?",
            )
            .bind(current)
            .fetch_optional(&mut *connection)
            .await?;
            let Some((source, request)) = retried else {
                return Ok(None);
            };
            if !Self::retries_commit(&request)? {
                return Ok(None);
            }
            current = source;
        }
    }

    /// Whether a stored continuation `request` runs only a node's follow-up
    /// steps.
    fn retries_commit(request: &str) -> Result<bool, DbError> {
        let request: ContinueGraphNodeRequest =
            serde_json::from_str(request).map_err(|error| Self::invalid(error.to_string()))?;

        Ok(request.kind == GraphNodeContinuation::RetryCommit)
    }

    pub(super) async fn execution_state(
        connection: &mut SqliteConnection,
        execution: &GraphExecutionRef,
    ) -> Result<(String, Option<String>), DbError> {
        let (query, id) = match execution {
            GraphExecutionRef::TaskAttempt { operation_id, .. } => (
                "SELECT status, last_error FROM session_operation WHERE id = ?",
                operation_id,
            ),
            GraphExecutionRef::UtilityRun { run_id } => (
                "SELECT status, last_error FROM agent_run WHERE id = ?",
                run_id,
            ),
        };

        Ok(sqlx::query_as(query).bind(id).fetch_one(connection).await?)
    }

    pub(super) async fn node_history(
        &self,
        execution: &GraphExecutionRef,
    ) -> Result<Option<GraphNodeHistory>, DbError> {
        let mut transaction = begin_read(&self.pool, "load graph node history").await?;
        let Some((current_id, record)) = Self::execution(&mut transaction, execution).await? else {
            return Ok(None);
        };
        let rows: Vec<HistoryRow> = sqlx::query_as(
            "SELECT e.id, c.prompt, c.request, r.body, t.metadata FROM execution_graph_execution \
             e LEFT JOIN execution_graph_continuation c ON c.execution_graph_execution_id = e.id \
             LEFT JOIN execution_graph_response r ON r.execution_graph_execution_id = e.id LEFT \
             JOIN execution_graph_task_turn t ON t.execution_graph_execution_id = e.id WHERE \
             e.execution_graph_id = ? AND e.node_id = ? AND e.id <= ? ORDER BY e.id",
        )
        .bind(&record.graph_id)
        .bind(&record.node_id)
        .bind(current_id)
        .fetch_all(&mut *transaction)
        .await?;
        let mut history = String::new();
        let mut attachments = Vec::new();
        let mut continuation_prompt = None;
        let mut retries_commit = false;
        for (id, prompt, request, body, metadata) in rows {
            let mut commit_only = false;
            if let Some(request) = request {
                let request: ContinueGraphNodeRequest = serde_json::from_str(&request)
                    .map_err(|error| Self::invalid(error.to_string()))?;
                match request.kind {
                    GraphNodeContinuation::Reply {
                        attachments: reply_attachments,
                        ..
                    } => attachments.extend(reply_attachments),
                    GraphNodeContinuation::RetryCommit => commit_only = true,
                    _ => {}
                }
            }
            if id == current_id {
                continuation_prompt = prompt;
                retries_commit = commit_only;
                break;
            }
            // A commit retry spoke no turn, and its response only copies the
            // saved one, so the node's conversation has nothing of it to
            // replay.
            if commit_only {
                continue;
            }
            if let Some(prompt) = prompt {
                let _ = writeln!(history, "User: {prompt}");
            }
            if let Some(body) = body {
                let _ = writeln!(history, "Assistant (protocol data): {body}");
            } else if let Some(metadata) = metadata {
                let metadata: serde_json::Value = serde_json::from_str(&metadata)
                    .map_err(|error| Self::invalid(error.to_string()))?;
                let _ = writeln!(
                    history,
                    "Assistant (observed before failed effects): {}",
                    metadata[0]
                );
            }
        }
        transaction.commit().await?;

        Ok(
            (!history.is_empty() || continuation_prompt.is_some()).then_some(GraphNodeHistory {
                attachments,
                continuation_prompt,
                retries_commit,
                text: history,
            }),
        )
    }
}
