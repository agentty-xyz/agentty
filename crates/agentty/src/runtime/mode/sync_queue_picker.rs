//! Key handling for the Sync queue picker popup.

use crossterm::event::{KeyCode, KeyEvent};

use crate::app::App;
use crate::presentation::app_mode::AppMode;
use crate::presentation::sync_queue_picker::SyncQueuePicker;
use crate::runtime::EventResult;

/// Handles navigation (`j`/`k`/`Down`/`Up`), multi-select (`Space`),
/// repository-filter toggling (`f`), claiming (`Enter`), and closing
/// (`q`/`Esc`).
pub(crate) async fn handle(app: &mut App, key: KeyEvent) -> EventResult {
    match key.code {
        KeyCode::Down | KeyCode::Char('j') => update_picker(app, SyncQueuePicker::select_next),
        KeyCode::Up | KeyCode::Char('k') => update_picker(app, SyncQueuePicker::select_previous),
        KeyCode::Char(' ') => update_picker(app, SyncQueuePicker::toggle_selected),
        KeyCode::Char('f') => app.toggle_sync_queue_repository_filter(),
        KeyCode::Enter => app.confirm_sync_queue_selection().await,
        KeyCode::Esc | KeyCode::Char('q') => app.close_sync_queue_picker(),
        _ => {}
    }

    EventResult::Continue
}

/// Applies `action` when the active modal is the Sync queue picker.
fn update_picker(app: &mut App, action: fn(&mut SyncQueuePicker)) {
    if let AppMode::SyncQueuePicker { picker } = &mut app.mode {
        action(picker);
    }
}

#[cfg(test)]
#[path = "sync_queue_picker_test.rs"]
mod tests;
