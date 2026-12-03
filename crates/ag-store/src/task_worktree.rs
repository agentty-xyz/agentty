//! Task worktree Env records: owners, bases, the per-session limit, and the
//! creation, removal, and restack progress that restart recovery reads.

use std::sync::Arc;

use ag_session::{EnvId, GraphExecutionRef, TASK_WORKTREE_LIMIT, TaskWorktreeId};
use ag_worker::GraphEnvDemand;
use async_trait::async_trait;
use sqlx::{SqliteConnection, SqlitePool};

use crate::connection::begin_write;
use crate::execution_graph::SqliteGraphRepository;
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

/// A restack in progress: the branch head and the base a ready task
/// worktree had before the host began moving its branch onto a new base.
///
/// The record already names the new base while this is stored, so a crash
/// mid-restack leaves both ends: recovery finishes the restack when the
/// branch was rebased, and otherwise puts the old base back.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct TaskWorktreeRestack {
    /// Commit the worktree branch pointed at before the rebase.
    pub from_commit: String,
    /// Base branch before the restack.
    pub from_base_ref: String,
    /// Base commit before the restack, the old base the rebase replays
    /// the branch's commits from.
    pub from_base_commit: String,
}

impl TaskWorktreeRestack {
    /// Reads the restack columns, which the schema keeps all set or all
    /// empty.
    fn from_columns(
        from_commit: Option<String>,
        from_base_ref: Option<String>,
        from_base_commit: Option<String>,
    ) -> Option<Self> {
        Some(Self {
            from_commit: from_commit?,
            from_base_ref: from_base_ref?,
            from_base_commit: from_base_commit?,
        })
    }
}

/// One recorded task worktree.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct TaskWorktreeRow {
    /// Commit the worktree branch starts from, fixed when the host creates
    /// the worktree and moved only by a restack; always set once the
    /// worktree is ready.
    pub base_commit: Option<String>,
    /// Branch the worktree starts from, resolved to `base_commit` when the
    /// host creates it and moved only by a restack; `None` only for records
    /// older than graph owners.
    pub base_ref: Option<String>,
    /// Reservation timestamp in Unix seconds.
    pub created_at: i64,
    /// Owning session and worktree identity.
    pub id: TaskWorktreeId,
    /// Graph node that reserved the worktree; `None` only for records older
    /// than graph owners.
    pub owner: Option<TaskWorktreeOwner>,
    /// The restack in progress, whose new base `base_ref` and `base_commit`
    /// already name; `None` when no restack is in progress.
    pub restack: Option<TaskWorktreeRestack>,
    /// What the host last measured the worktree to take, or `None` before
    /// it measured a ready worktree.
    pub size: Option<TaskWorktreeSize>,
    /// Creation or removal progress.
    pub state: TaskWorktreeState,
    /// Last state change in Unix seconds.
    pub updated_at: i64,
}

/// What a task worktree takes on disk, as the host measured it.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct TaskWorktreeSize {
    /// Bytes counted.
    pub bytes: u64,
    /// Whether the host stopped counting early, so the worktree takes at
    /// least `bytes`.
    pub is_lower_bound: bool,
}

impl TaskWorktreeSize {
    /// Reads the size columns; a size the schema forbids reads as none.
    fn from_columns(bytes: Option<i64>, is_lower_bound: bool) -> Option<Self> {
        Some(Self {
            bytes: u64::try_from(bytes?).ok()?,
            is_lower_bound,
        })
    }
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

/// Outcome of retiring a task worktree before its host removes it.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum TaskWorktreeRetirement {
    /// The record is now [`TaskWorktreeState::Removing`]; this is the record
    /// as it was before, so the host can reinstate it.
    Retired(Box<TaskWorktreeRow>),
    /// A queued or running graph node execution works in the worktree, or
    /// a restack of its branch is in progress, so it stays.
    Busy,
    /// The owner is no longer parked on the execution the check names: it
    /// was retried, continued, or replaced.
    Changed,
    /// The worktree has no record.
    Missing,
    /// These unstarted nodes of the session's current graph revisions still
    /// need the worktree, so it stays.
    Needed(Vec<String>),
}

/// What must still hold, beyond no execution working in the worktree, for a
/// worktree to retire.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum TaskWorktreeRetirementCheck {
    /// Nothing more: the worktree goes whatever its graph does next.
    Unconditional,
    /// The owner is still parked on `execution`, its latest execution or
    /// none, and no unstarted node of a current graph revision of the
    /// session needs the worktree; an expansion may have added one.
    OwnerParked {
        /// The owner's latest execution when the host decided.
        execution: Option<GraphExecutionRef>,
    },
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

    /// Moves a worktree to [`TaskWorktreeState::Removing`] unless a queued or
    /// running graph node execution works in it, a restack is in progress,
    /// or `check` fails, in the
    /// writer transaction graph claims and expansions take: a claim either
    /// precedes the retirement, which then sees its execution, or follows
    /// it and finds the worktree being removed, and an expansion's new
    /// nodes are either counted or blocked. Retiring a worktree being
    /// removed again succeeds.
    ///
    /// # Errors
    /// Fails when the records or graphs cannot be read or written.
    async fn retire_task_worktree(
        &self,
        id: &TaskWorktreeId,
        check: &TaskWorktreeRetirementCheck,
    ) -> Result<TaskWorktreeRetirement, DbError>;

    /// Returns a retired worktree to the state `row` records, when the host
    /// found it holds work it may not discard. Returns `false` when the
    /// record is gone or no longer being removed.
    ///
    /// # Errors
    /// Fails when the record cannot be written.
    async fn reinstate_task_worktree(&self, row: &TaskWorktreeRow) -> Result<bool, DbError>;

    /// Lists the sessions that keep task worktrees, in identifier order.
    ///
    /// # Errors
    /// Fails when the records cannot be read.
    async fn list_task_worktree_sessions(&self) -> Result<Vec<String>, DbError>;

    /// Deletes a record after its directory and branch are gone; a missing
    /// record is a no-op.
    async fn delete_task_worktree(&self, id: &TaskWorktreeId) -> Result<(), DbError>;

    /// Lists one session's task worktrees in reservation order.
    async fn list_task_worktrees(&self, session_id: &str) -> Result<Vec<TaskWorktreeRow>, DbError>;

    /// Lists the sessions that keep a ready task worktree not measured yet,
    /// in identifier order: of the project of `session_id` when given, of
    /// every project otherwise.
    ///
    /// # Errors
    /// Fails when the records cannot be read.
    async fn list_unmeasured_task_worktree_sessions(
        &self,
        session_id: Option<String>,
    ) -> Result<Vec<String>, DbError>;

    /// Records `size` as what a ready worktree takes. Returns `false` when
    /// the record is missing or not ready, such as one a removal began
    /// while the host measured it.
    ///
    /// # Errors
    /// Fails when the size does not fit the schema or the record cannot be
    /// written.
    async fn record_task_worktree_size(
        &self,
        id: &TaskWorktreeId,
        size: TaskWorktreeSize,
    ) -> Result<bool, DbError>;

    /// Records `restack` and moves a ready worktree's base to `onto_ref` at
    /// `onto_commit` in one write, before the host rebases its branch:
    /// once this returns, a commit the host makes on the branch already
    /// belongs to the new base, and a crash leaves the old head and base to
    /// recover from. Returns `false`, changing nothing, when the record is
    /// missing or not ready, already stores a restack, or no longer has the
    /// base `restack` says the host read.
    ///
    /// # Errors
    /// Fails when the record matches but `restack.from_commit`, `onto_ref`,
    /// or `onto_commit` is blank, or the record cannot be written.
    async fn begin_task_worktree_restack(
        &self,
        id: &TaskWorktreeId,
        restack: &TaskWorktreeRestack,
        onto_ref: &str,
        onto_commit: &str,
    ) -> Result<bool, DbError>;

    /// Clears the stored restack once the branch is rebased onto the new
    /// base, which the record keeps. Returns `false` when the record is
    /// missing or stores no restack.
    ///
    /// # Errors
    /// Fails when the record cannot be written.
    async fn finish_task_worktree_restack(&self, id: &TaskWorktreeId) -> Result<bool, DbError>;

    /// Puts back the base the stored restack moved from, exactly as it was,
    /// and clears the restack, when the branch stays on its old base.
    /// Returns `false` when the record is missing or stores no restack.
    ///
    /// # Errors
    /// Fails when the record cannot be written.
    async fn abandon_task_worktree_restack(&self, id: &TaskWorktreeId) -> Result<bool, DbError>;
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
       restack_from_commit,
       restack_from_base_ref,
       restack_from_base_commit,
       size_bytes,
       is_size_lower_bound AS "is_size_lower_bound: bool",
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
                TaskWorktreeRestack::from_columns(
                    row.restack_from_commit,
                    row.restack_from_base_ref,
                    row.restack_from_base_commit,
                ),
                TaskWorktreeSize::from_columns(row.size_bytes, row.is_size_lower_bound),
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
       restack_from_commit,
       restack_from_base_ref,
       restack_from_base_commit,
       size_bytes,
       is_size_lower_bound AS "is_size_lower_bound: bool",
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
                    TaskWorktreeRestack::from_columns(
                        row.restack_from_commit,
                        row.restack_from_base_ref,
                        row.restack_from_base_commit,
                    ),
                    TaskWorktreeSize::from_columns(row.size_bytes, row.is_size_lower_bound),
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
        restack: Option<TaskWorktreeRestack>,
        size: Option<TaskWorktreeSize>,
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
            restack,
            size,
            state,
            updated_at,
        }
    }

    /// Returns what the task worktrees of the project of `session_id`
    /// take, across its sessions, inside the caller's transaction: the
    /// bytes of the largest measured one, or zero when none was measured,
    /// and how many are being created or ready but not measured yet.
    pub(crate) async fn project_space(
        connection: &mut SqliteConnection,
        session_id: &str,
    ) -> Result<GraphEnvDemand, DbError> {
        let space = sqlx::query!(
            r#"
SELECT MAX(task_worktree.size_bytes) AS "largest: i64",
       COALESCE(SUM(task_worktree.state = 'creating'
                    OR (task_worktree.state = 'ready' AND task_worktree.size_bytes IS NULL)),
                0) AS "unmeasured!: i64"
FROM task_worktree
JOIN session ON session.id = task_worktree.session_id
WHERE session.project_id = (SELECT project_id FROM session WHERE id = ?)
"#,
            session_id
        )
        .fetch_one(connection)
        .await?;

        Ok(GraphEnvDemand {
            largest_sibling_bytes: space
                .largest
                .map_or(0, |bytes| u64::try_from(bytes).unwrap_or_default()),
            unmeasured_siblings: usize::try_from(space.unmeasured).unwrap_or_default(),
        })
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

    async fn retire_task_worktree(
        &self,
        id: &TaskWorktreeId,
        check: &TaskWorktreeRetirementCheck,
    ) -> Result<TaskWorktreeRetirement, DbError> {
        let mut transaction = begin_write(&self.pool, "retire_task_worktree").await?;
        let Some(row) = Self::load_in(&mut transaction, id).await? else {
            return Ok(TaskWorktreeRetirement::Missing);
        };
        // The host may be rebasing in the checkout; it finishes or
        // abandons the restack before the worktree can go.
        if row.restack.is_some() {
            return Ok(TaskWorktreeRetirement::Busy);
        }
        let env = EnvId::TaskWorktree(id.clone());
        let active =
            SqliteGraphRepository::active_work(&mut transaction, id.session_id.as_str()).await?;
        if active.iter().any(|work| work.uses_task_worktree(&env)) {
            return Ok(TaskWorktreeRetirement::Busy);
        }
        if let TaskWorktreeRetirementCheck::OwnerParked { execution } = check
            && let Some(refusal) = SqliteGraphRepository::retirement_refusal(
                &mut transaction,
                &row,
                execution.as_ref(),
            )
            .await?
        {
            return Ok(refusal);
        }
        let session_id = id.session_id.as_str();
        let updated_at = self.timestamp_source.now_timestamp_seconds();
        sqlx::query!(
            r"
UPDATE task_worktree
SET state = 'removing', updated_at = ?
WHERE session_id = ? AND id = ?
",
            updated_at,
            session_id,
            id.worktree_id
        )
        .execute(&mut *transaction)
        .await?;
        transaction.commit().await?;

        Ok(TaskWorktreeRetirement::Retired(Box::new(row)))
    }

    async fn reinstate_task_worktree(&self, row: &TaskWorktreeRow) -> Result<bool, DbError> {
        let session_id = row.id.session_id.as_str();
        let state = match row.state {
            TaskWorktreeState::Creating => "creating",
            TaskWorktreeState::Ready => "ready",
            TaskWorktreeState::Removing => "removing",
        };
        let updated_at = self.timestamp_source.now_timestamp_seconds();
        let result = sqlx::query!(
            r"
UPDATE task_worktree
SET state = ?, updated_at = ?
WHERE session_id = ? AND id = ? AND state = 'removing'
",
            state,
            updated_at,
            session_id,
            row.id.worktree_id
        )
        .execute(&self.pool)
        .await?;

        Ok(result.rows_affected() > 0)
    }

    async fn list_task_worktree_sessions(&self) -> Result<Vec<String>, DbError> {
        Ok(sqlx::query_scalar!(
            r#"
SELECT DISTINCT session_id AS "session_id!: String"
FROM task_worktree
ORDER BY session_id
"#
        )
        .fetch_all(&self.pool)
        .await?)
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

    async fn list_unmeasured_task_worktree_sessions(
        &self,
        session_id: Option<String>,
    ) -> Result<Vec<String>, DbError> {
        Ok(sqlx::query_scalar!(
            r#"
SELECT DISTINCT task_worktree.session_id AS "session_id!: String"
FROM task_worktree
JOIN session ON session.id = task_worktree.session_id
WHERE task_worktree.state = 'ready'
  AND task_worktree.size_bytes IS NULL
  AND (?1 IS NULL OR session.project_id = (SELECT project_id FROM session WHERE id = ?1))
ORDER BY task_worktree.session_id
"#,
            session_id
        )
        .fetch_all(&self.pool)
        .await?)
    }

    async fn record_task_worktree_size(
        &self,
        id: &TaskWorktreeId,
        size: TaskWorktreeSize,
    ) -> Result<bool, DbError> {
        let session_id = id.session_id.as_str();
        let bytes = i64::try_from(size.bytes).map_err(|_| DbError::InvalidData {
            entity: "task worktree",
            reason: "size is out of range".to_string(),
        })?;
        let result = sqlx::query!(
            r"
UPDATE task_worktree
SET size_bytes = ?, is_size_lower_bound = ?
WHERE session_id = ? AND id = ? AND state = 'ready'
",
            bytes,
            size.is_lower_bound,
            session_id,
            id.worktree_id
        )
        .execute(&self.pool)
        .await?;

        Ok(result.rows_affected() > 0)
    }

    async fn begin_task_worktree_restack(
        &self,
        id: &TaskWorktreeId,
        restack: &TaskWorktreeRestack,
        onto_ref: &str,
        onto_commit: &str,
    ) -> Result<bool, DbError> {
        let session_id = id.session_id.as_str();
        let updated_at = self.timestamp_source.now_timestamp_seconds();
        // One statement, so the old base is saved exactly when the new one
        // is set, and only over the base the host read.
        let result = sqlx::query!(
            r"
UPDATE task_worktree
SET restack_from_commit = ?,
    restack_from_base_ref = base_ref,
    restack_from_base_commit = base_commit,
    base_ref = ?,
    base_commit = ?,
    updated_at = ?
WHERE session_id = ?
  AND id = ?
  AND state = 'ready'
  AND restack_from_commit IS NULL
  AND base_ref = ?
  AND base_commit = ?
",
            restack.from_commit,
            onto_ref,
            onto_commit,
            updated_at,
            session_id,
            id.worktree_id,
            restack.from_base_ref,
            restack.from_base_commit
        )
        .execute(&self.pool)
        .await?;

        Ok(result.rows_affected() > 0)
    }

    async fn finish_task_worktree_restack(&self, id: &TaskWorktreeId) -> Result<bool, DbError> {
        let session_id = id.session_id.as_str();
        let updated_at = self.timestamp_source.now_timestamp_seconds();
        let result = sqlx::query!(
            r"
UPDATE task_worktree
SET restack_from_commit = NULL,
    restack_from_base_ref = NULL,
    restack_from_base_commit = NULL,
    updated_at = ?
WHERE session_id = ? AND id = ? AND restack_from_commit IS NOT NULL
",
            updated_at,
            session_id,
            id.worktree_id
        )
        .execute(&self.pool)
        .await?;

        Ok(result.rows_affected() > 0)
    }

    async fn abandon_task_worktree_restack(&self, id: &TaskWorktreeId) -> Result<bool, DbError> {
        let session_id = id.session_id.as_str();
        let updated_at = self.timestamp_source.now_timestamp_seconds();
        // Every right-hand side reads the record as it was before this
        // statement, so the base comes back from the stored restack.
        let result = sqlx::query!(
            r"
UPDATE task_worktree
SET base_ref = restack_from_base_ref,
    base_commit = restack_from_base_commit,
    restack_from_commit = NULL,
    restack_from_base_ref = NULL,
    restack_from_base_commit = NULL,
    updated_at = ?
WHERE session_id = ? AND id = ? AND restack_from_commit IS NOT NULL
",
            updated_at,
            session_id,
            id.worktree_id
        )
        .execute(&self.pool)
        .await?;

        Ok(result.rows_affected() > 0)
    }
}

#[cfg(test)]
#[path = "task_worktree_test.rs"]
mod tests;
