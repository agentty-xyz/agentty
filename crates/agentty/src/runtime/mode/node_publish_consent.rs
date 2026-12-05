//! Key handling for the question that asks to allow publishing a session's
//! node branches.

use crossterm::event::KeyEvent;

use crate::app::App;
use crate::presentation::app_mode::AppMode;
use crate::runtime::EventResult;

/// Handles key input while the node publishing question is visible: an
/// answer is recorded and starts a publishing check, and closing it leaves
/// the decision open.
///
/// Any other mode is left unchanged.
pub(crate) async fn handle(app: &mut App, key: KeyEvent) -> EventResult {
    match std::mem::replace(&mut app.mode, AppMode::List) {
        AppMode::NodePublishConsent {
            mut prompt,
            restore,
        } => {
            let decision = prompt.handle_key(key);
            app.apply_node_publish_consent_decision(decision, prompt, restore)
                .await;
        }
        mode => app.mode = mode,
    }

    EventResult::Continue
}

#[cfg(test)]
#[path = "node_publish_consent_test.rs"]
mod tests;
