//! Freeing disk space from a session's standalone worktrees, which always
//! asks first.
//!
//! Nothing is deleted when a node waits for disk space. The graph
//! inspector's `f` lists, for each parked worktree of the session, the
//! ignored directories a `.gitignore` file the repository tracks names, each
//! with its size; only once the user types the confirmation word does a
//! background task remove those of them that still match, worktree by
//! worktree, until the volume has the room the waiting node needs. Ignored
//! does not mean disposable, so files, directories only personal or
//! per-clone rules ignore, and anything not listed stay.

use std::path::Path;
use std::time::Duration;

use ag_session::{EnvId, GraphNodeStatus, TaskWorktreeId, TranscriptNotice};

use super::task_worktree_removal::checked_resources;
use crate::app::{AppEvent, AppServices, SessionManager, spawn};
use crate::domain::graph_resource::{
    MeasuredSize, ReclaimDirectory, ReclaimOffer, ReclaimTarget, format_size,
};
use crate::infra::db::TaskWorktreeState;

/// Directories smaller than this are not worth listing: 1 MiB.
pub(crate) const RECLAIM_MIN_BYTES: u64 = 1 << 20;

/// Entries the walk of one listed directory visits at most. It is larger
/// than a size walk's bound, since a walk cut short cannot prove that no
/// repository is inside, and the directory is then not listed.
const RECLAIM_WALK_ENTRY_LIMIT: usize = 2_000_000;

/// How long freeing a worktree waits for its Env gates before it leaves
/// the worktree as it is.
const RECLAIM_SETTLE_TIMEOUT: Duration = Duration::from_millis(250);

impl SessionManager {
    /// Lists what freeing space in the standalone worktrees of `session_id`
    /// would delete: for each parked worktree, the ignored directories the
    /// repository's tracked `.gitignore` files name, of at least
    /// [`RECLAIM_MIN_BYTES`], largest first. A worktree Git cannot list
    /// offers nothing. Listing changes nothing.
    pub(crate) async fn reclaim_offer(services: &AppServices, session_id: &str) -> ReclaimOffer {
        let rows = services
            .db()
            .task_worktrees()
            .list_task_worktrees(session_id)
            .await
            .unwrap_or_default();
        let mut offer = ReclaimOffer::default();
        for row in rows
            .into_iter()
            .filter(|row| row.state == TaskWorktreeState::Ready)
        {
            let directories = Self::reclaimable_directories(services, &row.id).await;
            if !directories.is_empty() {
                offer.targets.push(ReclaimTarget {
                    directories,
                    worktree: row.id,
                });
            }
        }

        offer
    }

    /// The directories of the worktree `id` worth freeing while it is
    /// parked, largest first, or none.
    async fn reclaimable_directories(
        services: &AppServices,
        id: &TaskWorktreeId,
    ) -> Vec<ReclaimDirectory> {
        let Some(resources) = Self::parked_resources(services, id).await else {
            return Vec::new();
        };
        let paths = services
            .git_client()
            .tracked_rule_ignored_directories(resources.folder.clone())
            .await
            .unwrap_or_default();
        let mut directories = Vec::new();
        for path in paths {
            let measured = services
                .fs_client()
                .directory_size(resources.folder.join(&path), RECLAIM_WALK_ENTRY_LIMIT)
                .await;
            // A bare repository inside would go with it, and a walk cut
            // short cannot prove there is none.
            if let Ok(size) = measured
                && size.bytes >= RECLAIM_MIN_BYTES
                && !size.holds_repository
                && !size.is_lower_bound
            {
                directories.push(ReclaimDirectory {
                    path,
                    size: MeasuredSize {
                        bytes: size.bytes,
                        is_lower_bound: size.is_lower_bound,
                    },
                });
            }
        }
        directories.sort_by_key(|directory| std::cmp::Reverse(directory.size.bytes));

        directories
    }

    /// Frees, in a tracked background task, the directories `offer` listed
    /// for `session_id` and the user confirmed, worktree by worktree, until
    /// the volume has `needed` bytes free, if a waiting node named that.
    /// Each worktree's outcome goes to the session's chat, and the graphs
    /// wake once something went.
    pub(crate) fn spawn_reclaim(
        services: &AppServices,
        session_id: &str,
        offer: ReclaimOffer,
        needed: Option<u64>,
    ) {
        let reclaim_services = services.clone();
        let session_id = session_id.to_string();
        services.track_cleanup_task(spawn::spawn_detached(async move {
            let notify = |notice: String| {
                let _ =
                    reclaim_services
                        .event_sender()
                        .send(AppEvent::SessionWorkflowNoticeUpdated {
                            notice: TranscriptNotice::Worktree.format(notice),
                            session_id: session_id.clone().into(),
                        });
            };
            let mut freed_any = false;
            for (index, target) in offer
                .targets
                .iter()
                .filter(|target| target.worktree.session_id == session_id.as_str())
                .enumerate()
            {
                if Self::has_room(&reclaim_services, needed).await {
                    if index == 0 {
                        notify(
                            "Deleted nothing: the volume already has the room the waiting node \
                             needs"
                                .to_string(),
                        );
                    }

                    break;
                }
                let (freed, notice) = Self::reclaim_target(&reclaim_services, target).await;
                freed_any |= freed;
                notify(notice);
            }
            if freed_any {
                Self::measure_session_task_worktrees(&reclaim_services, &session_id).await;
                reclaim_services.wake_graphs();
            }
        }));
    }

    /// Whether the worktree volume has `needed` bytes free; without a
    /// figure, freeing goes on through every listed worktree.
    async fn has_room(services: &AppServices, needed: Option<u64>) -> bool {
        let Some(needed) = needed else {
            return false;
        };

        services
            .fs_client()
            .available_space(services.base_path().to_path_buf())
            .await
            .is_ok_and(|free| free >= needed)
    }

    /// Removes the directories of `target` that are still ignored by a
    /// tracked rule while the worktree is parked, holding only its Env
    /// gates. Returns whether Git removed any, and the chat notice.
    async fn reclaim_target(services: &AppServices, target: &ReclaimTarget) -> (bool, String) {
        let branch = target.worktree.branch();
        let kept = format!("Kept {branch}: a node works in it or it changed since you looked");
        let Some(_environment) =
            Self::settled_environment(services, &target.worktree, RECLAIM_SETTLE_TIMEOUT).await
        else {
            return (false, kept);
        };
        let Some(resources) = Self::parked_resources(services, &target.worktree).await else {
            return (false, kept);
        };
        let git_client = services.git_client();
        let current = git_client
            .tracked_rule_ignored_directories(resources.folder.clone())
            .await
            .unwrap_or_default();
        let still_matching = target
            .directories
            .iter()
            .filter(|directory| current.contains(&directory.path))
            .map(|directory| directory.path.clone())
            .collect::<Vec<_>>();
        let clean = git_client
            .clean_ignored(resources.folder, still_matching)
            .await;
        // Only listed directories Git removed whole count; a directory that
        // holds a nested repository loses only the entries around it.
        let removed = target
            .directories
            .iter()
            .filter(|directory| clean.removed.contains(&directory.path))
            .collect::<Vec<_>>();
        let freed = removed
            .iter()
            .map(|directory| directory.size.bytes)
            .sum::<u64>();
        let inner = clean.removed.len() - removed.len();
        let kept_for_repositories = if inner == 0 {
            String::new()
        } else {
            format!(
                "; {inner} entries went from directories Git kept because repositories are nested \
                 in them"
            )
        };
        let stopped =
            ["; Git stopped early, so more may have gone", ""][usize::from(clean.is_complete)];
        if removed.is_empty() {
            return (
                inner > 0 || !clean.is_complete,
                format!("Freed nothing listed in {branch}{kept_for_repositories}{stopped}"),
            );
        }
        let paths = removed
            .iter()
            .map(|directory| directory.path.as_str())
            .collect::<Vec<_>>()
            .join(", ");

        (
            true,
            format!(
                "Freed {} in {branch}: {paths}{kept_for_repositories}{stopped}",
                format_size(freed)
            ),
        )
    }

    /// The resources of the worktree `id` while it is parked: its
    /// identifier is one Agentty generates, its record is ready, no queued
    /// or running execution of its session works in it, its folder is a real
    /// directory that passes the isolation check, and its status is clean,
    /// ignored files apart. `None` otherwise.
    async fn parked_resources(
        services: &AppServices,
        id: &TaskWorktreeId,
    ) -> Option<super::task_worktree::TaskWorktreeResources> {
        let resources = checked_resources(services.base_path(), id).ok()?;

        Self::is_parked_task_worktree(services, id, &resources.folder)
            .await
            .then_some(resources)
    }

    /// See [`Self::parked_resources`], for the folder `folder` of `id`.
    async fn is_parked_task_worktree(
        services: &AppServices,
        id: &TaskWorktreeId,
        folder: &Path,
    ) -> bool {
        let ready = services
            .db()
            .task_worktrees()
            .load_task_worktree(id)
            .await
            .ok()
            .flatten()
            .is_some_and(|row| row.state == TaskWorktreeState::Ready);
        let env = EnvId::TaskWorktree(id.clone());
        // Unreadable graphs count as a node working there.
        let in_use = Self::session_graph_states(services, id.session_id.as_str())
            .await
            .map_or(true, |graphs| {
                graphs.iter().any(|(graph, progress)| {
                    progress.nodes.iter().any(|state| {
                        matches!(
                            state.status,
                            GraphNodeStatus::Queued | GraphNodeStatus::Running
                        ) && graph
                            .nodes
                            .iter()
                            .any(|node| node.id == state.node_id && node.env_id == env)
                    })
                })
            });
        let fs_client = services.fs_client();
        let git_client = services.git_client();
        if !ready
            || in_use
            || fs_client.is_symlink(folder.to_path_buf())
            || !fs_client.is_dir(folder.to_path_buf())
            || super::isolation::validate_task_worktree(
                fs_client.as_ref(),
                git_client.as_ref(),
                folder,
                id,
            )
            .await
            .is_err()
        {
            return false;
        }

        git_client
            .is_worktree_clean(folder.to_path_buf())
            .await
            .unwrap_or(false)
    }
}

#[cfg(test)]
#[path = "task_worktree_reclaim_test.rs"]
mod tests;
