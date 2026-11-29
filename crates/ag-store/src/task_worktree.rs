//! Task worktree Env records: owners, bases, the per-session limit, and the
//! creation and removal progress that restart recovery reads.

use std::sync::Arc;

use ag_session::{TASK_WORKTREE_LIMIT, TaskWorktreeId};
use async_trait::async_trait;
use sqlx::{SqliteConnection, SqlitePool};

use crate::connection::begin_write;
use crate::{DbError, TimestampSource};

/// How far the host got in creating or removing a task worktree.
///
/// A crash can leave a worktree in any state, so each state names what the
/// host does next: recreate a `Creating` worktree from its base, keep a
/// `Ready` one with its commits, and finish removing a `Removing` one.
#[derive(Clone, Copy, Debug, Eq, PartialEq, sqlx::Type)]
#[sqlx(rename_all = "lowercase")]
pub enum TaskWorktreeState {
    /// The worktree may be missing or partly made.
    Creating,
    /// The worktree exists and may hold commits.
    Ready,
    /// The worktree is being removed and must not be used.
    Removing,
}

/// The graph node that reserved a task worktree and is the only node that
/// may create it.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct TaskWorktreeOwner {
    /// Graph of the owning node.
    pub graph_id: String,
    /// Top-level node that works in the worktree.
    pub node_id: String,
}

/// One recorded task worktree.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct TaskWorktreeRow {
    /// Commit the worktree branch starts from, fixed once when the host
    /// creates the worktree; always set once the worktree is ready.
    pub base_commit: Option<String>,
    /// Branch the worktree starts from, resolved to `base_commit` when the
    /// host creates it; `None` only for records older than graph owners.
    pub base_ref: Option<String>,
    /// Reservation timestamp in Unix seconds.
    pub created_at: i64,
    /// Owning session and worktree identity.
    pub id: TaskWorktreeId,
    /// Graph node that reserved the worktree; `None` only for records older
    /// than graph owners.
    pub owner: Option<TaskWorktreeOwner>,
    /// Creation or removal progress.
    pub state: TaskWorktreeState,
    /// Last state change in Unix seconds.
    pub updated_at: i64,
}

/// Outcome of reserving a task worktree.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum TaskWorktreeReservation {
    /// The record exists in [`TaskWorktreeState::Creating`].
    Reserved,
    /// The session already keeps [`TASK_WORKTREE_LIMIT`] task worktrees.
    LimitReached,
    /// The recorded worktree derives the same branch and directory names
    /// from another identifier, so both would share one checkout.
    NameTaken(Box<TaskWorktreeRow>),
}

/// Persistence boundary for task worktree Envs.
///
/// Records only track progress; hosts create and remove the directories and
/// branches. Deleting a session deletes its records, so hosts read them
/// before deleting the session. Graph claims reserve the worktrees their
/// nodes work in under the same rules as [`Self::reserve_task_worktree`].
#[cfg_attr(any(test, feature = "test-utils"), mockall::automock)]
#[async_trait]
pub trait TaskWorktreeRepository: Send + Sync {
    /// Records a new worktree that `owner` creates from `base_ref`, unless
    /// its session already keeps [`TASK_WORKTREE_LIMIT`] of them. Worktrees
    /// being created or removed count toward the limit because they still
    /// use disk space. Names derive from shortened identifiers, so a
    /// different identifier whose names match a kept worktree is refused.
    ///
    /// # Errors
    /// Fails when the session is missing, the identity already exists, or
    /// the identifier, owner, or base branch is blank.
    async fn reserve_task_worktree(
        &self,
        id: &TaskWorktreeId,
        owner: &TaskWorktreeOwner,
        base_ref: &str,
    ) -> Result<TaskWorktreeReservation, DbError>;

    /// Loads one worktree's record, or `None` when it has none.
    async fn load_task_worktree(
        &self,
        id: &TaskWorktreeId,
    ) -> Result<Option<TaskWorktreeRow>, DbError>;

    /// Records `base_commit` as the commit a worktree still being created
    /// starts from, unless one is recorded already, and returns the
    /// recorded commit: the first write wins, so a retried creation starts
    /// from the same commit. Returns `None` when the record is missing or
    /// no longer being created.
    ///
    /// # Errors
    /// Fails when `base_commit` is blank or the record cannot be written.
    async fn fix_task_worktree_base(
        &self,
        id: &TaskWorktreeId,
        base_commit: &str,
    ) -> Result<Option<String>, DbError>;

    /// Marks a created worktree ready. Returns `false` when the record is
    /// missing, has no base commit, or removal has already begun, so the
    /// host must not use it.
    async fn mark_task_worktree_ready(&self, id: &TaskWorktreeId) -> Result<bool, DbError>;

    /// Moves a worktree to [`TaskWorktreeState::Removing`] before the host
    /// deletes its directory and branch, also when retrying a removal.
    /// Returns `false` when no record exists.
    async fn begin_task_worktree_removal(&self, id: &TaskWorktreeId) -> Result<bool, DbError>;

    /// Deletes a record after its directory and branch are gone; a missing
    /// record is a no-op.
    async fn delete_task_worktree(&self, id: &TaskWorktreeId) -> Result<(), DbError>;

    /// Lists one session's task worktrees in reservation order.
    async fn list_task_worktrees(&self, session_id: &str) -> Result<Vec<TaskWorktreeRow>, DbError>;
}

/// `SQLite` implementation of [`TaskWorktreeRepository`].
#[derive(Clone)]
pub(crate) struct SqliteTaskWorktreeRepository {
    pool: SqlitePool,
    timestamp_source: Arc<dyn TimestampSource>,
}

impl SqliteTaskWorktreeRepository {
    /// Creates a task worktree repository backed by the provided pool and
    /// timestamp source.
    pub(crate) fn new(pool: SqlitePool, timestamp_source: Arc<dyn TimestampSource>) -> Self {
        Self {
            pool,
            timestamp_source,
        }
    }

    /// Checks inside the caller's transaction whether `id`, which has no
    /// record yet, may be reserved: returns
    /// [`TaskWorktreeReservation::Reserved`] when [`Self::insert_reserved`]
    /// may record it, or the reason it may not.
    pub(crate) async fn check_reservation(
        connection: &mut SqliteConnection,
        id: &TaskWorktreeId,
    ) -> Result<TaskWorktreeReservation, DbError> {
        let kept = Self::list_in(connection, id.session_id.as_str()).await?;
        if kept.len() >= TASK_WORKTREE_LIMIT {
            return Ok(TaskWorktreeReservation::LimitReached);
        }
        // An identical identifier is left to the primary key to reject.
        let directory_name = id.directory_name();
        if let Some(taken) = kept.into_iter().find(|row| {
            row.id.worktree_id != id.worktree_id && row.id.directory_name() == directory_name
        }) {
            return Ok(TaskWorktreeReservation::NameTaken(Box::new(taken)));
        }

        Ok(TaskWorktreeReservation::Reserved)
    }

    /// Records `id` as created by `owner` from `base_ref` inside the
    /// caller's write transaction, after [`Self::check_reservation`]
    /// allowed it.
    pub(crate) async fn insert_reserved(
        connection: &mut SqliteConnection,
        id: &TaskWorktreeId,
        owner: &TaskWorktreeOwner,
        base_ref: &str,
        now: i64,
    ) -> Result<(), DbError> {
        let session_id = id.session_id.as_str();
        sqlx::query!(
            r"
INSERT INTO task_worktree (session_id, id, graph_id, node_id, base_ref, state, created_at, updated_at)
VALUES (?, ?, ?, ?, ?, 'creating', ?, ?)
",
            session_id,
            id.worktree_id,
            owner.graph_id,
            owner.node_id,
            base_ref,
            now,
            now
        )
        .execute(connection)
        .await?;

        Ok(())
    }

    /// Loads one record inside the caller's transaction.
    pub(crate) async fn load_in(
        connection: &mut SqliteConnection,
        id: &TaskWorktreeId,
    ) -> Result<Option<TaskWorktreeRow>, DbError> {
        let session_id = id.session_id.as_str();
        let row = sqlx::query!(
            r#"
SELECT session_id AS "session_id!: String",
       id AS "id!: String",
       graph_id,
       node_id,
       base_ref,
       base_commit,
       state AS "state: TaskWorktreeState",
       created_at,
       updated_at
FROM task_worktree
WHERE session_id = ? AND id = ?
"#,
            session_id,
            id.worktree_id
        )
        .fetch_optional(connection)
        .await?;

        Ok(row.map(|row| {
            Self::row(
                (row.session_id, row.id),
                (row.graph_id, row.node_id),
                (row.base_ref, row.base_commit),
                row.state,
                (row.created_at, row.updated_at),
            )
        }))
    }

    /// Lists one session's records inside the caller's transaction, in
    /// reservation order.
    pub(crate) async fn list_in(
        connection: &mut SqliteConnection,
        session_id: &str,
    ) -> Result<Vec<TaskWorktreeRow>, DbError> {
        let rows = sqlx::query!(
            r#"
SELECT session_id AS "session_id!: String",
       id AS "id!: String",
       graph_id,
       node_id,
       base_ref,
       base_commit,
       state AS "state: TaskWorktreeState",
       created_at,
       updated_at
FROM task_worktree
WHERE session_id = ?
ORDER BY created_at, id
"#,
            session_id
        )
        .fetch_all(connection)
        .await?;

        Ok(rows
            .into_iter()
            .map(|row| {
                Self::row(
                    (row.session_id, row.id),
                    (row.graph_id, row.node_id),
                    (row.base_ref, row.base_commit),
                    row.state,
                    (row.created_at, row.updated_at),
                )
            })
            .collect())
    }

    /// Assembles one record from its columns; the schema keeps the owner's
    /// graph and node both set or both empty.
    fn row(
        (session_id, worktree_id): (String, String),
        (graph_id, node_id): (Option<String>, Option<String>),
        (base_ref, base_commit): (Option<String>, Option<String>),
        state: TaskWorktreeState,
        (created_at, updated_at): (i64, i64),
    ) -> TaskWorktreeRow {
        TaskWorktreeRow {
            base_commit,
            base_ref,
            created_at,
            id: TaskWorktreeId {
                session_id: session_id.into(),
                worktree_id,
            },
            owner: graph_id
                .zip(node_id)
                .map(|(graph_id, node_id)| TaskWorktreeOwner { graph_id, node_id }),
            state,
            updated_at,
        }
    }
}

#[async_trait]
impl TaskWorktreeRepository for SqliteTaskWorktreeRepository {
    async fn reserve_task_worktree(
        &self,
        id: &TaskWorktreeId,
        owner: &TaskWorktreeOwner,
        base_ref: &str,
    ) -> Result<TaskWorktreeReservation, DbError> {
        let mut transaction = begin_write(&self.pool, "reserve_task_worktree").await?;
        let reservation = Self::check_reservation(&mut transaction, id).await?;
        if reservation != TaskWorktreeReservation::Reserved {
            return Ok(reservation);
        }
        let now = self.timestamp_source.now_timestamp_seconds();
        Self::insert_reserved(&mut transaction, id, owner, base_ref, now).await?;
        transaction.commit().await?;

        Ok(TaskWorktreeReservation::Reserved)
    }

    async fn load_task_worktree(
        &self,
        id: &TaskWorktreeId,
    ) -> Result<Option<TaskWorktreeRow>, DbError> {
        let mut connection = self.pool.acquire().await?;

        Self::load_in(&mut connection, id).await
    }

    async fn fix_task_worktree_base(
        &self,
        id: &TaskWorktreeId,
        base_commit: &str,
    ) -> Result<Option<String>, DbError> {
        let session_id = id.session_id.as_str();
        let updated_at = self.timestamp_source.now_timestamp_seconds();
        let mut transaction = begin_write(&self.pool, "fix_task_worktree_base").await?;
        sqlx::query!(
            r"
UPDATE task_worktree
SET base_commit = ?, updated_at = ?
WHERE session_id = ? AND id = ? AND state = 'creating' AND base_commit IS NULL
",
            base_commit,
            updated_at,
            session_id,
            id.worktree_id
        )
        .execute(&mut *transaction)
        .await?;
        let recorded = sqlx::query_scalar!(
            r"
SELECT base_commit
FROM task_worktree
WHERE session_id = ? AND id = ? AND state = 'creating'
",
            session_id,
            id.worktree_id
        )
        .fetch_optional(&mut *transaction)
        .await?
        .flatten();
        transaction.commit().await?;

        Ok(recorded)
    }

    async fn mark_task_worktree_ready(&self, id: &TaskWorktreeId) -> Result<bool, DbError> {
        let session_id = id.session_id.as_str();
        let updated_at = self.timestamp_source.now_timestamp_seconds();
        let result = sqlx::query!(
            r"
UPDATE task_worktree
SET state = 'ready', updated_at = ?
WHERE session_id = ? AND id = ? AND state = 'creating' AND base_commit IS NOT NULL
",
            updated_at,
            session_id,
            id.worktree_id
        )
        .execute(&self.pool)
        .await?;

        Ok(result.rows_affected() > 0)
    }

    async fn begin_task_worktree_removal(&self, id: &TaskWorktreeId) -> Result<bool, DbError> {
        let session_id = id.session_id.as_str();
        let updated_at = self.timestamp_source.now_timestamp_seconds();
        let result = sqlx::query!(
            r"
UPDATE task_worktree
SET state = 'removing', updated_at = ?
WHERE session_id = ? AND id = ?
",
            updated_at,
            session_id,
            id.worktree_id
        )
        .execute(&self.pool)
        .await?;

        Ok(result.rows_affected() > 0)
    }

    async fn delete_task_worktree(&self, id: &TaskWorktreeId) -> Result<(), DbError> {
        let session_id = id.session_id.as_str();
        sqlx::query!(
            r"
DELETE FROM task_worktree
WHERE session_id = ? AND id = ?
",
            session_id,
            id.worktree_id
        )
        .execute(&self.pool)
        .await?;

        Ok(())
    }

    async fn list_task_worktrees(&self, session_id: &str) -> Result<Vec<TaskWorktreeRow>, DbError> {
        let mut connection = self.pool.acquire().await?;

        Self::list_in(&mut connection, session_id).await
    }
}

#[cfg(test)]
#[path = "task_worktree_test.rs"]
mod tests;
