//! Transactional session-snapshot persistence store.

use std::sync::Arc;

use sqlx::SqlitePool;

use crate::connection::begin_write;
use crate::session::ForkSessionSnapshot;
use crate::timestamp::TimestampSource;
use crate::{DbError, DbResultExt, status};

const FORK_SESSION_SNAPSHOT: &str = "fork session snapshot";

/// Internal store that owns cross-table fork snapshot transactions.
#[derive(Clone)]
pub(super) struct SessionSnapshotStore {
    pool: SqlitePool,
    timestamp_source: Arc<dyn TimestampSource>,
}

impl SessionSnapshotStore {
    /// Creates a snapshot store backed by one pool and timestamp source.
    pub(super) fn new(pool: SqlitePool, timestamp_source: Arc<dyn TimestampSource>) -> Self {
        Self {
            pool,
            timestamp_source,
        }
    }

    /// Forks durable session state while clearing source-specific linkage.
    pub(super) async fn fork(
        &self,
        snapshot: ForkSessionSnapshot<'_>,
        start_ref: Option<&str>,
    ) -> Result<(), DbError> {
        let ForkSessionSnapshot {
            new_session_id,
            source_session_id,
            status,
        } = snapshot;
        status::validate_session(status)?;
        let now = self.timestamp_source.now_timestamp_seconds();
        let mut transaction = begin_write(&self.pool, FORK_SESSION_SNAPSHOT).await?;
        let insert_result = sqlx::query(
            r"
INSERT INTO session (
    id, agent, model, base_branch, status, project_id, prompt,
    title, reasoning_level, response_style, speed_mode, added_lines, deleted_lines, has_diff, size,
    input_tokens, output_tokens, is_draft,
    provider_conversation_id,
    app_server_instruction_provider_conversation_id, questions, published_upstream_ref,
    merged_commit_hash, focused_review_text, focused_review_diff_hash,
    in_progress_total_seconds, in_progress_started_at,
    created_at, updated_at
)
SELECT ?, agent, model, base_branch, ?, project_id, prompt,
       title, reasoning_level, response_style, speed_mode, 0, 0, NULL, 'XS', 0, 0, 0,
       NULL, NULL, NULL, NULL, NULL, NULL, NULL, 0, NULL,
       ?, ?
FROM session
WHERE id = ?
",
        )
        .bind(new_session_id)
        .bind(status)
        .bind(now)
        .bind(now)
        .bind(source_session_id)
        .execute(&mut *transaction)
        .await
        .db_context(FORK_SESSION_SNAPSHOT)?;
        if insert_result.rows_affected() != 1 {
            return Err(DbError::QueryContext {
                operation: FORK_SESSION_SNAPSHOT,
                source: sqlx::Error::RowNotFound,
            });
        }

        sqlx::query!(
            r#"
INSERT INTO session_message (session_id, position, kind, content, created_at)
SELECT ?, position, kind, content, created_at
FROM session_message
WHERE session_id = ?
ORDER BY position, id
"#,
            new_session_id,
            source_session_id,
        )
        .execute(&mut *transaction)
        .await
        .db_context(FORK_SESSION_SNAPSHOT)?;

        // A fork continues the work of its source's task without taking a
        // task or claim of its own, so it keeps only the task's milestone and
        // context.
        sqlx::query!(
            r"
INSERT INTO session_platform_task (
    session_id, state, platform_url, title, brief, milestone_number, milestone_title,
    milestone_goal, task_context_json
)
SELECT ?, 'resolved', platform_url, title, brief, milestone_number, milestone_title,
       milestone_goal, task_context_json
FROM session_platform_task
WHERE session_id = ? AND state = 'resolved'
      AND ((milestone_number IS NOT NULL AND milestone_title IS NOT NULL)
           OR task_context_json IS NOT NULL)
",
            new_session_id,
            source_session_id,
        )
        .execute(&mut *transaction)
        .await
        .db_context(FORK_SESSION_SNAPSHOT)?;

        if let Some(start_ref) = start_ref {
            sqlx::query(
                "INSERT INTO session_preparation (session_id, state, start_ref) VALUES (?, \
                 'preparing', ?)",
            )
            .bind(new_session_id)
            .bind(start_ref)
            .execute(&mut *transaction)
            .await
            .db_context(FORK_SESSION_SNAPSHOT)?;
        }

        transaction
            .commit()
            .await
            .db_context(FORK_SESSION_SNAPSHOT)?;

        Ok(())
    }
}

#[cfg(test)]
#[path = "session_snapshot_test.rs"]
mod tests;
