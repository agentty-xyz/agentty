//! Sync queue picker presentation state tests.

use super::{SyncQueuePicker, SyncQueuePickerState, SyncQueueRow, SyncQueueSummary};

fn ready_item(number: u64, gated: bool) -> SyncQueueRow {
    SyncQueueRow {
        human_input_what: gated.then(|| "Approve schema".to_string()),
        milestone_number: 25,
        milestone_title: "Sync".to_string(),
        number,
        title: format!("Task {number}"),
    }
}

fn picker() -> SyncQueuePicker {
    SyncQueuePicker::loading(
        1,
        7,
        "agentty".to_string(),
        "agentty".to_string(),
        Some("github.com/agentty-xyz/agentty".to_string()),
        true,
    )
}

#[test]
fn queue_picker_navigates_multi_selects_and_falls_back_to_highlighted_item() {
    // Arrange
    let mut picker = picker();
    assert_eq!(picker.chosen_task_numbers(), Vec::<u64>::new());
    picker.select_next();
    picker.select_previous();
    picker.toggle_selected();

    let queue = SyncQueueSummary {
        ready: vec![
            ready_item(10, false),
            ready_item(11, true),
            ready_item(12, false),
        ],
        ..SyncQueueSummary::default()
    };
    picker.show_queue(queue);

    // Act
    picker.select_next();
    let default_choice = picker.chosen_task_numbers();

    picker.toggle_selected();
    picker.select_previous();
    picker.toggle_selected();
    let multi_choice = picker.chosen_task_numbers();

    picker.toggle_selected();
    let remaining_choice = picker.chosen_task_numbers();

    picker.start_claiming(2, 1);
    let claiming_state = picker.state.clone();
    picker.reload(3);
    let loading_state = picker.state.clone();
    picker.show_failure("Failed".to_string());

    // Assert
    assert_eq!(default_choice, vec![11]);
    assert_eq!(multi_choice, vec![10, 11]);
    assert_eq!(remaining_choice, vec![11]);
    assert_eq!(claiming_state, SyncQueuePickerState::Claiming { total: 1 });
    assert_eq!(loading_state, SyncQueuePickerState::Loading);
    assert_eq!(
        picker.state,
        SyncQueuePickerState::Failed("Failed".to_string())
    );
}
