//! What a session's standalone worktrees take on disk, and the work that
//! keeps it in bounds.
//!
//! - Sizes: after nodes settle, a background walk measures each ready worktree
//!   with the harness directories of its nodes' attempts and records the size,
//!   which the inspector shows and the disk floor reads.
//! - Attempt directories: an attempt's harness directory, with its dependency
//!   caches and commit hook files, goes once a later attempt of the same node
//!   settled, and with the worktree its node worked in.
//!
//! Size walks run one at a time in the background, with at most one more
//! pending, so they never hold up the dispatcher. Freeing ignored
//! directories asks first; see `task_worktree_reclaim`.

use std::collections::BTreeSet;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use ag_session::{
    EnvId, ExecutionGraph, ExecutionGraphProgress, GraphExecutionRef, GraphNodeStatus,
    TaskWorktreeId,
};

use super::SessionTaskService;
use super::task_worktree::TaskWorktreeResources;
use crate::app::{AGENTTY_HARNESS_DIR, AppServices, SessionManager, spawn};
use crate::domain::graph_resource::{MeasuredSize, TaskWorktreeUsage};
use crate::infra::db::{TaskWorktreeRow, TaskWorktreeSize, TaskWorktreeState};
use crate::infra::fs::{DirectorySize, FsError};

/// Entries one size walk visits at most per directory it measures, so a
/// build directory of hundreds of thousands of files yields a lower bound
/// in bounded time instead of a walk of every file.
pub(crate) const SIZE_WALK_ENTRY_LIMIT: usize = 250_000;

/// How often a driver whose node waits for disk space scans again, since
/// nothing signals space another program freed.
pub(crate) const DISK_WAIT_RESCAN: Duration = Duration::from_mins(1);

/// Background size walks waiting to run, coalesced while one run is going.
#[derive(Default)]
struct SpaceWork {
    /// Sessions whose worktrees to measure.
    measure: BTreeSet<String>,
    /// Whether a run is going; it picks up what is pending when it ends.
    running: bool,
}

/// Coalesces the background size walks of every session.
#[derive(Clone, Default)]
pub(crate) struct TaskWorktreeSpace(Arc<Mutex<SpaceWork>>);

impl TaskWorktreeSpace {
    /// Records `request` and starts a run unless one is going, which then
    /// takes it up when it ends.
    fn request(&self, services: &AppServices, request: impl FnOnce(&mut SpaceWork)) {
        let start = {
            let mut work = self.lock();
            request(&mut work);

            !std::mem::replace(&mut work.running, true)
        };
        if start {
            let services = services.clone();
            let space = self.clone();
            services
                .clone()
                .track_cleanup_task(spawn::spawn_detached(async move {
                    space.run(&services).await;
                }));
        }
    }

    /// Measures pending sessions until none is left.
    async fn run(&self, services: &AppServices) {
        loop {
            let measure = {
                let mut work = self.lock();
                if work.measure.is_empty() {
                    work.running = false;

                    return;
                }

                std::mem::take(&mut work.measure)
            };
            for session_id in measure {
                SessionManager::measure_session_task_worktrees(services, &session_id).await;
            }
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, SpaceWork> {
        self.0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }
}

impl SessionManager {
    /// Reads what the standalone worktrees of `session_id` take, as last
    /// measured. An unreadable record set reads as none, since the figure
    /// only informs.
    pub(crate) async fn task_worktree_usage(
        services: &AppServices,
        session_id: &str,
    ) -> TaskWorktreeUsage {
        let rows = services
            .db()
            .task_worktrees()
            .list_task_worktrees(session_id)
            .await
            .unwrap_or_default();

        TaskWorktreeUsage {
            worktrees: rows
                .into_iter()
                .map(|row| {
                    let size = row.size.map(|size| MeasuredSize {
                        bytes: size.bytes,
                        is_lower_bound: size.is_lower_bound,
                    });

                    (row.id, size)
                })
                .collect(),
        }
    }

    /// Measures the ready worktrees of `session_id` in the background, once
    /// any running measurement ends.
    pub(crate) fn measure_task_worktrees(services: &AppServices, session_id: &str) {
        services.task_worktree_space.request(services, |work| {
            work.measure.insert(session_id.to_string());
        });
    }

    /// Measures, in a tracked background task through the coalescing sizer,
    /// the sessions that keep a ready worktree not measured yet: of the
    /// project of `session_id` when given, as a node waiting for disk space
    /// asks, otherwise of every project, as at startup.
    pub(crate) fn measure_unmeasured_task_worktrees(
        services: &AppServices,
        session_id: Option<String>,
    ) {
        let measure_services = services.clone();
        services.track_cleanup_task(spawn::spawn_detached(async move {
            Self::queue_unmeasured_measurements(&measure_services, session_id).await;
        }));
    }

    /// Asks the coalescing sizer to measure the sessions that keep a ready
    /// worktree not measured yet, as
    /// [`Self::measure_unmeasured_task_worktrees`] names them, once their list
    /// is read. Startup calls it for every project, since worktrees a
    /// restart left unmeasured would otherwise count as large as the largest
    /// one for every node waiting for disk space.
    pub(crate) async fn queue_unmeasured_measurements(
        services: &AppServices,
        session_id: Option<String>,
    ) {
        let sessions = services
            .db()
            .task_worktrees()
            .list_unmeasured_task_worktree_sessions(session_id)
            .await
            .unwrap_or_default();
        for session_id in sessions {
            Self::measure_task_worktrees(services, &session_id);
        }
    }

    /// Measures every ready worktree of `session_id` with its nodes' attempt
    /// directories and records the sizes, then refreshes the session's
    /// views. A worktree that cannot be measured, or that stopped being
    /// ready meanwhile, keeps its last size.
    pub(super) async fn measure_session_task_worktrees(services: &AppServices, session_id: &str) {
        let rows = services
            .db()
            .task_worktrees()
            .list_task_worktrees(session_id)
            .await
            .unwrap_or_default();
        let graphs = Self::session_graph_states(services, session_id)
            .await
            .unwrap_or_default();
        for row in rows
            .iter()
            .filter(|row| row.state == TaskWorktreeState::Ready)
        {
            if let Some(size) = Self::measure_task_worktree(services, row, &graphs).await {
                // A size that cannot be stored is measured again after the
                // next settled node.
                let _ = services
                    .db()
                    .task_worktrees()
                    .record_task_worktree_size(&row.id, size)
                    .await;
            }
        }
        SessionTaskService::emit_session_updated(
            &services.event_sender(),
            &services.session_update_versions(),
            session_id,
        );
    }

    /// What the worktree of `row` takes with the harness directories of the
    /// attempts of its nodes in `graphs`, or `None` when its folder cannot
    /// be measured.
    async fn measure_task_worktree(
        services: &AppServices,
        row: &TaskWorktreeRow,
        graphs: &[(ExecutionGraph, ExecutionGraphProgress)],
    ) -> Option<TaskWorktreeSize> {
        let fs_client = services.fs_client();
        let resources = TaskWorktreeResources::new(services.base_path(), row.id.clone());
        // A folder that is gone takes nothing; one that cannot be read keeps
        // its last size.
        let folder = match fs_client
            .directory_size(resources.folder, SIZE_WALK_ENTRY_LIMIT)
            .await
        {
            Err(FsError::Io(error)) if error.kind() == std::io::ErrorKind::NotFound => {
                DirectorySize::default()
            }
            measured => measured.ok()?,
        };
        let mut size = TaskWorktreeSize {
            bytes: folder.bytes,
            is_lower_bound: folder.is_lower_bound,
        };
        for directory in attempt_directories(services, &worktree_attempts(graphs, &row.id, true)) {
            let attempt = fs_client
                .directory_size(directory, SIZE_WALK_ENTRY_LIMIT)
                .await
                .unwrap_or(DirectorySize::default());
            size.bytes = size.bytes.saturating_add(attempt.bytes);
            size.is_lower_bound |= attempt.is_lower_bound;
        }

        Some(size)
    }

    /// Removes the harness directories of the attempts of graph `graph_id`
    /// that a later attempt of the same node settled since, with their
    /// dependency caches and commit hook files: a node that runs again
    /// replays its history from the store, never from those directories.
    pub(crate) async fn remove_superseded_attempt_directories(
        services: &AppServices,
        session_id: &str,
        graph_id: &str,
    ) {
        let graphs = Self::session_graph_states(services, session_id)
            .await
            .unwrap_or_default();
        let superseded = graphs
            .iter()
            .filter(|(graph, _)| graph.id == graph_id)
            .flat_map(|(_, progress)| &progress.nodes)
            .filter(|node| {
                !matches!(
                    node.status,
                    GraphNodeStatus::Queued | GraphNodeStatus::Running
                )
            })
            .flat_map(|node| {
                node.executions
                    .split_last()
                    .map_or(&[][..], |(_, earlier)| earlier)
            })
            .filter_map(attempt_id)
            .collect::<Vec<_>>();
        Self::remove_attempt_directories(services, &superseded).await;
    }

    /// Removes the harness directories of every attempt of the nodes that
    /// worked in the worktree `id`, once the worktree itself is gone.
    pub(crate) async fn remove_worktree_attempt_directories(
        services: &AppServices,
        id: &TaskWorktreeId,
    ) {
        let graphs = Self::session_graph_states(services, id.session_id.as_str())
            .await
            .unwrap_or_default();
        Self::remove_attempt_directories(services, &worktree_attempts(&graphs, id, false)).await;
    }

    /// Removes the harness directory of each of `attempts`, unlinking a link
    /// in its place instead of following it. Each path is the harness
    /// directory of a runtime identifier Agentty generates from an attempt
    /// UUID, directly under the harness base.
    async fn remove_attempt_directories(services: &AppServices, attempts: &[String]) {
        let fs_client = services.fs_client();
        for directory in attempt_directories(services, attempts) {
            // A directory that cannot go now is tried again once another
            // attempt settles, and at the latest when the session ends.
            let _ = if fs_client.is_symlink(directory.clone()) {
                fs_client.remove_file(directory).await
            } else if fs_client.is_dir(directory.clone()) {
                fs_client.remove_dir_all(directory).await
            } else {
                Ok(())
            };
        }
    }
}

/// The attempt UUIDs of the nodes of `graphs` that work in the worktree
/// `id`: each node's latest only when `latest_only`, otherwise all.
fn worktree_attempts(
    graphs: &[(ExecutionGraph, ExecutionGraphProgress)],
    id: &TaskWorktreeId,
    latest_only: bool,
) -> Vec<String> {
    let env = EnvId::TaskWorktree(id.clone());

    graphs
        .iter()
        .flat_map(|(graph, progress)| {
            progress.nodes.iter().filter(|state| {
                graph
                    .nodes
                    .iter()
                    .any(|node| node.id == state.node_id && node.env_id == env)
            })
        })
        .flat_map(|state| {
            if latest_only {
                state.executions.last().into_iter().collect::<Vec<_>>()
            } else {
                state.executions.iter().collect()
            }
        })
        .filter_map(attempt_id)
        .collect()
}

/// The attempt UUID of a task attempt execution.
fn attempt_id(execution: &GraphExecutionRef) -> Option<String> {
    match execution {
        GraphExecutionRef::TaskAttempt { attempt_id, .. } => Some(attempt_id.clone()),
        GraphExecutionRef::UtilityRun { .. } => None,
    }
}

/// The harness directories of `attempts` that pass the proof every
/// deletion needs: the runtime identifier Agentty derives from an attempt
/// UUID names a directory directly under the harness base.
fn attempt_directories(services: &AppServices, attempts: &[String]) -> Vec<PathBuf> {
    let base = services.agentty_root().join(AGENTTY_HARNESS_DIR);

    attempts
        .iter()
        .filter_map(|attempt| ag_worker::SessionRunClient::isolated_runtime_id(attempt).ok())
        .map(|runtime_id| base.join(runtime_id))
        .filter(|directory| directory.parent() == Some(base.as_path()))
        .collect()
}

#[cfg(test)]
#[path = "task_worktree_space_test.rs"]
mod tests;
