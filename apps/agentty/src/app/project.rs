//! Active-project state, project discovery snapshots, and quick-select
//! helpers.

use std::path::{Path, PathBuf};

use crate::domain::project::{ProjectListItem, mru_project_order, ordered_project_items};
use crate::domain::selection::SelectionState;

/// Borrowed project state required to draw one UI frame.
pub(crate) struct ProjectRenderParts<'a> {
    /// Identifier of the currently active project.
    pub(crate) active_project_id: i64,
    /// Current local branch name for the active project.
    pub(crate) git_branch: Option<&'a str>,
    /// Latest ahead/behind counts for the active project branch.
    pub(crate) git_status: Option<(u32, u32)>,
    /// Current upstream reference tracked by the active project branch.
    pub(crate) git_upstream_ref: Option<&'a str>,
    /// Cached most-recently-opened ordering of `project_items`.
    pub(crate) mru_project_order: &'a [usize],
    /// Project rows available for rendering.
    pub(crate) project_items: &'a [ProjectListItem],
    /// Selected project row index.
    pub(crate) selected_index: Option<usize>,
    /// Working directory for the active project.
    pub(crate) working_dir: &'a Path,
}

/// Project domain state and git status tracking for the active project.
///
/// The active project can be missing from the projects the switcher offers,
/// such as one opened from a folder the catalog hides.
pub struct ProjectManager {
    /// Context of the project the terminal shows.
    active: ProjectContext,
    /// Most-recently-opened order over `project_items`, cached so the switcher
    /// popup never re-sorts on the render or key-input path. Rebuilt whenever
    /// `project_items` is replaced.
    mru_project_order: Vec<usize>,
    /// Projects the switcher offers: saved projects that are not session
    /// worktrees and that the project catalog shows.
    project_items: Vec<ProjectListItem>,
    table_state: SelectionState,
}

impl ProjectManager {
    /// Creates a project manager with initial active-project context and list.
    pub fn new(
        active_project_id: i64,
        active_project_name: String,
        git_branch: Option<String>,
        git_upstream_ref: Option<String>,
        project_items: Vec<ProjectListItem>,
        working_dir: PathBuf,
    ) -> Self {
        let mut manager = Self {
            active: ProjectContext::new(
                active_project_id,
                active_project_name,
                git_branch,
                git_upstream_ref,
                working_dir,
            ),
            mru_project_order: mru_project_order(&project_items),
            project_items,
            table_state: SelectionState::default(),
        };
        manager.select_active_project_row();

        manager
    }

    /// Returns project rows, active-project context, and semantic selection
    /// required for one frame.
    ///
    /// The render parts borrow disjoint manager fields directly so
    /// [`crate::ui::render_app`] can avoid cloning the project list on the
    /// render hot path while runtime retains the concrete table viewport.
    pub(crate) fn render_parts(&self) -> ProjectRenderParts<'_> {
        ProjectRenderParts {
            active_project_id: self.active.id,
            git_branch: self.active.git_branch.as_deref(),
            git_status: self.active.git_status,
            git_upstream_ref: self.active.git_upstream_ref.as_deref(),
            mru_project_order: &self.mru_project_order,
            project_items: &self.project_items,
            selected_index: self.table_state.selected(),
            working_dir: self.active.working_dir.as_path(),
        }
    }

    /// Returns the active project identifier.
    pub(crate) fn active_project_id(&self) -> i64 {
        self.active.id
    }

    /// Returns the active project display name.
    pub(crate) fn project_name(&self) -> &str {
        &self.active.name
    }

    /// Returns the git branch of the active project, when available.
    pub(crate) fn git_branch(&self) -> Option<&str> {
        self.active.git_branch.as_deref()
    }

    /// Returns the upstream reference tracked by the active project branch,
    /// when available.
    pub(crate) fn git_upstream_ref(&self) -> Option<&str> {
        self.active.git_upstream_ref.as_deref()
    }

    /// Returns whether a git branch is configured for the active project.
    pub(crate) fn has_git_branch(&self) -> bool {
        self.active.git_branch.is_some()
    }

    /// Returns the active project working directory.
    pub(crate) fn working_dir(&self) -> &Path {
        self.active.working_dir.as_path()
    }

    /// Returns project rows ordered most-recently-opened first for the
    /// sessions-view project switcher.
    pub(crate) fn mru_project_items(&self) -> Vec<&ProjectListItem> {
        ordered_project_items(&self.project_items, &self.mru_project_order)
    }

    /// Returns the context of the active project.
    pub(crate) fn active_context(&self) -> &ProjectContext {
        &self.active
    }

    /// Returns the selected project in the project list, when present.
    pub(crate) fn selected_project(&self) -> Option<&ProjectListItem> {
        let selected_index = self.table_state.selected()?;

        self.project_items.get(selected_index)
    }

    /// Returns the selected project identifier, when present.
    pub(crate) fn selected_project_id(&self) -> Option<i64> {
        self.selected_project()
            .map(|project_item| project_item.project.id)
    }

    /// Selects the next project row.
    pub(crate) fn next_project(&mut self) {
        if self.project_items.is_empty() {
            self.table_state.select(None);

            return;
        }

        let next_index = match self.table_state.selected() {
            Some(selected_index) => (selected_index + 1) % self.project_items.len(),
            None => 0,
        };
        self.table_state.select(Some(next_index));
    }

    /// Selects the previous project row.
    pub(crate) fn previous_project(&mut self) {
        if self.project_items.is_empty() {
            self.table_state.select(None);

            return;
        }

        let previous_index = match self.table_state.selected() {
            Some(selected_index) => {
                if selected_index == 0 {
                    self.project_items.len() - 1
                } else {
                    selected_index - 1
                }
            }
            None => 0,
        };
        self.table_state.select(Some(previous_index));
    }

    /// Replaces the active project's context, with no ahead/behind counts
    /// until the project's next poll.
    pub(crate) fn update_active_project_context(
        &mut self,
        active_project_id: i64,
        active_project_name: String,
        git_branch: Option<String>,
        git_upstream_ref: Option<String>,
        working_dir: PathBuf,
    ) {
        self.active = ProjectContext::new(
            active_project_id,
            active_project_name,
            git_branch,
            git_upstream_ref,
            working_dir,
        );
        self.select_active_project_row();
    }

    /// Replaces loaded project list snapshots and keeps selection stable.
    pub(crate) fn replace_project_items(&mut self, project_items: Vec<ProjectListItem>) {
        let selected_project_id = self.selected_project_id();
        self.mru_project_order = mru_project_order(&project_items);
        self.project_items = project_items;

        if self.project_items.is_empty() {
            self.table_state.select(None);

            return;
        }

        if let Some(selected_project_id) = selected_project_id
            && let Some(selected_index) = self
                .project_items
                .iter()
                .position(|project_item| project_item.project.id == selected_project_id)
        {
            self.table_state.select(Some(selected_index));

            return;
        }

        self.select_active_project_row();
    }

    /// Updates the last known ahead/behind counts of the active project.
    pub(crate) fn set_git_status(&mut self, git_status: Option<(u32, u32)>) {
        self.active.git_status = git_status;
    }

    /// Re-selects active project row in the projects list when present.
    fn select_active_project_row(&mut self) {
        if self.project_items.is_empty() {
            self.table_state.select(None);

            return;
        }

        let selected_index = self
            .project_items
            .iter()
            .position(|project_item| project_item.project.id == self.active.id)
            .unwrap_or(0);
        self.table_state.select(Some(selected_index));
    }
}

/// The active project's identity, checkout, and Git state.
pub(crate) struct ProjectContext {
    /// Current local branch name, when one is detected.
    git_branch: Option<String>,
    /// Latest ahead/behind counts of `git_branch` from the background fetch.
    git_status: Option<(u32, u32)>,
    /// Upstream reference tracked by `git_branch`, when one is configured.
    git_upstream_ref: Option<String>,
    /// Persisted project identifier.
    id: i64,
    /// Display name.
    name: String,
    /// Checkout directory the project's sessions start from.
    working_dir: PathBuf,
}

impl ProjectContext {
    /// Creates a context with no ahead/behind counts until the next fetch.
    pub(crate) fn new(
        id: i64,
        name: String,
        git_branch: Option<String>,
        git_upstream_ref: Option<String>,
        working_dir: PathBuf,
    ) -> Self {
        Self {
            git_branch,
            git_status: None,
            git_upstream_ref,
            id,
            name,
            working_dir,
        }
    }

    /// Returns the detected local branch, when one is known.
    pub(crate) fn git_branch(&self) -> Option<&str> {
        self.git_branch.as_deref()
    }

    /// Returns the persisted project identifier.
    pub(crate) fn id(&self) -> i64 {
        self.id
    }

    /// Returns the display name.
    pub(crate) fn name(&self) -> &str {
        &self.name
    }
}

#[cfg(test)]
#[path = "project_test.rs"]
mod tests;
