//! Shared in-memory repository fixtures exposed through `test-utils`.
//!
//! Test runners such as `cargo-nextest` start one process per test, so the
//! migrated schema is cached on disk rather than in process memory. Each
//! fixture deserializes that snapshot instead of replaying every migration.

use std::hash::{DefaultHasher, Hash, Hasher};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use sqlx::SqlitePool;
use sqlx::sqlite::{SqliteOwnedBuf, SqlitePoolOptions};

use crate::connection::{
    Database, INTERACTIVE_BUSY_TIMEOUT, MIGRATOR, open_in_memory_pool, open_options,
};
use crate::repository::{AppRepositories, RepositorySet};
use crate::timestamp::{TimestampSource, system_timestamp_source};

impl Database {
    /// Opens an isolated in-memory database initialized from the shared
    /// migrated-schema snapshot.
    ///
    /// # Errors
    /// Returns an error if the snapshot cannot be created, read, or loaded.
    #[doc(hidden)]
    pub async fn in_memory() -> Result<Self, crate::DbError> {
        Self::in_memory_with_timestamp_source(system_timestamp_source()).await
    }

    /// Opens an isolated snapshot-backed in-memory database whose
    /// repositories persist timestamps from `timestamp_source`.
    ///
    /// # Errors
    /// Returns an error if the snapshot cannot be created, read, or loaded.
    #[doc(hidden)]
    pub async fn in_memory_with_timestamp_source(
        timestamp_source: Arc<dyn TimestampSource>,
    ) -> Result<Self, crate::DbError> {
        let pool = open_snapshot_pool().await?;

        Ok(Self::from_pool(pool, timestamp_source))
    }
}

impl AppRepositories {
    /// Replaces proposal persistence for deterministic host workflow tests.
    #[doc(hidden)]
    #[must_use]
    pub fn with_graph_proposal_repository(
        &self,
        graph_proposal: Arc<dyn crate::GraphProposalRepository>,
    ) -> Self {
        let existing = &self.repositories;

        Self {
            repositories: Arc::new(RepositorySet {
                activity: Arc::clone(&existing.activity),
                graph: Arc::clone(&existing.graph),
                graph_dispatch: Arc::clone(&existing.graph_dispatch),
                graph_proposal,
                node_pull_request: Arc::clone(&existing.node_pull_request),
                operation: Arc::clone(&existing.operation),
                operation_liveness: Arc::clone(&existing.operation_liveness),
                pending_input: Arc::clone(&existing.pending_input),
                platform_task: Arc::clone(&existing.platform_task),
                project: Arc::clone(&existing.project),
                remote_device: Arc::clone(&existing.remote_device),
                review: Arc::clone(&existing.review),
                run: Arc::clone(&existing.run),
                sandbox_escape: Arc::clone(&existing.sandbox_escape),
                session: Arc::clone(&existing.session),
                session_document: Arc::clone(&existing.session_document),
                session_orchestration: Arc::clone(&existing.session_orchestration),
                setting: Arc::clone(&existing.setting),
                task: Arc::clone(&existing.task),
                task_worktree: Arc::clone(&existing.task_worktree),
                usage: Arc::clone(&existing.usage),
            }),
        }
    }

    /// Replaces only task persistence for deterministic host admission tests.
    #[doc(hidden)]
    #[must_use]
    pub fn with_task_repository(&self, task: Arc<dyn crate::TaskRepository>) -> Self {
        let existing = &self.repositories;

        Self {
            repositories: Arc::new(RepositorySet {
                activity: Arc::clone(&existing.activity),
                graph: Arc::clone(&existing.graph),
                graph_dispatch: Arc::clone(&existing.graph_dispatch),
                graph_proposal: Arc::clone(&existing.graph_proposal),
                node_pull_request: Arc::clone(&existing.node_pull_request),
                operation: Arc::clone(&existing.operation),
                operation_liveness: Arc::clone(&existing.operation_liveness),
                pending_input: Arc::clone(&existing.pending_input),
                platform_task: Arc::clone(&existing.platform_task),
                project: Arc::clone(&existing.project),
                remote_device: Arc::clone(&existing.remote_device),
                review: Arc::clone(&existing.review),
                run: Arc::clone(&existing.run),
                sandbox_escape: Arc::clone(&existing.sandbox_escape),
                session: Arc::clone(&existing.session),
                session_document: Arc::clone(&existing.session_document),
                session_orchestration: Arc::clone(&existing.session_orchestration),
                setting: Arc::clone(&existing.setting),
                task,
                task_worktree: Arc::clone(&existing.task_worktree),
                usage: Arc::clone(&existing.usage),
            }),
        }
    }

    /// Replaces graph queries and lifecycle writes while retaining dispatch.
    #[doc(hidden)]
    #[must_use]
    pub fn with_graph_repository(&self, graph: Arc<dyn crate::GraphRepository>) -> Self {
        let existing = &self.repositories;

        Self {
            repositories: Arc::new(RepositorySet {
                activity: Arc::clone(&existing.activity),
                graph,
                graph_dispatch: Arc::clone(&existing.graph_dispatch),
                graph_proposal: Arc::clone(&existing.graph_proposal),
                node_pull_request: Arc::clone(&existing.node_pull_request),
                operation: Arc::clone(&existing.operation),
                operation_liveness: Arc::clone(&existing.operation_liveness),
                pending_input: Arc::clone(&existing.pending_input),
                platform_task: Arc::clone(&existing.platform_task),
                project: Arc::clone(&existing.project),
                remote_device: Arc::clone(&existing.remote_device),
                review: Arc::clone(&existing.review),
                run: Arc::clone(&existing.run),
                sandbox_escape: Arc::clone(&existing.sandbox_escape),
                session: Arc::clone(&existing.session),
                session_document: Arc::clone(&existing.session_document),
                session_orchestration: Arc::clone(&existing.session_orchestration),
                setting: Arc::clone(&existing.setting),
                task: Arc::clone(&existing.task),
                task_worktree: Arc::clone(&existing.task_worktree),
                usage: Arc::clone(&existing.usage),
            }),
        }
    }

    /// Replaces only paired-device persistence for deterministic host
    /// remote-control tests.
    #[doc(hidden)]
    #[must_use]
    pub fn with_remote_device_repository(
        &self,
        remote_device: Arc<dyn crate::RemoteDeviceRepository>,
    ) -> Self {
        let existing = &self.repositories;

        Self {
            repositories: Arc::new(RepositorySet {
                activity: Arc::clone(&existing.activity),
                graph: Arc::clone(&existing.graph),
                graph_dispatch: Arc::clone(&existing.graph_dispatch),
                graph_proposal: Arc::clone(&existing.graph_proposal),
                node_pull_request: Arc::clone(&existing.node_pull_request),
                operation: Arc::clone(&existing.operation),
                operation_liveness: Arc::clone(&existing.operation_liveness),
                pending_input: Arc::clone(&existing.pending_input),
                platform_task: Arc::clone(&existing.platform_task),
                project: Arc::clone(&existing.project),
                remote_device,
                review: Arc::clone(&existing.review),
                run: Arc::clone(&existing.run),
                sandbox_escape: Arc::clone(&existing.sandbox_escape),
                session: Arc::clone(&existing.session),
                session_document: Arc::clone(&existing.session_document),
                session_orchestration: Arc::clone(&existing.session_orchestration),
                setting: Arc::clone(&existing.setting),
                task: Arc::clone(&existing.task),
                task_worktree: Arc::clone(&existing.task_worktree),
                usage: Arc::clone(&existing.usage),
            }),
        }
    }

    /// Replaces only session orchestration persistence for deterministic
    /// host orchestrator tests.
    #[doc(hidden)]
    #[must_use]
    pub fn with_session_orchestration_repository(
        &self,
        session_orchestration: Arc<dyn crate::SessionOrchestrationRepository>,
    ) -> Self {
        let existing = &self.repositories;

        Self {
            repositories: Arc::new(RepositorySet {
                activity: Arc::clone(&existing.activity),
                graph: Arc::clone(&existing.graph),
                graph_dispatch: Arc::clone(&existing.graph_dispatch),
                graph_proposal: Arc::clone(&existing.graph_proposal),
                node_pull_request: Arc::clone(&existing.node_pull_request),
                operation: Arc::clone(&existing.operation),
                operation_liveness: Arc::clone(&existing.operation_liveness),
                pending_input: Arc::clone(&existing.pending_input),
                platform_task: Arc::clone(&existing.platform_task),
                project: Arc::clone(&existing.project),
                remote_device: Arc::clone(&existing.remote_device),
                review: Arc::clone(&existing.review),
                run: Arc::clone(&existing.run),
                sandbox_escape: Arc::clone(&existing.sandbox_escape),
                session: Arc::clone(&existing.session),
                session_document: Arc::clone(&existing.session_document),
                session_orchestration,
                setting: Arc::clone(&existing.setting),
                task: Arc::clone(&existing.task),
                task_worktree: Arc::clone(&existing.task_worktree),
                usage: Arc::clone(&existing.usage),
            }),
        }
    }

    /// Replaces only node pull request persistence for deterministic tests
    /// of how hosts meet its failures.
    #[doc(hidden)]
    #[must_use]
    pub fn with_node_pull_request_repository(
        &self,
        node_pull_request: Arc<dyn crate::NodePullRequestRepository>,
    ) -> Self {
        let existing = &self.repositories;

        Self {
            repositories: Arc::new(RepositorySet {
                activity: Arc::clone(&existing.activity),
                graph: Arc::clone(&existing.graph),
                graph_dispatch: Arc::clone(&existing.graph_dispatch),
                graph_proposal: Arc::clone(&existing.graph_proposal),
                node_pull_request,
                operation: Arc::clone(&existing.operation),
                operation_liveness: Arc::clone(&existing.operation_liveness),
                pending_input: Arc::clone(&existing.pending_input),
                platform_task: Arc::clone(&existing.platform_task),
                project: Arc::clone(&existing.project),
                remote_device: Arc::clone(&existing.remote_device),
                review: Arc::clone(&existing.review),
                run: Arc::clone(&existing.run),
                sandbox_escape: Arc::clone(&existing.sandbox_escape),
                session: Arc::clone(&existing.session),
                session_document: Arc::clone(&existing.session_document),
                session_orchestration: Arc::clone(&existing.session_orchestration),
                setting: Arc::clone(&existing.setting),
                task: Arc::clone(&existing.task),
                task_worktree: Arc::clone(&existing.task_worktree),
                usage: Arc::clone(&existing.usage),
            }),
        }
    }

    /// Opens an isolated in-memory repository bundle for tests.
    ///
    /// # Errors
    /// Returns an error if the snapshot cannot be created, read, or loaded.
    #[doc(hidden)]
    pub async fn in_memory() -> Result<Self, crate::DbError> {
        let (repositories, _pool) = Self::in_memory_with_pool().await?;

        Ok(repositories)
    }

    /// Opens an isolated in-memory repository bundle plus its shared
    /// `SQLite` pool for tests that need raw SQL setup.
    ///
    /// # Errors
    /// Returns an error if the snapshot cannot be created, read, or loaded.
    #[doc(hidden)]
    pub async fn in_memory_with_pool() -> Result<(Self, SqlitePool), crate::DbError> {
        let pool = open_snapshot_pool().await?;
        let repositories = Self::from_pool(pool.clone());

        Ok((repositories, pool))
    }

    /// Creates a repository bundle backed by one shared `SQLite` pool.
    pub(crate) fn from_pool(pool: SqlitePool) -> Self {
        Self::from_pool_and_timestamp_source(pool, system_timestamp_source())
    }
}

/// Opens a one-connection in-memory pool whose schema is the migrated
/// snapshot, keeping the regular connection settings.
async fn open_snapshot_pool() -> Result<SqlitePool, crate::DbError> {
    let snapshot: Arc<[u8]> = load_or_create_snapshot().await?.into();
    let pool = SqlitePoolOptions::new()
        .max_connections(1)
        .after_connect(move |connection, _| {
            let snapshot = Arc::clone(&snapshot);

            Box::pin(async move {
                let data = SqliteOwnedBuf::try_from(&snapshot[..])?;

                connection.deserialize(None, data, false).await
            })
        })
        .connect_with(open_options(INTERACTIVE_BUSY_TIMEOUT).connect_options(Path::new(":memory:")))
        .await?;

    Ok(pool)
}

/// Reads the snapshot for the current migrations, creating and publishing it
/// atomically when no test process has done so yet.
async fn load_or_create_snapshot() -> Result<Vec<u8>, crate::DbError> {
    let path = snapshot_path();
    if let Ok(snapshot) = tokio::fs::read(&path).await
        && !snapshot.is_empty()
    {
        return Ok(snapshot);
    }
    let pool = open_in_memory_pool().await?;
    let snapshot = pool.acquire().await?.serialize(None).await?.to_vec();
    let staging = path.with_extension(format!("{}.tmp", std::process::id()));
    tokio::fs::write(&staging, &snapshot).await?;
    tokio::fs::rename(&staging, &path).await?;

    Ok(snapshot)
}

/// Names the snapshot after every migration version and checksum, so a
/// schema change never reuses a stale snapshot.
fn snapshot_path() -> PathBuf {
    let mut hasher = DefaultHasher::new();
    for migration in MIGRATOR.iter() {
        migration.version.hash(&mut hasher);
        migration.checksum.hash(&mut hasher);
    }

    std::env::temp_dir().join(format!("ag-store-schema-{:016x}.sqlite", hasher.finish()))
}
