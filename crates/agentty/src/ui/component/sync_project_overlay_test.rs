//! Sync project picker popup rendering tests.

use ratatui::Terminal;
use ratatui::backend::TestBackend;

use super::SyncProjectOverlay;
use crate::presentation::sync_project_picker::{SyncProjectOption, SyncProjectPicker};
use crate::ui::Component;

/// Renders `picker` on a 100 by 30 terminal and returns every cell.
fn render(picker: &SyncProjectPicker) -> String {
    let mut terminal = Terminal::new(TestBackend::new(100, 30)).expect("terminal");
    terminal
        .draw(|frame| SyncProjectOverlay { picker }.render(frame, frame.area()))
        .expect("draw");

    terminal
        .backend()
        .buffer()
        .content()
        .iter()
        .map(ratatui::buffer::Cell::symbol)
        .collect()
}

/// Returns a picker waiting for the list, whose project chose `current`.
fn picker(current: Option<&str>, is_stale: bool) -> SyncProjectPicker {
    SyncProjectPicker::loading(
        1,
        7,
        "agentty".to_string(),
        current.map(str::to_string),
        is_stale,
    )
}

/// Returns the row of the project `key`.
fn project(key: &str, repository: Option<&str>) -> SyncProjectOption {
    SyncProjectOption {
        key: Some(key.to_string()),
        name: key.to_uppercase(),
        repository: repository.map(str::to_string),
    }
}

#[test]
fn a_loading_picker_names_the_project_and_waits() {
    // Arrange
    let picker = picker(None, false);

    // Act
    let text = render(&picker);

    // Assert
    assert!(text.contains("Sync project"));
    assert!(text.contains("Project: agentty"));
    assert!(text.contains("Chosen: None"));
    assert!(text.contains("Loading the account's Sync projects..."));
    assert!(text.contains("q: close"));
    assert!(!text.contains("Enter: choose"));
}

#[test]
fn a_ready_picker_lists_none_first_then_the_projects() {
    // Arrange
    let mut picker = picker(Some("agentty"), false);
    picker.show_projects(
        vec![
            project("agentty", Some("github.com/agentty-xyz/agentty")),
            project("notes", None),
        ],
        3,
    );

    // Act
    let text = render(&picker);

    // Assert
    assert!(text.contains("Chosen: agentty"));
    assert!(text.contains("None: its sessions start no task"));
    assert!(text.contains("AGENTTY (agentty)  github.com/agentty-xyz/agentty"));
    assert!(text.contains("NOTES (notes)"));
    assert!(text.contains("3 more projects are not listed."));
    assert!(text.contains("Enter: choose"));
}

#[test]
fn a_stale_choice_is_marked_unavailable() {
    // Arrange
    let mut picker = picker(Some("gone"), false);
    picker.show_projects(vec![project("agentty", None)], 0);

    // Act
    let text = render(&picker);

    // Assert
    assert!(text.contains("Chosen: gone (unavailable to this account)"));
}

#[test]
fn a_failed_picker_shows_the_reason() {
    // Arrange
    let mut picker = picker(Some("agentty"), false);
    picker.show_failure("Could not reach the platform.".to_string());

    // Act
    let text = render(&picker);

    // Assert
    assert!(text.contains("Could not reach the platform."));
    assert!(text.contains("Chosen: agentty"));
    assert!(!text.contains("Enter: choose"));
}
