//! Presentation state of the picker that chooses a project's Sync project
//! on the platform.

/// Picker opened from the Platform tab to choose the platform Sync
/// project the active project's sessions record their work in.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SyncProjectPicker {
    /// Key chosen now, when the project names one.
    pub current: Option<String>,
    /// Whether the platform's answer showed the current choice is not
    /// among the account's projects any more.
    pub is_stale: bool,
    /// Identifier of the Agentty project the choice belongs to.
    pub project_id: i64,
    /// Display name of the Agentty project the choice belongs to.
    pub project_name: String,
    /// Identifies the list request this picker waits for, so the answer of
    /// a closed picker is dropped.
    pub request_id: u64,
    /// What the picker shows.
    pub state: SyncProjectPickerState,
}

/// What a Sync project picker shows.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum SyncProjectPickerState {
    /// Waiting for the platform to list the account's projects.
    Loading,
    /// The list could not be read.
    Failed(String),
    /// The choices, `None` first.
    Ready {
        /// How many projects the platform left out of the list.
        more_projects: u64,
        /// The rows, in the order shown.
        options: Vec<SyncProjectOption>,
        /// Highlighted row in `options`.
        selected: usize,
    },
}

/// One row of the picker.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SyncProjectOption {
    /// Key of the project, or `None` for the row that starts no task.
    pub key: Option<String>,
    /// Name of the project, shown as text.
    pub name: String,
    /// Repository of the project, shown as text.
    pub repository: Option<String>,
}

impl SyncProjectPicker {
    /// Starts a picker waiting for the answer of list request `request_id`
    /// for the Agentty project `project_id`, which currently names
    /// `current`; `is_stale` is whether an earlier answer found it
    /// unavailable.
    pub fn loading(
        request_id: u64,
        project_id: i64,
        project_name: String,
        current: Option<String>,
        is_stale: bool,
    ) -> Self {
        Self {
            current,
            is_stale,
            project_id,
            project_name,
            request_id,
            state: SyncProjectPickerState::Loading,
        }
    }

    /// Shows the platform's `projects`, of which `more_projects` more did
    /// not fit the answer, with `None` first and the current choice
    /// highlighted, and settles whether the current choice is stale: only a
    /// complete list can show that it is.
    pub fn show_projects(&mut self, projects: Vec<SyncProjectOption>, more_projects: u64) {
        let mut options = vec![SyncProjectOption {
            key: None,
            name: "None".to_string(),
            repository: None,
        }];
        options.extend(projects);
        let mut position = self.current.as_ref().and_then(|current| {
            options
                .iter()
                .position(|option| option.key.as_ref() == Some(current))
        });
        if self.current.is_some() && more_projects == 0 {
            self.is_stale = position.is_none();
        }
        // A cut list cannot show the choice is gone, so it keeps a row for
        // it and a bare `Enter` does not clear it.
        if let (None, Some(current), true) = (position, &self.current, more_projects > 0) {
            options.push(SyncProjectOption {
                key: Some(current.clone()),
                name: "Current choice".to_string(),
                repository: None,
            });
            position = Some(options.len() - 1);
        }
        self.state = SyncProjectPickerState::Ready {
            more_projects,
            options,
            selected: position.unwrap_or(0),
        };
    }

    /// Shows why the list could not be read.
    pub fn show_failure(&mut self, message: String) {
        self.state = SyncProjectPickerState::Failed(message);
    }

    /// Moves the highlight one row down, stopping at the last row.
    pub fn select_next(&mut self) {
        if let SyncProjectPickerState::Ready {
            options, selected, ..
        } = &mut self.state
        {
            *selected = (*selected + 1).min(options.len().saturating_sub(1));
        }
    }

    /// Moves the highlight one row up, stopping at the first row.
    pub fn select_previous(&mut self) {
        if let SyncProjectPickerState::Ready { selected, .. } = &mut self.state {
            *selected = selected.saturating_sub(1);
        }
    }

    /// Returns the highlighted row, or `None` while no row can be chosen.
    pub fn highlighted(&self) -> Option<&SyncProjectOption> {
        let SyncProjectPickerState::Ready {
            options, selected, ..
        } = &self.state
        else {
            return None;
        };

        options.get(*selected)
    }
}

#[cfg(test)]
#[path = "sync_project_picker_test.rs"]
mod tests;
