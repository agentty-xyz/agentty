//! Agentty persistence facade and database-location policy.

use std::fs::File;
use std::io;
use std::os::unix::fs::PermissionsExt as _;
use std::path::Path;
use std::sync::Arc;

pub use ag_store::{
    ActivityRepository, AppRepositories, AutomaticTurnClaim, AutomaticTurnRelease,
    ComposerDraftRow, Database, DbError, ForkSessionSnapshot, GRAPH_NODE_ACTIVITY_OPERATION_KIND,
    GraphEvidence, GraphExecutionRecord, GraphNodeHistory, GraphOutputReplyRecord,
    GraphProposalReplyRecord, GraphProposalRepository, GraphRepository,
    LEGACY_SESSION_AGENT_CLEAR_MARKER, NewOrchestrationEvent, NewOrchestratorDirective,
    NewPlatformTask, NewSessionReviewCommentResolution, ORCHESTRATOR_PROPOSAL_PREFIX,
    ORCHESTRATOR_TURN_OPERATION_KIND, OperationRepository, OrchestrationEventKind,
    OrchestrationEventRecord, OrchestratorDirectiveKey, OrchestratorDirectiveRecord,
    OrchestratorDirectiveState, OrchestratorTurnRecord, PersistedSessionCreation,
    PlatformTaskClaim, PlatformTaskName, PlatformTaskRow, PlatformTaskState, PoolAllotment,
    PoolGrant, ProjectListRow, ProjectRepository, ProjectRow, ReportedOrchestratorDirective,
    ReviewRepository, SessionAgentModelRow, SessionDetailRow, SessionFocusedReviewRow,
    SessionListRow, SessionMessageRow, SessionOperationRow, SessionOrchestration,
    SessionPreparationRepository, SessionPreparationRow, SessionPreparationState, SessionRemote,
    SessionRepository, SessionReviewAuditRow, SessionReviewCommentResolutionRow,
    SessionReviewRequestRow, SessionReviewWatchRow, SessionRow, SessionTurnMetadata,
    SessionUsageContextRow, SessionUsageRow, SettingRepository, SettledPlatformTask,
    StalledOperationRow, StoredGraphEvidence, StoredGraphResult, TaskAgentContextRow,
    TaskAgentHistoryRow, TaskAgentTurnMetadata, TaskAgentTurnRow, TaskRepository,
    TaskWorktreeOwner, TaskWorktreeRetirement, TaskWorktreeRetirementCheck, TaskWorktreeRow,
    TaskWorktreeSize, TaskWorktreeState, TimestampSource, UsageRepository,
};

use crate::infra::clock;

/// Subdirectory under the Agentty home where the database file is stored.
pub const DB_DIR: &str = "db";

/// Default Agentty database filename.
pub const DB_FILE: &str = "agentty.db";

/// Permission bits of the database directory: its owner alone reads, writes,
/// and enters it.
const DB_DIR_MODE: u32 = 0o700;

/// Acquires exclusive application ownership of one Agentty root, whose
/// database directory it creates when missing and keeps private to its owner.
///
/// Keep the returned file open until the application stops. The OS releases
/// the lock when the handle closes or the process exits; the lock file must
/// remain in place so concurrent starts always lock the same file.
/// Acquire this before opening the database or running startup recovery.
///
/// # Errors
/// Returns [`io::ErrorKind::WouldBlock`] when another instance owns this root,
/// or an I/O error when the lock directory or file cannot be opened or locked,
/// or the directory cannot be kept private.
pub async fn acquire_instance_lock(root: &Path) -> io::Result<File> {
    let directory = root.join(DB_DIR);
    tokio::fs::create_dir_all(&directory).await?;
    keep_directory_private(&directory).await?;
    let file = tokio::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(directory.join("agentty.lock"))
        .await?
        .into_std()
        .await;
    file.try_lock()?;

    Ok(file)
}

/// Returns a store timestamp source backed by Agentty's environment-selected
/// clock.
///
/// Feature tests pin that clock so database ordering and activity timestamps
/// remain deterministic alongside rendered frame time.
pub fn timestamp_source_from_environment() -> Arc<dyn TimestampSource> {
    let clock = clock::from_environment();

    Arc::new(move || clock::unix_timestamp_seconds(clock.as_ref()))
}

/// Keeps the directory at `path` private to its owner.
///
/// # Errors
/// Returns an error that names the directory if its permissions cannot be read
/// or set.
async fn keep_directory_private(path: &Path) -> io::Result<()> {
    let result: io::Result<()> = async {
        let mut permissions = tokio::fs::metadata(path).await?.permissions();
        if permissions.mode() & 0o777 != DB_DIR_MODE {
            permissions.set_mode(DB_DIR_MODE);
            tokio::fs::set_permissions(path, permissions).await?;
        }

        Ok(())
    }
    .await;

    result.map_err(|error| {
        io::Error::new(
            error.kind(),
            format!(
                "cannot keep the database directory `{}` private to its owner: {error}",
                path.display()
            ),
        )
    })
}

#[cfg(test)]
#[path = "db_test.rs"]
mod tests;
