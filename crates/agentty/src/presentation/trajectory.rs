//! State of the trajectory page: a harness session's settled turns as a
//! collapsible tree beside an inspector of the selected node.

use std::collections::HashSet;

use super::app_mode::{AppMode, ConfirmationViewMode};
use crate::domain::trajectory::{Trajectory, TrajectoryExpansion, TrajectoryNode, TrajectoryRow};

/// Which pane of the trajectory page receives navigation keys.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum TrajectoryFocus {
    /// The inspector scrolls the selected node's full content.
    Inspector,
    /// The tree moves the selection and expands or collapses nodes.
    Tree,
}

/// State of the trajectory page.
pub struct TrajectoryPanel {
    /// Nodes whose children show while no filter is active.
    pub expanded: HashSet<TrajectoryNode>,
    /// Text the tree is filtered by; empty shows every expanded node.
    pub filter: String,
    /// Pane that receives navigation keys.
    pub focus: TrajectoryFocus,
    /// Vertical scroll of the inspector content.
    pub inspector_scroll: u16,
    /// Whether keys edit [`Self::filter`].
    pub is_filter_editing: bool,
    /// Session view restored when the page closes.
    pub restore: ConfirmationViewMode,
    /// Visible tree rows, rebuilt when expansion or the filter changes.
    pub rows: Vec<TrajectoryRow>,
    /// Position of the selected row in [`Self::rows`].
    pub selected: usize,
    /// Turns loaded when the page opened, or why they could not be read.
    pub trajectory: Result<Trajectory, String>,
    /// First tree row drawn, kept so the selection stays visible.
    pub tree_offset: usize,
}

impl TrajectoryPanel {
    /// Opens the page on `trajectory` with the newest turn expanded and
    /// selected, above the session view `restore` reopens.
    pub(crate) fn new(
        trajectory: Result<Trajectory, String>,
        restore: ConfirmationViewMode,
    ) -> Self {
        let expanded = trajectory
            .as_ref()
            .map_or_else(|_| HashSet::new(), Trajectory::default_expanded);
        let mut panel = Self {
            expanded,
            filter: String::new(),
            focus: TrajectoryFocus::Tree,
            inspector_scroll: 0,
            is_filter_editing: false,
            restore,
            rows: Vec::new(),
            selected: 0,
            trajectory,
            tree_offset: 0,
        };
        panel.rebuild_rows();
        let newest_turn = panel
            .trajectory
            .as_ref()
            .map_or(0, |trajectory| trajectory.turn_count().saturating_sub(1));
        panel.select_node(TrajectoryNode::Turn(newest_turn));

        panel
    }

    /// Returns the selected node, or `None` when no row shows.
    pub(crate) fn selected_node(&self) -> Option<TrajectoryNode> {
        self.rows.get(self.selected).map(|row| row.node)
    }

    /// Moves the selection by `delta` rows, stopping at either end.
    pub(crate) fn move_selection(&mut self, delta: isize) {
        let last = self.rows.len().saturating_sub(1);
        let target = self.selected.saturating_add_signed(delta).min(last);
        self.select_row(target);
    }

    /// Selects the first row, or the last when `last` is set.
    pub(crate) fn select_edge(&mut self, last: bool) {
        let target = if last {
            self.rows.len().saturating_sub(1)
        } else {
            0
        };
        self.select_row(target);
    }

    /// Collapses the selected node when its children show; otherwise
    /// selects the node that holds it.
    pub(crate) fn collapse(&mut self) {
        let Some(row) = self.rows.get(self.selected).copied() else {
            return;
        };
        if row.expansion == TrajectoryExpansion::Expanded && self.filter.is_empty() {
            self.expanded.remove(&row.node);
            self.rebuild_rows();
        } else if let Some(parent) = row.node.parent() {
            self.select_node(parent);
        }
    }

    /// Expands the selected node when its children are hidden; otherwise
    /// selects its first child.
    pub(crate) fn expand(&mut self) {
        let Some(row) = self.rows.get(self.selected).copied() else {
            return;
        };
        match row.expansion {
            TrajectoryExpansion::Collapsed if self.filter.is_empty() => {
                self.expanded.insert(row.node);
                self.rebuild_rows();
            }
            TrajectoryExpansion::Expanded => self.move_selection(1),
            _ => {}
        }
    }

    /// Expands or collapses the selected node, returning `false` when it
    /// holds no children to toggle.
    pub(crate) fn toggle(&mut self) -> bool {
        let Some(row) = self.rows.get(self.selected).copied() else {
            return false;
        };
        match row.expansion {
            TrajectoryExpansion::Leaf => return false,
            TrajectoryExpansion::Collapsed => self.expand(),
            TrajectoryExpansion::Expanded => self.collapse(),
        }

        true
    }

    /// Expands every node holding children, or collapses every one.
    pub(crate) fn set_all_expanded(&mut self, is_expanded: bool) {
        self.expanded = match (&self.trajectory, is_expanded) {
            (Ok(trajectory), true) => trajectory.expandable_nodes(),
            _ => HashSet::new(),
        };
        self.rebuild_rows();
    }

    /// Starts editing the filter, keeping its current text.
    pub(crate) fn start_filter(&mut self) {
        self.is_filter_editing = true;
        self.focus = TrajectoryFocus::Tree;
    }

    /// Appends `character` to the filter being edited.
    pub(crate) fn push_filter_char(&mut self, character: char) {
        self.filter.push(character);
        self.rebuild_rows();
    }

    /// Removes the filter's last character.
    pub(crate) fn pop_filter_char(&mut self) {
        self.filter.pop();
        self.rebuild_rows();
    }

    /// Stops editing the filter and keeps it applied.
    pub(crate) fn finish_filter(&mut self) {
        self.is_filter_editing = false;
    }

    /// Stops editing and removes the filter, showing every expanded node.
    pub(crate) fn clear_filter(&mut self) {
        self.is_filter_editing = false;
        self.filter.clear();
        self.rebuild_rows();
    }

    /// Scrolls the inspector by `delta` lines, never past `max_scroll`.
    pub(crate) fn scroll_inspector(&mut self, delta: i32, max_scroll: u16) {
        let scrolled = i32::from(self.inspector_scroll).saturating_add(delta);
        self.inspector_scroll = u16::try_from(scrolled.max(0))
            .unwrap_or(u16::MAX)
            .min(max_scroll);
    }

    /// Moves [`Self::tree_offset`] so the selected row shows within
    /// `height` rows.
    pub(crate) fn keep_selection_visible(&mut self, height: usize) {
        let height = height.max(1);
        if self.selected < self.tree_offset {
            self.tree_offset = self.selected;
        } else if self.selected >= self.tree_offset + height {
            self.tree_offset = self.selected + 1 - height;
        }
    }

    /// Restores the session view that opened the page.
    #[must_use]
    pub fn into_mode(self) -> AppMode {
        self.restore.into_view_mode()
    }

    /// Rebuilds the visible rows, keeping the selected node, or the node
    /// that holds it, selected.
    fn rebuild_rows(&mut self) {
        let selected = self.selected_node();
        self.rows = self.trajectory.as_ref().map_or_else(
            |_| Vec::new(),
            |trajectory| trajectory.rows(&self.expanded, &self.filter),
        );
        let mut candidate = selected;
        while let Some(node) = candidate {
            if let Some(position) = self.rows.iter().position(|row| row.node == node) {
                self.selected = position;

                return;
            }
            candidate = node.parent();
        }
        self.select_row(0);
    }

    /// Selects `node` when a row shows it.
    fn select_node(&mut self, node: TrajectoryNode) {
        if let Some(position) = self.rows.iter().position(|row| row.node == node) {
            self.select_row(position);
        }
    }

    /// Selects row `position`, scrolling the inspector back to the top when
    /// the selection moves.
    fn select_row(&mut self, position: usize) {
        if position != self.selected {
            self.inspector_scroll = 0;
        }
        self.selected = position;
    }
}

#[cfg(test)]
#[path = "trajectory_test.rs"]
mod tests;
