//! Opening the Sync queue picker from the Sessions list, toggling its
//! repository filter, claiming selected ready tasks explicitly, and spawning
//! one isolated session per claimed task.

use uuid::Uuid;

use crate::app::platform::PlatformUpdate;
use crate::app::platform_sync::{SyncAccess, SyncTicket, human_input_required_notice};
use crate::app::{App, AppEvent, spawn};
use crate::domain::platform_sync::{session_label, sync_repository};
use crate::infra::platform::{SyncError, SyncQueue, SyncStart, SyncWork};
use crate::presentation::app_mode::AppMode;
use crate::presentation::sync_queue_picker::{
    SyncQueuePicker, SyncQueuePickerState, SyncQueueRow, SyncQueueSummary,
};

/// Shown when the user opens the queue picker without Sync signed in/enabled.
const SYNC_REQUIRED: &str =
    "Sign in on the Platform tab with Sync enabled before opening the Sync queue.";
/// Shown when the active project has no Sync project chosen yet.
const PROJECT_REQUIRED: &str =
    "Choose a Sync project on the Platform tab first (press p there), then open the Sync queue.";
/// Shown when loading the queue fails because Sync was turned off.
const SYNC_OFF: &str = "The platform no longer offers Sync to this account.";
/// Prefix when listing the Sync queue fails.
const QUEUE_LOAD_FAILED: &str = "Could not load the Sync project's queue";

impl App {
    /// Opens the Sync queue picker for the active project and fetches its
    /// queue from the platform, or shows `SyncBlockedPopup` when Sync or a
    /// Sync project choice is missing.
    pub(crate) async fn open_sync_queue_picker(&mut self) {
        let project_id = self.projects.active_project_id();
        let project_name = self.projects.project_name().to_string();
        let Some(access) = self.platform.sync_access() else {
            self.show_sync_queue_blocked(project_name, SYNC_REQUIRED.to_string());
            return;
        };
        let Some(sync_project_key) = self
            .platform
            .sync_projects()
            .key(project_id)
            .map(str::to_string)
        else {
            self.show_sync_queue_blocked(project_name, PROJECT_REQUIRED.to_string());
            return;
        };

        let repository = self
            .services
            .git_client()
            .repo_url(self.projects.working_dir().to_path_buf())
            .await
            .ok()
            .and_then(|url| sync_repository(&url));
        let filter_to_repository = repository.is_some();
        let request_id = self.platform.sync_projects_mut().next_request();
        let picker = SyncQueuePicker::loading(
            request_id,
            project_id,
            project_name,
            sync_project_key.clone(),
            repository.clone(),
            filter_to_repository,
        );
        self.mode = AppMode::SyncQueuePicker {
            picker: Box::new(picker),
        };
        let filter = filter_to_repository.then_some(repository).flatten();
        self.spawn_sync_queue_fetch(access, request_id, sync_project_key, filter);
    }

    /// Toggles the active repository filter in the open Sync queue picker and
    /// reloads the queue.
    pub(crate) fn toggle_sync_queue_repository_filter(&mut self) {
        let Some(access) = self.platform.sync_access() else {
            return;
        };
        let request_id = self.platform.sync_projects_mut().next_request();
        let AppMode::SyncQueuePicker { picker } = &mut self.mode else {
            return;
        };
        if picker.repository.is_none()
            || matches!(picker.state, SyncQueuePickerState::Claiming { .. })
        {
            return;
        }
        picker.filter_to_repository = !picker.filter_to_repository;
        picker.reload(request_id);
        let project_key = picker.sync_project_key.clone();
        let filter = picker
            .filter_to_repository
            .then(|| picker.repository.clone())
            .flatten();
        self.spawn_sync_queue_fetch(access, request_id, project_key, filter);
    }

    /// Receives the queue fetch answer for `request_id`.
    pub(crate) fn apply_sync_queue_loaded(
        &mut self,
        request_id: u64,
        ticket: SyncTicket,
        result: Result<SyncQueue, SyncError>,
    ) {
        let AppMode::SyncQueuePicker { picker } = &mut self.mode else {
            return;
        };
        if picker.request_id != request_id || picker.state != SyncQueuePickerState::Loading {
            return;
        }
        let is_current = self
            .platform
            .sync_access()
            .is_some_and(|access| access.ticket.sign_in == ticket.sign_in);
        if !is_current {
            picker.show_failure(SYNC_OFF.to_string());
            self.mark_dirty();
            return;
        }
        match result {
            Ok(queue) => picker.show_queue(queue_summary(queue)),
            Err(error) => {
                let is_disabled = error == SyncError::SyncDisabled;
                picker.show_failure(if is_disabled {
                    SYNC_OFF.to_string()
                } else {
                    format!("{QUEUE_LOAD_FAILED}: {error}")
                });
                if is_disabled {
                    self.platform.disable_sync(ticket);
                }
            }
        }
        self.mark_dirty();
    }

    /// Claims the selected (or highlighted) ready tasks on Sync via explicit
    /// `task_number` requests and prepares their isolated sessions.
    pub(crate) async fn confirm_sync_queue_selection(&mut self) {
        let Some(access) = self.platform.sync_access() else {
            self.close_sync_queue_picker();
            return;
        };
        let resolved_repository = self
            .services
            .git_client()
            .repo_url(self.projects.working_dir().to_path_buf())
            .await
            .ok()
            .and_then(|url| sync_repository(&url));
        let request_id = self.platform.sync_projects_mut().next_request();
        let (project_id, sync_project_key, task_numbers, repository) = {
            let AppMode::SyncQueuePicker { picker } = &mut self.mode else {
                return;
            };
            let task_numbers = picker.chosen_task_numbers();
            if task_numbers.is_empty() {
                return;
            }
            let Some(repository) = resolved_repository else {
                picker.show_failure(
                    "This repository has no origin remote matching a Sync repository.".to_string(),
                );
                self.mark_dirty();
                return;
            };
            picker.start_claiming(request_id, task_numbers.len());

            (
                picker.project_id,
                picker.sync_project_key.clone(),
                task_numbers,
                repository,
            )
        };
        let instance_name = self.platform.instance_name().to_string();
        let event_tx = self.services.event_sender();
        spawn::spawn_detached(async move {
            let mut outcomes = Vec::with_capacity(task_numbers.len());
            for task_number in task_numbers {
                let seed = Uuid::new_v4().to_string();
                let work = SyncWork {
                    brief: String::new(),
                    not_duplicates: Vec::new(),
                    project: sync_project_key.clone(),
                    repository: repository.clone(),
                    session: session_label(&instance_name, &seed),
                    takeover: None,
                    task_number: Some(task_number),
                    title: String::new(),
                };
                let outcome = access.client.start_sync_work(&access.token, &work).await;
                outcomes.push((task_number, outcome));
            }
            let _ = event_tx.send(AppEvent::PlatformUpdated {
                update: PlatformUpdate::SyncQueueClaimed {
                    outcomes,
                    project_id,
                    request_id,
                    ticket: access.ticket,
                },
            });
        });
    }

    /// Applies the explicit claim outcomes, spawning an isolated session and
    /// worktree for each claimed task and showing any failure (including
    /// `409 human_input_required`) in `SyncBlockedPopup`.
    pub(crate) async fn apply_sync_queue_claimed(
        &mut self,
        request_id: u64,
        project_id: i64,
        ticket: SyncTicket,
        outcomes: Vec<(u64, Result<SyncStart, SyncError>)>,
    ) {
        let project_name = match &self.mode {
            AppMode::SyncQueuePicker { picker }
                if picker.request_id == request_id
                    && matches!(picker.state, SyncQueuePickerState::Claiming { .. }) =>
            {
                Some(picker.project_name.clone())
            }
            _ => None,
        };
        let Some(access) = self
            .platform
            .signed_in_access()
            .filter(|access| access.ticket.sign_in == ticket.sign_in)
        else {
            if let Some(project_name) = project_name {
                self.show_sync_queue_blocked(project_name, SYNC_OFF.to_string());
            }
            return;
        };
        let project_name = match (project_name, self.platform.sync_access().is_some()) {
            (Some(project_name), true) => project_name,
            (maybe_project, _) => {
                let claimed: Vec<SyncStart> = outcomes
                    .into_iter()
                    .filter_map(|(_, outcome)| outcome.ok())
                    .collect();
                release_claimed_tasks(&access, claimed);
                if let Some(project_name) = maybe_project {
                    self.show_sync_queue_blocked(project_name, SYNC_OFF.to_string());
                }
                return;
            }
        };

        let mut failures = Vec::new();
        let mut to_release = Vec::new();
        for (task_number, outcome) in outcomes {
            match outcome {
                Ok(start) => {
                    if let Err(reason) = self
                        .spawn_claimed_sync_session(project_id, &access.platform_url, &start)
                        .await
                    {
                        to_release.push(start);
                        failures.push(format!("Task #{task_number}: {reason}"));
                    }
                }
                Err(SyncError::HumanInputRequired { message, task }) => {
                    failures.push(human_input_required_notice(message.as_deref(), &task));
                }
                Err(error) => {
                    if error == SyncError::SyncDisabled {
                        self.platform.disable_sync(ticket);
                    }
                    failures.push(format!("Task #{task_number}: {error}"));
                }
            }
        }
        release_claimed_tasks(&access, to_release);
        if failures.is_empty() {
            self.mode = AppMode::List;
        } else {
            self.show_sync_queue_blocked(project_name, failures.join("\n\n"));
        }
        self.mark_dirty();
    }

    /// Closes the Sync queue picker.
    pub(crate) fn close_sync_queue_picker(&mut self) {
        if matches!(self.mode, AppMode::SyncQueuePicker { .. }) {
            self.mode = AppMode::List;
        }
    }

    /// Displays a modal explanation for a Sync queue action refusal.
    fn show_sync_queue_blocked(&mut self, project_name: String, message: String) {
        self.mode = AppMode::SyncBlockedPopup {
            default_branch: None,
            is_loading: false,
            message,
            project_name: Some(project_name),
            title: "Sync queue".to_string(),
        };
        self.mark_dirty();
    }

    /// Fetches the Sync queue in the background and reports `SyncQueueLoaded`.
    fn spawn_sync_queue_fetch(
        &self,
        access: SyncAccess,
        request_id: u64,
        project: String,
        repository: Option<String>,
    ) {
        let event_tx = self.services.event_sender();
        spawn::spawn_detached(async move {
            let result = access
                .client
                .sync_queue(&access.token, &project, repository)
                .await;
            let _ = event_tx.send(AppEvent::PlatformUpdated {
                update: PlatformUpdate::SyncQueueLoaded {
                    request_id,
                    result,
                    ticket: access.ticket,
                },
            });
        });
    }
}

/// Releases claimed Sync tasks in the background when the picker closes before
/// settlement or local session creation fails.
fn release_claimed_tasks(access: &SyncAccess, starts: Vec<SyncStart>) {
    if starts.is_empty() {
        return;
    }
    let client = std::sync::Arc::clone(&access.client);
    let token = access.token.clone();
    spawn::spawn_detached(async move {
        for start in starts {
            let task_ref = start.task.reference();
            let _ = client
                .release_sync_task(&token, &task_ref, &start.claim_id)
                .await;
        }
    });
}

/// Converts a transport [`SyncQueue`] into the UI-facing summary state.
fn queue_summary(queue: SyncQueue) -> SyncQueueSummary {
    SyncQueueSummary {
        blocked_count: total_count(queue.blocked.len(), queue.more_blocked),
        in_progress_count: total_count(queue.in_progress.len(), queue.more_in_progress),
        more_ready: queue.more_ready,
        owner_queue_count: total_count(queue.owner_queue.len(), queue.more_owner_queue),
        ready: queue
            .ready
            .into_iter()
            .map(|item| SyncQueueRow {
                human_input_what: item.human_input_required.map(|gate| gate.what),
                milestone_number: item.milestone.number,
                milestone_title: item.milestone.title,
                number: item.number,
                title: item.title,
            })
            .collect(),
    }
}

/// Combines parsed items and server overflow count without wrapping.
fn total_count(loaded: usize, more: u64) -> usize {
    usize::try_from(more)
        .unwrap_or(usize::MAX)
        .saturating_add(loaded)
}

#[cfg(test)]
#[path = "sync_queue_test.rs"]
mod tests;
