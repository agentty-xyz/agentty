//! Commands the user approved to run outside the native sandbox, by session.

use std::collections::BTreeSet;

use ag_contracts::SandboxEscapeScope;
use async_trait::async_trait;
use sqlx::SqlitePool;

use crate::DbError;
use crate::connection::begin_write;

/// Persistence boundary for sandbox-escape approvals.
///
/// Deleting a session deletes its approvals.
#[async_trait]
pub trait SandboxEscapeRepository: Send + Sync {
    /// Approves the exact shell `command` for `session_id` with `scope`. A
    /// session-wide approval stays session-wide when a next-turn approval
    /// of the same command follows.
    ///
    /// # Errors
    /// Fails when the session is missing or the command is blank.
    async fn approve_sandbox_escape(
        &self,
        session_id: &str,
        command: &str,
        scope: SandboxEscapeScope,
    ) -> Result<(), DbError>;

    /// Removes any approval of the exact shell `command` for `session_id`,
    /// whatever its scope, so a later answer that keeps the command in the
    /// sandbox wins over an earlier one that approved it.
    async fn revoke_sandbox_escape(&self, session_id: &str, command: &str) -> Result<(), DbError>;

    /// Returns the commands approved for the session's turn about to start
    /// and removes its next-turn approvals, so each serves one turn.
    async fn take_sandbox_escapes(&self, session_id: &str) -> Result<BTreeSet<String>, DbError>;
}

/// `SQLite` implementation of [`SandboxEscapeRepository`].
#[derive(Clone)]
pub(crate) struct SqliteSandboxEscapeRepository {
    pool: SqlitePool,
}

impl SqliteSandboxEscapeRepository {
    /// Creates a sandbox-escape repository backed by `pool`.
    pub(crate) fn new(pool: SqlitePool) -> Self {
        Self { pool }
    }
}

#[async_trait]
impl SandboxEscapeRepository for SqliteSandboxEscapeRepository {
    async fn approve_sandbox_escape(
        &self,
        session_id: &str,
        command: &str,
        scope: SandboxEscapeScope,
    ) -> Result<(), DbError> {
        let scope = match scope {
            SandboxEscapeScope::NextTurn => "next_turn",
            SandboxEscapeScope::Session => "session",
        };
        sqlx::query!(
            r"
INSERT INTO session_sandbox_escape (session_id, command, scope)
VALUES (?, ?, ?)
ON CONFLICT (session_id, command) DO UPDATE
SET scope = 'session'
WHERE excluded.scope = 'session'
",
            session_id,
            command,
            scope
        )
        .execute(&self.pool)
        .await?;

        Ok(())
    }

    async fn revoke_sandbox_escape(&self, session_id: &str, command: &str) -> Result<(), DbError> {
        sqlx::query!(
            r"
DELETE FROM session_sandbox_escape
WHERE session_id = ? AND command = ?
",
            session_id,
            command
        )
        .execute(&self.pool)
        .await?;

        Ok(())
    }

    async fn take_sandbox_escapes(&self, session_id: &str) -> Result<BTreeSet<String>, DbError> {
        let mut transaction = begin_write(&self.pool, "take_sandbox_escapes").await?;
        let commands = sqlx::query_scalar!(
            r"
SELECT command
FROM session_sandbox_escape
WHERE session_id = ?
",
            session_id
        )
        .fetch_all(&mut *transaction)
        .await?;
        sqlx::query!(
            r"
DELETE FROM session_sandbox_escape
WHERE session_id = ? AND scope = 'next_turn'
",
            session_id
        )
        .execute(&mut *transaction)
        .await?;
        transaction.commit().await?;

        Ok(commands.into_iter().collect())
    }
}

#[cfg(test)]
#[path = "sandbox_escape_test.rs"]
mod tests;
