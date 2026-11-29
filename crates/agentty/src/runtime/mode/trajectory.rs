//! Key handling for the trajectory page.

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::layout::Rect;

use super::input_key;
use crate::app::App;
use crate::presentation::app_mode::AppMode;
use crate::presentation::trajectory::{TrajectoryFocus, TrajectoryPanel};
use crate::runtime::EventResult;
use crate::ui::page::trajectory::{self, TrajectoryInspectorCache, TrajectoryLayout};

/// Rows `PageDown` and `PageUp` move the tree selection by.
const PAGE_ROWS: isize = 10;

/// Lines `PageDown` and `PageUp` scroll the inspector by.
const PAGE_LINES: i32 = 10;

/// Handles key input while the trajectory page is open in `content_area`.
///
/// While the filter is edited, text keys edit it, `Enter` keeps it, and
/// `Esc` clears it. Otherwise `q` closes the page, `Esc` leaves the
/// inspector, then clears the filter, then closes the page, `/` edits the
/// filter, and `Tab` switches focus. The tree moves with `j`/`k`, folds with
/// `h`/`l`, toggles or inspects with `Enter`, and folds everything with
/// `H`/`L`; the inspector scrolls with `j`/`k` and pages.
///
/// Inspector scroll limits are measured through `cache`, the snapshot the
/// page paints from.
pub(crate) fn handle(
    app: &mut App,
    content_area: Rect,
    cache: &TrajectoryInspectorCache,
    key: KeyEvent,
) -> EventResult {
    let AppMode::Trajectory(panel) = &mut app.mode else {
        return EventResult::Continue;
    };
    if resolve_key(panel, content_area, cache, key) == PageAction::Close {
        app.close_trajectory();
    }

    EventResult::Continue
}

/// What a key asks of the app beyond the page's own state.
#[derive(Debug, Eq, PartialEq)]
enum PageAction {
    /// Close the page and restore the session view.
    Close,
    /// Nothing beyond the page's own state.
    None,
}

/// Applies `key` to the page's own state, laid out in `content_area`, and
/// returns what else it asks.
fn resolve_key(
    panel: &mut TrajectoryPanel,
    content_area: Rect,
    cache: &TrajectoryInspectorCache,
    key: KeyEvent,
) -> PageAction {
    if panel.is_filter_editing {
        edit_filter(panel, key);
    } else {
        match key.code {
            KeyCode::Char('q') => return PageAction::Close,
            KeyCode::Esc => return leave(panel),
            KeyCode::Char('/') => panel.start_filter(),
            KeyCode::Tab | KeyCode::BackTab => panel.focus = switched_focus(panel.focus),
            _ if panel.focus == TrajectoryFocus::Inspector => {
                scroll_inspector(panel, content_area, cache, key);
            }
            _ => navigate_tree(panel, key),
        }
    }
    let layout = TrajectoryLayout::new(content_area, panel.focus);
    panel.keep_selection_visible(layout.tree_height());

    PageAction::None
}

/// Applies one key to the filter being edited.
fn edit_filter(panel: &mut TrajectoryPanel, key: KeyEvent) {
    match key.code {
        KeyCode::Esc => panel.clear_filter(),
        KeyCode::Backspace => panel.pop_filter_char(),
        code if input_key::is_enter_key(code) => panel.finish_filter(),
        KeyCode::Char(character) if !key.modifiers.contains(KeyModifiers::CONTROL) => {
            panel.push_filter_char(character);
        }
        _ => {}
    }
}

/// Steps back once: out of the inspector, then out of the filter, then
/// off the page.
fn leave(panel: &mut TrajectoryPanel) -> PageAction {
    if panel.focus == TrajectoryFocus::Inspector {
        panel.focus = TrajectoryFocus::Tree;
    } else if !panel.filter.is_empty() {
        panel.clear_filter();
    } else {
        return PageAction::Close;
    }

    PageAction::None
}

/// Returns the other pane.
fn switched_focus(focus: TrajectoryFocus) -> TrajectoryFocus {
    match focus {
        TrajectoryFocus::Inspector => TrajectoryFocus::Tree,
        TrajectoryFocus::Tree => TrajectoryFocus::Inspector,
    }
}

/// Applies one key to the focused tree.
fn navigate_tree(panel: &mut TrajectoryPanel, key: KeyEvent) {
    match key.code {
        KeyCode::Char('j') | KeyCode::Down => panel.move_selection(1),
        KeyCode::Char('k') | KeyCode::Up => panel.move_selection(-1),
        KeyCode::PageDown => panel.move_selection(PAGE_ROWS),
        KeyCode::PageUp => panel.move_selection(-PAGE_ROWS),
        KeyCode::Char('g') | KeyCode::Home => panel.select_edge(false),
        KeyCode::Char('G') | KeyCode::End => panel.select_edge(true),
        KeyCode::Char('h') | KeyCode::Left => panel.collapse(),
        KeyCode::Char('l') | KeyCode::Right => panel.expand(),
        KeyCode::Char('H') => panel.set_all_expanded(false),
        KeyCode::Char('L') => panel.set_all_expanded(true),
        code if input_key::is_enter_key(code) => {
            if !panel.toggle() && panel.selected_node().is_some() {
                panel.focus = TrajectoryFocus::Inspector;
            }
        }
        _ => {}
    }
}

/// Applies one key to the focused inspector, never scrolling past its
/// content laid out in `content_area`; only scroll keys measure that content,
/// through the `cache` the page paints from.
fn scroll_inspector(
    panel: &mut TrajectoryPanel,
    content_area: Rect,
    cache: &TrajectoryInspectorCache,
    key: KeyEvent,
) {
    let delta = match key.code {
        KeyCode::Char('j') | KeyCode::Down => 1,
        KeyCode::Char('k') | KeyCode::Up => -1,
        KeyCode::PageDown => PAGE_LINES,
        KeyCode::PageUp => -PAGE_LINES,
        KeyCode::Char('g') | KeyCode::Home => i32::MIN,
        KeyCode::Char('G') | KeyCode::End => i32::MAX,
        code if matches!(code, KeyCode::Char('h') | KeyCode::Left)
            || input_key::is_enter_key(code) =>
        {
            panel.focus = TrajectoryFocus::Tree;

            return;
        }
        _ => return,
    };
    let max_scroll = trajectory::inspector_max_scroll(panel, content_area, cache);
    panel.scroll_inspector(delta, max_scroll);
}

#[cfg(test)]
#[path = "trajectory_test.rs"]
mod tests;
