//! The platform Sync project each project names. A project records its
//! sessions' work on the platform's Sync only when it names one; the
//! default names none, and then its sessions start no task, even while
//! Sync is on for the account.
//!
//! The Platform tab shows the active project's choice and opens a picker
//! filled from the platform's list of the account's projects, with `None`
//! first. The choice is a project setting holding the project's key, and
//! empty for none. A chosen project the platform answers as unavailable is
//! marked stale until the user chooses again, so a session never starts a
//! task in a project the account has lost.

use std::collections::{HashMap, HashSet};

use crate::app::platform::PlatformUpdate;
use crate::app::{App, spawn};
use crate::domain::setting::SettingName;
use crate::infra::db::AppRepositories;
use crate::infra::platform::{SyncError, SyncProjects};
use crate::presentation::app_mode::AppMode;
use crate::presentation::platform::SyncProjectRow;
use crate::presentation::sync_project_picker::{
    SyncProjectOption, SyncProjectPicker, SyncProjectPickerState,
};

/// Shown when the account's projects could not be listed.
const LIST_FAILED: &str = "Could not list the account's Sync projects";
/// Shown in the picker when the platform stopped offering Sync.
const SYNC_OFF: &str = "The platform no longer offers Sync to this account.";
/// Shown when the choice could not be saved.
const NOT_SAVED: &str = "Could not save the choice";

/// The Sync project each project names, as this launch knows it.
#[derive(Debug, Default)]
pub(crate) struct SyncProjectChoices {
    /// Keys by project, for the projects that name one.
    keys: HashMap<i64, String>,
    /// List requests sent, so the answer of a closed picker is dropped.
    requests: u64,
    /// Projects whose chosen Sync project the platform answered as
    /// unavailable.
    stale: HashSet<i64>,
}

impl SyncProjectChoices {
    /// Starts from the keys saved with the projects; an empty key names
    /// none.
    pub(crate) fn from_saved(saved: HashMap<i64, String>) -> Self {
        Self {
            keys: saved
                .into_iter()
                .filter(|(_, key)| !key.is_empty())
                .collect(),
            ..Self::default()
        }
    }

    /// Returns the key `project_id` names, if any.
    pub(crate) fn key(&self, project_id: i64) -> Option<&str> {
        self.keys.get(&project_id).map(String::as_str)
    }

    /// Returns whether the platform answered that the project's chosen Sync
    /// project is unavailable.
    pub(crate) fn is_stale(&self, project_id: i64) -> bool {
        self.stale.contains(&project_id)
    }

    /// Records the choice of `project_id`, which is no longer stale.
    fn choose(&mut self, project_id: i64, key: Option<String>) {
        self.stale.remove(&project_id);
        match key {
            Some(key) => {
                self.keys.insert(project_id, key);
            }
            None => {
                self.keys.remove(&project_id);
            }
        }
    }

    /// Records whether the chosen Sync project of `project_id` is
    /// unavailable.
    fn set_stale(&mut self, project_id: i64, is_stale: bool) {
        if is_stale {
            self.stale.insert(project_id);
        } else {
            self.stale.remove(&project_id);
        }
    }

    /// Forgets every unavailable mark, since the account that earned them is
    /// signed out.
    pub(crate) fn clear_stale(&mut self) {
        self.stale.clear();
    }

    /// Returns the identifier of the next list request.
    fn next_request(&mut self) -> u64 {
        self.requests += 1;

        self.requests
    }
}

/// Reads the keys saved with every project.
pub(crate) async fn load_saved_sync_projects(db: &AppRepositories) -> SyncProjectChoices {
    let saved = db
        .settings()
        .load_project_setting_values(SettingName::SyncProject)
        .await
        .unwrap_or_default();

    SyncProjectChoices::from_saved(saved)
}

impl App {
    /// Returns the Sync project the active project names, for the Platform
    /// tab.
    pub(crate) fn sync_project_row(&self) -> SyncProjectRow<'_> {
        let project_id = self.projects.active_project_id();
        let choices = self.platform.sync_projects();

        SyncProjectRow {
            is_stale: choices.is_stale(project_id),
            key: choices.key(project_id),
            project_name: self.projects.project_name(),
        }
    }

    /// Returns the key of the Sync project `project_id` names, read from
    /// its saved setting; `None` means its sessions start no task.
    pub(crate) async fn sync_project_of(&self, project_id: i64) -> Option<String> {
        self.services
            .db()
            .settings()
            .get_project_setting(project_id, SettingName::SyncProject)
            .await
            .ok()
            .flatten()
            .filter(|key| !key.is_empty())
    }

    /// Opens the picker for the active project and asks the platform for
    /// the account's projects in the background. Nothing opens unless the
    /// platform's Sync is on.
    pub(crate) fn open_sync_project_picker(&mut self) {
        let Some(access) = self.platform.sync_access() else {
            return;
        };
        let project_id = self.projects.active_project_id();
        let choices = self.platform.sync_projects_mut();
        let request_id = choices.next_request();
        let picker = SyncProjectPicker::loading(
            request_id,
            project_id,
            self.projects.project_name().to_string(),
            choices.key(project_id).map(str::to_string),
            choices.is_stale(project_id),
        );
        self.mode = AppMode::SyncProjectPicker {
            picker: Box::new(picker),
        };
        let event_tx = self.services.event_sender();
        spawn::spawn_detached(async move {
            let result = access.client.list_sync_projects(&access.token).await;
            let _ = event_tx.send(crate::app::AppEvent::PlatformUpdated {
                update: PlatformUpdate::SyncProjectsListed {
                    request_id,
                    result,
                    ticket: access.ticket,
                },
            });
        });
    }

    /// Shows the answer to the list request `request_id` in the picker that
    /// waits for it, and records whether it found the chosen project
    /// unavailable. An answer for a closed or replaced picker is dropped.
    pub(crate) fn apply_sync_projects_listed(
        &mut self,
        request_id: u64,
        ticket: crate::app::platform_sync::SyncTicket,
        result: Result<SyncProjects, SyncError>,
    ) {
        let AppMode::SyncProjectPicker { picker } = &mut self.mode else {
            return;
        };
        if picker.request_id != request_id || picker.state != SyncProjectPickerState::Loading {
            return;
        }
        // An answer to a sign-in that ended, or after Sync went off, says
        // nothing about the account that is signed in now.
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
            Ok(projects) => {
                let options = projects
                    .projects
                    .into_iter()
                    .map(|project| SyncProjectOption {
                        key: Some(project.key),
                        name: project.name,
                        repository: project.repository,
                    })
                    .collect();
                picker.show_projects(options, projects.more_projects);
                // Only a complete list reaches a verdict on the choice; a cut
                // one leaves a mark a start answer set meanwhile alone.
                if picker.current.is_some() && projects.more_projects == 0 {
                    let (project_id, is_stale) = (picker.project_id, picker.is_stale);
                    self.platform
                        .sync_projects_mut()
                        .set_stale(project_id, is_stale);
                }
            }
            Err(error) => {
                let is_disabled = error == SyncError::SyncDisabled;
                picker.show_failure(if is_disabled {
                    SYNC_OFF.to_string()
                } else {
                    format!("{LIST_FAILED}: {error}")
                });
                if is_disabled {
                    self.platform.disable_sync(ticket);
                }
            }
        }
        self.mark_dirty();
    }

    /// Saves the highlighted row as the active project's Sync project and
    /// closes the picker; a failure to save stays in the picker.
    pub(crate) async fn choose_sync_project(&mut self) {
        let AppMode::SyncProjectPicker { picker } = &mut self.mode else {
            return;
        };
        let Some(key) = picker.highlighted().map(|option| option.key.clone()) else {
            return;
        };
        let project_id = picker.project_id;
        let saved = self
            .services
            .db()
            .settings()
            .upsert_project_setting(
                project_id,
                SettingName::SyncProject,
                key.as_deref().unwrap_or_default(),
            )
            .await;
        if let Err(error) = saved {
            if let AppMode::SyncProjectPicker { picker } = &mut self.mode {
                picker.show_failure(format!("{NOT_SAVED}: {error}"));
            }

            return;
        }
        self.platform.sync_projects_mut().choose(project_id, key);
        self.mode = AppMode::List;
    }

    /// Closes the picker without changing the choice.
    pub(crate) fn close_sync_project_picker(&mut self) {
        if matches!(self.mode, AppMode::SyncProjectPicker { .. }) {
            self.mode = AppMode::List;
        }
    }

    /// Marks the Sync project `key` as unavailable for the project of
    /// `session_id`, after the platform answered that the account has no
    /// such project; a project that names another key by now is left alone.
    pub(crate) async fn mark_sync_project_unavailable(&mut self, session_id: &str, key: &str) {
        self.set_sync_project_stale(session_id, key, true).await;
    }

    /// Clears the unavailable mark of the Sync project `key` for the
    /// project of `session_id`, after the platform gave it a task there.
    pub(crate) async fn mark_sync_project_available(&mut self, session_id: &str, key: &str) {
        self.set_sync_project_stale(session_id, key, false).await;
    }

    /// Sets the unavailable mark of the project of `session_id` while it
    /// still names `key`.
    async fn set_sync_project_stale(&mut self, session_id: &str, key: &str, is_stale: bool) {
        let Ok(project_id) = self.session_project_id(session_id).await else {
            return;
        };
        let choices = self.platform.sync_projects_mut();
        if choices.key(project_id) == Some(key) {
            choices.set_stale(project_id, is_stale);
        }
    }
}

#[cfg(test)]
#[path = "sync_project_test.rs"]
mod tests;
