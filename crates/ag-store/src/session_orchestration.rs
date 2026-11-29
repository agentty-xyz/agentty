//! Sessions whose chat turns orchestrate their execution graphs, the
//! directives their orchestrator turns sent, and their provider-call pool.

use std::sync::Arc;

use ag_session::ExtendGraphBudgetRequest;
use async_trait::async_trait;
use sqlx::{SqliteConnection, SqlitePool};

use crate::connection::begin_write;
use crate::execution_graph::SqliteGraphRepository;
use crate::{DbError, TimestampSource};

/// The orchestration state of one session, which the approval of its
/// first graph proposal creates.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SessionOrchestration {
    /// Automatic turns the session has run since the user last wrote.
    pub automatic_turn_count: u64,
    /// When orchestration switched on, in Unix seconds.
    pub enabled_at: i64,
    /// Whether the session was told that its automatic turns ran out.
    pub is_automatic_turn_cap_announced: bool,
    /// Whether the session's chat turns orchestrate its graphs.
    pub is_enabled: bool,
    /// Provider calls the orchestrator has allotted from the pool.
    pub provider_call_allotted_count: u64,
    /// Provider calls the orchestrator may allot in all.
    pub provider_call_pool_limit: u64,
}

impl SessionOrchestration {
    /// Provider calls a session's pool starts with.
    pub const DEFAULT_PROVIDER_CALL_POOL: u64 = 200;
}

/// Where one recorded orchestrator directive stands.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum OrchestratorDirectiveState {
    /// Recorded with its turn and not applied yet.
    Pending,
    /// The host applied it.
    Applied,
    /// The host refused it, when it was recorded or applied.
    Refused,
    /// A cancel that waits for the user to confirm it.
    AwaitingConfirmation,
    /// A cancel the user confirmed, which the host then applied.
    Confirmed,
    /// A cancel the user declined.
    Declined,
}

impl OrchestratorDirectiveState {
    /// The state as the table stores it.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::Applied => "applied",
            Self::Refused => "refused",
            Self::AwaitingConfirmation => "awaiting_confirmation",
            Self::Confirmed => "confirmed",
            Self::Declined => "declined",
        }
    }

    /// Reads a stored state.
    fn parse(state: &str) -> Result<Self, DbError> {
        Ok(match state {
            "pending" => Self::Pending,
            "applied" => Self::Applied,
            "refused" => Self::Refused,
            "awaiting_confirmation" => Self::AwaitingConfirmation,
            "confirmed" => Self::Confirmed,
            "declined" => Self::Declined,
            _ => {
                return Err(DbError::InvalidData {
                    entity: "orchestrator directive",
                    reason: "unknown state".to_string(),
                });
            }
        })
    }
}

/// The identity of one directive: its turn's batch and its position in it.
#[derive(Clone, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub struct OrchestratorDirectiveKey {
    /// The batch of the turn that sent it.
    pub batch_id: String,
    /// Its zero-based position among the batch's directives.
    pub position: u32,
}

/// One directive a turn's persistence records.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct NewOrchestratorDirective {
    /// The host's account of a refusal; empty for a pending directive.
    pub detail: String,
    /// The validated directive with its resolved targets, as JSON the host
    /// defines.
    pub directive: String,
    /// Its position in the batch.
    pub position: u32,
    /// [`OrchestratorDirectiveState::Pending`] or
    /// [`OrchestratorDirectiveState::Refused`].
    pub state: OrchestratorDirectiveState,
}

/// What an orchestrator turn's persistence records: its batch of directives
/// and the directives whose latest state its brief showed.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct OrchestratorTurnRecord {
    /// The batch identity of the turn's directives.
    pub batch_id: String,
    /// The turn's directives, as the host read and checked them.
    pub directives: Vec<NewOrchestratorDirective>,
    /// Directives whose state the turn's brief reported, with that state.
    pub reported: Vec<ReportedOrchestratorDirective>,
}

/// What publishing an orchestrator directive's graph proposal takes from
/// the session's pool, and records for the directive.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PoolAllotment {
    /// Calls allotted from the pool to a new graph's budget; zero for an
    /// expansion, which spends from its graph's budget.
    pub calls: u64,
    /// What the directive records once applied.
    pub detail: String,
    /// The directive, still pending.
    pub directive: OrchestratorDirectiveKey,
}

/// One directive a brief reported, with the state it reported. It counts as
/// reported only while it still holds that state, so a change during the
/// turn reaches the next brief.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ReportedOrchestratorDirective {
    /// The directive.
    pub key: OrchestratorDirectiveKey,
    /// The state the brief reported.
    pub state: OrchestratorDirectiveState,
}

/// One recorded directive.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct OrchestratorDirectiveRecord {
    /// When its turn recorded it, in Unix seconds.
    pub created_at: i64,
    /// The host's account of where it stands.
    pub detail: String,
    /// The validated directive, as recorded.
    pub directive: String,
    /// Its identity.
    pub key: OrchestratorDirectiveKey,
    /// Where it stands.
    pub state: OrchestratorDirectiveState,
}

/// The outcome of allotting a budget extension from a session's pool.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PoolGrant {
    /// The calls were allotted and the budget extended; `left` calls remain
    /// in the pool.
    Granted {
        /// Calls the pool has left.
        left: u64,
    },
    /// The pool has only `left` calls, fewer than asked; nothing changed.
    Short {
        /// Calls the pool has left.
        left: u64,
    },
    /// The directive is no longer pending, so nothing changed.
    Settled,
}

/// Persistence boundary for session orchestration.
///
/// The orchestration row is created only inside the approval of a
/// session's graph proposal; directives are recorded only inside the
/// persistence of the turn that sent them. Deleting a session deletes both.
#[cfg_attr(any(test, feature = "test-utils"), mockall::automock)]
#[async_trait]
pub trait SessionOrchestrationRepository: Send + Sync {
    /// Reads the orchestration state of `session_id`, or `None` when the
    /// session never approved a graph proposal.
    async fn load_session_orchestration(
        &self,
        session_id: &str,
    ) -> Result<Option<SessionOrchestration>, DbError>;

    /// Lists the directives of `session_id` in `state`, oldest batch first
    /// and in batch order.
    async fn orchestrator_directives(
        &self,
        session_id: &str,
        state: OrchestratorDirectiveState,
    ) -> Result<Vec<OrchestratorDirectiveRecord>, DbError>;

    /// Lists the directives of `session_id` whose latest state no brief
    /// reported yet, leaving out pending ones, oldest first.
    async fn unreported_orchestrator_directives(
        &self,
        session_id: &str,
    ) -> Result<Vec<OrchestratorDirectiveRecord>, DbError>;

    /// Moves the directive `key` from `from` to `to` with `detail`, so a
    /// later brief reports it again. Returns `false`, changing nothing,
    /// when it is not in `from`, which makes every transition happen once.
    async fn settle_orchestrator_directive(
        &self,
        key: &OrchestratorDirectiveKey,
        from: OrchestratorDirectiveState,
        to: OrchestratorDirectiveState,
        detail: &str,
    ) -> Result<bool, DbError>;

    /// Allots `request`'s calls from the pool of `session_id` and records
    /// the budget extension, then marks the pending directive `key` applied
    /// with `detail`, in one transaction.
    ///
    /// # Errors
    /// Fails, changing nothing, when the session does not orchestrate or
    /// the extension cannot be recorded, such as for a stale revision.
    async fn extend_graph_budget_from_pool(
        &self,
        key: &OrchestratorDirectiveKey,
        session_id: &str,
        request: &ExtendGraphBudgetRequest,
        detail: &str,
    ) -> Result<PoolGrant, DbError>;

    /// Raises the pool of `session_id` by `additional_calls` under the
    /// identity `action_id`. Returns `false` for an identical redelivery,
    /// which adds nothing.
    ///
    /// # Errors
    /// Fails when the session does not orchestrate, the count is not
    /// positive, or the identity names a different extension.
    async fn extend_session_call_pool(
        &self,
        session_id: &str,
        action_id: &str,
        additional_calls: u64,
    ) -> Result<bool, DbError>;

    /// Refuses, with `detail`, every directive still pending or waiting
    /// for a confirmation, such as the ones a restart left behind, so none
    /// is applied or asked late. Returns how many it refused.
    async fn refuse_unsettled_orchestrator_directives(&self, detail: &str) -> Result<u64, DbError>;
}

/// Records an orchestrator turn's directives and marks what its brief
/// reported, inside the caller's write transaction.
pub(crate) async fn record_orchestrator_turn(
    connection: &mut SqliteConnection,
    session_id: &str,
    record: &OrchestratorTurnRecord,
    now: i64,
) -> Result<(), DbError> {
    for directive in &record.directives {
        let position = i64::from(directive.position);
        let state = directive.state.as_str();
        let settled_at = (directive.state != OrchestratorDirectiveState::Pending).then_some(now);
        sqlx::query!(
            r"
INSERT INTO session_orchestration_directive
    (batch_id, position, session_id, directive, state, detail, created_at, settled_at)
VALUES (?, ?, ?, ?, ?, ?, ?, ?)
",
            record.batch_id,
            position,
            session_id,
            directive.directive,
            state,
            directive.detail,
            now,
            settled_at
        )
        .execute(&mut *connection)
        .await?;
    }
    for reported in &record.reported {
        let position = i64::from(reported.key.position);
        let state = reported.state.as_str();
        sqlx::query!(
            r"
UPDATE session_orchestration_directive
SET is_reported = 1
WHERE batch_id = ? AND position = ? AND session_id = ? AND state = ?
",
            reported.key.batch_id,
            position,
            session_id,
            state
        )
        .execute(&mut *connection)
        .await?;
    }

    Ok(())
}

/// `SQLite` implementation of [`SessionOrchestrationRepository`].
#[derive(Clone)]
pub(crate) struct SqliteSessionOrchestrationRepository {
    pool: SqlitePool,
    timestamp_source: Arc<dyn TimestampSource>,
}

impl SqliteSessionOrchestrationRepository {
    /// Creates a session orchestration repository backed by `pool`.
    pub(crate) fn new(pool: SqlitePool, timestamp_source: Arc<dyn TimestampSource>) -> Self {
        Self {
            pool,
            timestamp_source,
        }
    }

    /// Reads one stored directive row.
    fn record(
        batch_id: String,
        position: i64,
        directive: String,
        state: &str,
        detail: String,
        created_at: i64,
    ) -> Result<OrchestratorDirectiveRecord, DbError> {
        Ok(OrchestratorDirectiveRecord {
            created_at,
            detail,
            directive,
            // The table keeps positions nonnegative and small.
            key: OrchestratorDirectiveKey {
                batch_id,
                position: u32::try_from(position).unwrap_or_default(),
            },
            state: OrchestratorDirectiveState::parse(state)?,
        })
    }

    /// Moves `key` from `from` to `to` inside the caller's transaction.
    pub(crate) async fn settle_in(
        connection: &mut SqliteConnection,
        key: &OrchestratorDirectiveKey,
        from: OrchestratorDirectiveState,
        to: OrchestratorDirectiveState,
        detail: &str,
        now: i64,
    ) -> Result<bool, DbError> {
        let position = i64::from(key.position);
        let (from, to) = (from.as_str(), to.as_str());
        let updated = sqlx::query!(
            r"
UPDATE session_orchestration_directive
SET state = ?, detail = ?, is_reported = 0, settled_at = ?
WHERE batch_id = ? AND position = ? AND state = ?
",
            to,
            detail,
            now,
            key.batch_id,
            position,
            from
        )
        .execute(&mut *connection)
        .await?;

        Ok(updated.rows_affected() == 1)
    }

    /// Whether the directive `key` of `session_id` is still pending, inside
    /// the caller's transaction.
    pub(crate) async fn is_pending_in(
        connection: &mut SqliteConnection,
        key: &OrchestratorDirectiveKey,
        session_id: &str,
    ) -> Result<bool, DbError> {
        let position = i64::from(key.position);
        let pending = OrchestratorDirectiveState::Pending.as_str();

        Ok(sqlx::query_scalar!(
            r#"
SELECT COUNT(*) AS "count!: i64"
FROM session_orchestration_directive
WHERE batch_id = ? AND position = ? AND session_id = ? AND state = ?
"#,
            key.batch_id,
            position,
            session_id,
            pending
        )
        .fetch_one(&mut *connection)
        .await?
            == 1)
    }

    /// Allots `calls` from the pool of `session_id`, inside the caller's
    /// transaction.
    pub(crate) async fn allot_in(
        connection: &mut SqliteConnection,
        session_id: &str,
        calls: u64,
    ) -> Result<(), DbError> {
        let calls = i64::try_from(calls).unwrap_or(i64::MAX);
        sqlx::query!(
            r"
UPDATE session_orchestration
SET provider_call_allotted_count = provider_call_allotted_count + ?
WHERE session_id = ?
",
            calls,
            session_id
        )
        .execute(&mut *connection)
        .await?;

        Ok(())
    }

    /// The pool of `session_id` as `(limit, allotted)`.
    pub(crate) async fn pool_in(
        connection: &mut SqliteConnection,
        session_id: &str,
    ) -> Result<(i64, i64), DbError> {
        let row = sqlx::query!(
            r#"
SELECT
    provider_call_pool_limit AS "limit!: i64",
    provider_call_allotted_count AS "allotted!: i64"
FROM session_orchestration
WHERE session_id = ?
"#,
            session_id
        )
        .fetch_optional(&mut *connection)
        .await?
        .ok_or_else(|| DbError::InvalidData {
            entity: "session orchestration",
            reason: "the session does not orchestrate its graphs".to_string(),
        })?;

        Ok((row.limit, row.allotted))
    }
}

#[async_trait]
impl SessionOrchestrationRepository for SqliteSessionOrchestrationRepository {
    async fn load_session_orchestration(
        &self,
        session_id: &str,
    ) -> Result<Option<SessionOrchestration>, DbError> {
        let row = sqlx::query!(
            r#"
SELECT
    automatic_turn_count AS "automatic_turn_count!: i64",
    enabled_at AS "enabled_at!: i64",
    is_automatic_turn_cap_announced AS "is_automatic_turn_cap_announced!: bool",
    is_enabled AS "is_enabled!: bool",
    provider_call_allotted_count AS "provider_call_allotted_count!: i64",
    provider_call_pool_limit AS "provider_call_pool_limit!: i64"
FROM session_orchestration
WHERE session_id = ?
"#,
            session_id
        )
        .fetch_optional(&self.pool)
        .await?;
        // Table constraints keep every count nonnegative.
        let count = |value: i64| u64::try_from(value).unwrap_or_default();

        Ok(row.map(|row| SessionOrchestration {
            automatic_turn_count: count(row.automatic_turn_count),
            enabled_at: row.enabled_at,
            is_automatic_turn_cap_announced: row.is_automatic_turn_cap_announced,
            is_enabled: row.is_enabled,
            provider_call_allotted_count: count(row.provider_call_allotted_count),
            provider_call_pool_limit: count(row.provider_call_pool_limit),
        }))
    }

    async fn orchestrator_directives(
        &self,
        session_id: &str,
        state: OrchestratorDirectiveState,
    ) -> Result<Vec<OrchestratorDirectiveRecord>, DbError> {
        let state = state.as_str();
        let rows = sqlx::query!(
            r#"
SELECT
    batch_id AS "batch_id!: String",
    position AS "position!: i64",
    directive AS "directive!: String",
    state AS "state!: String",
    detail AS "detail!: String",
    created_at AS "created_at!: i64"
FROM session_orchestration_directive
WHERE session_id = ? AND state = ?
ORDER BY created_at, batch_id, position
"#,
            session_id,
            state
        )
        .fetch_all(&self.pool)
        .await?;

        rows.into_iter()
            .map(|row| {
                Self::record(
                    row.batch_id,
                    row.position,
                    row.directive,
                    &row.state,
                    row.detail,
                    row.created_at,
                )
            })
            .collect()
    }

    async fn unreported_orchestrator_directives(
        &self,
        session_id: &str,
    ) -> Result<Vec<OrchestratorDirectiveRecord>, DbError> {
        let rows = sqlx::query!(
            r#"
SELECT
    batch_id AS "batch_id!: String",
    position AS "position!: i64",
    directive AS "directive!: String",
    state AS "state!: String",
    detail AS "detail!: String",
    created_at AS "created_at!: i64"
FROM session_orchestration_directive
WHERE session_id = ? AND is_reported = 0 AND state <> 'pending'
ORDER BY created_at, batch_id, position
"#,
            session_id
        )
        .fetch_all(&self.pool)
        .await?;

        rows.into_iter()
            .map(|row| {
                Self::record(
                    row.batch_id,
                    row.position,
                    row.directive,
                    &row.state,
                    row.detail,
                    row.created_at,
                )
            })
            .collect()
    }

    async fn settle_orchestrator_directive(
        &self,
        key: &OrchestratorDirectiveKey,
        from: OrchestratorDirectiveState,
        to: OrchestratorDirectiveState,
        detail: &str,
    ) -> Result<bool, DbError> {
        let now = self.timestamp_source.now_timestamp_seconds();
        let mut connection = self.pool.acquire().await?;

        Self::settle_in(&mut connection, key, from, to, detail, now).await
    }

    async fn extend_graph_budget_from_pool(
        &self,
        key: &OrchestratorDirectiveKey,
        session_id: &str,
        request: &ExtendGraphBudgetRequest,
        detail: &str,
    ) -> Result<PoolGrant, DbError> {
        let now = self.timestamp_source.now_timestamp_seconds();
        let mut transaction = begin_write(&self.pool, "extend graph budget from pool").await?;
        let is_pending = Self::is_pending_in(&mut transaction, key, session_id).await?;
        if !is_pending {
            return Ok(PoolGrant::Settled);
        }
        let (limit, allotted) = Self::pool_in(&mut transaction, session_id).await?;
        let left = u64::try_from(limit - allotted).unwrap_or_default();
        // Bounded by the directive's call limit, so it fits.
        let calls = u64::try_from(request.additional_calls).unwrap_or(u64::MAX);
        if calls > left {
            return Ok(PoolGrant::Short { left });
        }
        SqliteGraphRepository::record_budget_extension_in(&mut transaction, request, now).await?;
        Self::allot_in(&mut transaction, session_id, calls).await?;
        Self::settle_in(
            &mut transaction,
            key,
            OrchestratorDirectiveState::Pending,
            OrchestratorDirectiveState::Applied,
            detail,
            now,
        )
        .await?;
        transaction.commit().await?;

        Ok(PoolGrant::Granted { left: left - calls })
    }

    async fn extend_session_call_pool(
        &self,
        session_id: &str,
        action_id: &str,
        additional_calls: u64,
    ) -> Result<bool, DbError> {
        let invalid = |reason: &str| DbError::InvalidData {
            entity: "session orchestration",
            reason: reason.to_string(),
        };
        let calls = i64::try_from(additional_calls)
            .ok()
            .filter(|calls| *calls > 0)
            .ok_or_else(|| invalid("add a positive number of provider calls"))?;
        let now = self.timestamp_source.now_timestamp_seconds();
        let mut transaction = begin_write(&self.pool, "extend session call pool").await?;
        let recorded = sqlx::query!(
            r#"
SELECT
    session_id AS "session_id!: String",
    additional_provider_call_count AS "calls!: i64"
FROM session_orchestration_pool_extension
WHERE id = ?
"#,
            action_id
        )
        .fetch_optional(&mut *transaction)
        .await?;
        if let Some(recorded) = recorded {
            if (recorded.session_id.as_str(), recorded.calls) != (session_id, calls) {
                return Err(invalid(
                    "pool extension identity was used for a different extension",
                ));
            }

            return Ok(false);
        }
        Self::pool_in(&mut transaction, session_id).await?;
        sqlx::query!(
            r"
INSERT INTO session_orchestration_pool_extension
    (id, session_id, additional_provider_call_count, created_at)
VALUES (?, ?, ?, ?)
",
            action_id,
            session_id,
            calls,
            now
        )
        .execute(&mut *transaction)
        .await?;
        sqlx::query!(
            r"
UPDATE session_orchestration
SET provider_call_pool_limit = provider_call_pool_limit + ?
WHERE session_id = ?
",
            calls,
            session_id
        )
        .execute(&mut *transaction)
        .await?;
        transaction.commit().await?;

        Ok(true)
    }

    async fn refuse_unsettled_orchestrator_directives(&self, detail: &str) -> Result<u64, DbError> {
        // A read first, so a start with nothing left behind writes nothing
        // that other processes watching the database would notice.
        let pending = sqlx::query_scalar!(
            r#"
SELECT COUNT(*) AS "count!: i64"
FROM session_orchestration_directive
WHERE state IN ('pending', 'awaiting_confirmation')
"#
        )
        .fetch_one(&self.pool)
        .await?;
        if pending == 0 {
            return Ok(0);
        }
        let now = self.timestamp_source.now_timestamp_seconds();
        let refused = sqlx::query!(
            r"
UPDATE session_orchestration_directive
SET state = 'refused', detail = ?, is_reported = 0, settled_at = ?
WHERE state IN ('pending', 'awaiting_confirmation')
",
            detail,
            now
        )
        .execute(&self.pool)
        .await?;

        Ok(refused.rows_affected())
    }
}
