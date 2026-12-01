//! Host layout and removal of task worktree Envs.
//!
//! A task worktree is a sibling of its session's worktree under the Agentty
//! worktree base, on its own branch. The session owns it: deleting the
//! session, or a cancel the user confirmed in the terminal, removes every
//! task worktree it still keeps; any other end of the session keeps those
//! that hold work.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use ag_git as git;
use ag_session::{GraphNode, TASK_WORKTREE_LIMIT, TaskWorktreeId, TranscriptNotice};
use tracing::warn;

use super::isolation;
use crate::app::session::SessionError;
use crate::app::{AppServices, SessionManager};
use crate::infra::db::{AppRepositories, TaskWorktreeState};
use crate::infra::fs::{FsClient, FsError};

/// Directory and branch of one task worktree on this host.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct TaskWorktreeResources {
    /// Branch the worktree checks out.
    pub(crate) branch: String,
    /// Worktree directory under the Agentty worktree base.
    pub(crate) folder: PathBuf,
    /// Durable identity that names the record to delete after removal.
    pub(crate) id: TaskWorktreeId,
}

impl TaskWorktreeResources {
    /// Places one task worktree beside its session's worktree under `base`.
    pub(crate) fn new(base: &Path, id: TaskWorktreeId) -> Self {
        Self {
            branch: id.branch(),
            folder: base.join(id.directory_name()),
            id,
        }
    }
}

impl SessionManager {
    /// Returns the directory of `worktree` under the worktree base `base`.
    pub(in crate::app) fn task_worktree_folder(base: &Path, worktree: &TaskWorktreeId) -> PathBuf {
        TaskWorktreeResources::new(base, worktree.clone()).folder
    }

    /// Makes `worktree`, which graph node `node` works in, ready for the
    /// node's run, creating it when its record says it is still being
    /// created, and returns the chat notice of a creation.
    ///
    /// Creation holds the worktree cleanup lane, so no prune or removal of
    /// Agentty's overlaps it. A branch of the worktree's name that does not
    /// point at the recorded base commit holds other work, so creation then
    /// stops before touching it or its checkout. Otherwise it first discards
    /// what an interrupted creation left: the directory, its Git record, and
    /// the branch. It then fixes the base commit
    /// from the recorded base branch (the first commit recorded wins, so a
    /// retry starts from the same one), adds the worktree on its own branch,
    /// prepares the node's backend there, checks its isolation, and marks
    /// it ready. A failure leaves the record being created, so a retry
    /// starts over.
    ///
    /// # Errors
    /// Returns an error when the record is missing or being removed, a
    /// ready worktree's folder is missing, a branch with other work holds
    /// its name, or any Git, filesystem, backend, or database step fails.
    pub(in crate::app) async fn prepare_task_worktree(
        services: &AppServices,
        session_folder: &Path,
        worktree: &TaskWorktreeId,
        node: &GraphNode,
    ) -> Result<Option<String>, SessionError> {
        let records = services.db().task_worktrees();
        let resources = TaskWorktreeResources::new(services.base_path(), worktree.clone());
        let fs_client = services.fs_client();
        let git_client = services.git_client();
        let row = records
            .load_task_worktree(worktree)
            .await?
            .ok_or_else(|| task_worktree_error(&resources, "has no record"))?;
        match row.state {
            TaskWorktreeState::Ready if fs_client.is_dir(resources.folder.clone()) => {
                return Ok(None);
            }
            TaskWorktreeState::Ready => {
                return Err(task_worktree_error(
                    &resources,
                    "is ready but its folder is missing",
                ));
            }
            TaskWorktreeState::Removing => {
                return Err(task_worktree_error(&resources, "is being removed"));
            }
            TaskWorktreeState::Creating => {}
        }

        let lane = services.worktree_cleanup_lane();
        let _creation_turn = lane.lock().await;
        let repo_root = git_client
            .main_repo_root(session_folder.to_path_buf())
            .await?;
        // Node publishing reads and pushes objects only from the repository
        // the host recorded from the project's path. A session folder whose
        // `.git` pointer leads to another repository makes no node worktree.
        let recorded = Self::session_common_dir(services, worktree.session_id.as_str()).await?;
        let found = git_client.repository_common_dir(repo_root.clone()).await?;
        if found != recorded {
            let wait = ag_session::NodePublishWait::OtherRepository {
                found: found.display().to_string(),
                expected: recorded.display().to_string(),
            };

            return Err(task_worktree_error(&resources, &wait.wording()));
        }
        Self::discard_creation_leftovers(
            (fs_client.as_ref(), git_client.as_ref()),
            &resources,
            &repo_root,
            row.base_commit.as_deref(),
        )
        .await?;
        let base_ref = row.base_ref.unwrap_or_default();
        let base_commit = match row.base_commit {
            Some(base_commit) => base_commit,
            None => {
                git_client
                    .ref_hash(repo_root.clone(), base_ref.clone())
                    .await?
            }
        };
        let base_commit = records
            .fix_task_worktree_base(worktree, &base_commit)
            .await?
            .ok_or_else(|| task_worktree_error(&resources, "stopped being created"))?;
        git_client
            .create_worktree(
                repo_root,
                resources.folder.clone(),
                resources.branch.clone(),
                base_commit,
            )
            .await?;
        services
            .setup_session_backend(node.agent.kind(), &resources.folder)
            .map_err(|error| {
                SessionError::Workflow(format!("Failed to set up the node's backend: {error}"))
            })?;
        isolation::validate_task_worktree(
            fs_client.as_ref(),
            git_client.as_ref(),
            &resources.folder,
            worktree,
        )
        .await?;
        if !records.mark_task_worktree_ready(worktree).await? {
            return Err(task_worktree_error(&resources, "stopped being created"));
        }
        let used = records
            .list_task_worktrees(worktree.session_id.as_str())
            .await?
            .len();

        Ok(Some(TranscriptNotice::Worktree.format(format!(
            "Created {} for node {} from {base_ref} ({used} of {TASK_WORKTREE_LIMIT} worktrees in \
             use)",
            resources.branch, node.id
        ))))
    }

    /// Discards what an interrupted creation of `resources` left in
    /// `repo_root`: its directory, or a link in its place without following
    /// it, its Git record, including the lock an interrupted `git worktree
    /// add` keeps on it, and its branch, at the head it read. A branch that
    /// does not point at `base_commit`, the recorded one, holds other work,
    /// so it refuses before touching anything, and a checkout holding other
    /// work keeps its files as well as its branch.
    ///
    /// # Errors
    /// Refuses such a branch, and returns filesystem and Git failures.
    async fn discard_creation_leftovers(
        (fs_client, git_client): (&dyn FsClient, &dyn git::GitClient),
        resources: &TaskWorktreeResources,
        repo_root: &Path,
        base_commit: Option<&str>,
    ) -> Result<(), SessionError> {
        let leftover_branch = git_client
            .ref_hash(
                repo_root.to_path_buf(),
                format!("refs/heads/{}", resources.branch),
            )
            .await
            .ok();
        if leftover_branch
            .as_deref()
            .is_some_and(|head| base_commit != Some(head))
        {
            return Err(task_worktree_error(
                resources,
                "cannot be created because its branch already exists with other work; Agentty \
                 leaves that branch and its checkout alone, so rename or delete it, then retry \
                 the node",
            ));
        }
        if fs_client.is_symlink(resources.folder.clone()) {
            fs_client.remove_file(resources.folder.clone()).await?;
        } else if fs_client.is_dir(resources.folder.clone()) {
            fs_client.remove_dir_all(resources.folder.clone()).await?;
        }
        // Only a worktree still being created reaches here, so a lock on its
        // record is the one an interrupted `git worktree add` kept.
        if git_client
            .worktree_lock(repo_root.to_path_buf(), resources.folder.clone())
            .await?
            != git::WorktreeLock::Unlocked
        {
            git_client
                .unlock_worktree(repo_root.to_path_buf(), resources.folder.clone())
                .await?;
        }
        git_client.prune_worktrees(repo_root.to_path_buf()).await?;
        if let Some(head) = leftover_branch {
            git_client
                .delete_branch_at(repo_root.to_path_buf(), resources.branch.clone(), head)
                .await?;
        }

        Ok(())
    }

    /// Loads a session's task worktrees, so deletion can still remove them
    /// after the session's records cascade away.
    ///
    /// # Errors
    /// Returns an error when the records cannot be read.
    pub(super) async fn load_task_worktrees(
        repositories: &AppRepositories,
        base: &Path,
        session_id: &str,
    ) -> Result<Vec<TaskWorktreeResources>, SessionError> {
        Ok(repositories
            .task_worktrees()
            .list_task_worktrees(session_id)
            .await?
            .into_iter()
            .map(|row| TaskWorktreeResources::new(base, row.id))
            .collect())
    }

    /// Removes the task worktrees a canceled session keeps, deleting each
    /// record only once its directory and branch are gone.
    ///
    /// A worktree whose removal fails keeps its record in the removing
    /// state, so it still counts toward the session's limit and a later
    /// cleanup can find it. `repo_root` lets a branch be deleted even when
    /// its worktree directory was never fully created; without it, the root
    /// is resolved from each worktree. Callers hold the worktree cleanup
    /// lane.
    pub(super) async fn remove_canceled_task_worktrees(
        repositories: &AppRepositories,
        fs_client: Arc<dyn FsClient>,
        git_client: Arc<dyn git::GitClient>,
        worktrees: Vec<TaskWorktreeResources>,
        repo_root: Option<PathBuf>,
        session_id: &str,
    ) {
        for worktree in worktrees {
            // Only Agentty's own interrupted `git worktree add` locks the
            // record of a worktree still being created.
            let own_lock = repositories
                .task_worktrees()
                .load_task_worktree(&worktree.id)
                .await
                .ok()
                .flatten()
                .is_some_and(|row| row.state == crate::infra::db::TaskWorktreeState::Creating);
            if let Err(error) = repositories
                .task_worktrees()
                .begin_task_worktree_removal(&worktree.id)
                .await
            {
                warn!(%session_id, %error, "failed to mark a task worktree for removal");

                continue;
            }
            let id = worktree.id.clone();
            let cleanup_errors = Self::remove_task_worktree_resources(
                fs_client.as_ref(),
                git_client.as_ref(),
                (worktree, own_lock),
                repo_root.clone(),
            )
            .await;
            if !cleanup_errors.is_empty() {
                Self::warn_cleanup_errors(session_id, &cleanup_errors);

                continue;
            }
            if let Err(error) = repositories
                .task_worktrees()
                .delete_task_worktree(&id)
                .await
            {
                warn!(%session_id, %error, "failed to delete a removed task worktree record");
            }
        }
    }

    /// Removes one task worktree's directory, Git record, and branch.
    ///
    /// A directory or branch that is already gone counts as removed, so a
    /// reservation that never got its directory, or a retry after a partial
    /// removal, can still finish. Returns the failures that leave something
    /// behind, including a repository that cannot be resolved, because the
    /// branch could then survive its record. Deletion and cancellation both
    /// remove task worktrees through this routine. A lock on Git's record
    /// is lifted only when `own_lock` says Agentty placed it, as its
    /// interrupted creation does.
    pub(super) async fn remove_task_worktree_resources(
        fs_client: &dyn FsClient,
        git_client: &dyn git::GitClient,
        (worktree, own_lock): (TaskWorktreeResources, bool),
        repo_root: Option<PathBuf>,
    ) -> Vec<String> {
        let mut cleanup_errors = Vec::new();
        let repo_root = match repo_root {
            Some(repo_root) => Some(repo_root),
            None => git_client
                .main_repo_root(worktree.folder.clone())
                .await
                .ok(),
        };

        if let Err(FsError::Io(error)) = fs_client.remove_dir_all(worktree.folder.clone()).await
            && error.kind() != std::io::ErrorKind::NotFound
        {
            cleanup_errors.push(format!("failed to remove worktree directory: {error}"));
        }

        let Some(repo_root) = repo_root else {
            cleanup_errors.push("failed to resolve the repository of the branch".to_string());

            return cleanup_errors;
        };
        // A lock on the worktree's record is left to whoever placed it, so
        // its record and branch stay until they lift it.
        match git_client
            .worktree_lock(repo_root.clone(), worktree.folder.clone())
            .await
        {
            Ok(git::WorktreeLock::Unlocked) => {}
            Ok(git::WorktreeLock::Locked(_)) if own_lock => {
                if let Err(error) = git_client
                    .unlock_worktree(repo_root.clone(), worktree.folder.clone())
                    .await
                {
                    cleanup_errors.push(format!("failed to unlock the worktree record: {error}"));

                    return cleanup_errors;
                }
            }
            Ok(git::WorktreeLock::Locked(_)) => {
                cleanup_errors.push("Git keeps the worktree record locked".to_string());

                return cleanup_errors;
            }
            Err(error) => {
                cleanup_errors.push(format!("failed to read the worktree record: {error}"));

                return cleanup_errors;
            }
        }
        if let Err(error) = git_client.prune_worktrees(repo_root.clone()).await {
            cleanup_errors.push(format!("failed to prune worktree record: {error}"));
        }
        // A failed deletion only matters while the branch still resolves.
        if let Err(error) = git_client
            .delete_branch(repo_root.clone(), worktree.branch.clone())
            .await
            && git_client
                .ref_hash(repo_root, format!("refs/heads/{}", worktree.branch))
                .await
                .is_ok()
        {
            cleanup_errors.push(format!("failed to delete branch: {error}"));
        }

        cleanup_errors
    }
}

/// Says what keeps the task worktree of `resources` from being used.
fn task_worktree_error(resources: &TaskWorktreeResources, detail: &str) -> SessionError {
    SessionError::Workflow(format!("Task worktree `{}` {detail}", resources.branch))
}

#[cfg(test)]
#[path = "task_worktree_test.rs"]
pub(super) mod tests;
