//! Confirmation overlay construction and choice rendering unit tests.

use super::ConfirmationOverlay;
use crate::ui::Component;

#[test]
fn test_confirmation_overlay_new_stores_fields() {
    // Arrange
    let message = "Delete session?";
    let selected_first = false;
    let title = "Confirm";

    // Act
    let overlay = ConfirmationOverlay::new(title, message).selected_first(selected_first);

    // Assert
    assert_eq!(overlay.message, message);
    assert_eq!(overlay.selected_first, selected_first);
    assert_eq!(overlay.title, title);
}

#[test]
fn test_confirmation_overlay_render_hides_bottom_navigation_hints() {
    // Arrange
    let backend = ratatui::backend::TestBackend::new(100, 20);
    let mut terminal = ratatui::Terminal::new(backend).expect("failed to create terminal");
    let overlay =
        ConfirmationOverlay::new("Confirm Delete", "Delete session?").selected_first(false);

    // Act
    terminal
        .draw(|frame| {
            let area = frame.area();
            Component::render(&overlay, frame, area);
        })
        .expect("failed to draw");

    // Assert
    let buffer = terminal.backend().buffer();
    let content = buffer.content();
    let text: String = content.iter().map(ratatui::buffer::Cell::symbol).collect();
    assert!(text.contains("Yes"));
    assert!(text.contains("No"));
    assert!(!text.contains("Left/Right"));
    assert!(!text.contains(": choose"));
    assert!(!text.contains(": select"));
}

#[test]
fn test_confirmation_overlay_render_preserves_choices_for_long_message() {
    // Arrange
    let backend = ratatui::backend::TestBackend::new(100, 20);
    let mut terminal = ratatui::Terminal::new(backend).expect("failed to create terminal");
    let message = "Delete session \"session with a very long name that keeps going and would \
                   otherwise hide choices in the confirmation popup\"?";
    let overlay = ConfirmationOverlay::new("Confirm Delete", message).selected_first(false);

    // Act
    terminal
        .draw(|frame| {
            let area = frame.area();
            Component::render(&overlay, frame, area);
        })
        .expect("failed to draw");

    // Assert
    let buffer = terminal.backend().buffer();
    let content = buffer.content();
    let text: String = content.iter().map(ratatui::buffer::Cell::symbol).collect();
    assert!(text.contains("Yes"));
    assert!(text.contains("No"));
    assert!(text.contains("..."));
}

#[test]
fn confirmation_overlay_wraps_the_whole_message_above_the_choices_when_asked() {
    // Arrange
    let backend = ratatui::backend::TestBackend::new(80, 24);
    let mut terminal = ratatui::Terminal::new(backend).expect("failed to create terminal");
    let message = "Still running: the turn in \"Fix login\". Restart into v9.0.0 once this work \
                   ends? Until then, nothing new starts and queued prompts wait.";
    let overlay = ConfirmationOverlay::new("Restart When Idle", message).wrap_message(true);

    // Act
    terminal
        .draw(|frame| overlay.render(frame, frame.area()))
        .expect("failed to draw");

    // Assert
    let buffer = terminal.backend().buffer();
    let rows = (0..buffer.area.height)
        .map(|row| {
            (0..buffer.area.width)
                .map(|column| buffer[(column, row)].symbol())
                .collect::<String>()
        })
        .collect::<Vec<_>>();
    let text = rows.join("\n");
    assert!(text.contains("Still running"));
    assert!(text.contains("wait."));
    assert!(!text.contains("..."));
    let row_of = |needle: &str| rows.iter().position(|row| row.contains(needle));
    assert!(row_of("wait.") < row_of("Yes"));
}

#[test]
fn a_wrapped_message_too_tall_for_the_screen_ends_with_an_ellipsis_above_the_choices() {
    // Arrange
    let backend = ratatui::backend::TestBackend::new(80, 24);
    let mut terminal = ratatui::Terminal::new(backend).expect("failed to create terminal");
    let titles = (1..=12)
        .map(|index| format!("\"Session {index} with a long title that keeps going\""))
        .collect::<Vec<_>>()
        .join(", ");
    let message = format!(
        "Still running: turns in {titles}. Restart into v9.0.0 once this work ends? Press R again \
         to cancel."
    );
    let overlay = ConfirmationOverlay::new("Restart When Idle", &message).wrap_message(true);

    // Act
    terminal
        .draw(|frame| overlay.render(frame, frame.area()))
        .expect("failed to draw");

    // Assert
    let buffer = terminal.backend().buffer();
    let rows = (0..buffer.area.height)
        .map(|row| {
            (0..buffer.area.width)
                .map(|column| buffer[(column, row)].symbol())
                .collect::<String>()
        })
        .collect::<Vec<_>>();
    let row_of = |needle: &str| rows.iter().position(|row| row.contains(needle));
    assert!(row_of("Still running").is_some());
    assert!(row_of("to cancel.").is_none());
    let ellipsis = row_of("...").expect("message ends with an ellipsis");
    let choices = row_of("Yes").expect("choices stay visible");
    assert!(ellipsis < choices);
    assert!(rows[choices].contains("No"));
}

#[test]
fn confirmation_overlay_renders_custom_binary_choice_labels() {
    // Arrange
    let backend = ratatui::backend::TestBackend::new(80, 20);
    let mut terminal = ratatui::Terminal::new(backend).expect("failed to create terminal");
    let overlay = ConfirmationOverlay::new("Integration Approach", "Choose a destination")
        .option_labels("Local merges", "Review requests")
        .selected_first(true);

    // Act
    terminal
        .draw(|frame| overlay.render(frame, frame.area()))
        .expect("failed to draw");

    // Assert
    let text = terminal
        .backend()
        .buffer()
        .content()
        .iter()
        .map(ratatui::buffer::Cell::symbol)
        .collect::<String>();
    assert!(text.contains("Local merges"));
    assert!(text.contains("Review requests"));
}
