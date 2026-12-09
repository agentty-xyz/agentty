//! Key handling for the prompt that confirms where a project's sessions
//! publish, and where its own branch syncs.

use crossterm::event::KeyEvent;

use crate::app::App;
use crate::presentation::app_mode::AppMode;
use crate::runtime::EventResult;

/// Handles key input while a remote confirmation prompt is visible: a choice
/// confirms and goes on with the action the prompt held back, and cancel
/// drops it.
///
/// Any other mode is left unchanged.
pub(crate) async fn handle(app: &mut App, key: KeyEvent) -> EventResult {
    match std::mem::replace(&mut app.mode, AppMode::List) {
        AppMode::RemoteConfirmation {
            mut confirmation,
            restore_view,
        } => {
            let decision = confirmation.handle_key(key);
            app.apply_remote_confirmation_decision(decision, confirmation, restore_view)
                .await;
        }
        AppMode::ProjectRemoteConfirmation {
            project_id,
            mut prompt,
        } => {
            let decision = prompt.handle_key(key);
            app.apply_project_remote_confirmation_decision(decision, (project_id, prompt))
                .await;
        }
        mode => app.mode = mode,
    }

    EventResult::Continue
}

#[cfg(test)]
#[path = "remote_confirmation_test.rs"]
mod tests;
