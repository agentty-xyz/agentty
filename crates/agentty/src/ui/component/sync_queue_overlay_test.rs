//! Sync queue picker overlay rendering tests.

use ratatui::Terminal;
use ratatui::backend::TestBackend;

use super::SyncQueueOverlay;
use crate::presentation::sync_queue_picker::{
    SyncQueuePicker, SyncQueuePickerState, SyncQueueRow, SyncQueueSummary,
};
use crate::ui::Component;

fn render(picker: &SyncQueuePicker) -> String {
    render_with_width(picker, 120)
}

fn render_with_width(picker: &SyncQueuePicker, width: u16) -> String {
    let mut terminal = Terminal::new(TestBackend::new(width, 30)).expect("terminal");
    terminal
        .draw(|frame| SyncQueueOverlay { picker }.render(frame, frame.area()))
        .expect("draw");

    terminal
        .backend()
        .buffer()
        .content()
        .iter()
        .map(ratatui::buffer::Cell::symbol)
        .collect()
}

fn picker(repository: Option<&str>, filter_to_repository: bool) -> SyncQueuePicker {
    SyncQueuePicker::loading(
        1,
        7,
        "agentty".to_string(),
        "agentty".to_string(),
        repository.map(str::to_string),
        filter_to_repository,
    )
}

#[test]
fn overlay_renders_loading_claiming_failed_empty_and_ready_states() {
    // Arrange
    let loading = picker(Some("github.com/agentty-xyz/agentty"), true);
    let mut claiming = picker(None, false);
    claiming.start_claiming(2, 2);
    let mut failed = picker(None, false);
    failed.show_failure("Could not load queue.".to_string());
    let mut empty = picker(None, false);
    empty.show_queue(SyncQueueSummary::default());
    let mut ready = picker(Some("github.com/agentty-xyz/agentty"), true);
    ready.show_queue(SyncQueueSummary {
        blocked_count: 1,
        in_progress_count: 1,
        more_ready: 3,
        owner_queue_count: 1,
        ready: vec![
            SyncQueueRow {
                human_input_what: Some("Approve migration".to_string()),
                milestone_number: 25,
                milestone_title: "Integrate".to_string(),
                number: 14,
                title: "Build picker".to_string(),
            },
            SyncQueueRow {
                human_input_what: None,
                milestone_number: 25,
                milestone_title: "Integrate".to_string(),
                number: 15,
                title: "Add tests".to_string(),
            },
        ],
    });
    ready.toggle_selected();

    // Act
    let loading_text = render(&loading);
    let claiming_text = render(&claiming);
    let failed_text = render(&failed);
    let empty_text = render(&empty);
    let ready_text = render(&ready);

    // Assert
    assert!(loading_text.contains("Sync queue"));
    assert!(loading_text.contains("Loading the Sync project queue..."));
    assert!(loading_text.contains("Filter: github.com/agentty-xyz/agentty"));
    assert!(claiming_text.contains("Claiming 2 task(s) on Sync..."));
    assert!(failed_text.contains("Could not load queue."));
    assert!(empty_text.contains("No ready tasks match the current filter."));
    assert!(ready_text.contains("[x] #14 [input] Build picker"));
    assert!(ready_text.contains("[ ] #15 Add tests"));
    assert!(ready_text.contains("[M25 Integrate]"));
    assert!(ready_text.contains("[input required: Approve migration]"));
    assert!(ready_text.contains("3 more ready tasks are not shown."));
    assert!(ready_text.contains("Enter: spawn 1"));
    assert!(matches!(ready.state, SyncQueuePickerState::Ready { .. }));
}

#[test]
fn narrow_terminal_keeps_human_input_marker_visible_before_long_title() {
    // Arrange
    let mut ready = picker(None, false);
    ready.show_queue(SyncQueueSummary {
        ready: vec![SyncQueueRow {
            human_input_what: Some("Approve migration".to_string()),
            milestone_number: 25,
            milestone_title: "Integrate".to_string(),
            number: 14,
            title: "Long title ".repeat(12),
        }],
        ..SyncQueueSummary::default()
    });

    // Act
    let narrow = render_with_width(&ready, 60);

    // Assert
    assert!(narrow.contains("#14 [input] Long title"));
}
