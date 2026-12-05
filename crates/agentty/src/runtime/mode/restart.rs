//! Restart into the installed update from list mode: `R` asks first, and
//! the restart is refused with a message while work runs or for `npx` runs.

use crate::app::App;
use crate::app::restart::RestartReadiness;
use crate::presentation::app_mode::{AppMode, ConfirmationIntent};
use crate::runtime::EventResult;
use crate::runtime::mode::confirmation::DEFAULT_OPTION_INDEX;

/// Title of the popup that explains a refused restart.
const REFUSED_TITLE: &str = "Restart unavailable";

/// Opens the restart confirmation, or the popup saying why Agentty cannot
/// restart now. Does nothing when no update is installed.
pub(crate) async fn open(app: &mut App) {
    let readiness = app.restart_readiness().await;
    if let RestartReadiness::Ready { version } = readiness {
        app.mode = AppMode::Confirmation {
            confirmation_intent: ConfirmationIntent::Restart,
            confirmation_message: format!("Restart into {version}?"),
            confirmation_title: "Confirm Restart".to_string(),
            restore_view: None,
            session_id: None,
            selected_confirmation_index: DEFAULT_OPTION_INDEX,
        };

        return;
    }
    if let Some(mode) = refusal_mode(readiness) {
        app.mode = mode;
    }
}

/// Quits the loop for a restart after confirmation, checking again that
/// nothing started running since the question opened.
pub(crate) async fn confirm(app: &mut App) -> EventResult {
    app.mode = AppMode::List;
    let readiness = app.restart_readiness().await;
    if matches!(readiness, RestartReadiness::Ready { .. }) {
        if app.request_restart() {
            return EventResult::Quit;
        }
        app.mode =
            refused("Agentty is checking for an update. Press R again in a moment.".to_string());

        return EventResult::Continue;
    }
    if let Some(mode) = refusal_mode(readiness) {
        app.mode = mode;
    }

    EventResult::Continue
}

/// Returns the popup explaining why `readiness` refuses a restart, or `None`
/// when there is nothing to explain.
fn refusal_mode(readiness: RestartReadiness) -> Option<AppMode> {
    let message = match readiness {
        RestartReadiness::Busy { running: 1 } => "A session, project sync, or agent run is still \
                                                  running. Press R again once it finishes; a \
                                                  restart now would interrupt it."
            .to_string(),
        RestartReadiness::Busy { running } => format!(
            "{running} sessions, project syncs, or agent runs are still running. Press R again \
             once they finish; a restart now would interrupt them."
        ),
        RestartReadiness::Unchecked { error } => format!(
            "Agentty could not check for running work, so it will not restart now: {error}. Press \
             R to try again."
        ),
        RestartReadiness::Installing { version } => format!(
            "The update to {version} is installing. Press R again once it finishes; a restart now \
             would cut it short."
        ),
        RestartReadiness::NpxRun { version } => format!(
            "This Agentty runs through npx, which cannot restart in place. Quit and run the npx \
             command again to use {version}."
        ),
        RestartReadiness::Ready { .. } | RestartReadiness::Unavailable => return None,
    };

    Some(refused(message))
}

/// Returns the popup that refuses a restart with `message`.
fn refused(message: String) -> AppMode {
    AppMode::SyncBlockedPopup {
        default_branch: None,
        is_loading: false,
        message,
        project_name: None,
        title: REFUSED_TITLE.to_string(),
    }
}

#[cfg(test)]
#[path = "restart_test.rs"]
mod tests;
