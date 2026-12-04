//! The remote the project's own branch syncs with.
//!
//! The project's checkout shares its Git configuration with every session's
//! worktree, so an agent can rewrite `origin` there, and a pull from or a push
//! to it would reach whatever it then names. The background fetch and the sync
//! of the checked-out branch therefore reach only the addresses of the remote
//! the user confirmed for the project, and never the live configuration. The
//! background fetch skips while `origin` is not that remote; a sync the user
//! starts asks first, in the prompt of [`crate::app::remote_confirmation`], and
//! a caller that cannot ask refuses.

use std::path::Path;

use ag_git::{GitClient, GitError, RemoteAddresses};

use crate::app::remote_confirmation::{
    CONFIRM_ON_THE_HOST, RemoteQuestion, changed_while_open, stored_addresses,
};
use crate::app::sync::SyncContext;
use crate::app::{App, SessionError};
use crate::infra::db::AppRepositories;
use crate::presentation::app_mode::AppMode;
use crate::presentation::remote_confirmation::{
    RemoteChoice, RemoteConfirmationDecision, RemotePrompt,
};

/// What the status bar says once when the background fetch skips.
const UNCONFIRMED_ORIGIN: &str = "origin not confirmed; press `s`";

/// What a failed sync says when the project has no confirmed remote, which
/// only a sync that skipped the confirmation can meet.
const NO_CONFIRMED_REMOTE: &str =
    "The project's remote is not confirmed; start the sync again to confirm it";

/// Why a sync refuses an `origin` that names a repository agents write in.
const AGENT_WRITABLE_ORIGIN: &str = "`origin` names a repository inside the project or Agentty's \
                                     session folders, where agents write";

/// How `origin` stands against the remote the user confirmed for the project.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum ProjectRemoteCheck {
    /// `origin` names the remote the user confirmed, whose addresses these
    /// are.
    Confirmed(RemoteAddresses),
    /// The project has no confirmed remote, or `origin` names another one, or
    /// none: nothing is fetched or pushed until the user confirms.
    Unconfirmed(RemoteQuestion),
}

/// What a sync the user starts does about the project's remote.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum ProjectSyncGate {
    /// The remote is confirmed: the sync goes on.
    Proceed,
    /// The user has to confirm first.
    Ask(RemoteQuestion),
    /// The sync cannot start, for this reason.
    Refuse(String),
}

/// Compares the live `origin` of the checkout at `repo_root` with the remote
/// the user confirmed for `project_id`.
///
/// # Errors
/// Returns an error when the store or Git cannot be read, or the project has
/// no confirmed remote and its repository no `origin`: there is nothing to
/// confirm.
pub(crate) async fn check_project_remote(
    db: &AppRepositories,
    git_client: &dyn GitClient,
    project_id: i64,
    repo_root: &Path,
) -> Result<ProjectRemoteCheck, GitError> {
    let project = confirmed_project_remote(db, project_id).await?;
    let shown = git_client.origin_addresses(repo_root.to_path_buf()).await?;

    match (project, shown) {
        (None, None) => Err(GitError::OutputParse(
            "The project's repository has no `origin` remote".to_string(),
        )),
        (Some(project), Some(shown)) if project == shown => {
            Ok(ProjectRemoteCheck::Confirmed(project))
        }
        (project, shown) => Ok(ProjectRemoteCheck::Unconfirmed(RemoteQuestion {
            can_keep_project: project.is_some(),
            project,
            shown,
        })),
    }
}

/// Decides what a sync the user starts does, given the checkout at
/// `repo_root` of `project_id`: an `origin` that names a repository inside
/// `repo_root` or `session_folders`, where agents write, is refused instead
/// of asked about.
pub(crate) async fn project_sync_gate(
    db: &AppRepositories,
    git_client: &dyn GitClient,
    project_id: i64,
    (repo_root, session_folders): (&Path, &Path),
) -> ProjectSyncGate {
    match check_project_remote(db, git_client, project_id, repo_root).await {
        Ok(ProjectRemoteCheck::Confirmed(_)) => ProjectSyncGate::Proceed,
        Ok(ProjectRemoteCheck::Unconfirmed(question)) => {
            if question
                .shown
                .as_ref()
                .is_some_and(|shown| shown.has_local_path_under(&[repo_root, session_folders]))
            {
                return ProjectSyncGate::Refuse(AGENT_WRITABLE_ORIGIN.to_string());
            }

            ProjectSyncGate::Ask(question)
        }
        Err(error) => ProjectSyncGate::Refuse(error.to_string()),
    }
}

/// Returns the addresses a sync of `project_id` pulls from and pushes to:
/// those of the remote the user confirmed, whatever `origin` names now.
///
/// # Errors
/// Returns why the sync cannot run: the store cannot be read, or the project
/// has no confirmed remote.
pub(crate) async fn project_sync_remote(
    db: &AppRepositories,
    project_id: i64,
) -> Result<RemoteAddresses, String> {
    confirmed_project_remote(db, project_id)
        .await
        .map_err(|error| error.to_string())?
        .ok_or_else(|| NO_CONFIRMED_REMOTE.to_string())
}

/// Applies the user's `choice` for `project_id` against what the prompt
/// showed: the confirmation holds only while the project's confirmed remote
/// is still the one shown, or still none.
///
/// # Errors
/// Returns an error when the store cannot be written, or the project's
/// remote changed since the prompt showed it.
pub(crate) async fn confirm_project_remote(
    db: &AppRepositories,
    project_id: i64,
    question: &RemoteQuestion,
    (choice, confirmed_at): (RemoteChoice, i64),
) -> Result<(), SessionError> {
    let projects = db.projects();
    let done = match (choice, &question.shown, &question.project) {
        (RemoteChoice::UseShown, Some(shown), project) => {
            projects
                .replace_project_remote(
                    project_id,
                    project.as_ref().map(stored_addresses),
                    &stored_addresses(shown),
                    confirmed_at,
                )
                .await?
        }
        (RemoteChoice::KeepProject, _, Some(project)) if question.can_keep_project => {
            confirmed_project_remote(db, project_id)
                .await
                .is_ok_and(|current| current.as_ref() == Some(project))
        }
        _ => false,
    };
    if done {
        return Ok(());
    }

    Err(changed_while_open())
}

/// The remote the user confirmed for `project_id`, when they did.
async fn confirmed_project_remote(
    db: &AppRepositories,
    project_id: i64,
) -> Result<Option<RemoteAddresses>, GitError> {
    let row = db
        .projects()
        .load_project_remote(project_id)
        .await
        .map_err(|error| {
            GitError::OutputParse(format!(
                "Agentty could not read the project's confirmed remote: {error}"
            ))
        })?;

    Ok(row.map(|row| RemoteAddresses {
        fetch_url: row.remote.fetch_url,
        push_urls: row.remote.push_urls,
    }))
}

impl App {
    /// Starts the sync of the active project's branch as the user asked, and
    /// asks first when its remote is not the one the user confirmed.
    ///
    /// A sync that already runs is left alone, and a sync that cannot start
    /// says why in the status bar.
    pub(crate) async fn request_sync_main(&mut self) {
        let sync_context = self.sync_handle.context_snapshot();
        if self
            .project_sync_statuses
            .get(&sync_context.project_id)
            .is_some_and(crate::app::ProjectSyncStatus::is_running)
        {
            return;
        }
        match self.project_sync_gate_of(&sync_context).await {
            ProjectSyncGate::Proceed => self.start_sync_main(),
            ProjectSyncGate::Ask(question) => {
                self.mode = AppMode::ProjectRemoteConfirmation {
                    project_id: sync_context.project_id,
                    prompt: Box::new(RemotePrompt::for_project((
                        question.shown,
                        question.project,
                    ))),
                };
            }
            ProjectSyncGate::Refuse(message) => {
                let session_model = self.sessions.default_session_model();
                self.block_sync_main(sync_context, session_model, message);
            }
        }
    }

    /// Returns why a caller that cannot ask the user may not sync the project
    /// `sync_context` describes: its remote is not the confirmed one, which
    /// the user confirms in Agentty on the host.
    ///
    /// # Errors
    /// Returns the refusal when the sync may not start.
    pub(crate) async fn require_confirmed_project_remote(
        &self,
        sync_context: &SyncContext,
    ) -> Result<(), String> {
        match self.project_sync_gate_of(sync_context).await {
            ProjectSyncGate::Proceed => Ok(()),
            ProjectSyncGate::Ask(_) => Err(CONFIRM_ON_THE_HOST.to_string()),
            ProjectSyncGate::Refuse(message) => Err(message),
        }
    }

    /// Applies the decision a key made in the open project remote prompt: a
    /// choice confirms what the prompt showed and starts the sync it held
    /// back, cancel drops it, and anything else keeps the prompt open.
    ///
    /// The sync that goes on runs for the active project, which the prompt
    /// cannot outlive a switch of: it is modal. A sync reads the confirmed
    /// remote of its own project, so it never reaches one the user did not
    /// confirm.
    pub(crate) async fn apply_project_remote_confirmation_decision(
        &mut self,
        decision: RemoteConfirmationDecision,
        (project_id, prompt): (i64, Box<RemotePrompt>),
    ) {
        let choice = match decision {
            RemoteConfirmationDecision::Stay => {
                self.mode = AppMode::ProjectRemoteConfirmation { project_id, prompt };

                return;
            }
            RemoteConfirmationDecision::Cancel => {
                self.mode = AppMode::List;

                return;
            }
            RemoteConfirmationDecision::Choose(choice) => choice,
        };
        let question = RemoteQuestion {
            can_keep_project: prompt.can_keep_project,
            project: prompt.project,
            shown: prompt.shown,
        };
        let confirmed_at = self.remote_confirmation_time();
        let confirmed = confirm_project_remote(
            self.services.db(),
            project_id,
            &question,
            (choice, confirmed_at),
        )
        .await;
        match confirmed {
            Ok(()) => {
                self.mode = AppMode::List;
                self.start_sync_main();
            }
            Err(error) => {
                self.mode = AppMode::SyncBlockedPopup {
                    default_branch: None,
                    is_loading: false,
                    message: error.to_string(),
                    project_name: None,
                    title: "Remote not confirmed".to_string(),
                };
            }
        }
    }

    /// Says, for each of `project_ids` in order, that its background fetch
    /// skips; see [`Self::show_project_remote_unconfirmed`].
    pub(crate) fn show_remotes_unconfirmed(&mut self, project_ids: Vec<i64>) {
        for project_id in project_ids {
            self.show_project_remote_unconfirmed(project_id);
        }
    }

    /// Says once that the background fetch of `project_id` skips, because
    /// `origin` is not the remote the user confirmed; a sync the user starts
    /// asks.
    pub(crate) fn show_project_remote_unconfirmed(&mut self, project_id: i64) {
        if self
            .project_sync_statuses
            .get(&project_id)
            .is_some_and(crate::app::ProjectSyncStatus::is_running)
        {
            return;
        }
        let Some(context) = self.projects.context(project_id) else {
            return;
        };
        let target = (
            project_id,
            context.name().to_string(),
            context
                .git_branch()
                .map_or_else(|| "not detected".to_string(), str::to_string),
        );
        self.show_project_sync_blocked(target, UNCONFIRMED_ORIGIN.to_string());
    }

    /// Reads where the sync of the project `sync_context` describes stands
    /// against the remote the user confirmed.
    async fn project_sync_gate_of(&self, sync_context: &SyncContext) -> ProjectSyncGate {
        let repo_root = crate::app::sync::repo_root(sync_context).await;

        project_sync_gate(
            self.services.db(),
            sync_context.git_client.as_ref(),
            sync_context.project_id,
            (&repo_root, self.services.base_path()),
        )
        .await
    }
}

#[cfg(test)]
#[path = "project_remote_test.rs"]
mod tests;
