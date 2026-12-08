//! Key handling for list mode across the projects, sessions, settings, and
//! platform tabs.

use std::io;

use ag_tui_text::text_util::inline_text;
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

use crate::app::{App, Tab};
use crate::domain::input::InputCommand;
use crate::domain::session::{Session, Status};
use crate::domain::session_order::ArchiveAction;
use crate::presentation::app_mode::{AppMode, ConfirmationIntent, HelpContext};
use crate::presentation::help_action::{
    HelpAction, archive_action, insert_restart_action, platform_actions, project_list_actions,
    session_list_actions, settings_actions,
};
use crate::presentation::platform::PlatformTabView;
use crate::presentation::setting::{SettingsAction, SettingsInput, SettingsPresentationState};
use crate::runtime::mode::confirmation::DEFAULT_OPTION_INDEX;
use crate::runtime::mode::{input_key, platform, restart};
use crate::runtime::{EventResult, key_handler};

/// Handles key input while the app is in list mode.
///
/// Pressing `q` opens a confirmation overlay instead of quitting immediately,
/// with `No` selected by default. Pressing `Enter` on the `Projects` tab
/// selects the active project and then moves focus to `Tab::Sessions`.
/// `c` opens a cancel confirmation overlay for running sessions, review
/// sessions, sessions waiting on questions and unstarted draft sessions, `r`
/// asks to sync every running or review-ready session of the active project,
/// `R` asks to restart into an installed update on every tab, and `Tab`
/// cycles tabs forward while `Shift+Tab` cycles backward. On the `Platform`
/// tab, `Enter` runs the sign-in state's main action, and keys no other arm
/// takes go to the tab's own handler.
pub(crate) async fn handle(app: &mut App, key: KeyEvent) -> io::Result<EventResult> {
    if app.tabs.current() == Tab::Settings
        && (app
            .settings_presentation
            .is_launch_configuration_list_editor_open()
            || app.settings_presentation.is_selector_dropdown_open())
    {
        if let Some(action) = settings_overlay_action_for_key(&app.settings_presentation, key) {
            apply_settings_action(app, action).await;
        }

        return Ok(EventResult::Continue);
    }

    match key.code {
        KeyCode::Char('q') => {
            app.mode = AppMode::Confirmation {
                confirmation_intent: ConfirmationIntent::Quit,
                confirmation_message: "Quit agentty?".to_string(),
                confirmation_title: "Confirm Quit".to_string(),
                restore_view: None,
                session_id: None,
                selected_confirmation_index: DEFAULT_OPTION_INDEX,
            };

            return Ok(EventResult::Continue);
        }
        KeyCode::Tab => {
            app.next_tab();
            app.persist_current_tab().await;
        }
        KeyCode::BackTab => {
            app.previous_tab();
            app.persist_current_tab().await;
        }
        KeyCode::Char('a')
            if app.tabs.current() == Tab::Sessions && key.modifiers == KeyModifiers::NONE =>
        {
            open_session_creation_flow(app).await;
        }
        KeyCode::Char('t')
            if app.tabs.current() == Tab::Sessions && key.modifiers == KeyModifiers::NONE =>
        {
            app.open_sync_queue_picker().await;
        }
        KeyCode::Char('a') if app.tabs.current() == Tab::Projects => {
            app.open_project_path_input(false);
        }
        KeyCode::Char('d') if app.tabs.current() == Tab::Projects => {
            app.open_project_path_input(true);
        }
        KeyCode::Char('p')
            if app.tabs.current() == Tab::Sessions && key.modifiers == KeyModifiers::NONE =>
        {
            app.mode = AppMode::ProjectSwitcher {
                selected_option_index: 0,
            };
        }
        KeyCode::Char('j') | KeyCode::Down => match app.tabs.current() {
            Tab::Projects => app.next_project(),
            Tab::Sessions => app.next(),
            Tab::Settings => apply_settings_action(app, SettingsAction::Next).await,
            Tab::Platform => app.remote_control.select_next_device(),
        },
        KeyCode::Char('k') | KeyCode::Up => match app.tabs.current() {
            Tab::Projects => app.previous_project(),
            Tab::Sessions => app.previous(),
            Tab::Settings => apply_settings_action(app, SettingsAction::Previous).await,
            Tab::Platform => app.remote_control.select_previous_device(),
        },
        KeyCode::Enter => return handle_enter_key(app).await,
        KeyCode::Char('c') if app.tabs.current() == Tab::Sessions => {
            open_cancel_confirmation(app).await;
        }
        KeyCode::Char('r')
            if app.tabs.current() == Tab::Sessions && key.modifiers == KeyModifiers::NONE =>
        {
            if let Some(mode) =
                sync_all_sessions_confirmation_mode(app.syncable_session_ids().len())
            {
                app.mode = mode;
            }
        }
        KeyCode::Char('R') => restart::open(app).await,
        KeyCode::Char(character) if character.eq_ignore_ascii_case(&'s') => start_sync(app).await,
        KeyCode::Char('?') => open_list_help_overlay(app),
        _ if app.tabs.current() == Tab::Platform => platform::handle(app, key).await,
        _ => {}
    }

    Ok(EventResult::Continue)
}

async fn open_cancel_confirmation(app: &mut App) {
    let mode = match app.selected_session() {
        Some(session) => {
            let task_worktrees = app
                .services
                .db()
                .task_worktrees()
                .list_task_worktrees(session.id.as_str())
                .await
                .map_or(0, |rows| rows.len());
            let open_pull_requests = app.stay_open_clause(session.id.as_str(), None).await;
            cancel_confirmation_mode(session, task_worktrees, &open_pull_requests)
        }
        None => None,
    };
    if let Some(mode) = mode {
        app.mode = mode;
    }
}

/// Resolves a terminal key through the active settings overlay's input policy.
fn settings_overlay_action_for_key(
    state: &SettingsPresentationState,
    key: KeyEvent,
) -> Option<SettingsAction> {
    settings_input_for_key(key).and_then(|input| state.action_for_input(input))
}

/// Translates terminal-specific keys into frontend-neutral settings input.
fn settings_input_for_key(key: KeyEvent) -> Option<SettingsInput> {
    let input_command = input_key::command_for_key(key, input_key::InputCapabilities::SINGLE_LINE);

    match (key.code, input_command) {
        (KeyCode::Esc, _) => Some(SettingsInput::Cancel),
        (KeyCode::Enter, _) => Some(SettingsInput::Confirm),
        (KeyCode::Down, _) => Some(SettingsInput::MoveDown),
        (KeyCode::Up, _) => Some(SettingsInput::MoveUp),
        (KeyCode::Char(character), Some(InputCommand::Insert(_))) => {
            Some(SettingsInput::Character(character))
        }
        (_, Some(command)) => Some(SettingsInput::Edit(command)),
        (_, None) => None,
    }
}

/// Projects a cancelable session into its confirmation without starting a
/// workflow; it says what canceling deletes of the `task_worktrees`
/// standalone worktrees the session keeps, and, when `open_pull_requests`
/// is not empty, which pull requests stay open.
fn cancel_confirmation_mode(
    session: &Session,
    task_worktrees: usize,
    open_pull_requests: &str,
) -> Option<AppMode> {
    if !session.allows_cancel_action() {
        return None;
    }
    let session_title = inline_text(session.display_title());
    let worktrees = match task_worktrees {
        0 => String::new(),
        1 => " This also deletes its standalone worktree and its branch, with the changes and \
              commits there that exist nowhere else."
            .to_string(),
        count => format!(
            " This also deletes its {count} standalone worktrees and their branches, with the \
             changes and commits there that exist nowhere else."
        ),
    };

    let open_pull_requests = if open_pull_requests.is_empty() {
        String::new()
    } else {
        format!(" {open_pull_requests}")
    };

    Some(AppMode::Confirmation {
        confirmation_intent: ConfirmationIntent::CancelSession,
        confirmation_message: format!(
            "Cancel session \"{session_title}\"?{worktrees}{open_pull_requests}"
        ),
        confirmation_title: "Confirm Cancel".to_string(),
        restore_view: None,
        session_id: Some(session.id.clone()),
        selected_confirmation_index: DEFAULT_OPTION_INDEX,
    })
}

/// Projects the confirmation for syncing `syncable_sessions` sessions, or
/// `None` when no session admits sync.
fn sync_all_sessions_confirmation_mode(syncable_sessions: usize) -> Option<AppMode> {
    let confirmation_message = match syncable_sessions {
        0 => return None,
        1 => "Sync 1 session with its base branch?".to_string(),
        count => format!("Sync {count} sessions with their base branches?"),
    };

    Some(AppMode::Confirmation {
        confirmation_intent: ConfirmationIntent::SyncAllSessions,
        confirmation_message,
        confirmation_title: "Confirm Sync".to_string(),
        restore_view: None,
        session_id: None,
        selected_confirmation_index: DEFAULT_OPTION_INDEX,
    })
}

/// Opens the session selector, preceded by an advisory when configured
/// pre-commit validation has no executable Git hook.
async fn open_session_creation_flow(app: &mut App) {
    app.refresh_harness_models();
    if let Some(warning) = app.pre_commit_hook_warning().await {
        app.mode = AppMode::PreCommitHookWarning {
            message: format!(
                "{warning}\n\nPress Enter to continue to session options, or Esc to cancel."
            ),
        };

        return;
    }

    app.mode = key_handler::session_creation_mode();
}

/// Handles `Enter` in list mode and triggers the selected tab primary action.
///
/// On the sessions tab, any selected session can be opened in view mode.
async fn handle_enter_key(app: &mut App) -> io::Result<EventResult> {
    match app.tabs.current() {
        Tab::Projects => match app.switch_selected_project().await {
            Ok(()) => {
                app.tabs.set(Tab::Sessions);
                app.persist_current_tab().await;
            }
            Err(error) => app.project_catalog_message(error.to_string()),
        },
        Tab::Sessions => {
            match app.sessions.selected_archive_action() {
                Some(ArchiveAction::LoadMore) => {
                    app.sessions
                        .load_more_archived_sessions(&mut app.mode, &app.projects, &app.services)
                        .await;

                    return Ok(EventResult::Continue);
                }
                Some(ArchiveAction::ShowLess) => {
                    app.sessions
                        .show_less_archived_sessions(&mut app.mode, &app.projects, &app.services)
                        .await;

                    return Ok(EventResult::Continue);
                }
                None => {}
            }
            if let Some(session_index) = app.sessions.selected_session_index() {
                let Some(session_id) = app
                    .sessions
                    .session_at(session_index)
                    .map(|session| session.id.clone())
                else {
                    return Ok(EventResult::Continue);
                };

                app.sessions
                    .load_session_detail_into_state(app.services.db(), session_id.as_str())
                    .await;
                app.restore_review_output(&session_id);

                let questions = app
                    .sessions
                    .session_at(session_index)
                    .filter(|session| session.status == Status::Question)
                    .map(|session| session.questions.clone());
                if let Some(questions) = questions {
                    app.enter_question_mode(session_id.as_str(), questions);
                } else if !app.restore_prompt_progress(session_id.as_str()).await {
                    app.mode = AppMode::View {
                        session_id,
                        scroll_offset: None,
                    };
                }
            }
        }
        Tab::Settings => {
            apply_settings_action(app, SettingsAction::Activate).await;
        }
        Tab::Platform => app.activate_platform().await,
    }

    Ok(EventResult::Continue)
}

/// Applies a semantic settings-screen action and persists any requested value
/// change through the narrow settings application service.
async fn apply_settings_action(app: &mut App, action: SettingsAction) {
    let operation = {
        let view = app.settings.view();

        app.settings_presentation.apply(&view, action)
    };

    if let Some(operation) = operation {
        app.apply_settings_operation(operation).await;
    }
}

/// Starts the sync action for the active project, which asks first when
/// its remote is not confirmed.
async fn start_sync(app: &mut App) {
    app.request_sync_main().await;
}

/// Opens the help overlay with list-mode action availability projection.
fn open_list_help_overlay(app: &mut App) {
    let keybindings = list_keybindings(app);

    app.mode = AppMode::Help {
        context: HelpContext::List { keybindings },
        scroll_offset: 0,
    };
}

/// Projects current list-mode action availability into keybinding entries,
/// with the restart action while an installed update offers one, or its
/// cancel action while a restart waits for running work.
fn list_keybindings(app: &App) -> Vec<HelpAction> {
    let mut actions = tab_keybindings(app);
    let is_restart_pending = app.restart_pending.is_some();
    if is_restart_pending || app.restart_offer_version().is_some() {
        insert_restart_action(&mut actions, is_restart_pending);
    }

    actions
}

/// Projects the current tab's list-mode actions into keybinding entries.
fn tab_keybindings(app: &App) -> Vec<HelpAction> {
    if app.tabs.current() == Tab::Projects {
        return project_list_actions();
    }

    if app.tabs.current() == Tab::Settings {
        return settings_actions();
    }

    if app.tabs.current() == Tab::Platform {
        return platform_actions(PlatformTabView {
            platform: app.platform.view(),
            remote_control: app.remote_control.view(),
            sync_project: app.sync_project_row(),
        });
    }

    let is_sessions_tab = app.tabs.current() == Tab::Sessions;
    let selected_session = app.selected_session();
    let can_cancel_selected_session =
        is_sessions_tab && selected_session.is_some_and(Session::allows_cancel_action);
    let can_open_selected_session = is_sessions_tab
        && app
            .sessions
            .selected_session_index()
            .and_then(|selected_index| app.sessions.session_at(selected_index))
            .is_some();
    let can_sync_sessions = is_sessions_tab && !app.syncable_session_ids().is_empty();
    let mut actions = session_list_actions(
        can_cancel_selected_session,
        can_open_selected_session,
        can_sync_sessions,
    );
    if let Some(action) = app.sessions.selected_archive_action() {
        actions.insert(0, archive_action(action));
    }

    actions
}

#[cfg(test)]
#[path = "list_test.rs"]
mod tests;
