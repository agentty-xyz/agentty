//! The `GraphRepository` persistence trait and its SQLite implementation.

use std::collections::BTreeMap;
use std::num::NonZeroU64;
use std::sync::Arc;

use ag_contracts::{ModelUsage, TurnUsage};
use ag_session::{ExecutionGraph, GraphExecutionRef, GraphOutputReplyOutcome, GraphResultRef};
use async_trait::async_trait;
use sqlx::{SqliteConnection, SqlitePool};

use super::{
    GraphEvidence, GraphExecutionRecord, GraphNodeHistory, GraphOutputReplyRecord,
    GraphQuestionMessage, StoredGraphResult,
};
use crate::connection::{begin_read, begin_write};
use crate::{DbError, TimestampSource};

/// Persistence only: no dispatch, capacity allocation, or automatic replay.
#[cfg_attr(any(test, feature = "test-utils"), mockall::automock)]
#[async_trait]
pub trait GraphRepository: Send + Sync {
    /// Projects operation/run status, gates, results and clarification from
    /// one database snapshot. Never admits or recovers work.
    async fn progress(
        &self,
        graph_id: &str,
    ) -> Result<Option<ag_session::ExecutionGraphProgress>, DbError>;

    /// Revision-checked terminal cancellation. Admission closes atomically;
    /// active workers still own cleanup and resource release.
    async fn cancel(&self, request: &ag_session::GraphControlRequest) -> Result<(), DbError>;

    /// Withdraws a node with no execution, together with its children when
    /// it is a parent and every node that depends on any withdrawn node, in
    /// the writer transaction a claim also takes, so a node is either claimed
    /// or withdrawn. No revision changes. A redelivered action returns the
    /// nodes it took with `is_recorded` false. Rejects stale, canceled, or
    /// completed graphs, unknown or withdrawn nodes, a started node, child,
    /// or dependent (named in the reason with the nodes that link it), and an
    /// identity reused for another withdrawal.
    async fn withdraw_node(
        &self,
        request: &ag_session::WithdrawGraphNodeRequest,
    ) -> Result<super::WithdrawnGraphNodes, DbError>;

    /// Requests cancellation of the node's exact latest execution while it
    /// is queued or running, through its operation's durable cancel flag;
    /// its worker still owns cleanup and settles it as canceled. Returns the
    /// flagged operation, whose running turn the host interrupts, or `None`
    /// when cancellation was already requested while it still runs. Rejects
    /// stale or canceled graphs, an execution that is not the node's latest
    /// or no longer runs, and utility runs, which only graph cancellation
    /// stops.
    async fn cancel_node(
        &self,
        request: &ag_session::CancelGraphNodeRequest,
    ) -> Result<Option<String>, DbError>;

    /// Records one explicit retry/answer against the latest execution. It is
    /// consumed by a later atomic claim, retaining the original exact inputs.
    async fn continue_node(
        &self,
        request: &ag_session::ContinueGraphNodeRequest,
    ) -> Result<bool, DbError>;

    /// Replays only this node's immutable attempts and explicit replies,
    /// including images attached to free-form replies.
    async fn execution_history(
        &self,
        execution: &GraphExecutionRef,
    ) -> Result<Option<GraphNodeHistory>, DbError>;

    /// Returns static task dispatch context UUIDs before session deletion
    /// cascades their receipts. Legacy links never allocate runtime resources.
    async fn list_task_context_ids(&self, session_id: &str) -> Result<Vec<String>, DbError>;
    /// Records an isolated task's observed response and provider continuation
    /// before ordered effects. Requires the exact running graph claim; usage
    /// is accounted once. This does not settle execution or release gates.
    async fn record_task_turn(
        &self,
        dispatch: &ag_worker::GraphDispatch,
        metadata: &crate::TaskAgentTurnMetadata,
    ) -> Result<bool, DbError>;

    /// Reads an observed task turn, including a response whose effects failed.
    /// An execution that only commits the work an earlier one saved reads
    /// that earlier turn. The immutable graph receipt retains its request,
    /// inputs and assignment.
    async fn load_task_turn(
        &self,
        execution: &GraphExecutionRef,
    ) -> Result<Option<crate::TaskAgentTurnMetadata>, DbError>;

    /// Returns the session message of the chat question recorded with a
    /// task turn: its id, where a later question has a larger one, and when
    /// it was written. `None` means the turn asked nothing in chat or its
    /// question message no longer exists.
    async fn task_question_message(
        &self,
        execution: &GraphExecutionRef,
    ) -> Result<Option<GraphQuestionMessage>, DbError>;

    /// Returns the purpose label of each labeled graph of `session_id`, by
    /// graph identity. Unlabeled graphs, including every graph saved before
    /// labels existed, are absent.
    async fn graph_labels(&self, session_id: &str) -> Result<BTreeMap<String, String>, DbError>;
    /// Saves a complete validated snapshot atomically. Creation requires
    /// revision one and no expected revision; updates require the current
    /// revision and its immediate successor. Identical historical redelivery
    /// returns false. Ownership is immutable. Once execution links exist,
    /// only [`Self::expand_graph`] adds revisions.
    async fn save_graph(
        &self,
        graph: &ExecutionGraph,
        expected_revision: Option<NonZeroU64>,
    ) -> Result<bool, DbError>;

    /// Appends nodes as the next revision, checked against the expected
    /// current revision. Existing nodes, executions, results, and pinned
    /// inputs stay valid, and work addressed to earlier revisions continues
    /// under the new one. Appended nodes spend from the existing budgets and
    /// never add credit. Returns `false` for an identical redelivery; rejects
    /// a stale revision, canceled graphs, appended nodes that depend on a
    /// withdrawn node, invalid expanded graphs, and an identity reused for a
    /// different expansion. A completed graph takes the nodes and leaves
    /// completion until they settle; nothing that ran changes.
    async fn expand_graph(
        &self,
        request: &ag_session::ExpandExecutionGraphRequest,
    ) -> Result<bool, DbError>;

    /// Saves a launch snapshot and fixes its provider-call limits atomically,
    /// or verifies that an earlier launch fixed the same limits. Returns the
    /// calls each budget still has after recorded spending, so relaunching
    /// after a restart never replenishes credit. A graph that executed
    /// without a ledger cannot gain one.
    async fn launch_graph(
        &self,
        graph: &ExecutionGraph,
        provider_call_limits: &BTreeMap<String, usize>,
    ) -> Result<BTreeMap<String, usize>, DbError>;

    /// Loads the provider-call limits fixed at first launch, without
    /// extensions; empty when the graph has no ledger.
    async fn budget_limits(&self, graph_id: &str) -> Result<BTreeMap<String, usize>, DbError>;

    /// Loads the provider calls each budget has left, extensions included,
    /// as the store recorded its spending; empty when the graph has no
    /// ledger. A live driver may hold spending not recorded yet.
    async fn budget_remaining(&self, graph_id: &str) -> Result<BTreeMap<String, usize>, DbError>;

    /// Records one explicit, revision-checked extension of a launched budget
    /// and adds its calls to the credit a relaunch resumes from. Returns
    /// `false` for an identical redelivery of the same action. Rejects
    /// canceled graphs, unknown budgets, out-of-range amounts, and an action
    /// identity reused for a different extension.
    async fn extend_budget(
        &self,
        request: &ag_session::ExtendGraphBudgetRequest,
    ) -> Result<bool, DbError>;

    /// Adds spent calls to one budget, or subtracts refunded reservations,
    /// clamped between zero and the current limit.
    async fn record_budget_spending(
        &self,
        graph_id: &str,
        budget_id: &str,
        calls: i64,
    ) -> Result<(), DbError>;

    /// Loads a specified immutable revision, or the current revision for None.
    async fn load_graph(
        &self,
        graph_id: &str,
        revision: Option<NonZeroU64>,
    ) -> Result<Option<ExecutionGraph>, DbError>;

    /// Lists current snapshots for one session in graph creation order.
    async fn list_graphs(&self, session_id: &str) -> Result<Vec<ExecutionGraph>, DbError>;

    /// Links an existing execution and captures all exact inputs atomically.
    /// Checks current revision, ownership, execution kind, and input gates.
    /// Identical redelivery retains inputs even after newer outputs exist.
    /// This does not admit work, enforce resource limits, or establish gates
    /// unrelated to inputs; a future coordinator must do so before dispatch.
    async fn link_execution(&self, record: &GraphExecutionRecord) -> Result<bool, DbError>;

    /// Loads an execution's original graph, node, and exact input receipt.
    async fn load_execution(
        &self,
        execution: &GraphExecutionRef,
    ) -> Result<Option<GraphExecutionRecord>, DbError>;

    /// Lists a revision's execution receipts in link order from one snapshot.
    async fn list_executions(
        &self,
        graph_id: &str,
        revision: NonZeroU64,
    ) -> Result<Vec<GraphExecutionRecord>, DbError>;

    /// Saves one immutable output per execution/output name, initially
    /// Produced. Versions are consecutive within the graph node's named
    /// output. Returns false for identical redelivery; conflicting
    /// identities/bodies fail.
    async fn produce_result(&self, reference: &GraphResultRef, body: &str)
    -> Result<bool, DbError>;

    /// Loads the body and evidence for an exact result identity in one
    /// snapshot.
    async fn load_result(&self, result_id: &str) -> Result<Option<StoredGraphResult>, DbError>;

    /// Lists retained versions of one node output in increasing version order.
    /// No version is implicitly selected or accepted.
    async fn list_results(
        &self,
        graph_id: &str,
        node_id: &str,
        output_name: &str,
    ) -> Result<Vec<StoredGraphResult>, DbError>;

    /// Records host validation for the exact reference after checking the
    /// stored schema, successful authority, and absence of clarification.
    /// Repeated identical evidence returns false and preserves its timestamp.
    async fn validate_result(
        &self,
        reference: &GraphResultRef,
        evidence: &GraphEvidence,
    ) -> Result<bool, DbError>;

    /// Records explicit host-attested acceptance of an exact validated version.
    /// No latest-result selection or task-completion side effect occurs.
    async fn accept_result(
        &self,
        reference: &GraphResultRef,
        evidence: &GraphEvidence,
    ) -> Result<bool, DbError>;

    /// Records a chat reply to an exact output version that is not accepted,
    /// together with its visible prompt. Identical redelivery returns false;
    /// a reused identity with different inputs fails.
    async fn record_output_reply(&self, reply: &GraphOutputReplyRecord) -> Result<bool, DbError>;

    /// Records the first decision for an output reply and returns the stored
    /// one; a later decision never replaces it.
    async fn decide_output_reply(
        &self,
        reply_id: &str,
        outcome: GraphOutputReplyOutcome,
    ) -> Result<GraphOutputReplyOutcome, DbError>;

    /// Marks that an output reply's decided action was attempted, or that the
    /// reply was abandoned.
    async fn settle_output_reply(&self, reply_id: &str) -> Result<(), DbError>;

    /// Lists a session's unsettled output replies in reply order, leaving out
    /// replies to canceled graphs and to output versions that were accepted or
    /// replaced by a newer version. Never decides or applies them.
    async fn unsettled_output_replies(
        &self,
        session_id: &str,
    ) -> Result<Vec<GraphOutputReplyRecord>, DbError>;
}

pub(crate) struct SqliteGraphRepository {
    pub(super) pool: SqlitePool,
    pub(super) timestamp_source: Arc<dyn TimestampSource>,
}

impl SqliteGraphRepository {
    pub(crate) fn new(pool: SqlitePool, timestamp_source: Arc<dyn TimestampSource>) -> Self {
        Self {
            pool,
            timestamp_source,
        }
    }

    pub(super) fn invalid(reason: impl Into<String>) -> DbError {
        DbError::InvalidData {
            entity: "execution graph",
            reason: reason.into(),
        }
    }

    pub(super) fn integer(value: NonZeroU64) -> Result<i64, DbError> {
        i64::try_from(value.get())
            .map_err(|_| Self::invalid("Revision or version exceeds SQLite range"))
    }

    pub(super) async fn graph(
        connection: &mut SqliteConnection,
        graph_id: &str,
        revision: Option<NonZeroU64>,
    ) -> Result<Option<ExecutionGraph>, DbError> {
        let revision = revision.map(Self::integer).transpose()?;
        let row = sqlx::query!(
            "SELECT r.snapshot FROM execution_graph_revision r JOIN execution_graph g ON g.id = \
             r.execution_graph_id WHERE g.id = ? AND r.revision = COALESCE(?, g.revision)",
            graph_id,
            revision
        )
        .fetch_optional(connection)
        .await?;
        row.map(|row| {
            let graph: ExecutionGraph = serde_json::from_str(&row.snapshot)
                .map_err(|error| Self::invalid(error.to_string()))?;
            graph
                .validate()
                .map_err(|error| Self::invalid(error.to_string()))?;

            Ok(graph)
        })
        .transpose()
    }

    /// Loads the current snapshot for work addressed to `revision`: the
    /// current revision, or an earlier one that only expansions followed, so
    /// every node it names is unchanged.
    pub(super) async fn current(
        connection: &mut SqliteConnection,
        graph_id: &str,
        revision: NonZeroU64,
    ) -> Result<ExecutionGraph, DbError> {
        let graph = Self::graph(&mut *connection, graph_id, None)
            .await?
            .ok_or_else(|| Self::invalid("Graph does not exist"))?;
        if revision > graph.revision {
            return Err(Self::invalid("Stale graph revision"));
        }
        if revision < graph.revision {
            let (from, to) = (Self::integer(revision)?, Self::integer(graph.revision)?);
            let expansions: i64 = sqlx::query_scalar(
                "SELECT COUNT(*) FROM execution_graph_expansion WHERE execution_graph_id = ? AND \
                 revision > ? AND revision <= ?",
            )
            .bind(graph_id)
            .bind(from)
            .bind(to)
            .fetch_one(&mut *connection)
            .await?;
            if expansions != to - from {
                return Err(Self::invalid("Stale graph revision"));
            }
        }

        Ok(graph)
    }
}

#[async_trait]
impl GraphRepository for SqliteGraphRepository {
    async fn progress(
        &self,
        graph_id: &str,
    ) -> Result<Option<ag_session::ExecutionGraphProgress>, DbError> {
        self.graph_progress(graph_id).await
    }

    async fn cancel(&self, request: &ag_session::GraphControlRequest) -> Result<(), DbError> {
        self.cancel_graph(request).await
    }

    async fn withdraw_node(
        &self,
        request: &ag_session::WithdrawGraphNodeRequest,
    ) -> Result<super::WithdrawnGraphNodes, DbError> {
        self.record_withdrawal(request).await
    }

    async fn cancel_node(
        &self,
        request: &ag_session::CancelGraphNodeRequest,
    ) -> Result<Option<String>, DbError> {
        self.cancel_graph_node(request).await
    }

    async fn continue_node(
        &self,
        request: &ag_session::ContinueGraphNodeRequest,
    ) -> Result<bool, DbError> {
        self.continue_graph_node(request).await
    }

    async fn execution_history(
        &self,
        execution: &GraphExecutionRef,
    ) -> Result<Option<GraphNodeHistory>, DbError> {
        self.node_history(execution).await
    }

    async fn list_task_context_ids(&self, session_id: &str) -> Result<Vec<String>, DbError> {
        sqlx::query_scalar(
            "SELECT a.id FROM execution_graph_execution e JOIN task_attempt a ON a.id = \
             e.task_attempt_id JOIN task t ON t.id = a.task_id WHERE t.session_id = ? AND \
             e.is_dispatch_claimed = 1 ORDER BY e.id",
        )
        .bind(session_id)
        .fetch_all(&self.pool)
        .await
        .map_err(Into::into)
    }

    async fn record_task_turn(
        &self,
        dispatch: &ag_worker::GraphDispatch,
        metadata: &crate::TaskAgentTurnMetadata,
    ) -> Result<bool, DbError> {
        self.save_task_turn(dispatch, metadata).await
    }

    async fn load_task_turn(
        &self,
        execution: &GraphExecutionRef,
    ) -> Result<Option<crate::TaskAgentTurnMetadata>, DbError> {
        let mut connection = self.pool.acquire().await?;
        let Some((id, record)) = Self::execution(&mut connection, execution).await? else {
            return Ok(None);
        };
        let Some(saved) = Self::saved_turn_id(&mut connection, id).await? else {
            return Ok(None);
        };
        let metadata: String = sqlx::query_scalar(
            "SELECT metadata FROM execution_graph_task_turn WHERE execution_graph_execution_id = ?",
        )
        .bind(saved)
        .fetch_one(&mut *connection)
        .await?;
        let (
            assistant_message,
            harness_turn_report,
            instruction_conversation_id,
            input_tokens,
            output_tokens,
            provider_conversation_id,
        ) = serde_json::from_str(&metadata).map_err(|error| Self::invalid(error.to_string()))?;
        // The receipt keeps only the token totals, recorded under the node's
        // model.
        let graph = Self::current(&mut connection, &record.graph_id, record.graph_revision).await?;
        let model = graph
            .nodes
            .iter()
            .find(|node| node.id == record.node_id)
            .map_or_default(|node| node.agent.model().as_str().to_string());

        Ok(Some(crate::TaskAgentTurnMetadata {
            assistant_message,
            harness_turn_report,
            instruction_conversation_id,
            provider_conversation_id,
            usage: TurnUsage::single(ModelUsage {
                input_tokens,
                output_tokens,
                requests: 1,
                ..ModelUsage::new(model)
            }),
        }))
    }

    async fn task_question_message(
        &self,
        execution: &GraphExecutionRef,
    ) -> Result<Option<GraphQuestionMessage>, DbError> {
        let mut connection = self.pool.acquire().await?;
        let Some((id, _)) = Self::execution(&mut connection, execution).await? else {
            return Ok(None);
        };
        let message = sqlx::query_as!(
            GraphQuestionMessage,
            "SELECT m.id AS \"id!\", m.created_at AS \"created_at!\" FROM \
             execution_graph_task_turn t JOIN session_message m ON m.id = t.session_message_id \
             WHERE t.execution_graph_execution_id = ?",
            id
        )
        .fetch_optional(&mut *connection)
        .await?;

        Ok(message)
    }

    async fn graph_labels(&self, session_id: &str) -> Result<BTreeMap<String, String>, DbError> {
        let rows = sqlx::query!(
            "SELECT id, label AS \"label!\" FROM execution_graph WHERE session_id = ? AND label \
             IS NOT NULL",
            session_id
        )
        .fetch_all(&self.pool)
        .await?;

        Ok(rows.into_iter().map(|row| (row.id, row.label)).collect())
    }

    async fn save_graph(
        &self,
        graph: &ExecutionGraph,
        expected_revision: Option<NonZeroU64>,
    ) -> Result<bool, DbError> {
        let mut transaction = begin_write(&self.pool, "save graph").await?;
        let saved = Self::save_in(
            &mut transaction,
            graph,
            expected_revision,
            self.timestamp_source.now_timestamp_seconds(),
        )
        .await?;
        transaction.commit().await?;

        Ok(saved)
    }

    async fn expand_graph(
        &self,
        request: &ag_session::ExpandExecutionGraphRequest,
    ) -> Result<bool, DbError> {
        self.record_expansion(request).await
    }

    async fn launch_graph(
        &self,
        graph: &ExecutionGraph,
        provider_call_limits: &BTreeMap<String, usize>,
    ) -> Result<BTreeMap<String, usize>, DbError> {
        self.launch_with_budgets(graph, provider_call_limits).await
    }

    async fn budget_limits(&self, graph_id: &str) -> Result<BTreeMap<String, usize>, DbError> {
        self.budget_limits_for(graph_id).await
    }

    async fn budget_remaining(&self, graph_id: &str) -> Result<BTreeMap<String, usize>, DbError> {
        self.budget_remaining_for(graph_id).await
    }

    async fn extend_budget(
        &self,
        request: &ag_session::ExtendGraphBudgetRequest,
    ) -> Result<bool, DbError> {
        self.record_budget_extension(request).await
    }

    async fn record_budget_spending(
        &self,
        graph_id: &str,
        budget_id: &str,
        calls: i64,
    ) -> Result<(), DbError> {
        self.add_budget_spending(graph_id, budget_id, calls).await
    }

    async fn load_graph(
        &self,
        graph_id: &str,
        revision: Option<NonZeroU64>,
    ) -> Result<Option<ExecutionGraph>, DbError> {
        let mut connection = self.pool.acquire().await?;

        Self::graph(&mut connection, graph_id, revision).await
    }

    async fn list_graphs(&self, session_id: &str) -> Result<Vec<ExecutionGraph>, DbError> {
        let mut connection = self.pool.acquire().await?;

        Self::session_graphs(&mut connection, session_id).await
    }

    async fn link_execution(&self, record: &GraphExecutionRecord) -> Result<bool, DbError> {
        let mut transaction = begin_write(&self.pool, "link graph execution").await?;
        let inserted = Self::link(
            &mut transaction,
            record,
            self.timestamp_source.now_timestamp_seconds(),
        )
        .await?;
        transaction.commit().await?;

        Ok(inserted)
    }

    async fn load_execution(
        &self,
        execution: &GraphExecutionRef,
    ) -> Result<Option<GraphExecutionRecord>, DbError> {
        let mut transaction = begin_read(&self.pool, "load graph execution").await?;
        let record = Self::execution(&mut transaction, execution).await?;
        transaction.commit().await?;

        Ok(record.map(|(_, record)| record))
    }

    async fn list_executions(
        &self,
        graph_id: &str,
        revision: NonZeroU64,
    ) -> Result<Vec<GraphExecutionRecord>, DbError> {
        let revision = Self::integer(revision)?;
        let mut transaction = begin_read(&self.pool, "list graph executions").await?;
        let rows = sqlx::query!(
            "SELECT reference FROM execution_graph_execution WHERE execution_graph_id = ? AND \
             revision = ? ORDER BY id",
            graph_id,
            revision
        )
        .fetch_all(&mut *transaction)
        .await?;
        let mut records = Vec::with_capacity(rows.len());
        for row in rows {
            let reference: GraphExecutionRef = serde_json::from_str(&row.reference)
                .map_err(|error| Self::invalid(error.to_string()))?;
            let (_, record) = Self::execution(&mut transaction, &reference)
                .await?
                .ok_or_else(|| Self::invalid("Execution receipt disappeared"))?;
            records.push(record);
        }
        transaction.commit().await?;

        Ok(records)
    }

    async fn produce_result(
        &self,
        reference: &GraphResultRef,
        body: &str,
    ) -> Result<bool, DbError> {
        let mut transaction = begin_write(&self.pool, "produce graph result").await?;
        let inserted = Self::produce(
            &mut transaction,
            reference,
            body,
            self.timestamp_source.now_timestamp_seconds(),
        )
        .await?;
        transaction.commit().await?;

        Ok(inserted)
    }

    async fn load_result(&self, result_id: &str) -> Result<Option<StoredGraphResult>, DbError> {
        let mut transaction = begin_read(&self.pool, "load graph result").await?;
        let result = Self::result(&mut transaction, result_id).await?;
        transaction.commit().await?;

        Ok(result)
    }

    async fn list_results(
        &self,
        graph_id: &str,
        node_id: &str,
        output_name: &str,
    ) -> Result<Vec<StoredGraphResult>, DbError> {
        let mut transaction = begin_read(&self.pool, "list graph results").await?;
        let rows = sqlx::query!(
            "SELECT id, reference, body FROM execution_graph_result WHERE execution_graph_id = ? \
             AND node_id = ? AND output_name = ? ORDER BY version",
            graph_id,
            node_id,
            output_name
        )
        .fetch_all(&mut *transaction)
        .await?;
        let mut results = Vec::with_capacity(rows.len());
        for row in rows {
            let result =
                Self::decode_result(&mut transaction, &row.id, &row.reference, row.body).await?;
            results.push(result);
        }
        transaction.commit().await?;

        Ok(results)
    }

    async fn validate_result(
        &self,
        reference: &GraphResultRef,
        evidence: &GraphEvidence,
    ) -> Result<bool, DbError> {
        self.attest(reference, evidence, "validation").await
    }

    async fn accept_result(
        &self,
        reference: &GraphResultRef,
        evidence: &GraphEvidence,
    ) -> Result<bool, DbError> {
        self.attest(reference, evidence, "acceptance").await
    }

    async fn record_output_reply(&self, reply: &GraphOutputReplyRecord) -> Result<bool, DbError> {
        self.save_output_reply(reply).await
    }

    async fn decide_output_reply(
        &self,
        reply_id: &str,
        outcome: GraphOutputReplyOutcome,
    ) -> Result<GraphOutputReplyOutcome, DbError> {
        self.save_output_reply_decision(reply_id, outcome).await
    }

    async fn settle_output_reply(&self, reply_id: &str) -> Result<(), DbError> {
        self.mark_output_reply_settled(reply_id).await
    }

    async fn unsettled_output_replies(
        &self,
        session_id: &str,
    ) -> Result<Vec<GraphOutputReplyRecord>, DbError> {
        self.pending_output_replies(session_id).await
    }
}

impl SqliteGraphRepository {
    /// Saves one validated snapshot inside the caller's writer transaction.
    pub(super) async fn save_in(
        transaction: &mut SqliteConnection,
        graph: &ExecutionGraph,
        expected_revision: Option<NonZeroU64>,
        now: i64,
    ) -> Result<bool, DbError> {
        graph
            .validate()
            .map_err(|error| Self::invalid(error.to_string()))?;
        let revision = Self::integer(graph.revision)?;
        if let Some(existing) =
            Self::graph(&mut *transaction, &graph.id, Some(graph.revision)).await?
        {
            if existing != *graph {
                return Err(Self::invalid(
                    "Revision identity already has different contents",
                ));
            }

            return Ok(false);
        }
        let current = Self::graph(&mut *transaction, &graph.id, None).await?;
        if let Some(current) = current {
            if current.session_id != graph.session_id
                || expected_revision != Some(current.revision)
                || current.revision.get().checked_add(1) != Some(graph.revision.get())
            {
                return Err(Self::invalid(
                    "Revision must follow the expected revision and retain ownership",
                ));
            }
            let linked = sqlx::query!(
                "SELECT id FROM execution_graph_execution WHERE execution_graph_id = ? LIMIT 1",
                graph.id
            )
            .fetch_optional(&mut *transaction)
            .await?;
            if linked.is_some() {
                return Err(Self::invalid("Cannot revise a graph with execution links"));
            }
            sqlx::query!(
                "UPDATE execution_graph SET revision = ? WHERE id = ?",
                revision,
                graph.id
            )
            .execute(&mut *transaction)
            .await?;
        } else {
            if expected_revision.is_some() || revision != 1 {
                return Err(Self::invalid(
                    "New graphs require revision one and no expected revision",
                ));
            }
            let session_id = graph.session_id.as_str();
            sqlx::query!(
                "INSERT INTO execution_graph (id, session_id, revision) VALUES (?, ?, ?)",
                graph.id,
                session_id,
                revision
            )
            .execute(&mut *transaction)
            .await?;
        }
        Self::insert_snapshot(transaction, graph, now).await?;

        Ok(true)
    }

    /// Stores `label` beside graph `graph_id`, or clears it for `None`. The
    /// label must already be in the form [`ExecutionGraph::clean_label`]
    /// produces, so stored labels stay bounded and free of hidden
    /// characters.
    pub(super) async fn label_in(
        connection: &mut SqliteConnection,
        graph_id: &str,
        label: Option<&str>,
    ) -> Result<(), DbError> {
        if label.is_some_and(|label| ExecutionGraph::clean_label(label).as_deref() != Some(label)) {
            return Err(Self::invalid(
                "Graph labels must be short and free of hidden characters",
            ));
        }
        sqlx::query!(
            "UPDATE execution_graph SET label = ? WHERE id = ?",
            label,
            graph_id
        )
        .execute(connection)
        .await?;

        Ok(())
    }

    /// Stores the immutable snapshot of one new revision.
    pub(super) async fn insert_snapshot(
        connection: &mut SqliteConnection,
        graph: &ExecutionGraph,
        now: i64,
    ) -> Result<(), DbError> {
        let revision = Self::integer(graph.revision)?;
        let snapshot = serde_json::json!(graph).to_string();
        sqlx::query!(
            "INSERT INTO execution_graph_revision (execution_graph_id, revision, snapshot, \
             created_at) VALUES (?, ?, ?, ?)",
            graph.id,
            revision,
            snapshot,
            now
        )
        .execute(connection)
        .await?;

        Ok(())
    }

    /// Lists current snapshots for one session in graph creation order.
    pub(super) async fn session_graphs(
        connection: &mut SqliteConnection,
        session_id: &str,
    ) -> Result<Vec<ExecutionGraph>, DbError> {
        let rows = sqlx::query!(
            "SELECT r.snapshot FROM execution_graph g JOIN execution_graph_revision r ON \
             r.execution_graph_id = g.id AND r.revision = g.revision WHERE g.session_id = ? ORDER \
             BY g.rowid",
            session_id
        )
        .fetch_all(connection)
        .await?;
        rows.into_iter()
            .map(|row| {
                let graph: ExecutionGraph = serde_json::from_str(&row.snapshot)
                    .map_err(|error| Self::invalid(error.to_string()))?;
                graph
                    .validate()
                    .map_err(|error| Self::invalid(error.to_string()))?;

                Ok(graph)
            })
            .collect()
    }
}
