//! Project-scoped persistence adapters and query helpers.

use std::sync::Arc;

use async_trait::async_trait;
use sqlx::SqlitePool;

use crate::DbError;
use crate::connection::begin_write;
use crate::timestamp::TimestampSource;

/// Row returned when loading a project from the `project` table.
pub struct ProjectRow {
    /// Creation timestamp in Unix seconds.
    pub created_at: i64,
    /// Optional user-defined display name.
    pub display_name: Option<String>,
    /// Last observed branch for the project checkout.
    pub git_branch: Option<String>,
    /// Stable database identifier.
    pub id: i64,
    /// Whether the project is pinned ahead of other projects.
    pub is_favorite: bool,
    /// Most recent project-open timestamp in Unix seconds.
    pub last_opened_at: Option<i64>,
    /// Persisted project checkout path.
    pub path: String,
    /// Last metadata update timestamp in Unix seconds.
    pub updated_at: i64,
}

/// Row returned when loading one project with aggregated session statistics.
pub struct ProjectListRow {
    /// Number of sessions in an active lifecycle state.
    pub active_session_count: i64,
    /// Project creation timestamp in Unix seconds.
    pub created_at: i64,
    /// Optional user-defined display name.
    pub display_name: Option<String>,
    /// Last observed branch for the project checkout.
    pub git_branch: Option<String>,
    /// Stable project identifier.
    pub id: i64,
    /// Total input tokens accumulated by sessions in this project.
    pub input_tokens: i64,
    /// Whether the project is pinned ahead of other projects.
    pub is_favorite: bool,
    /// Most recent project-open timestamp in Unix seconds.
    pub last_opened_at: Option<i64>,
    /// Most recent session update timestamp in Unix seconds.
    pub last_session_updated_at: Option<i64>,
    /// Total output tokens accumulated by sessions in this project.
    pub output_tokens: i64,
    /// Persisted project checkout path.
    pub path: String,
    /// Total sessions belonging to the project.
    pub session_count: i64,
    /// Last project metadata update timestamp in Unix seconds.
    pub updated_at: i64,
}

/// The remote the user confirmed for a project: the addresses its sessions
/// fetch from and push to, and when the user confirmed them.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ProjectRemote {
    /// When the user confirmed the addresses, in Unix seconds.
    pub confirmed_at: i64,
    /// The confirmed addresses.
    pub remote: crate::SessionRemote,
}

/// Project-focused persistence boundary used by app orchestration and tests.
#[cfg_attr(test, mockall::automock)]
#[async_trait]
pub trait ProjectRepository: Send + Sync {
    /// Looks up a project by identifier.
    async fn get_project(&self, id: i64) -> Result<Option<ProjectRow>, DbError>;

    /// Loads the remote the user confirmed for the project, if they did.
    async fn load_project_remote(&self, project_id: i64) -> Result<Option<ProjectRemote>, DbError>;

    /// Loads all configured projects with aggregated session stats.
    async fn load_projects_with_stats(&self) -> Result<Vec<ProjectListRow>, DbError>;

    /// Makes `shown` the project's confirmed remote at `confirmed_at`, only
    /// while the project's confirmed remote still equals `expected` (`None`
    /// for a project that has none). Returns whether it did. In the same
    /// transaction, the project's sessions that hold the same addresses
    /// unconfirmed are confirmed, and those that hold any other addresses and
    /// have published nothing take `shown`; a session that published keeps
    /// its own.
    async fn replace_project_remote(
        &self,
        project_id: i64,
        expected: Option<crate::SessionRemote>,
        shown: &crate::SessionRemote,
        confirmed_at: i64,
    ) -> Result<bool, DbError>;

    /// Marks a project as recently opened at the current Unix timestamp.
    async fn touch_project_last_opened(&self, project_id: i64) -> Result<(), DbError>;

    /// Inserts or updates a project by path and returns its identifier.
    async fn upsert_project(&self, path: &str, git_branch: Option<String>) -> Result<i64, DbError>;
}

/// Makes `shown` the project's confirmed remote at `confirmed_at` in
/// `connection`, only while the project's confirmed remote still equals
/// `expected` (`None` for a project that has none). Returns whether it did.
pub(crate) async fn swap_project_remote(
    connection: &mut sqlx::SqliteConnection,
    project_id: i64,
    expected: Option<&crate::SessionRemote>,
    (shown, confirmed_at): (&crate::SessionRemote, i64),
) -> Result<bool, DbError> {
    let push_urls = crate::session::join_push_urls(shown);
    let result = if let Some(expected) = expected {
        let expected_push_urls = crate::session::join_push_urls(expected);
        sqlx::query!(
            r"
UPDATE project_remote
SET fetch_url = ?, push_urls = ?, confirmed_at = ?
WHERE project_id = ? AND fetch_url = ? AND push_urls = ?
",
            shown.fetch_url,
            push_urls,
            confirmed_at,
            project_id,
            expected.fetch_url,
            expected_push_urls
        )
        .execute(connection)
        .await?
    } else {
        sqlx::query!(
            r"
INSERT INTO project_remote (project_id, fetch_url, push_urls, confirmed_at)
VALUES (?, ?, ?, ?)
ON CONFLICT (project_id) DO NOTHING
",
            project_id,
            shown.fetch_url,
            push_urls,
            confirmed_at
        )
        .execute(connection)
        .await?
    };

    Ok(result.rows_affected() == 1)
}

/// `SQLite` implementation of [`ProjectRepository`].
#[derive(Clone)]
pub(crate) struct SqliteProjectRepository {
    pool: SqlitePool,
    timestamp_source: Arc<dyn TimestampSource>,
}

impl SqliteProjectRepository {
    /// Creates a project repository backed by the provided pool.
    pub(crate) fn new(pool: SqlitePool, timestamp_source: Arc<dyn TimestampSource>) -> Self {
        Self {
            pool,
            timestamp_source,
        }
    }
}

#[async_trait]
impl ProjectRepository for SqliteProjectRepository {
    async fn get_project(&self, id: i64) -> Result<Option<ProjectRow>, DbError> {
        let row = sqlx::query_as!(
            ProjectRow,
            r#"
SELECT created_at,
       display_name,
       git_branch,
       id,
       is_favorite AS "is_favorite: _",
       last_opened_at,
       path,
       updated_at
FROM project
WHERE id = ?
"#,
            id
        )
        .fetch_optional(&self.pool)
        .await?;

        Ok(row)
    }

    async fn load_project_remote(&self, project_id: i64) -> Result<Option<ProjectRemote>, DbError> {
        let row = sqlx::query!(
            r"SELECT fetch_url, push_urls, confirmed_at FROM project_remote WHERE project_id = ?",
            project_id
        )
        .fetch_optional(&self.pool)
        .await?;

        Ok(row.map(|row| ProjectRemote {
            confirmed_at: row.confirmed_at,
            remote: crate::SessionRemote {
                fetch_url: row.fetch_url,
                push_urls: crate::session::split_push_urls(&row.push_urls),
            },
        }))
    }

    async fn replace_project_remote(
        &self,
        project_id: i64,
        expected: Option<crate::SessionRemote>,
        shown: &crate::SessionRemote,
        confirmed_at: i64,
    ) -> Result<bool, DbError> {
        let mut transaction = begin_write(&self.pool, "replace project remote").await?;
        let replaced = swap_project_remote(
            &mut transaction,
            project_id,
            expected.as_ref(),
            (shown, confirmed_at),
        )
        .await?;
        if !replaced {
            return Ok(false);
        }
        crate::session::spread_project_remote(
            &mut transaction,
            (project_id, ""),
            shown,
            confirmed_at,
        )
        .await?;
        transaction.commit().await?;

        Ok(true)
    }

    async fn load_projects_with_stats(&self) -> Result<Vec<ProjectListRow>, DbError> {
        let rows = sqlx::query_as!(
            ProjectListQueryRow,
            r#"
WITH stats AS (
    SELECT project_id,
           MAX(updated_at) AS last_session_updated_at,
           SUM(input_tokens) AS input_tokens,
           SUM(output_tokens) AS output_tokens,
           COUNT(*) AS session_count,
           COUNT(CASE WHEN status NOT IN ('Done', 'Canceled', 'Queued', 'Merging')
                      THEN 1 END) AS active_session_count
    FROM session
    WHERE project_id IS NOT NULL
    GROUP BY project_id
)
SELECT stats.active_session_count,
       p.created_at AS "created_at!",
       p.display_name,
       p.git_branch,
       p.id AS "id!",
       stats.input_tokens AS "input_tokens?: i64",
       p.is_favorite AS "is_favorite: _",
       p.last_opened_at,
       stats.last_session_updated_at AS "last_session_updated_at?: i64",
       stats.output_tokens AS "output_tokens?: i64",
       p.path,
       stats.session_count,
       p.updated_at AS "updated_at!"
FROM project AS p
LEFT JOIN stats
ON stats.project_id = p.id
ORDER BY p.is_favorite DESC,
         COALESCE(p.last_opened_at, 0) DESC,
         p.path
            "#
        )
        .fetch_all(&self.pool)
        .await?;

        Ok(rows
            .into_iter()
            .map(ProjectListQueryRow::into_project_list_row)
            .collect())
    }

    async fn touch_project_last_opened(&self, project_id: i64) -> Result<(), DbError> {
        let now = self.timestamp_source.now_timestamp_seconds();

        sqlx::query!(
            r"
UPDATE project
SET last_opened_at = ?,
    updated_at = ?
WHERE id = ?
",
            now,
            now,
            project_id
        )
        .execute(&self.pool)
        .await?;

        Ok(())
    }

    async fn upsert_project(&self, path: &str, git_branch: Option<String>) -> Result<i64, DbError> {
        let now = self.timestamp_source.now_timestamp_seconds();

        sqlx::query(
            r"
INSERT INTO project (path, git_branch, created_at, updated_at)
VALUES (?, ?, ?, ?)
ON CONFLICT(path) DO UPDATE
SET git_branch = excluded.git_branch,
    updated_at = excluded.updated_at
",
        )
        .bind(path)
        .bind(git_branch.as_deref())
        .bind(now)
        .bind(now)
        .execute(&self.pool)
        .await?;

        let row = sqlx::query_as!(
            ProjectIdValueRow,
            r#"
SELECT id AS "value!: _"
FROM project
WHERE path = ?
"#,
            path
        )
        .fetch_one(&self.pool)
        .await?;

        Ok(row.value)
    }
}

/// Scalar row used to return one required project identifier.
struct ProjectIdValueRow {
    value: i64,
}

/// Macro-mapped row returned when loading one project with optional joined
/// session aggregates.
struct ProjectListQueryRow {
    active_session_count: Option<i64>,
    created_at: i64,
    display_name: Option<String>,
    git_branch: Option<String>,
    id: i64,
    input_tokens: Option<i64>,
    is_favorite: bool,
    last_opened_at: Option<i64>,
    last_session_updated_at: Option<i64>,
    output_tokens: Option<i64>,
    path: String,
    session_count: Option<i64>,
    updated_at: i64,
}

impl ProjectListQueryRow {
    /// Converts optional joined aggregate values into the public row shape.
    fn into_project_list_row(self) -> ProjectListRow {
        let Self {
            active_session_count,
            created_at,
            display_name,
            git_branch,
            id,
            input_tokens,
            is_favorite,
            last_opened_at,
            last_session_updated_at,
            output_tokens,
            path,
            session_count,
            updated_at,
        } = self;

        ProjectListRow {
            active_session_count: active_session_count.unwrap_or(0),
            created_at,
            display_name,
            git_branch,
            id,
            input_tokens: input_tokens.unwrap_or(0),
            is_favorite,
            last_opened_at,
            last_session_updated_at,
            output_tokens: output_tokens.unwrap_or(0),
            path,
            session_count: session_count.unwrap_or(0),
            updated_at,
        }
    }
}
