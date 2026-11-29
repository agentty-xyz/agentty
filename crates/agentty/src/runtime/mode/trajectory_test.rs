use std::time::UNIX_EPOCH;

use ag_contracts::{TranscriptItem, TranscriptToolCall, TranscriptTurn, TranscriptTurnStatus};
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::layout::Rect;

use super::{PageAction, handle, resolve_key};
use crate::domain::trajectory::{Trajectory, TrajectoryNode};
use crate::presentation::app_mode::{AppMode, ConfirmationViewMode};
use crate::presentation::trajectory::{TrajectoryFocus, TrajectoryPanel};
use crate::runtime::EventResult;
use crate::ui::page::trajectory::TrajectoryInspectorCache;

/// Content area wide enough for the tree and inspector side by side.
const WIDE: Rect = Rect::new(0, 0, 120, 20);

/// Content area that shows one pane at a time.
const NARROW: Rect = Rect::new(0, 0, 60, 20);

/// Returns a panel on two turns, the second with a tool call whose long
/// output overflows the inspector.
fn panel() -> TrajectoryPanel {
    let turn = |index, items| TranscriptTurn {
        failure: None,
        finished_at: UNIX_EPOCH,
        index,
        input: vec!["Prompt".to_string()],
        instructions: None,
        items,
        started_at: UNIX_EPOCH,
        status: TranscriptTurnStatus::Completed,
        usage: None,
    };
    let output = "line\n".repeat(60);
    let trajectory = Trajectory::new(vec![
        turn(0, vec![TranscriptItem::Output("Done".to_string())]),
        turn(
            1,
            vec![TranscriptItem::ToolCall(TranscriptToolCall {
                answered: true,
                arguments: "{}".to_string(),
                name: "bash".to_string(),
                output,
            })],
        ),
    ]);

    TrajectoryPanel::new(
        Ok(trajectory),
        ConfirmationViewMode {
            scroll_offset: None,
            session_id: "sess".into(),
        },
    )
}

/// Applies each of `keys` in order in `area`, returning the last action.
fn press(panel: &mut TrajectoryPanel, area: Rect, keys: &[KeyCode]) -> PageAction {
    let cache = TrajectoryInspectorCache::default();

    keys.iter().fold(PageAction::None, |_, code| {
        resolve_key(
            panel,
            area,
            &cache,
            KeyEvent::new(*code, KeyModifiers::NONE),
        )
    })
}

#[test]
fn tree_keys_move_fold_and_inspect() {
    // Arrange
    let mut panel = panel();

    // Act, Assert
    press(&mut panel, WIDE, &[KeyCode::Char('g')]);
    assert_eq!(panel.selected_node(), Some(TrajectoryNode::Turn(0)));
    press(&mut panel, WIDE, &[KeyCode::Char('l')]);
    assert_eq!(panel.rows.len(), 7);
    press(&mut panel, WIDE, &[KeyCode::Char('h')]);
    assert_eq!(panel.rows.len(), 5);
    press(&mut panel, WIDE, &[KeyCode::Right, KeyCode::Left]);
    assert_eq!(panel.rows.len(), 5);
    press(&mut panel, WIDE, &[KeyCode::Char('j'), KeyCode::Down]);
    assert_eq!(panel.selected, 2);
    press(&mut panel, WIDE, &[KeyCode::Char('k'), KeyCode::Up]);
    assert_eq!(panel.selected, 0);
    press(&mut panel, WIDE, &[KeyCode::PageDown]);
    assert_eq!(panel.selected, 4);
    press(&mut panel, WIDE, &[KeyCode::PageUp, KeyCode::End]);
    assert_eq!(panel.selected, 4);
    press(&mut panel, WIDE, &[KeyCode::Home, KeyCode::Char('G')]);
    assert_eq!(panel.selected, 4);
    press(&mut panel, WIDE, &[KeyCode::Char('L')]);
    assert_eq!(panel.rows.len(), 7);
    press(&mut panel, WIDE, &[KeyCode::Char('H')]);
    assert_eq!(panel.rows.len(), 2);
    press(&mut panel, WIDE, &[KeyCode::Enter]);
    assert_eq!(panel.rows.len(), 4, "Enter toggles a branch");
    press(&mut panel, WIDE, &[KeyCode::Char('x')]);
    assert_eq!(panel.rows.len(), 4, "other keys do nothing");
    press(&mut panel, WIDE, &[KeyCode::Char('j'), KeyCode::Enter]);
    assert_eq!(
        panel.focus,
        TrajectoryFocus::Inspector,
        "Enter inspects a leaf"
    );
}

#[test]
fn inspector_keys_scroll_within_its_content_and_return_to_the_tree() {
    // Arrange
    let mut panel = panel();
    press(&mut panel, WIDE, &[KeyCode::Char('G'), KeyCode::Tab]);

    // Act, Assert
    press(&mut panel, WIDE, &[KeyCode::Char('j'), KeyCode::Down]);
    assert_eq!(panel.inspector_scroll, 2);
    press(&mut panel, WIDE, &[KeyCode::Char('k'), KeyCode::Up]);
    assert_eq!(panel.inspector_scroll, 0);
    press(&mut panel, WIDE, &[KeyCode::PageDown]);
    assert_eq!(panel.inspector_scroll, 10);
    press(&mut panel, WIDE, &[KeyCode::PageUp]);
    assert_eq!(panel.inspector_scroll, 0);
    press(&mut panel, WIDE, &[KeyCode::Char('G')]);
    let bottom = panel.inspector_scroll;
    assert!(bottom > 40, "{bottom}");
    press(&mut panel, WIDE, &[KeyCode::End, KeyCode::Char('x')]);
    assert_eq!(
        panel.inspector_scroll, bottom,
        "it never scrolls past the end"
    );
    press(&mut panel, WIDE, &[KeyCode::Home]);
    assert_eq!(panel.inspector_scroll, 0);
    press(&mut panel, WIDE, &[KeyCode::Char('g'), KeyCode::Char('h')]);
    assert_eq!(panel.focus, TrajectoryFocus::Tree);
    press(&mut panel, WIDE, &[KeyCode::BackTab, KeyCode::Left]);
    assert_eq!(panel.focus, TrajectoryFocus::Tree);
    press(&mut panel, WIDE, &[KeyCode::Tab, KeyCode::Enter]);
    assert_eq!(panel.focus, TrajectoryFocus::Tree);
    press(&mut panel, WIDE, &[KeyCode::Tab, KeyCode::Tab]);
    assert_eq!(panel.focus, TrajectoryFocus::Tree);
}

#[test]
fn filter_keys_edit_keep_and_clear_the_filter() {
    // Arrange
    let mut panel = panel();

    // Act, Assert
    press(&mut panel, WIDE, &[KeyCode::Char('/')]);
    assert!(panel.is_filter_editing);
    press(
        &mut panel,
        WIDE,
        &[KeyCode::Char('l'), KeyCode::Char('q'), KeyCode::Backspace],
    );
    assert_eq!(panel.filter, "l");
    resolve_key(
        &mut panel,
        WIDE,
        &TrajectoryInspectorCache::default(),
        KeyEvent::new(KeyCode::Char('u'), KeyModifiers::CONTROL),
    );
    press(&mut panel, WIDE, &[KeyCode::Tab]);
    assert_eq!(panel.filter, "l");
    press(&mut panel, WIDE, &[KeyCode::Enter]);
    assert!(!panel.is_filter_editing);
    assert_eq!(panel.filter, "l");
    press(&mut panel, WIDE, &[KeyCode::Char('/'), KeyCode::Esc]);
    assert!(!panel.is_filter_editing);
    assert_eq!(panel.filter, "");
}

#[test]
fn escape_steps_back_from_the_inspector_then_the_filter_then_the_page() {
    // Arrange
    let mut panel = panel();
    press(
        &mut panel,
        WIDE,
        &[
            KeyCode::Char('/'),
            KeyCode::Char('l'),
            KeyCode::Enter,
            KeyCode::Tab,
        ],
    );

    // Act, Assert
    assert_eq!(press(&mut panel, WIDE, &[KeyCode::Esc]), PageAction::None);
    assert_eq!(panel.focus, TrajectoryFocus::Tree);
    assert_eq!(press(&mut panel, WIDE, &[KeyCode::Esc]), PageAction::None);
    assert_eq!(panel.filter, "");
    assert_eq!(press(&mut panel, WIDE, &[KeyCode::Esc]), PageAction::Close);
    assert_eq!(
        press(&mut panel, WIDE, &[KeyCode::Char('q')]),
        PageAction::Close
    );
}

#[tokio::test]
async fn keys_leave_other_modes_alone() {
    // Arrange
    let (mut app, _directory) = crate::test_support::new_test_app().await;
    app.mode = AppMode::List;

    // Act
    let result = handle(
        &mut app,
        WIDE,
        &TrajectoryInspectorCache::default(),
        KeyEvent::new(KeyCode::Char('q'), KeyModifiers::NONE),
    );

    // Assert
    assert!(matches!(result, EventResult::Continue));
    assert!(matches!(app.mode, AppMode::List));
}

#[test]
fn narrow_page_scrolls_the_tree_to_keep_the_selection_visible() {
    // Arrange
    let mut panel = panel();
    let short = Rect::new(0, 0, 60, 5);

    // Act
    press(&mut panel, short, &[KeyCode::Char('L'), KeyCode::Char('G')]);

    // Assert
    assert_eq!(panel.selected, 6);
    assert_eq!(panel.tree_offset, 6);
    press(&mut panel, NARROW, &[KeyCode::Enter]);
    assert_eq!(panel.focus, TrajectoryFocus::Inspector);
    press(&mut panel, NARROW, &[KeyCode::Char('j')]);
    assert_eq!(panel.inspector_scroll, 1);
}
