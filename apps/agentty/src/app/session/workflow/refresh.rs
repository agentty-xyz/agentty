//! Session refresh scheduling and post-reload view state restoration.

use std::collections::HashSet;
use std::path::Path;
use std::time::Instant;

use ag_forge as forge;
use tracing::warn;

use super::SESSION_REFRESH_INTERVAL;
use super::load::{LoadedProjectSessions, SessionLoadInput};
use crate::app::session::SessionError;
use crate::app::{AppServices, ProjectManager, SessionManager};
use crate::domain::session::{ForgeKind, ReviewRequest, SessionId, Status};
use crate::domain::session_order::{self, ArchiveAction};
use crate::presentation::app_mode::{AppMode, ConfirmationViewMode, HelpContext};

impl SessionManager {
    /// Reloads session rows when the metadata cache indicates a change.
    ///
    /// This is a low-frequency fallback safety poll; primary refreshes should
    /// come from explicit `RefreshSessions` events. Returns `true` when the
    /// poll detected persisted changes and refreshed the in-memory snapshots.
    ///
    /// The metadata compares the session count across every project, which
    /// feeds the global activity heatmap, with the active project's latest
    /// update, so session updates in other projects do not trigger a reload.
    pub async fn refresh_sessions_if_needed(
        &mut self,
        mode: &mut AppMode,
        projects: &ProjectManager,
        services: &AppServices,
    ) -> bool {
        if !self.is_session_refresh_due() {
            return false;
        }

        self.state.refresh_deadline = self.next_refresh_deadline();

        let Ok(sessions_metadata) = services
            .db()
            .sessions()
            .load_sessions_metadata(projects.active_project_id())
            .await
        else {
            return false;
        };
        if sessions_metadata == self.state.active_page().sessions_metadata() {
            return false;
        }

        self.reload_sessions(mode, projects, services, Some(sessions_metadata))
            .await;

        true
    }

    /// Reloads sessions immediately, bypassing refresh deadline checks.
    pub(crate) async fn refresh_sessions_now(
        &mut self,
        mode: &mut AppMode,
        projects: &ProjectManager,
        services: &AppServices,
    ) {
        let sessions_metadata = services
            .db()
            .sessions()
            .load_sessions_metadata(projects.active_project_id())
            .await
            .ok();
        self.reload_sessions(mode, projects, services, sessions_metadata)
            .await;
        self.state.refresh_deadline = self.next_refresh_deadline();
    }

    /// Loads or reloads the viewed page of `project_id`, a listed project the
    /// terminal does not show, from its checkout at `working_dir`.
    ///
    /// The page holds the project's first archive page with worktree
    /// availability and detected branch names, as the active page does, but
    /// no activity history or selection; its git statuses come from the
    /// project's background poll. A reload keeps the page's lease, its
    /// sessions' transient rows, and its git statuses. Returns whether the
    /// page loaded; a failed load keeps the previous page, or none.
    pub(crate) async fn load_viewed_page(
        &mut self,
        services: &AppServices,
        project_id: i64,
        working_dir: &Path,
    ) -> bool {
        let sessions_metadata = services
            .db()
            .sessions()
            .load_sessions_metadata(project_id)
            .await;
        let clock = services.clock();
        let fs_client = services.fs_client();
        let mut previous_transcripts = self.state.take_viewed_page_transcripts(project_id);
        let loaded = Self::try_load_project_sessions(
            SessionLoadInput {
                active_project_id: project_id,
                active_session_id: None,
                archive_limit: session_order::ARCHIVE_PAGE_SIZE,
                base: services.base_path(),
                clock: clock.as_ref(),
                db: services.db(),
                fs_client: fs_client.as_ref(),
                working_dir,
            },
            self.state.handles_mut(),
            &mut previous_transcripts,
        )
        .await;
        let LoadedProjectSessions {
            archive_page,
            session_worktree_availability,
            sessions,
        } = match loaded {
            Ok(loaded) => loaded,
            Err(error) => {
                warn!(%error, project_id, "keeping the viewed page after a load failure");
                self.state
                    .restore_viewed_page_transcripts(project_id, previous_transcripts);

                return false;
            }
        };
        let session_branch_names = self.detect_session_branch_names(&sessions).await;
        let page = self.state.viewed_page_mut_or_insert(project_id);
        page.set_archive_page(
            archive_page.archived_session_count,
            archive_page.has_more_archived_sessions,
        );
        page.replace_sessions(sessions);
        page.set_session_worktree_availability(session_worktree_availability);
        page.set_session_branch_names(session_branch_names);
        // A failed read leaves a fingerprint the next refresh will not match.
        page.set_sessions_metadata(sessions_metadata.unwrap_or_default());

        true
    }

    /// Loads the next archive page and focuses its first newly loaded session.
    pub(crate) async fn load_more_archived_sessions(
        &mut self,
        mode: &mut AppMode,
        projects: &ProjectManager,
        services: &AppServices,
    ) {
        let previous_ids: HashSet<_> = self
            .state
            .sessions()
            .iter()
            .map(|session| session.id.clone())
            .collect();
        let previous_limit = self.state.active_page().archive_limit;
        self.state.active_page_mut().archive_limit =
            previous_limit.saturating_add(session_order::ARCHIVE_PAGE_SIZE);
        if !self.reload_sessions(mode, projects, services, None).await {
            self.state.active_page_mut().archive_limit = previous_limit;

            return;
        }
        let sessions = self.state.sessions();
        let next_index = session_order::selectable_session_indexes(sessions)
            .into_iter()
            .find(|index| {
                let session = &sessions[*index];

                matches!(session.status, Status::Done | Status::Canceled)
                    && !previous_ids.contains(&session.id)
            })
            .or_else(|| {
                session_order::selectable_session_indexes(sessions)
                    .last()
                    .copied()
            });
        self.state.table_state.select(next_index);
    }

    /// Collapses the archive back to its first page and focuses the
    /// `Load more...` action so the archive can be expanded again.
    pub(crate) async fn show_less_archived_sessions(
        &mut self,
        mode: &mut AppMode,
        projects: &ProjectManager,
        services: &AppServices,
    ) {
        let previous_limit = self.state.active_page().archive_limit;
        self.state.active_page_mut().archive_limit = session_order::ARCHIVE_PAGE_SIZE;
        if !self.reload_sessions(mode, projects, services, None).await {
            self.state.active_page_mut().archive_limit = previous_limit;

            return;
        }
        if !self.state.select_archive_action(ArchiveAction::LoadMore) {
            let last_index = session_order::selectable_session_indexes(self.state.sessions())
                .last()
                .copied();
            self.state.table_state.select(last_index);
        }
    }

    /// Refreshes one linked review request and persists the latest normalized
    /// remote state.
    ///
    /// Linked review requests remain available for `Done` and `Canceled`
    /// sessions. When merge or cancel cleanup has removed the session
    /// worktree, this reconstructs the forge remote from the stored review
    /// request URL so refresh can continue without reviving legacy worktree
    /// behavior.
    ///
    /// # Errors
    /// Returns an error if the session is missing, has no linked review
    /// request, the forge remote cannot be resolved, the provider refresh
    /// fails, or persistence fails.
    pub async fn refresh_review_request(
        &mut self,
        services: &AppServices,
        session_id: &str,
    ) -> Result<ReviewRequest, SessionError> {
        let session = self.session_or_err(session_id)?;
        let linked_review_request = session.review_request.clone().ok_or_else(|| {
            SessionError::Workflow("Session has no linked review request".to_string())
        })?;
        let remote = self
            .review_request_remote(services, session, Some(&linked_review_request))
            .await?;
        let refreshed_summary = services
            .review_request_client()
            .refresh_review_request(remote, linked_review_request.summary.display_id.clone())
            .await
            .map_err(|error| SessionError::Workflow(error.detail_message()))?;
        self.store_review_request_summary(services, session_id, refreshed_summary)
            .await
    }

    /// Reloads sessions and derived statistics, then restores UI state.
    async fn reload_sessions(
        &mut self,
        mode: &mut AppMode,
        projects: &ProjectManager,
        services: &AppServices,
        sessions_metadata: Option<(i64, i64)>,
    ) -> bool {
        let selected_archive_action = self.selected_archive_action();
        let selected_index = self.state.table_state.selected();
        let selected_session_id = selected_index
            .and_then(|index| self.state.sessions().get(index))
            .map(|session| session.id.clone());
        let detail_session_id = Self::mode_session_id(mode).cloned();

        let archive_limit = self.state.active_page().archive_limit;
        let project_id = projects.active_project_id();
        let clock = services.clock();
        let fs_client = services.fs_client();
        let mut previous_transcripts = self.state.take_session_transcripts();
        let (sessions, stats_activity, session_worktree_availability, archive_page) =
            match Self::try_load_sessions_with_fs_client(
                SessionLoadInput {
                    archive_limit,
                    active_project_id: project_id,
                    active_session_id: detail_session_id.as_deref(),
                    base: services.base_path(),
                    clock: clock.as_ref(),
                    db: services.db(),
                    fs_client: fs_client.as_ref(),
                    working_dir: projects.working_dir(),
                },
                self.state.handles_mut(),
                &mut previous_transcripts,
            )
            .await
            {
                Ok(loaded_sessions) => loaded_sessions,
                Err(error) => {
                    warn!(%error, "preserving active session state after refresh failure");
                    self.state.restore_session_transcripts(previous_transcripts);

                    return false;
                }
            };
        let page = self.state.active_page_mut();
        page.set_project_id(project_id);
        page.set_archive_page(
            archive_page.archived_session_count,
            archive_page.has_more_archived_sessions,
        );
        for session in &sessions {
            crate::diag!(
                "reload_sessions session={} status={:?} previous={:?}",
                session.id,
                session.status,
                self.state
                    .sessions()
                    .iter()
                    .find(|previous| previous.id == session.id)
                    .map(|previous| previous.status)
            );
        }
        self.state.replace_sessions(sessions);
        self.state
            .replace_session_worktree_availability(session_worktree_availability);
        self.refresh_session_branch_names().await;
        self.stats_activity = stats_activity;
        self.restore_table_selection(selected_session_id.as_deref(), selected_index);
        if let Some(action) = selected_archive_action {
            self.state.select_archive_action(action);
        }
        self.ensure_mode_session_exists(mode);

        let active_session_ids: HashSet<SessionId> = self
            .sessions()
            .iter()
            .map(|session| session.id.clone())
            .collect();
        self.state
            .retain_follow_up_task_positions(&active_session_ids);
        self.state.retain_session_branch_names(&active_session_ids);
        self.state.retain_session_git_statuses(&active_session_ids);

        if let Some(sessions_metadata) = sessions_metadata {
            self.state
                .active_page_mut()
                .set_sessions_metadata(sessions_metadata);
        } else {
            self.update_sessions_metadata_cache(services).await;
        }

        true
    }

    /// Returns the session whose detail is visible or being edited in the
    /// current application mode.
    fn mode_session_id(mode: &AppMode) -> Option<&SessionId> {
        match mode {
            AppMode::ExecutionGraph(view) => Some(&view.restore.session_id),
            AppMode::Confirmation {
                session_id: Some(session_id),
                ..
            }
            | AppMode::Prompt { session_id, .. }
            | AppMode::Question { session_id, .. }
            | AppMode::View { session_id, .. }
            | AppMode::DiffLoading { session_id, .. }
            | AppMode::Diff { session_id, .. }
            | AppMode::Help {
                context: HelpContext::View { session_id, .. } | HelpContext::Diff { session_id, .. },
                ..
            }
            | AppMode::ViewInfoPopup {
                restore_view: ConfirmationViewMode { session_id, .. },
                ..
            }
            | AppMode::LaunchConfigurationSelector {
                restore_view: ConfirmationViewMode { session_id, .. },
                ..
            }
            | AppMode::PublishBranchInput {
                restore_view: ConfirmationViewMode { session_id, .. },
                ..
            }
            | AppMode::RemoteConfirmation {
                restore_view: ConfirmationViewMode { session_id, .. },
                ..
            } => Some(session_id),
            AppMode::NodePublishConsent { restore, .. } => Some(restore.session_id()),
            AppMode::ChatGptSignIn { dialog } => Some(dialog.session_id()),
            AppMode::ApiKeyInput { dialog } => Some(dialog.session_id()),
            _ => None,
        }
    }

    /// Returns `true` when periodic session refresh should run.
    pub(crate) fn is_session_refresh_due(&self) -> bool {
        self.state.clock.now_instant() >= self.state.refresh_deadline
    }

    /// Computes the next refresh deadline from the injected clock.
    fn next_refresh_deadline(&self) -> Instant {
        self.state.clock.now_instant() + SESSION_REFRESH_INTERVAL
    }

    /// Resolves forge remote metadata for one persisted review-request link.
    ///
    /// The repository comes from the fetch address the host recorded for the
    /// session, never from the worktree's configuration. When that remote
    /// cannot be resolved, the stored review-request URL stands in.
    pub(super) async fn review_request_remote(
        &self,
        services: &AppServices,
        session: &crate::domain::session::Session,
        review_request: Option<&ReviewRequest>,
    ) -> Result<forge::ForgeRemote, SessionError> {
        if let Ok(repo_url) =
            crate::app::node_pull_request::session_repo_url(services.db(), &session.id).await
        {
            return services
                .review_request_client()
                .detect_remote(repo_url)
                .map_err(|error| SessionError::Workflow(error.detail_message()));
        }

        let repo_url = review_request
            .and_then(Self::review_request_repo_url)
            .ok_or_else(|| {
                SessionError::Workflow(
                    "Failed to resolve repository remote for linked review request".to_string(),
                )
            })?;

        services
            .review_request_client()
            .detect_remote(repo_url)
            .map_err(|error| SessionError::Workflow(error.detail_message()))
    }

    /// Derives a repository URL from one persisted review-request web URL.
    pub(crate) fn review_request_repo_url(review_request: &ReviewRequest) -> Option<String> {
        let web_url = review_request.summary.web_url.trim_end_matches('/');

        match review_request.summary.forge_kind {
            ForgeKind::GitHub => web_url
                .split_once("/pull/")
                .map(|(repo_url, _)| repo_url.to_string()),
            ForgeKind::GitLab => web_url
                .split_once("/-/merge_requests/")
                .or_else(|| web_url.split_once("/merge_requests/"))
                .map(|(repo_url, _)| repo_url.to_string()),
        }
    }

    /// Restores table selection after session list reload.
    fn restore_table_selection(
        &mut self,
        selected_session_id: Option<&str>,
        selected_index: Option<usize>,
    ) {
        let session_count = self.state.sessions().len();
        if session_count == 0 {
            self.state.table_state.select(None);

            return;
        }

        if let Some(session_id) = selected_session_id
            && let Some(index) = self
                .sessions()
                .iter()
                .position(|session| session.id == session_id)
        {
            self.state.table_state.select(Some(index));

            return;
        }

        let restored_index = selected_index.map(|index| index.min(session_count - 1));
        self.state.table_state.select(restored_index);
    }

    /// Switches back to list mode if the currently viewed session is missing.
    fn ensure_mode_session_exists(&self, mode: &mut AppMode) {
        let mode_session_id = Self::mode_session_id(mode);
        let Some(session_id) = mode_session_id else {
            return;
        };
        if self.session_index_for_id(session_id).is_none() {
            *mode = AppMode::List;
        }
    }

    /// Refreshes the active page's cached session metadata, used by
    /// incremental list reloads, for the project the page holds.
    pub(crate) async fn update_sessions_metadata_cache(&mut self, services: &AppServices) {
        let project_id = self.state.active_page().project_id();
        if let Ok(sessions_metadata) = services
            .db()
            .sessions()
            .load_sessions_metadata(project_id)
            .await
        {
            self.state
                .active_page_mut()
                .set_sessions_metadata(sessions_metadata);
        }
    }
}

/// Outcome from syncing one session's review request state with the forge.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum SyncReviewRequestOutcome {
    /// The linked review request is still open.
    Open {
        /// Short display identifier (for example `#42`).
        display_id: String,
        /// Optional provider-specific status detail.
        status_summary: Option<String>,
    },
    /// The linked review request was merged upstream.
    Merged {
        /// Short display identifier (for example `#42`).
        display_id: String,
        /// Optional session branch `HEAD` hash observed during sync for
        /// continuation context.
        session_head_hash: Option<String>,
    },
    /// The linked review request was closed without merge.
    Closed {
        /// Short display identifier (for example `#42`).
        display_id: String,
    },
    /// No review request was found for the session branch.
    NoReviewRequest,
}

#[cfg(test)]
#[path = "refresh_test.rs"]
mod tests;
