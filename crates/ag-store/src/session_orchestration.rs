//! Sessions whose chat turns orchestrate their execution graphs.

use async_trait::async_trait;
use sqlx::SqlitePool;

use crate::DbError;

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

/// Persistence boundary for session orchestration.
///
/// The row is created only inside the approval of a session's graph
/// proposal, so this boundary only reads it. Deleting a session deletes it.
#[async_trait]
pub trait SessionOrchestrationRepository: Send + Sync {
    /// Reads the orchestration state of `session_id`, or `None` when the
    /// session never approved a graph proposal.
    async fn load_session_orchestration(
        &self,
        session_id: &str,
    ) -> Result<Option<SessionOrchestration>, DbError>;
}

/// `SQLite` implementation of [`SessionOrchestrationRepository`].
#[derive(Clone)]
pub(crate) struct SqliteSessionOrchestrationRepository {
    pool: SqlitePool,
}

impl SqliteSessionOrchestrationRepository {
    /// Creates a session orchestration repository backed by `pool`.
    pub(crate) fn new(pool: SqlitePool) -> Self {
        Self { pool }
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
}
