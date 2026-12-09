//! Key handling for the picker that chooses a project's Sync project.

use crossterm::event::{KeyCode, KeyEvent};

use crate::app::App;
use crate::presentation::app_mode::AppMode;
use crate::runtime::EventResult;

/// Moves the highlight with `j`/`k` or the arrow keys, chooses the
/// highlighted row with `Enter`, and closes the picker with `q` or `Esc`.
pub(crate) async fn handle(app: &mut App, key: KeyEvent) -> EventResult {
    let AppMode::SyncProjectPicker { picker } = &mut app.mode else {
        return EventResult::Continue;
    };
    match key.code {
        KeyCode::Down | KeyCode::Char('j') => picker.select_next(),
        KeyCode::Up | KeyCode::Char('k') => picker.select_previous(),
        KeyCode::Enter => app.choose_sync_project().await,
        KeyCode::Esc | KeyCode::Char('q') => app.close_sync_project_picker(),
        _ => {}
    }

    EventResult::Continue
}

#[cfg(test)]
#[path = "sync_project_picker_test.rs"]
mod tests;
