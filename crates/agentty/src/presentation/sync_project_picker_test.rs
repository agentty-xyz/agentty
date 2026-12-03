//! Sync project picker state tests.

use super::{SyncProjectOption, SyncProjectPicker, SyncProjectPickerState};

/// Returns the project row of `key`.
fn project(key: &str) -> SyncProjectOption {
    SyncProjectOption {
        key: Some(key.to_string()),
        name: key.to_uppercase(),
        repository: None,
    }
}

/// Returns the row that chooses no project.
fn none() -> SyncProjectOption {
    SyncProjectOption {
        key: None,
        name: "None".to_string(),
        repository: None,
    }
}

/// Returns a picker for a project that names `current`.
fn picker(current: Option<&str>) -> SyncProjectPicker {
    SyncProjectPicker::loading(
        1,
        7,
        "agentty".to_string(),
        current.map(str::to_string),
        false,
    )
}

/// Returns the name of the highlighted row.
fn highlighted_name(picker: &SyncProjectPicker) -> Option<&str> {
    picker.highlighted().map(|option| option.name.as_str())
}

#[test]
fn a_loading_picker_chooses_nothing_and_ignores_movement() {
    // Arrange
    let mut picker = picker(None);

    // Act
    picker.select_next();
    picker.select_previous();

    // Assert
    assert_eq!(picker.state, SyncProjectPickerState::Loading);
    assert_eq!(picker.highlighted(), None);
}

#[test]
fn projects_follow_none_and_the_current_choice_is_highlighted() {
    // Arrange
    let mut picker = picker(Some("notes"));

    // Act
    picker.show_projects(vec![project("agentty"), project("notes")], 0);

    // Assert
    assert_eq!(
        picker.state,
        SyncProjectPickerState::Ready {
            more_projects: 0,
            options: vec![none(), project("agentty"), project("notes")],
            selected: 2,
        }
    );
    assert_eq!(picker.highlighted(), Some(&project("notes")));
    assert!(!picker.is_stale);
}

#[test]
fn no_choice_highlights_none() {
    // Arrange
    let mut picker = picker(None);

    // Act
    picker.show_projects(vec![project("agentty")], 0);

    // Assert
    assert_eq!(picker.highlighted(), Some(&none()));
    assert!(!picker.is_stale);
}

#[test]
fn a_complete_list_without_the_choice_marks_it_stale() {
    // Arrange
    let mut picker = picker(Some("gone"));

    // Act
    picker.show_projects(vec![project("agentty")], 0);

    // Assert
    assert!(picker.is_stale);
    assert_eq!(picker.highlighted(), Some(&none()));
}

#[test]
fn a_cut_list_cannot_show_the_choice_is_stale_and_a_found_choice_is_not() {
    // Arrange
    let mut cut = picker(Some("gone"));
    let mut found = SyncProjectPicker {
        is_stale: true,
        ..picker(Some("agentty"))
    };

    // Act
    cut.show_projects(vec![project("agentty")], 2);
    found.show_projects(vec![project("agentty")], 0);

    // Assert
    assert!(!cut.is_stale);
    assert!(!found.is_stale);
    assert_eq!(
        cut.highlighted().and_then(|option| option.key.as_deref()),
        Some("gone")
    );
}

#[test]
fn the_highlight_stops_at_both_ends() {
    // Arrange
    let mut picker = picker(None);
    picker.show_projects(vec![project("agentty")], 0);

    // Act
    picker.select_previous();
    let first = highlighted_name(&picker).map(str::to_string);
    picker.select_next();
    picker.select_next();
    picker.select_next();

    // Assert
    assert_eq!(first.as_deref(), Some("None"));
    assert_eq!(highlighted_name(&picker), Some("AGENTTY"));
}

#[test]
fn a_failure_replaces_the_list_and_chooses_nothing() {
    // Arrange
    let mut picker = picker(None);
    picker.show_projects(vec![project("agentty")], 0);

    // Act
    picker.show_failure("Could not reach the platform.".to_string());

    // Assert
    assert_eq!(
        picker.state,
        SyncProjectPickerState::Failed("Could not reach the platform.".to_string())
    );
    assert_eq!(picker.highlighted(), None);
}
