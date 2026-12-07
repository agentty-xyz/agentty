//! Restart into the installed update from list mode: `R` asks first, and
//! offers to restart once running work ends while work runs. `R` cancels a
//! restart that waits. The restart is refused with a message for `npx` runs
//! or when running work cannot be checked.

use std::time::Instant;

use crate::app::App;
use crate::app::restart::{PendingRestartStep, RestartReadiness, RunningWork};
use crate::presentation::app_mode::{AppMode, ConfirmationIntent};
use crate::runtime::EventResult;
use crate::runtime::mode::confirmation::DEFAULT_OPTION_INDEX;

/// Title of the popup that explains a refused restart.
const REFUSED_TITLE: &str = "Restart unavailable";

/// Opens the restart confirmation, the confirmation to restart once running
/// work ends, or the popup saying why Agentty cannot restart now. Cancels
/// the restart instead while one waits. Does nothing when no update is
/// installed.
pub(crate) async fn open(app: &mut App) {
    if app.cancel_pending_restart() {
        return;
    }
    app.restart_cancel_notice = None;
    app.mark_dirty();
    match app.restart_readiness().await {
        RestartReadiness::Ready { version } => {
            app.mode = confirmation(
                ConfirmationIntent::Restart,
                "Confirm Restart",
                format!("Restart into {version}?"),
            );
        }
        RestartReadiness::Busy { running, version } => open_when_idle(app, &running, &version),
        readiness => {
            if let Some(mode) = refusal_mode(readiness) {
                app.mode = mode;
            }
        }
    }
}

/// Quits the loop for a restart after confirmation, checking again that
/// nothing started running since the question opened; work that started
/// meanwhile opens the offer to restart once it ends.
pub(crate) async fn confirm(app: &mut App) -> EventResult {
    app.mode = AppMode::List;
    match app.restart_readiness().await {
        RestartReadiness::Ready { .. } => {
            if app.request_restart() {
                return EventResult::Quit;
            }
            app.mode = refused(
                "Agentty is checking for an update. Press R again in a moment.".to_string(),
            );
        }
        RestartReadiness::Busy { running, version } => open_when_idle(app, &running, &version),
        readiness => {
            if let Some(mode) = refusal_mode(readiness) {
                app.mode = mode;
            }
        }
    }

    EventResult::Continue
}

/// Starts waiting to restart once running work ends, after the user
/// confirmed it, checking the update again first. Work that already ended
/// restarts at the next check of the runtime loop.
pub(crate) async fn confirm_when_idle(app: &mut App) {
    app.mode = AppMode::List;
    match app.restart_readiness().await {
        RestartReadiness::Busy { running, version } => app.start_pending_restart(version, running),
        RestartReadiness::Ready { version } => {
            app.start_pending_restart(version, RunningWork::default());
        }
        readiness => {
            if let Some(mode) = refusal_mode(readiness) {
                app.mode = mode;
            }
        }
    }
}

/// Checks a waiting restart once it is due at `now`, and quits the loop for
/// the restart once running work ended; see
/// [`App::advance_pending_restart`].
pub(crate) async fn poll(app: &mut App, now: Instant) -> EventResult {
    if app.advance_pending_restart(now).await == PendingRestartStep::Restart {
        return EventResult::Quit;
    }

    EventResult::Continue
}

/// Opens the confirmation to restart into `version` once `running` ends,
/// saying that the restart drops queued prompts and how many are queued.
fn open_when_idle(app: &mut App, running: &RunningWork, version: &str) {
    let queued = match running.queued_prompts {
        0 => String::new(),
        1 => " 1 prompt is queued now.".to_string(),
        count => format!(" {count} prompts are queued now."),
    };
    app.mode = confirmation(
        ConfirmationIntent::RestartWhenIdle,
        "Restart When Idle",
        format!(
            "Still running: {}. Restart into {version} once this work ends? Until then, nothing \
             new starts and follow-ups wait in their queue, which the restart drops.{queued} \
             Press R again to cancel.",
            running.describe()
        ),
    );
}

/// Returns the restart confirmation for `intent` with `title` and
/// `message`, with `No` selected.
fn confirmation(intent: ConfirmationIntent, title: &str, message: String) -> AppMode {
    AppMode::Confirmation {
        confirmation_intent: intent,
        confirmation_message: message,
        confirmation_title: title.to_string(),
        restore_view: None,
        session_id: None,
        selected_confirmation_index: DEFAULT_OPTION_INDEX,
    }
}

/// Returns the popup explaining why `readiness` refuses a restart, or `None`
/// when there is nothing to explain.
fn refusal_mode(readiness: RestartReadiness) -> Option<AppMode> {
    let message = match readiness {
        RestartReadiness::Unchecked { error } => format!(
            "Agentty could not check for running work, so it will not restart now: {error}. Press \
             R to try again."
        ),
        RestartReadiness::NpxRun { version } => format!(
            "This Agentty runs through npx, which cannot restart in place. Quit and run the npx \
             command again to use {version}."
        ),
        RestartReadiness::Busy { .. }
        | RestartReadiness::Ready { .. }
        | RestartReadiness::Unavailable => return None,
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
