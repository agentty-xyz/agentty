//! Presentation state of the picker that lists Sync queue tasks and lets the
//! user multi-select ready tasks to spawn sessions from.

use std::collections::BTreeSet;

/// Picker opened from the Sessions list to inspect the active Sync project's
/// work queue and spawn isolated sessions for one or more selected ready tasks.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SyncQueuePicker {
    /// Whether the queue request filters to `repository`.
    pub filter_to_repository: bool,
    /// Identifier of the active Agentty project.
    pub project_id: i64,
    /// Display name of the active Agentty project.
    pub project_name: String,
    /// Sync repository (`host/path`) of the active checkout, if available.
    pub repository: Option<String>,
    /// Identifies the latest queue or claim request this picker waits for.
    pub request_id: u64,
    /// Current picker state.
    pub state: SyncQueuePickerState,
    /// Key of the Sync project selected for `project_id`.
    pub sync_project_key: String,
}

/// Summary and ready items shown inside [`SyncQueuePicker`].
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct SyncQueueSummary {
    /// Count of blocked items returned.
    pub blocked_count: usize,
    /// Count of in-progress items returned.
    pub in_progress_count: usize,
    /// Count of ready items omitted due to budget limits.
    pub more_ready: u64,
    /// Count of owner-queue items returned.
    pub owner_queue_count: usize,
    /// Ready tasks displayed in rank order.
    pub ready: Vec<SyncQueueRow>,
}

/// One ready task row rendered by the Sync queue picker.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SyncQueueRow {
    /// Short prompt when the task is gated by `human_input_required`.
    pub human_input_what: Option<String>,
    /// Milestone number within its project.
    pub milestone_number: u64,
    /// Milestone title.
    pub milestone_title: String,
    /// Task number within its project.
    pub number: u64,
    /// Task title.
    pub title: String,
}

/// Current display state of [`SyncQueuePicker`].
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum SyncQueuePickerState {
    /// Waiting for the queue request.
    Loading,
    /// Queue loading failed.
    Failed(String),
    /// Claiming `total` selected tasks and spawning their sessions.
    Claiming {
        /// Number of tasks being claimed.
        total: usize,
    },
    /// Queue loaded; user may toggle tasks and confirm.
    Ready {
        /// Highlighted index inside `queue.ready`.
        highlighted: usize,
        /// Latest loaded Sync queue snapshot.
        queue: SyncQueueSummary,
        /// Task numbers explicitly checked with `Space`.
        selected_numbers: BTreeSet<u64>,
    },
}

impl SyncQueuePicker {
    /// Creates a picker waiting on `request_id`.
    pub fn loading(
        request_id: u64,
        project_id: i64,
        project_name: String,
        sync_project_key: String,
        repository: Option<String>,
        filter_to_repository: bool,
    ) -> Self {
        Self {
            filter_to_repository,
            project_id,
            project_name,
            repository,
            request_id,
            state: SyncQueuePickerState::Loading,
            sync_project_key,
        }
    }

    /// Transitions the picker to `Ready` with `queue`.
    pub fn show_queue(&mut self, queue: SyncQueueSummary) {
        self.state = SyncQueuePickerState::Ready {
            highlighted: 0,
            queue,
            selected_numbers: BTreeSet::new(),
        };
    }

    /// Transitions the picker to `Failed(message)`.
    pub fn show_failure(&mut self, message: String) {
        self.state = SyncQueuePickerState::Failed(message);
    }

    /// Marks the picker as loading a refreshed queue under `request_id`.
    pub fn reload(&mut self, request_id: u64) {
        self.request_id = request_id;
        self.state = SyncQueuePickerState::Loading;
    }

    /// Transitions the picker to `Claiming` for `total` tasks under
    /// `request_id`.
    pub fn start_claiming(&mut self, request_id: u64, total: usize) {
        self.request_id = request_id;
        self.state = SyncQueuePickerState::Claiming { total };
    }

    /// Moves the highlight one ready item down.
    pub fn select_next(&mut self) {
        if let SyncQueuePickerState::Ready {
            highlighted, queue, ..
        } = &mut self.state
            && !queue.ready.is_empty()
        {
            *highlighted = (*highlighted + 1).min(queue.ready.len() - 1);
        }
    }

    /// Moves the highlight one ready item up.
    pub fn select_previous(&mut self) {
        if let SyncQueuePickerState::Ready { highlighted, .. } = &mut self.state {
            *highlighted = highlighted.saturating_sub(1);
        }
    }

    /// Toggles selection of the highlighted ready task.
    pub fn toggle_selected(&mut self) {
        if let SyncQueuePickerState::Ready {
            highlighted,
            queue,
            selected_numbers,
        } = &mut self.state
            && let Some(item) = queue.ready.get(*highlighted)
            && !selected_numbers.remove(&item.number)
        {
            selected_numbers.insert(item.number);
        }
    }

    /// Returns the chosen ready task numbers in queue order: explicitly
    /// toggled tasks when non-empty, or the single highlighted ready task
    /// otherwise.
    pub fn chosen_task_numbers(&self) -> Vec<u64> {
        let SyncQueuePickerState::Ready {
            highlighted,
            queue,
            selected_numbers,
        } = &self.state
        else {
            return Vec::new();
        };
        if !selected_numbers.is_empty() {
            return queue
                .ready
                .iter()
                .filter(|item| selected_numbers.contains(&item.number))
                .map(|item| item.number)
                .collect();
        }

        queue
            .ready
            .get(*highlighted)
            .map(|item| item.number)
            .into_iter()
            .collect()
    }
}

#[cfg(test)]
#[path = "sync_queue_picker_test.rs"]
mod tests;
