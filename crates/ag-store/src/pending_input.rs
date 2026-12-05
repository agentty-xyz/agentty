//! Input the user wrote for a session and has not sent yet: the composer
//! draft and the chat prompts queued behind a running turn.

use async_trait::async_trait;
use sqlx::SqlitePool;

use crate::DbError;
use crate::connection::begin_write;

/// One session's saved composer draft.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ComposerDraftRow {
    /// Cursor position in characters from the start of `text`.
    pub cursor: i64,
    /// Session the draft belongs to.
    pub session_id: String,
    /// Unsent composer text; never empty.
    pub text: String,
}

/// Persistence boundary for unsent session input.
///
/// Deleting a session deletes its draft and its queued prompts.
#[async_trait]
pub trait PendingInputRepository: Send + Sync {
    /// Saves the composer draft of `session_id`, replacing any earlier one.
    /// Empty `text` removes the draft instead.
    ///
    /// # Errors
    /// Fails when the session is missing or the write fails.
    async fn save_composer_draft(
        &self,
        session_id: &str,
        text: &str,
        cursor: i64,
    ) -> Result<(), DbError>;

    /// Returns every saved composer draft.
    async fn load_composer_drafts(&self) -> Result<Vec<ComposerDraftRow>, DbError>;

    /// Replaces the queued prompts of `session_id` with `prompts`, oldest
    /// first. An empty slice removes them all.
    ///
    /// # Errors
    /// Fails when the session is missing or the write fails.
    async fn replace_queued_messages(
        &self,
        session_id: &str,
        prompts: &[String],
    ) -> Result<(), DbError>;

    /// Returns the queued prompts of `session_id`, oldest first.
    async fn load_queued_messages(&self, session_id: &str) -> Result<Vec<String>, DbError>;
}

/// `SQLite` implementation of [`PendingInputRepository`].
#[derive(Clone)]
pub(crate) struct SqlitePendingInputRepository {
    pool: SqlitePool,
}

impl SqlitePendingInputRepository {
    /// Creates a pending-input repository backed by `pool`.
    pub(crate) fn new(pool: SqlitePool) -> Self {
        Self { pool }
    }
}

#[async_trait]
impl PendingInputRepository for SqlitePendingInputRepository {
    async fn save_composer_draft(
        &self,
        session_id: &str,
        text: &str,
        cursor: i64,
    ) -> Result<(), DbError> {
        if text.is_empty() {
            sqlx::query!(
                r"
DELETE FROM session_composer_draft
WHERE session_id = ?
",
                session_id
            )
            .execute(&self.pool)
            .await?;

            return Ok(());
        }

        sqlx::query!(
            r"
INSERT INTO session_composer_draft (session_id, text, cursor)
VALUES (?, ?, ?)
ON CONFLICT (session_id) DO UPDATE
SET text = excluded.text, cursor = excluded.cursor
",
            session_id,
            text,
            cursor
        )
        .execute(&self.pool)
        .await?;

        Ok(())
    }

    async fn load_composer_drafts(&self) -> Result<Vec<ComposerDraftRow>, DbError> {
        let rows = sqlx::query_as!(
            ComposerDraftRow,
            r#"
SELECT session_id AS "session_id!", text, cursor
FROM session_composer_draft
ORDER BY session_id
"#
        )
        .fetch_all(&self.pool)
        .await?;

        Ok(rows)
    }

    async fn replace_queued_messages(
        &self,
        session_id: &str,
        prompts: &[String],
    ) -> Result<(), DbError> {
        let mut transaction = begin_write(&self.pool, "replace_queued_messages").await?;
        sqlx::query!(
            r"
DELETE FROM session_queued_message
WHERE session_id = ?
",
            session_id
        )
        .execute(&mut *transaction)
        .await?;
        for (position, prompt) in (0_i64..).zip(prompts) {
            sqlx::query!(
                r"
INSERT INTO session_queued_message (session_id, position, prompt)
VALUES (?, ?, ?)
",
                session_id,
                position,
                prompt
            )
            .execute(&mut *transaction)
            .await?;
        }
        transaction.commit().await?;

        Ok(())
    }

    async fn load_queued_messages(&self, session_id: &str) -> Result<Vec<String>, DbError> {
        let prompts = sqlx::query_scalar!(
            r"
SELECT prompt
FROM session_queued_message
WHERE session_id = ?
ORDER BY position
",
            session_id
        )
        .fetch_all(&self.pool)
        .await?;

        Ok(prompts)
    }
}

#[cfg(test)]
#[path = "pending_input_test.rs"]
mod tests;
