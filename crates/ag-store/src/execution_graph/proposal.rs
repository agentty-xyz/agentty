//! Durable proposal reservations and atomic exact-version approval.

use ag_protocol::GraphProposalOutcome;
use ag_session::{
    GraphProposalAction, GraphProposalApproval, GraphProposalChoice, GraphProposalReplyOutcome,
    GraphProposalState, GraphProposalVersion, GraphProposalVersionOutcome,
};
use async_trait::async_trait;
use sqlx::{Row, SqliteConnection};

use crate::DbError;
use crate::connection::{begin_read, begin_write};
use crate::execution_graph::{GraphProposalReplyRecord, SqliteGraphRepository};
use crate::session_orchestration::{
    OrchestratorDirectiveState, PoolAllotment, PoolGrant, SqliteSessionOrchestrationRepository,
};

/// How the identity of every proposal a session's orchestrator publishes
/// starts.
pub const ORCHESTRATOR_PROPOSAL_PREFIX: &str = "orchestrator:";

/// Narrow persistence boundary; querying never generates or dispatches work.
#[cfg_attr(any(test, feature = "test-utils"), mockall::automock)]
#[async_trait]
pub trait GraphProposalRepository: Send + Sync {
    /// Captures original input and the first generation reservation once.
    /// Every captured candidate must be its graph's stored snapshot at the
    /// captured revision, in the same session, and not canceled.
    async fn create(&self, state: &GraphProposalState) -> Result<bool, DbError>;
    /// Returns when the proposal was first requested, in Unix seconds, or
    /// `None` when it does not exist.
    async fn created_at(&self, id: &str) -> Result<Option<i64>, DbError>;
    /// Loads a current or historical immutable preview with its action
    /// receipts.
    async fn get(
        &self,
        id: &str,
        version: Option<u32>,
    ) -> Result<Option<GraphProposalState>, DbError>;
    /// Lists current proposals for a session, including pending restored work.
    async fn list(&self, session_id: &str) -> Result<Vec<GraphProposalState>, DbError>;
    /// Loads only the session's most recently requested proposal, so
    /// frequent status reads stay independent of proposal history length.
    /// Proposals a session's orchestrator published, whose identities start
    /// with [`ORCHESTRATOR_PROPOSAL_PREFIX`], are left out: they are
    /// approved when written, so they never take a reply, and must never
    /// hide the user's own proposal.
    async fn latest(&self, session_id: &str) -> Result<Option<GraphProposalState>, DbError>;
    /// Reserves a bounded explicit retry or complete clarification answer set.
    async fn reserve(
        &self,
        id: &str,
        version: u32,
        action: &GraphProposalAction,
    ) -> Result<GraphProposalState, DbError>;
    /// Completes a reservation once; conflicting or canceled completions fail.
    async fn finish(
        &self,
        id: &str,
        version: u32,
        outcome: &GraphProposalVersionOutcome,
    ) -> Result<(), DbError>;
    /// Atomically publishes the inspected snapshot, its purpose label, and
    /// the approval receipt. An expansion instead appends its nodes to the
    /// captured graph its target chose, which must still be at the captured
    /// revision, and leaves that graph's label as it is.
    /// Duplicate approval returns false and must never restart dispatch.
    async fn approve(&self, id: &str, version: u32) -> Result<bool, DbError>;
    /// Writes and approves the proposal a session orchestrator's directive
    /// converted to, in one write transaction: the checks of
    /// [`Self::create`], the body of [`Self::approve`], the allotment of
    /// `allotment.calls` from the session's call pool, and the directive's
    /// move from `pending` to `applied` with `allotment.detail`.
    ///
    /// `state` must be one resolved, unapproved version whose launch is
    /// exactly what its target and nodes resolve to, as a generated
    /// proposal's must be when the user approves it. An expansion keeps the
    /// exact revision its captured graph was shown at.
    ///
    /// Returns [`PoolGrant::Settled`], changing nothing, when the directive
    /// is no longer pending, as for a redelivery, and [`PoolGrant::Short`]
    /// when the pool has fewer calls left than the allotment.
    ///
    /// # Errors
    /// Fails, changing nothing, for an invalid capture, a stale, canceled,
    /// or foreign captured graph, a launch that does not match, a session
    /// that does not orchestrate, and a proposal identity already used.
    async fn publish(
        &self,
        state: &GraphProposalState,
        allotment: &PoolAllotment,
    ) -> Result<PoolGrant, DbError>;
    /// Permanently discards one current unapproved proposal.
    async fn cancel(&self, id: &str, version: u32) -> Result<(), DbError>;
    /// Records a chat reply to the current pending version together with its
    /// visible user prompt. Returns false for identical redelivery; reuse with
    /// different inputs, or a stale, approved, or canceled version, fails.
    async fn record_reply(
        &self,
        reply_id: &str,
        proposal_id: &str,
        version: u32,
        message: &str,
    ) -> Result<bool, DbError>;
    /// Records the first decision for a reply and returns the stored one;
    /// later decisions never replace it.
    async fn decide_reply(
        &self,
        reply_id: &str,
        outcome: GraphProposalReplyOutcome,
    ) -> Result<GraphProposalReplyRecord, DbError>;
    /// Marks that a reply's decided action was attempted, or that the reply
    /// was abandoned, so restart recovery no longer acts on it.
    async fn settle_reply(&self, reply_id: &str) -> Result<(), DbError>;
    /// Lists a session's unsettled replies to proposal versions that still
    /// accept replies, in recording order.
    async fn unsettled_replies(
        &self,
        session_id: &str,
    ) -> Result<Vec<GraphProposalReplyRecord>, DbError>;
}

impl SqliteGraphRepository {
    async fn proposal_get(
        connection: &mut SqliteConnection,
        id: &str,
        version: Option<u32>,
    ) -> Result<Option<GraphProposalState>, DbError> {
        let row = sqlx::query(
            "SELECT p.capture, v.snapshot, v.is_cancelled, v.approval FROM graph_proposal p JOIN \
             graph_proposal_version v ON v.graph_proposal_id = p.id AND v.version = COALESCE(?, \
             p.version) WHERE p.id = ?",
        )
        .bind(version)
        .bind(id)
        .fetch_optional(connection)
        .await?;
        row.map(|row| {
            let mut state: GraphProposalState = serde_json::from_str(row.try_get("capture")?)
                .map_err(|error| Self::invalid(error.to_string()))?;
            state.version = serde_json::from_str(row.try_get("snapshot")?)
                .map_err(|error| Self::invalid(error.to_string()))?;
            state.version.is_cancelled = row.try_get("is_cancelled")?;
            let approval: Option<String> = row.try_get("approval")?;
            state.version.approval = approval
                .map(|value| {
                    serde_json::from_str(&value).map_err(|error| Self::invalid(error.to_string()))
                })
                .transpose()?;

            Ok(state)
        })
        .transpose()
    }

    /// The session's most recently requested proposal, leaving out the
    /// ones its orchestrator published.
    async fn latest_requested(
        connection: &mut SqliteConnection,
        session_id: &str,
    ) -> Result<Option<GraphProposalState>, DbError> {
        let id: Option<String> = sqlx::query_scalar(
            "SELECT id FROM graph_proposal WHERE session_id = ? AND substr(id, 1, length(?)) <> ? \
             ORDER BY rowid DESC LIMIT 1",
        )
        .bind(session_id)
        .bind(ORCHESTRATOR_PROPOSAL_PREFIX)
        .bind(ORCHESTRATOR_PROPOSAL_PREFIX)
        .fetch_optional(&mut *connection)
        .await?;
        match id {
            Some(id) => Self::proposal_get(connection, &id, None).await,
            None => Ok(None),
        }
    }

    pub(super) async fn proposal_current(
        connection: &mut SqliteConnection,
        id: &str,
        version: u32,
    ) -> Result<GraphProposalState, DbError> {
        let state = Self::proposal_get(connection, id, None)
            .await?
            .ok_or_else(|| Self::invalid("Proposal is missing"))?;
        if state.version.number != version || state.version.is_cancelled {
            return Err(Self::invalid("Stale or canceled proposal version"));
        }

        Ok(state)
    }

    /// Checks that every candidate `state` captured is its graph's stored
    /// snapshot at the captured revision, with its stored label, in the
    /// proposal's session, and not canceled.
    async fn proposal_check_candidates(
        connection: &mut SqliteConnection,
        state: &GraphProposalState,
    ) -> Result<(), DbError> {
        for candidate in &state.candidates {
            let graph = &candidate.graph;
            let stored = Self::graph(&mut *connection, &graph.id, Some(graph.revision)).await?;
            let label: Option<Option<String>> =
                sqlx::query_scalar("SELECT label FROM execution_graph WHERE id = ?")
                    .bind(&graph.id)
                    .fetch_optional(&mut *connection)
                    .await?;
            if stored.as_ref() != Some(graph)
                || graph.session_id != state.input.session_id
                || label.flatten() != candidate.label
                || Self::cancelled(&mut *connection, &graph.id).await?
            {
                return Err(Self::invalid(
                    "Graph proposals may only extend stored graphs of their session that can take \
                     more work",
                ));
            }
        }

        Ok(())
    }

    /// Approves the unapproved current version of `state` inside the
    /// caller's transaction: publishes its inspected launch, or appends an
    /// expansion's nodes to the chosen graph at its captured revision, then
    /// records the receipt and switches the session's orchestration on.
    async fn approve_in(
        connection: &mut SqliteConnection,
        state: &GraphProposalState,
        now: i64,
    ) -> Result<(), DbError> {
        let (id, version) = (state.input.id.as_str(), state.version.number);
        let GraphProposalVersionOutcome::Generated {
            launch: Some(launch),
            response,
        } = &state.version.outcome
        else {
            return Err(Self::invalid("Only a resolved preview can be approved"));
        };
        let GraphProposalOutcome::Proposal { proposal } = &response.outcome else {
            return Err(Self::invalid("Clarification cannot be approved"));
        };
        // The inspected launch must be exactly what the version's target and
        // nodes resolve to against the captured graphs.
        let choice = state.choice(proposal).map_err(Self::invalid)?;
        let expected = state.launch(&choice, proposal).map_err(Self::invalid)?;
        if **launch != expected {
            return Err(Self::invalid(
                "Resolved snapshot or limits do not match inspected proposal",
            ));
        }
        match choice {
            GraphProposalChoice::Expansion(candidate) => {
                // An expansion appends exactly the inspected nodes to the
                // chosen graph, which must still be at the captured
                // revision, and spends from the budgets fixed when it
                // launched.
                let base = &candidate.graph;
                let request = ag_session::ExpandExecutionGraphRequest {
                    graph: ag_session::GraphControlRequest {
                        graph_id: base.id.clone(),
                        revision: base.revision,
                    },
                    id: format!("graph-proposal:{id}:{version}"),
                    nodes: expected.graph.nodes[base.nodes.len()..].to_vec(),
                };
                Self::expand_in(&mut *connection, &request, now).await?;
            }
            GraphProposalChoice::NewGraph { label } => {
                // Approval fixes the inspected execution limits with the
                // published snapshot, so execution spending is durable from
                // its first call.
                Self::save_in(&mut *connection, &launch.graph, None, now).await?;
                Self::label_in(&mut *connection, &launch.graph.id, label.as_deref()).await?;
                Self::open_budgets(
                    &mut *connection,
                    &launch.graph.id,
                    &launch.provider_call_limits,
                    now,
                )
                .await?;
            }
        }
        let receipt = GraphProposalApproval {
            graph_id: launch.graph.id.clone(),
            limits: state.limits.clone(),
            version,
        };
        sqlx::query(
            "UPDATE graph_proposal_version SET approval = ? WHERE graph_proposal_id = ? AND \
             version = ?",
        )
        .bind(serde_json::json!(receipt).to_string())
        .bind(id)
        .bind(version)
        .execute(&mut *connection)
        .await?;
        // The session's first approved proposal switches orchestration on;
        // later approvals find the row and change nothing.
        sqlx::query(
            "INSERT OR IGNORE INTO session_orchestration (session_id, enabled_at, switched_on_at) \
             VALUES (?, ?, ?)",
        )
        .bind(state.input.session_id.as_str())
        .bind(now)
        .bind(now)
        .execute(&mut *connection)
        .await?;

        Ok(())
    }

    async fn proposal_insert_version(
        &self,
        connection: &mut SqliteConnection,
        id: &str,
        version: &GraphProposalVersion,
    ) -> Result<(), DbError> {
        sqlx::query(
            "INSERT INTO graph_proposal_version (graph_proposal_id, version, snapshot, \
             is_generating, created_at) VALUES (?, ?, ?, 1, ?)",
        )
        .bind(id)
        .bind(version.number)
        .bind(serde_json::json!(version).to_string())
        .bind(self.timestamp_source.now_timestamp_seconds())
        .execute(connection)
        .await?;

        Ok(())
    }
}

#[async_trait]
impl GraphProposalRepository for SqliteGraphRepository {
    async fn create(&self, state: &GraphProposalState) -> Result<bool, DbError> {
        if state.input.id.trim().is_empty()
            || state.version.number != 1
            || state.input.request.text.trim().is_empty()
            || state.limits.generations == 0
            || state.version.outcome != GraphProposalVersionOutcome::Generating
            || state.version.approval.is_some()
            || state.version.is_cancelled
        {
            return Err(Self::invalid("Invalid initial proposal capture"));
        }
        let mut transaction = begin_write(&self.pool, "create graph proposal").await?;
        // Generation may only extend the exact stored revisions it is shown.
        Self::proposal_check_candidates(&mut transaction, state).await?;
        let inserted = sqlx::query(
            "INSERT OR IGNORE INTO graph_proposal (id, session_id, version, capture, created_at) \
             VALUES (?, ?, 1, ?, ?)",
        )
        .bind(&state.input.id)
        .bind(state.input.session_id.as_str())
        .bind(serde_json::json!(state).to_string())
        .bind(self.timestamp_source.now_timestamp_seconds())
        .execute(&mut *transaction)
        .await?
        .rows_affected()
            == 1;
        if inserted {
            self.proposal_insert_version(&mut transaction, &state.input.id, &state.version)
                .await?;
        } else {
            let existing = Self::proposal_get(&mut transaction, &state.input.id, None)
                .await?
                .ok_or_else(|| Self::invalid("Proposal disappeared"))?;
            if existing.input != state.input {
                return Err(Self::invalid(
                    "Proposal identity has different original input",
                ));
            }
        }
        transaction.commit().await?;

        Ok(inserted)
    }

    async fn created_at(&self, id: &str) -> Result<Option<i64>, DbError> {
        sqlx::query_scalar!("SELECT created_at FROM graph_proposal WHERE id = ?", id)
            .fetch_optional(&self.pool)
            .await
            .map_err(Into::into)
    }

    async fn get(
        &self,
        id: &str,
        version: Option<u32>,
    ) -> Result<Option<GraphProposalState>, DbError> {
        let mut connection = self.pool.acquire().await?;

        Self::proposal_get(&mut connection, id, version).await
    }

    async fn list(&self, session_id: &str) -> Result<Vec<GraphProposalState>, DbError> {
        let mut transaction = begin_read(&self.pool, "list graph proposals").await?;
        let ids: Vec<String> =
            sqlx::query_scalar("SELECT id FROM graph_proposal WHERE session_id = ? ORDER BY rowid")
                .bind(session_id)
                .fetch_all(&mut *transaction)
                .await?;
        let mut states = Vec::new();
        for id in ids {
            if let Some(state) = Self::proposal_get(&mut transaction, &id, None).await? {
                states.push(state);
            }
        }
        transaction.commit().await?;

        Ok(states)
    }

    async fn latest(&self, session_id: &str) -> Result<Option<GraphProposalState>, DbError> {
        let mut transaction = begin_read(&self.pool, "load latest graph proposal").await?;
        let state = Self::latest_requested(&mut transaction, session_id).await?;
        transaction.commit().await?;

        Ok(state)
    }

    async fn reserve(
        &self,
        id: &str,
        version: u32,
        action: &GraphProposalAction,
    ) -> Result<GraphProposalState, DbError> {
        let mut transaction = begin_write(&self.pool, "reserve graph proposal").await?;
        let mut state = Self::proposal_current(&mut transaction, id, version).await?;
        if state.version.approval.is_some() || version >= state.limits.generations {
            return Err(Self::invalid(
                "Proposal is approved or generation limit is exhausted",
            ));
        }
        let mut attachments = state.version.attachments.clone();
        let answers = match action {
            GraphProposalAction::Regenerate => state.version.answers.clone(),
            GraphProposalAction::Answer(answers) => {
                let GraphProposalVersionOutcome::Generated { response, .. } =
                    &state.version.outcome
                else {
                    return Err(Self::invalid("Proposal has no clarification questions"));
                };
                let GraphProposalOutcome::Clarification { questions } = &response.outcome else {
                    return Err(Self::invalid("Proposal has no clarification questions"));
                };
                if answers.len() != questions.len()
                    || answers.iter().any(|answer| answer.trim().is_empty())
                {
                    return Err(Self::invalid("Answer the complete exact question set"));
                }
                let mut history = state.version.answers.clone();
                history.extend(questions.iter().zip(answers).map(|(question, answer)| {
                    serde_json::json!({"question": question.text, "answer": answer}).to_string()
                }));
                history
            }
            GraphProposalAction::Revise(feedback) => {
                if feedback.text.trim().is_empty() {
                    return Err(Self::invalid("Revision feedback is empty"));
                }
                let text = &feedback.text;
                let mut entry = match &state.version.outcome {
                    GraphProposalVersionOutcome::Generated { response, .. } => {
                        match &response.outcome {
                            GraphProposalOutcome::Clarification { questions } => {
                                let questions: Vec<&str> = questions
                                    .iter()
                                    .map(|question| question.text.as_str())
                                    .collect();

                                serde_json::json!({"questions": questions, "reply": text})
                            }
                            GraphProposalOutcome::Proposal { .. } => {
                                serde_json::json!({"feedback": text})
                            }
                        }
                    }
                    _ => serde_json::json!({"feedback": text}),
                };
                if feedback.has_attachments() {
                    // Images are delivered after the request images and
                    // earlier feedback images, numbered from one.
                    let first = state.input.request.attachments.len() + attachments.len() + 1;
                    entry["images"] = feedback
                        .attachments
                        .iter()
                        .zip(first..)
                        .map(|(attachment, number)| {
                            serde_json::json!({
                                "placeholder": attachment.placeholder,
                                "task_input_attachment": number,
                            })
                        })
                        .collect();
                }
                attachments.extend_from_slice(&feedback.attachments);
                let mut history = state.version.answers.clone();
                history.push(entry.to_string());

                history
            }
            _ => return Err(Self::invalid("Action cannot reserve generation")),
        };
        if serde_json::json!(answers).to_string().len() > state.limits.bytes {
            return Err(Self::invalid(
                "Clarification history exceeds captured size limit",
            ));
        }
        state.version = GraphProposalVersion {
            answers,
            approval: None,
            attachments,
            is_cancelled: false,
            number: version + 1,
            outcome: GraphProposalVersionOutcome::Generating,
            parent_id: format!("graph-proposal:{id}:{}", version + 1),
            utility_run_id: None,
        };
        sqlx::query("UPDATE graph_proposal SET version = ? WHERE id = ?")
            .bind(state.version.number)
            .bind(id)
            .execute(&mut *transaction)
            .await?;
        self.proposal_insert_version(&mut transaction, id, &state.version)
            .await?;
        transaction.commit().await?;

        Ok(state)
    }

    async fn finish(
        &self,
        id: &str,
        version: u32,
        outcome: &GraphProposalVersionOutcome,
    ) -> Result<(), DbError> {
        if matches!(outcome, GraphProposalVersionOutcome::Generating) {
            return Err(Self::invalid("Generation completion must be terminal"));
        }
        let mut transaction = begin_write(&self.pool, "finish graph proposal").await?;
        let mut state = Self::proposal_current(&mut transaction, id, version).await?;
        if state.version.outcome != GraphProposalVersionOutcome::Generating {
            if state.version.outcome == *outcome {
                return Ok(());
            }
            return Err(Self::invalid("Proposal version is immutable"));
        }
        state.version.utility_run_id = sqlx::query_scalar(
            "SELECT id FROM agent_run WHERE parent_id = ? AND session_id = ? ORDER BY rowid LIMIT \
             1",
        )
        .bind(&state.version.parent_id)
        .bind(state.input.session_id.as_str())
        .fetch_optional(&mut *transaction)
        .await?;
        state.version.outcome = outcome.clone();
        sqlx::query(
            "UPDATE graph_proposal_version SET snapshot = ?, is_generating = 0 WHERE \
             graph_proposal_id = ? AND version = ?",
        )
        .bind(serde_json::json!(state.version).to_string())
        .bind(id)
        .bind(version)
        .execute(&mut *transaction)
        .await?;
        transaction.commit().await?;

        Ok(())
    }

    async fn approve(&self, id: &str, version: u32) -> Result<bool, DbError> {
        let mut transaction = begin_write(&self.pool, "approve graph proposal").await?;
        let state = Self::proposal_current(&mut transaction, id, version).await?;
        if state.version.approval.is_some() {
            return Ok(false);
        }
        let now = self.timestamp_source.now_timestamp_seconds();
        Self::approve_in(&mut transaction, &state, now).await?;
        transaction.commit().await?;

        Ok(true)
    }

    async fn publish(
        &self,
        state: &GraphProposalState,
        allotment: &PoolAllotment,
    ) -> Result<PoolGrant, DbError> {
        if state.input.id.trim().is_empty()
            || state.version.number != 1
            || state.input.request.text.trim().is_empty()
            || state.version.approval.is_some()
            || state.version.is_cancelled
            || !matches!(
                state.version.outcome,
                GraphProposalVersionOutcome::Generated {
                    launch: Some(_),
                    ..
                }
            )
        {
            return Err(Self::invalid("Invalid published proposal capture"));
        }
        // A new graph's budget is exactly what the pool allots it, and an
        // expansion spends only from its graph's budget.
        let budget = match &state.version.outcome {
            GraphProposalVersionOutcome::Generated {
                launch: Some(launch),
                ..
            } => launch.provider_call_limits.values().sum::<usize>(),
            _ => 0,
        };
        if u64::try_from(budget).ok() != Some(allotment.calls)
            || !state.input.id.starts_with(ORCHESTRATOR_PROPOSAL_PREFIX)
        {
            return Err(Self::invalid(
                "The allotment does not match the published graph's budget",
            ));
        }
        let now = self.timestamp_source.now_timestamp_seconds();
        let session_id = state.input.session_id.as_str();
        let mut transaction = begin_write(&self.pool, "publish graph proposal").await?;
        // A directive applies once: a redelivery finds it settled.
        if !SqliteSessionOrchestrationRepository::is_pending_in(
            &mut transaction,
            &allotment.directive,
            session_id,
        )
        .await?
        {
            return Ok(PoolGrant::Settled);
        }
        // A proposal of the user's keeps its place until they decide it.
        if Self::latest_requested(&mut transaction, session_id)
            .await?
            .is_some_and(|latest| latest.version.approval.is_none() && !latest.version.is_cancelled)
        {
            return Err(Self::invalid(
                "a proposal of the user's awaits their approval",
            ));
        }
        // It may only extend the exact stored revision it was shown.
        Self::proposal_check_candidates(&mut transaction, state).await?;
        let (limit, allotted) =
            SqliteSessionOrchestrationRepository::pool_in(&mut transaction, session_id).await?;
        let left = u64::try_from(limit - allotted).unwrap_or_default();
        if allotment.calls > left {
            return Ok(PoolGrant::Short { left });
        }
        sqlx::query(
            "INSERT INTO graph_proposal (id, session_id, version, capture, created_at) VALUES (?, \
             ?, 1, ?, ?)",
        )
        .bind(&state.input.id)
        .bind(session_id)
        .bind(serde_json::json!(state).to_string())
        .bind(now)
        .execute(&mut *transaction)
        .await?;
        sqlx::query(
            "INSERT INTO graph_proposal_version (graph_proposal_id, version, snapshot, \
             is_generating, created_at) VALUES (?, 1, ?, 0, ?)",
        )
        .bind(&state.input.id)
        .bind(serde_json::json!(state.version).to_string())
        .bind(now)
        .execute(&mut *transaction)
        .await?;
        Self::approve_in(&mut transaction, state, now).await?;
        SqliteSessionOrchestrationRepository::allot_in(
            &mut transaction,
            session_id,
            allotment.calls,
        )
        .await?;
        SqliteSessionOrchestrationRepository::settle_in(
            &mut transaction,
            &allotment.directive,
            OrchestratorDirectiveState::Pending,
            OrchestratorDirectiveState::Applied,
            &allotment.detail,
            now,
        )
        .await?;
        transaction.commit().await?;

        Ok(PoolGrant::Granted {
            left: left - allotment.calls,
        })
    }

    async fn cancel(&self, id: &str, version: u32) -> Result<(), DbError> {
        let mut transaction = begin_write(&self.pool, "cancel graph proposal").await?;
        let state = Self::proposal_get(&mut transaction, id, None)
            .await?
            .ok_or_else(|| Self::invalid("Proposal is missing"))?;
        if state.version.number != version || state.version.approval.is_some() {
            return Err(Self::invalid("Stale or already approved proposal"));
        }
        sqlx::query(
            "UPDATE graph_proposal_version SET is_cancelled = 1 WHERE graph_proposal_id = ? AND \
             version = ?",
        )
        .bind(id)
        .bind(version)
        .execute(&mut *transaction)
        .await?;
        transaction.commit().await?;

        Ok(())
    }

    async fn record_reply(
        &self,
        reply_id: &str,
        proposal_id: &str,
        version: u32,
        message: &str,
    ) -> Result<bool, DbError> {
        self.save_proposal_reply(reply_id, proposal_id, version, message)
            .await
    }

    async fn decide_reply(
        &self,
        reply_id: &str,
        outcome: GraphProposalReplyOutcome,
    ) -> Result<GraphProposalReplyRecord, DbError> {
        self.save_proposal_reply_decision(reply_id, outcome).await
    }

    async fn settle_reply(&self, reply_id: &str) -> Result<(), DbError> {
        self.settle_proposal_reply(reply_id).await
    }

    async fn unsettled_replies(
        &self,
        session_id: &str,
    ) -> Result<Vec<GraphProposalReplyRecord>, DbError> {
        self.unsettled_proposal_replies(session_id).await
    }
}
