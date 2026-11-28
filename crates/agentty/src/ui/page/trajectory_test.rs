use std::time::{Duration, UNIX_EPOCH};

use ag_contracts::{
    TranscriptItem, TranscriptToolCall, TranscriptTurn, TranscriptTurnStatus, TranscriptUsage,
};
use ratatui::Terminal;
use ratatui::backend::TestBackend;
use ratatui::layout::Rect;

use super::{TrajectoryLayout, inspector_max_scroll, render};
use crate::domain::trajectory::{Trajectory, TrajectoryNode};
use crate::presentation::app_mode::ConfirmationViewMode;
use crate::presentation::trajectory::{TrajectoryFocus, TrajectoryPanel};
use crate::ui::style;

/// Returns a turn at `index` ending as `status`, producing `items`.
fn turn(index: u64, status: TranscriptTurnStatus, items: Vec<TranscriptItem>) -> TranscriptTurn {
    TranscriptTurn {
        failure: None,
        finished_at: UNIX_EPOCH + Duration::from_secs(65),
        index,
        input: vec!["Create notes".to_string()],
        instructions: Some("Stay in the repository.".to_string()),
        items,
        started_at: UNIX_EPOCH,
        status,
        usage: Some(TranscriptUsage {
            cache_read: 0,
            input: 1_000,
            output: 500,
            reasoning: 0,
        }),
    }
}

/// Returns a panel on a completed turn that narrates, writes, and answers,
/// a failed turn whose call went unanswered, and an interrupted one.
fn panel() -> TrajectoryPanel {
    let write = TranscriptItem::ToolCall(TranscriptToolCall {
        answered: true,
        arguments: r#"{"path":"notes.txt","patch":"+harness"}"#.to_string(),
        name: "write".to_string(),
        output: "Wrote notes.txt\n\tline two".to_string(),
    });
    let unanswered = TranscriptItem::ToolCall(TranscriptToolCall {
        answered: false,
        arguments: r#"{"command":"cargo test"}"#.to_string(),
        name: "bash".to_string(),
        output: String::new(),
    });
    let mut interrupted = turn(2, TranscriptTurnStatus::Interrupted, Vec::new());
    interrupted.usage = None;
    let trajectory = Trajectory::new(vec![
        turn(
            0,
            TranscriptTurnStatus::Completed,
            vec![
                TranscriptItem::Message("I will write the notes file first.".to_string()),
                write,
                TranscriptItem::Output("Created notes.".to_string()),
            ],
        ),
        turn(
            1,
            TranscriptTurnStatus::Failed,
            vec![
                TranscriptItem::Reasoning("Run the suite.".to_string()),
                unanswered,
            ],
        ),
        interrupted,
    ]);

    TrajectoryPanel::new(
        Ok(trajectory),
        ConfirmationViewMode {
            scroll_offset: None,
            session_id: "sess".into(),
        },
    )
}

/// Draws `panel` into a `width` by `height` page and returns its rows.
fn draw(panel: &TrajectoryPanel, width: u16, height: u16) -> Vec<String> {
    let mut terminal = Terminal::new(TestBackend::new(width, height)).expect("terminal");
    terminal
        .draw(|frame| render(frame, frame.area(), panel, "Add notes"))
        .expect("draw");
    let buffer = terminal.backend().buffer();

    (0..height)
        .map(|row| {
            (0..width)
                .map(|column| buffer[(column, row)].symbol())
                .collect()
        })
        .collect()
}

/// Selects `node` in `panel`.
fn select(panel: &mut TrajectoryPanel, node: TrajectoryNode) {
    panel.selected = panel
        .rows
        .iter()
        .position(|row| row.node == node)
        .expect("row");
}

#[test]
fn wide_page_shows_totals_tree_and_inspector_side_by_side() {
    // Arrange
    let mut panel = panel();
    panel.set_all_expanded(true);
    select(&mut panel, TrajectoryNode::Item { item: 0, turn: 0 });

    // Act
    let rows = draw(&panel, 120, 24);
    let page = rows.join("\n");

    // Assert
    assert!(
        rows[0].starts_with("Trajectory  Add notes  ·  3 turns · 2 calls · 3.0k tok"),
        "{page}"
    );
    for text in [
        "- Turn 1  1m 5s · 1.5k tok · 1 call",
        "- Turn 2  1m 5s · 1.5k tok · 1 call · failed",
        "- Turn 3  1m 5s · 0 calls · interrupted",
        "USER      Create notes",
        "CONTEXT   Stay in the repository.",
        "ASSISTANT I will write the notes",
        "- TOOL CALL write notes.txt",
        "RESULT    2 lines · Wrote notes.txt",
        "NO RESULT The turn stopped",
        "ANSWER    Created notes.",
        "THINKING  Run the suite.",
        "ASSISTANT Assistant message · turn 1",
        "Characters        34",
        "── Message ──",
        "j/k: move",
    ] {
        assert!(page.contains(text), "{text} in:\n{page}");
    }
}

#[test]
fn selected_row_is_highlighted_across_the_tree() {
    // Arrange
    let panel = panel();
    let mut terminal = Terminal::new(TestBackend::new(120, 12)).expect("terminal");

    // Act
    terminal
        .draw(|frame| render(frame, frame.area(), &panel, "Add notes"))
        .expect("draw");

    // Assert
    let buffer = terminal.backend().buffer();
    let selection = style::row_selection_style().bg;
    assert_eq!(buffer[(2, 4)].bg, selection.expect("selection background"));
    assert_eq!(buffer[(40, 4)].bg, selection.expect("selection background"));
}

#[test]
fn inspector_keeps_preformatted_whitespace_and_marks_empty_bodies() {
    // Arrange
    let mut panel = panel();
    panel.set_all_expanded(true);
    select(&mut panel, TrajectoryNode::Item { item: 1, turn: 0 });
    let call_page = draw(&panel, 120, 30).join("\n");
    select(&mut panel, TrajectoryNode::ToolResult { item: 1, turn: 1 });

    // Act
    let missing_page = draw(&panel, 120, 30).join("\n");

    // Assert
    assert!(
        call_page.contains("  \"patch\": \"+harness\""),
        "{call_page}"
    );
    assert!(call_page.contains("    line two"), "{call_page}");
    assert!(missing_page.contains("(empty)"), "{missing_page}");
    assert!(
        missing_page.contains("no result: the turn stopped first"),
        "{missing_page}"
    );
}

#[test]
fn filter_shows_in_the_header_with_its_own_hints() {
    // Arrange
    let mut panel = panel();
    panel.start_filter();
    for character in "zzz".chars() {
        panel.push_filter_char(character);
    }

    // Act
    let editing = draw(&panel, 120, 12).join("\n");
    panel.finish_filter();
    let applied = draw(&panel, 120, 12).join("\n");

    // Assert
    assert!(editing.contains("/ zzz▏  0 matching rows"), "{editing}");
    assert!(editing.contains("No node matches the filter."), "{editing}");
    assert!(
        editing.contains("Select a node to inspect it."),
        "{editing}"
    );
    assert!(editing.contains("Enter: apply"), "{editing}");
    assert!(applied.contains("/ zzz  0 matching rows"), "{applied}");
}

#[test]
fn narrow_page_shows_the_focused_pane_alone() {
    // Arrange
    let mut panel = panel();
    let tree_page = draw(&panel, 80, 16).join("\n");
    panel.focus = TrajectoryFocus::Inspector;

    // Act
    let inspector_page = draw(&panel, 80, 16).join("\n");

    // Assert
    assert!(tree_page.contains("Turns"), "{tree_page}");
    assert!(!tree_page.contains("Inspector"), "{tree_page}");
    assert!(inspector_page.contains("Inspector"), "{inspector_page}");
    assert!(!inspector_page.contains(" Turns "), "{inspector_page}");
    assert!(inspector_page.contains("j/k: scroll"), "{inspector_page}");
}

#[test]
fn empty_and_unreadable_trajectories_explain_themselves() {
    // Arrange
    let restore = || ConfirmationViewMode {
        scroll_offset: None,
        session_id: "sess".into(),
    };
    let empty = TrajectoryPanel::new(Ok(Trajectory::new(Vec::new())), restore());
    let unreadable = TrajectoryPanel::new(Err("locked".to_string()), restore());

    // Act
    let empty_page = draw(&empty, 120, 10).join("\n");
    let unreadable_page = draw(&unreadable, 120, 10).join("\n");

    // Assert
    assert!(
        empty_page.contains("No ag-harness turns recorded for this session"),
        "{empty_page}"
    );
    assert!(
        empty_page.contains("0 turns · 0 calls · 0 tok"),
        "{empty_page}"
    );
    assert!(
        unreadable_page.contains("Could not read the trajectory: locked"),
        "{unreadable_page}"
    );
}

#[test]
fn inspector_scroll_limit_and_tree_height_follow_the_layout() {
    // Arrange
    let mut panel = panel();
    panel.set_all_expanded(true);
    select(&mut panel, TrajectoryNode::Item { item: 1, turn: 0 });
    let area = Rect::new(0, 0, 120, 8);

    // Act
    let max_scroll = inspector_max_scroll(&panel, area);
    let wide = TrajectoryLayout::new(area, TrajectoryFocus::Tree);
    let narrow = TrajectoryLayout::new(Rect::new(0, 0, 60, 8), TrajectoryFocus::Inspector);

    // Assert
    assert_eq!(max_scroll, 11);
    assert_eq!(wide.tree_height(), 4);
    assert!(wide.inspector.is_some());
    assert_eq!(narrow.tree_height(), 0);
    assert!(narrow.inspector.is_some());
}
