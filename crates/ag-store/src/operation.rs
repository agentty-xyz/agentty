//! Session-operation persistence adapters and query helpers.

use std::sync::Arc;

use ag_worker::HEARTBEAT_STALL_WINDOW;
pub use ag_worker::{OperationRepository, SessionOperationRow};
use async_trait::async_trait;
use sqlx::SqlitePool;

use crate::timestamp::TimestampSource;
use crate::{DbError, DbResultExt, status};

/// A running session operation whose heartbeat is overdue.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct StalledOperationRow {
    /// Last liveness timestamp in Unix seconds.
    pub heartbeat_at: i64,
    /// Stable operation identifier.
    pub id: String,
    /// Persisted operation-kind discriminator.
    pub kind: String,
    /// Seconds since `heartbeat_at`, by the clock that wrote it.
    pub silent_seconds: i64,
}

/// Judges whether running session operations still report liveness.
#[async_trait]
pub trait OperationLivenessRepository: Send + Sync {
    /// Loads the running operations of `session_id` that reported no
    /// heartbeat for [`HEARTBEAT_STALL_WINDOW`], longest silent first.
    ///
    /// The store compares each heartbeat with its own timestamp source, the
    /// clock that wrote it, so the verdict never mixes clocks. It measures
    /// silence only: an operation that keeps reporting is never listed,
    /// however long it runs. Operations that never heartbeat by design, such
    /// as graph leases, are listed too; callers leave those out.
    async fn load_stalled_session_operations(
        &self,
        session_id: &str,
    ) -> Result<Vec<StalledOperationRow>, DbError>;
}

/// `SQLite` implementation of [`OperationRepository`] and
/// [`OperationLivenessRepository`].
#[derive(Clone)]
pub(crate) struct SqliteOperationRepository {
    pool: SqlitePool,
    timestamp_source: Arc<dyn TimestampSource>,
}

impl SqliteOperationRepository {
    /// Creates an operation repository backed by the provided pool.
    pub(crate) fn new(pool: SqlitePool, timestamp_source: Arc<dyn TimestampSource>) -> Self {
        Self {
            pool,
            timestamp_source,
        }
    }
}

#[async_trait]
impl OperationRepository<DbError> for SqliteOperationRepository {
    async fn fail_unfinished_session_operations(&self, reason: &str) -> Result<(), DbError> {
        let now = self.timestamp_source.now_timestamp_seconds();

        sqlx::query!(
            r"
UPDATE session_operation
SET status = 'failed',
    finished_at = ?,
    heartbeat_at = ?,
    last_error = ?,
    cancel_requested = 1
WHERE status IN ('queued', 'running')
",
            now,
            now,
            reason
        )
        .execute(&self.pool)
        .await
        .db_context("fail unfinished session operations")?;

        Ok(())
    }

    async fn is_cancel_requested_for_operation(&self, operation_id: &str) -> Result<bool, DbError> {
        let row = sqlx::query_as!(
            RequiredBoolValueRow,
            r#"
SELECT EXISTS(
    SELECT 1
    FROM session_operation
    WHERE id = ?
      AND cancel_requested = 1
      AND status IN ('queued', 'running')
) AS "value!: _"
"#,
            operation_id
        )
        .fetch_one(&self.pool)
        .await?;

        Ok(row.value)
    }

    async fn is_session_operation_unfinished(&self, operation_id: &str) -> Result<bool, DbError> {
        let row = sqlx::query_as!(
            RequiredBoolValueRow,
            r#"
SELECT EXISTS(
    SELECT 1
    FROM session_operation
    WHERE id = ?
      AND status IN ('queued', 'running')
) AS "value!: _"
"#,
            operation_id
        )
        .fetch_one(&self.pool)
        .await?;

        Ok(row.value)
    }

    async fn load_unfinished_session_operations(
        &self,
    ) -> Result<Vec<SessionOperationRow>, DbError> {
        let rows = sqlx::query_as!(
            SessionOperationRow,
            r#"
SELECT id AS "id!", session_id AS "session_id!", kind AS "kind!", status AS "status!",
       queued_at, started_at, finished_at,
       heartbeat_at, last_error,
       cancel_requested AS "cancel_requested: _"
FROM session_operation
WHERE status IN ('queued', 'running')
ORDER BY queued_at ASC, id ASC
            "#
        )
        .fetch_all(&self.pool)
        .await?;
        for row in &rows {
            status::validate_operation(&row.status)?;
        }

        Ok(rows)
    }

    async fn mark_session_operation_canceled(
        &self,
        operation_id: &str,
        reason: &str,
    ) -> Result<(), DbError> {
        let now = self.timestamp_source.now_timestamp_seconds();

        sqlx::query!(
            r"
UPDATE session_operation
SET status = 'canceled',
    finished_at = ?,
    heartbeat_at = ?,
    last_error = ?
WHERE id = ?
",
            now,
            now,
            reason,
            operation_id
        )
        .execute(&self.pool)
        .await?;

        Ok(())
    }

    async fn mark_session_operation_done(&self, operation_id: &str) -> Result<(), DbError> {
        let now = self.timestamp_source.now_timestamp_seconds();

        sqlx::query!(
            r"
UPDATE session_operation
SET status = CASE WHEN cancel_requested = 1 THEN 'canceled' ELSE 'done' END,
    finished_at = ?,
    heartbeat_at = ?,
    last_error = CASE WHEN cancel_requested = 1 THEN 'Canceled by user' ELSE NULL END
WHERE id = ?
",
            now,
            now,
            operation_id
        )
        .execute(&self.pool)
        .await?;

        Ok(())
    }

    async fn mark_session_operation_failed(
        &self,
        operation_id: &str,
        error: &str,
    ) -> Result<(), DbError> {
        let now = self.timestamp_source.now_timestamp_seconds();

        sqlx::query!(
            r"
UPDATE session_operation
SET status = CASE WHEN cancel_requested = 1 THEN 'canceled' ELSE 'failed' END,
    finished_at = ?,
    heartbeat_at = ?,
    last_error = ?
WHERE id = ?
",
            now,
            now,
            error,
            operation_id
        )
        .execute(&self.pool)
        .await?;

        Ok(())
    }

    async fn mark_session_operation_running(&self, operation_id: &str) -> Result<(), DbError> {
        let now = self.timestamp_source.now_timestamp_seconds();

        sqlx::query!(
            r"
UPDATE session_operation
SET status = 'running',
    started_at = COALESCE(started_at, ?),
    heartbeat_at = ?,
    last_error = NULL
WHERE id = ?
",
            now,
            now,
            operation_id
        )
        .execute(&self.pool)
        .await?;

        Ok(())
    }

    async fn heartbeat(&self, operation_id: &str) -> Result<(), DbError> {
        let now = self.timestamp_source.now_timestamp_seconds();
        sqlx::query!(
            "UPDATE session_operation SET heartbeat_at = ? WHERE id = ? AND status = 'running'",
            now,
            operation_id
        )
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    async fn claim_session_operation(
        &self,
        operation_id: &str,
        session_id: &str,
        kind: &str,
    ) -> Result<bool, DbError> {
        let queued_at = self.timestamp_source.now_timestamp_seconds();

        let claimed = sqlx::query!(
            r#"
INSERT INTO session_operation (id, session_id, kind, status, queued_at)
VALUES (?, ?, ?, 'queued', ?)
ON CONFLICT(id) DO UPDATE SET
    session_id = excluded.session_id,
    kind = excluded.kind,
    status = 'queued',
    queued_at = excluded.queued_at,
    started_at = NULL,
    finished_at = NULL,
    heartbeat_at = NULL,
    last_error = NULL,
    cancel_requested = 0
WHERE session_operation.status IN ('failed', 'canceled')
RETURNING id AS "id!: String"
"#,
            operation_id,
            session_id,
            kind,
            queued_at
        )
        .fetch_optional(&self.pool)
        .await
        .db_context("claim session operation")?;

        Ok(claimed.is_some())
    }

    async fn insert_session_operation(
        &self,
        operation_id: &str,
        session_id: &str,
        kind: &str,
    ) -> Result<(), DbError> {
        let queued_at = self.timestamp_source.now_timestamp_seconds();

        sqlx::query!(
            r"
INSERT INTO session_operation (id, session_id, kind, status, queued_at)
VALUES (?, ?, ?, 'queued', ?)
",
            operation_id,
            session_id,
            kind,
            queued_at
        )
        .execute(&self.pool)
        .await?;

        Ok(())
    }

    async fn set_session_operation_kind(
        &self,
        operation_id: &str,
        kind: &str,
    ) -> Result<(), DbError> {
        sqlx::query!(
            r"
UPDATE session_operation
SET kind = ?
WHERE id = ? AND status IN ('queued', 'running')
",
            kind,
            operation_id
        )
        .execute(&self.pool)
        .await?;

        Ok(())
    }

    async fn request_cancel_for_session_operations(&self, session_id: &str) -> Result<(), DbError> {
        sqlx::query!(
            r"
UPDATE session_operation
SET cancel_requested = 1
WHERE session_id = ?
  AND status IN ('queued', 'running')
",
            session_id
        )
        .execute(&self.pool)
        .await?;

        Ok(())
    }
}

#[async_trait]
impl OperationLivenessRepository for SqliteOperationRepository {
    async fn load_stalled_session_operations(
        &self,
        session_id: &str,
    ) -> Result<Vec<StalledOperationRow>, DbError> {
        let now = self.timestamp_source.now_timestamp_seconds();
        let window = i64::try_from(HEARTBEAT_STALL_WINDOW.as_secs()).unwrap_or(i64::MAX);

        let rows = sqlx::query_as!(
            StalledOperationRow,
            r#"
SELECT id AS "id!", kind AS "kind!", heartbeat_at AS "heartbeat_at!",
       ? - heartbeat_at AS "silent_seconds!: i64"
FROM session_operation
WHERE session_id = ?
  AND status = 'running'
  AND ? - heartbeat_at >= ?
ORDER BY heartbeat_at ASC, id ASC
"#,
            now,
            session_id,
            now,
            window
        )
        .fetch_all(&self.pool)
        .await?;

        Ok(rows)
    }
}

/// Row returned when loading one non-null boolean scalar value.
struct RequiredBoolValueRow {
    value: bool,
}

#[cfg(test)]
#[path = "operation_test.rs"]
mod tests;
