use std::time::UNIX_EPOCH;

use ag_contracts::{TranscriptItem, TranscriptToolCall, TranscriptTurn, TranscriptTurnStatus};

use crate::domain::trajectory::{Trajectory, TrajectoryNode};
use crate::presentation::app_mode::{AppMode, ConfirmationViewMode};
use crate::presentation::trajectory::{TrajectoryFocus, TrajectoryPanel};

/// Returns a completed turn at `index` prompting `prompt` and producing
/// `items`.
fn turn(index: u64, prompt: &str, items: Vec<TranscriptItem>) -> TranscriptTurn {
    TranscriptTurn {
        failure: None,
        finished_at: UNIX_EPOCH,
        index,
        input: vec![prompt.to_string()],
        instructions: None,
        items,
        started_at: UNIX_EPOCH,
        status: TranscriptTurnStatus::Completed,
        usage: None,
    }
}

/// Returns a two-turn trajectory whose second turn makes one tool call.
fn trajectory() -> Trajectory {
    Trajectory::new(vec![
        turn(0, "First", vec![TranscriptItem::Output("Done".to_string())]),
        turn(
            1,
            "Second",
            vec![
                TranscriptItem::ToolCall(TranscriptToolCall {
                    answered: true,
                    arguments: r#"{"path":"notes.txt"}"#.to_string(),
                    name: "read".to_string(),
                    output: "harness".to_string(),
                }),
                TranscriptItem::Output("Read it".to_string()),
            ],
        ),
    ])
}

/// Returns the session view the panel restores.
fn restore() -> ConfirmationViewMode {
    ConfirmationViewMode {
        scroll_offset: Some(4),
        session_id: "session-1".into(),
    }
}

/// Returns a panel open on [`trajectory`].
fn panel() -> TrajectoryPanel {
    TrajectoryPanel::new(Ok(trajectory()), restore())
}

#[test]
fn new_panel_selects_the_expanded_newest_turn() {
    // Arrange, Act
    let panel = panel();

    // Assert
    assert_eq!(panel.selected_node(), Some(TrajectoryNode::Turn(1)));
    assert_eq!(panel.rows.len(), 6);
    assert_eq!(panel.focus, TrajectoryFocus::Tree);
}

#[test]
fn unreadable_trajectory_shows_no_rows() {
    // Arrange
    let mut panel = TrajectoryPanel::new(Err("locked".to_string()), restore());

    // Act
    panel.collapse();
    panel.expand();
    let toggled = panel.toggle();
    panel.set_all_expanded(true);

    // Assert
    assert!(!toggled);
    assert_eq!(panel.rows, Vec::new());
    assert_eq!(panel.selected_node(), None);
}

#[test]
fn selection_moves_within_the_rows_and_resets_the_inspector_scroll() {
    // Arrange
    let mut panel = panel();
    panel.inspector_scroll = 3;

    // Act, Assert
    panel.move_selection(1);
    assert_eq!(panel.selected, 2);
    assert_eq!(panel.inspector_scroll, 0);
    panel.move_selection(100);
    assert_eq!(panel.selected, 5);
    panel.move_selection(-100);
    assert_eq!(panel.selected, 0);
    panel.select_edge(true);
    assert_eq!(panel.selected, 5);
    panel.select_edge(false);
    assert_eq!(panel.selected, 0);
}

#[test]
fn collapse_folds_an_expanded_node_or_selects_its_holder() {
    // Arrange
    let mut panel = panel();
    panel.move_selection(2);

    // Act, Assert
    assert_eq!(
        panel.selected_node(),
        Some(TrajectoryNode::Item { item: 0, turn: 1 })
    );
    panel.move_selection(1);
    panel.collapse();
    assert_eq!(
        panel.selected_node(),
        Some(TrajectoryNode::Item { item: 0, turn: 1 }),
        "a leaf selects its holder"
    );
    panel.collapse();
    assert_eq!(panel.rows.len(), 5, "the call folds its result away");
    panel.collapse();
    assert_eq!(panel.selected_node(), Some(TrajectoryNode::Turn(1)));
    panel.collapse();
    assert_eq!(panel.rows.len(), 2);
    panel.collapse();
    assert_eq!(panel.selected_node(), Some(TrajectoryNode::Turn(1)));
}

#[test]
fn expand_unfolds_a_collapsed_node_or_enters_an_expanded_one() {
    // Arrange
    let mut panel = panel();
    panel.select_edge(false);

    // Act, Assert
    panel.expand();
    assert_eq!(panel.rows.len(), 8);
    assert_eq!(panel.selected_node(), Some(TrajectoryNode::Turn(0)));
    panel.expand();
    assert_eq!(
        panel.selected_node(),
        Some(TrajectoryNode::Input { input: 0, turn: 0 })
    );
    panel.expand();
    assert_eq!(
        panel.selected_node(),
        Some(TrajectoryNode::Input { input: 0, turn: 0 }),
        "a leaf has nothing to expand"
    );
}

#[test]
fn toggle_flips_branches_and_reports_leaves() {
    // Arrange
    let mut panel = panel();

    // Act, Assert
    assert!(panel.toggle());
    assert_eq!(panel.rows.len(), 2);
    assert!(panel.toggle());
    assert_eq!(panel.rows.len(), 6);
    panel.move_selection(1);
    assert!(!panel.toggle());
}

#[test]
fn every_node_expands_or_collapses_at_once() {
    // Arrange
    let mut panel = panel();

    // Act, Assert
    panel.set_all_expanded(true);
    assert_eq!(panel.rows.len(), 8);
    panel.set_all_expanded(false);
    assert_eq!(panel.rows.len(), 2);
    assert_eq!(panel.selected_node(), Some(TrajectoryNode::Turn(1)));
}

#[test]
fn filter_edits_rebuild_rows_and_clearing_restores_them() {
    // Arrange
    let mut panel = panel();
    panel.focus = TrajectoryFocus::Inspector;

    // Act, Assert
    panel.start_filter();
    assert!(panel.is_filter_editing);
    assert_eq!(panel.focus, TrajectoryFocus::Tree);
    for character in "harnessx".chars() {
        panel.push_filter_char(character);
    }
    assert_eq!(panel.rows, Vec::new());
    assert_eq!(panel.selected, 0);
    panel.pop_filter_char();
    assert_eq!(panel.filter, "harness");
    assert_eq!(panel.rows.len(), 3);
    panel.select_edge(false);
    panel.expand();
    panel.collapse();
    assert_eq!(panel.rows.len(), 3, "folding does nothing while filtered");
    panel.finish_filter();
    assert!(!panel.is_filter_editing);
    assert_eq!(panel.filter, "harness");
    panel.clear_filter();
    assert_eq!(panel.filter, "");
    assert_eq!(panel.rows.len(), 6);
}

#[test]
fn inspector_scroll_stays_within_its_content() {
    // Arrange
    let mut panel = panel();

    // Act, Assert
    panel.scroll_inspector(5, 3);
    assert_eq!(panel.inspector_scroll, 3);
    panel.scroll_inspector(-1, 3);
    assert_eq!(panel.inspector_scroll, 2);
    panel.scroll_inspector(i32::MIN, 3);
    assert_eq!(panel.inspector_scroll, 0);
}

#[test]
fn tree_offset_follows_the_selection() {
    // Arrange
    let mut panel = panel();
    panel.select_edge(true);

    // Act, Assert
    panel.keep_selection_visible(2);
    assert_eq!(panel.tree_offset, 4);
    panel.select_edge(false);
    panel.keep_selection_visible(2);
    assert_eq!(panel.tree_offset, 0);
    panel.keep_selection_visible(0);
    assert_eq!(panel.tree_offset, 0);
}

#[test]
fn closing_restores_the_session_view() {
    // Arrange
    let panel = panel();

    // Act
    let mode = panel.into_mode();

    // Assert
    assert!(matches!(
        mode,
        AppMode::View {
            scroll_offset: Some(4),
            ref session_id,
        } if session_id == "session-1"
    ));
}
