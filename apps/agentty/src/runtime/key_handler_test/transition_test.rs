//! Key-handler mode transition tests for launch-configuration selectors,
//! confirmations, and info popups.

use std::sync::Arc;

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use mockall::predicate::eq;
use ratatui::layout::Rect;

use super::super::{
    content_area_for_terminal, current_project_switcher_selection,
    current_session_creation_selection, handle_cancel_session_confirmation,
    handle_confirmation_decision, handle_launch_configuration_selector_key,
    handle_merge_confirmation, handle_pre_commit_hook_warning_key, handle_publish_branch_input_key,
    handle_regenerate_review_confirmation, handle_view_info_popup_key,
    next_launch_configuration_index, previous_launch_configuration_index,
    update_project_switcher_selection, update_session_creation_selection,
};
use crate::infra::tmux::MockTmuxClient;
use crate::presentation::app_mode::{
    AppMode, ConfirmationIntent, ConfirmationViewMode, HelpContext,
};
use crate::runtime::EventResult;
use crate::runtime::mode::confirmation::ConfirmationDecision;

#[tokio::test]
async fn test_handle_launch_configuration_selector_key_escape_restores_view_mode() {
    // Arrange
    let (mut app, _base_dir) = crate::test_support::new_test_app_with_mock_tmux_client().await;
    app.mode = AppMode::LaunchConfigurationSelector {
        commands: vec!["cargo test".to_string(), "npm run dev".to_string()],
        restore_view: ConfirmationViewMode {
            scroll_offset: Some(3),
            session_id: "session-id".into(),
        },
        selected_command_index: 1,
    };

    // Act
    let event_result = handle_launch_configuration_selector_key(
        &mut app,
        KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE),
    )
    .await;

    // Assert
    assert!(matches!(event_result, Ok(EventResult::Continue)));
    assert!(matches!(
        app.mode,
        AppMode::View {
            ref session_id,
            scroll_offset: Some(3),
        } if session_id == "session-id"
    ));
}

#[tokio::test]
async fn test_handle_launch_configuration_selector_key_with_empty_commands_keeps_index_zero() {
    // Arrange
    let (mut app, _base_dir) = crate::test_support::new_test_app_with_mock_tmux_client().await;
    app.mode = AppMode::LaunchConfigurationSelector {
        commands: Vec::new(),
        restore_view: ConfirmationViewMode {
            scroll_offset: None,
            session_id: "session-id".into(),
        },
        selected_command_index: 0,
    };

    // Act
    let event_result = handle_launch_configuration_selector_key(
        &mut app,
        KeyEvent::new(KeyCode::Down, KeyModifiers::NONE),
    )
    .await;

    // Assert
    assert!(matches!(event_result, Ok(EventResult::Continue)));
    assert!(matches!(
        app.mode,
        AppMode::LaunchConfigurationSelector {
            selected_command_index: 0,
            ..
        }
    ));
}

#[tokio::test]
async fn test_handle_launch_configuration_selector_key_enter_restores_view_without_session() {
    // Arrange
    let (mut app, _base_dir) = crate::test_support::new_test_app_with_mock_tmux_client().await;
    app.mode = AppMode::LaunchConfigurationSelector {
        commands: vec!["cargo test".to_string()],
        restore_view: ConfirmationViewMode {
            scroll_offset: Some(4),
            session_id: "session-id".into(),
        },
        selected_command_index: 0,
    };

    // Act
    let event_result = handle_launch_configuration_selector_key(
        &mut app,
        KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE),
    )
    .await;

    // Assert
    assert!(matches!(event_result, Ok(EventResult::Continue)));
    assert!(matches!(
        app.mode,
        AppMode::View {
            ref session_id,
            scroll_offset: Some(4),
        } if session_id == "session-id"
    ));
}

#[tokio::test]
async fn test_handle_launch_configuration_selector_key_enter_runs_selected_command_in_tmux() {
    // Arrange
    let mut mock_tmux_client = MockTmuxClient::new();
    mock_tmux_client
        .expect_open_window_for_folder()
        .times(1)
        .returning(|_| Box::pin(async { Some("@24".to_string()) }));
    mock_tmux_client
        .expect_run_command_in_window()
        .with(eq("@24".to_string()), eq("npm run dev".to_string()))
        .times(1)
        .returning(|_, _| Box::pin(async {}));
    let (mut app, _base_dir) =
        crate::test_support::new_git_test_app_with_tmux_client(Arc::new(mock_tmux_client)).await;
    let expected_session_id = app
        .create_session()
        .await
        .expect("failed to create session");
    app.mode = AppMode::LaunchConfigurationSelector {
        commands: vec!["cargo test".to_string(), "npm run dev".to_string()],
        restore_view: ConfirmationViewMode {
            scroll_offset: Some(2),
            session_id: expected_session_id.clone().into(),
        },
        selected_command_index: 1,
    };

    // Act
    let event_result = handle_launch_configuration_selector_key(
        &mut app,
        KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE),
    )
    .await;

    // Assert
    assert!(matches!(event_result, Ok(EventResult::Continue)));
    assert!(matches!(
        app.mode,
        AppMode::View {
            ref session_id,
            scroll_offset: Some(2),
        } if session_id == &expected_session_id
    ));
}

#[tokio::test]
async fn test_handle_launch_configuration_selector_key_unknown_key_preserves_state() {
    // Arrange
    let (mut app, _base_dir) = crate::test_support::new_test_app_with_mock_tmux_client().await;
    app.mode = AppMode::LaunchConfigurationSelector {
        commands: vec!["cargo test".to_string(), "npm run dev".to_string()],
        restore_view: ConfirmationViewMode {
            scroll_offset: Some(1),
            session_id: "session-id".into(),
        },
        selected_command_index: 1,
    };

    // Act
    let event_result = handle_launch_configuration_selector_key(
        &mut app,
        KeyEvent::new(KeyCode::Char('x'), KeyModifiers::NONE),
    )
    .await;

    // Assert
    assert!(matches!(event_result, Ok(EventResult::Continue)));
    assert!(matches!(
        app.mode,
        AppMode::LaunchConfigurationSelector {
            selected_command_index: 1,
            ref commands,
            restore_view:
                ConfirmationViewMode {
                    scroll_offset: Some(1),
                    ref session_id,
                },
        } if commands == &vec!["cargo test".to_string(), "npm run dev".to_string()]
            && session_id == "session-id"
    ));
}

#[tokio::test]
async fn test_cancel_session_confirmation_tolerates_a_missing_session() {
    // Arrange
    crate::test_support::enable_tracing_log_fallback();
    let mut app = crate::test_support::new_test_app_without_retained_base_dir().await;

    // Act
    let event_result =
        handle_cancel_session_confirmation(&mut app, Some("missing-session".into())).await;

    // Assert
    assert!(matches!(event_result, Ok(EventResult::Continue)));
    assert!(matches!(app.mode, AppMode::List));
}

#[tokio::test]
async fn test_handle_view_info_popup_key_restores_view_mode() {
    // Arrange
    let (mut app, _base_dir) = crate::test_support::new_test_app_with_mock_tmux_client().await;
    app.mode = AppMode::ViewInfoPopup {
        is_loading: false,
        loading_label: "Refreshing review request...".to_string(),
        message: "Review request refreshed.".to_string(),
        restore_view: ConfirmationViewMode {
            scroll_offset: Some(2),
            session_id: "session-id".into(),
        },
        title: "Review request refreshed".to_string(),
    };

    // Act
    let event_result =
        handle_view_info_popup_key(&mut app, KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));

    // Assert
    assert!(matches!(event_result, EventResult::Continue));
    assert!(matches!(
        app.mode,
        AppMode::View {
            ref session_id,
            scroll_offset: Some(2),
            ..
        } if session_id == "session-id"
    ));
}

#[tokio::test]
async fn test_pre_commit_warning_escape_returns_to_session_list() {
    // Arrange
    let (mut app, _base_dir) = crate::test_support::new_test_app().await;
    app.mode = AppMode::PreCommitHookWarning {
        message: "Missing pre-commit hook".to_string(),
    };

    // Act
    let result = handle_pre_commit_hook_warning_key(
        &mut app,
        KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE),
    );

    // Assert
    assert!(matches!(result, EventResult::Continue));
    assert!(matches!(app.mode, AppMode::List));
}

#[test]
fn test_next_launch_configuration_index_wraps_to_start() {
    // Arrange
    let commands = vec!["cargo test".to_string(), "npm run dev".to_string()];

    // Act
    let index = next_launch_configuration_index(1, &commands);

    // Assert
    assert_eq!(index, 0);
}

#[test]
fn test_previous_launch_configuration_index_wraps_to_end() {
    // Arrange
    let commands = vec!["cargo test".to_string(), "npm run dev".to_string()];
    let no_commands: Vec<String> = Vec::new();

    for (current_index, commands, expected_index) in [
        (0, commands.as_slice(), 1),
        (1, commands.as_slice(), 0),
        (3, no_commands.as_slice(), 0),
    ] {
        // Act
        let index = previous_launch_configuration_index(current_index, commands);

        // Assert
        assert_eq!(index, expected_index);
    }
}

#[tokio::test]
async fn overlay_helpers_leave_other_modes_unchanged() {
    // Arrange
    let (mut app, _base_dir) = crate::test_support::new_test_app_with_mock_tmux_client().await;
    app.mode = AppMode::Help {
        context: HelpContext::List {
            keybindings: Vec::new(),
        },
        scroll_offset: 7,
    };
    let escape = KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE);

    // Act
    let session_creation_selection = current_session_creation_selection(&app);
    update_session_creation_selection(&mut app, 2);
    let project_switcher_selection = current_project_switcher_selection(&app);
    update_project_switcher_selection(&mut app, 3);
    let view_info_result = handle_view_info_popup_key(&mut app, escape);
    let publish_result = handle_publish_branch_input_key(&mut app, escape).await;
    let launch_result = handle_launch_configuration_selector_key(&mut app, escape).await;
    let confirm_result =
        handle_confirmation_decision(&mut app, ConfirmationDecision::Confirm).await;

    // Assert
    assert_eq!(session_creation_selection, 0);
    assert_eq!(project_switcher_selection, 0);
    assert!(matches!(view_info_result, EventResult::Continue));
    assert!(matches!(publish_result, EventResult::Continue));
    assert!(matches!(launch_result, Ok(EventResult::Continue)));
    assert!(matches!(confirm_result, Ok(EventResult::Continue)));
    assert!(matches!(
        app.mode,
        AppMode::Help {
            scroll_offset: 7,
            ..
        }
    ));
}

#[tokio::test]
async fn test_session_confirmation_handlers_accept_no_selected_session() {
    // Arrange
    let mut app = crate::test_support::new_test_app_without_retained_base_dir().await;

    // Act
    let cancel_result = handle_cancel_session_confirmation(&mut app, None).await;
    let merge_result = handle_merge_confirmation(&mut app, None, None).await;
    let regenerate_result = handle_regenerate_review_confirmation(&mut app, None, None);
    let missing_regenerate_result = handle_regenerate_review_confirmation(
        &mut app,
        Some("missing-session".into()),
        Some(ConfirmationViewMode {
            scroll_offset: Some(5),
            session_id: "restore-session".into(),
        }),
    );

    // Assert
    assert!(matches!(cancel_result, Ok(EventResult::Continue)));
    assert!(matches!(merge_result, Ok(EventResult::Continue)));
    assert!(matches!(regenerate_result, EventResult::Continue));
    assert!(matches!(missing_regenerate_result, EventResult::Continue));
    assert!(matches!(
        app.mode,
        AppMode::View {
            ref session_id,
            scroll_offset: Some(5),
        } if session_id == "restore-session"
    ));
}

#[test]
fn test_content_area_for_terminal_excludes_global_bars() {
    // Arrange
    let terminal_rect = Rect::new(0, 0, 120, 30);

    // Act
    let content_area = content_area_for_terminal(terminal_rect);

    // Assert
    assert_eq!(content_area, Rect::new(0, 1, 120, 28));
}

#[tokio::test]
async fn test_handle_confirmation_decision_confirm_quits_when_no_session_context() {
    // Arrange
    let (mut app, _base_dir) = crate::test_support::new_test_app_with_mock_tmux_client().await;
    app.mode = AppMode::Confirmation {
        confirmation_intent: ConfirmationIntent::Quit,
        confirmation_message: "Quit agentty?".to_string(),
        confirmation_title: "Confirm Quit".to_string(),
        restore_view: None,
        session_id: None,
        selected_confirmation_index: 0,
    };

    // Act
    let event_result = handle_confirmation_decision(&mut app, ConfirmationDecision::Confirm).await;

    // Assert
    assert!(matches!(event_result, Ok(EventResult::Quit)));
    assert!(matches!(app.mode, AppMode::List));
}

#[tokio::test]
async fn confirming_restart_quits_the_loop_for_the_restart() {
    // Arrange
    let (mut app, _base_dir) = crate::test_support::new_test_app_with_mock_tmux_client().await;
    app.update_status = Some(crate::app::UpdateStatus::Complete {
        version: "v9.0.0".to_string(),
    });
    app.mode = AppMode::Confirmation {
        confirmation_intent: ConfirmationIntent::Restart,
        confirmation_message: "Restart into v9.0.0?".to_string(),
        confirmation_title: "Confirm Restart".to_string(),
        restore_view: None,
        session_id: None,
        selected_confirmation_index: 0,
    };

    // Act
    let event_result = handle_confirmation_decision(&mut app, ConfirmationDecision::Confirm).await;

    // Assert
    assert!(matches!(event_result, Ok(EventResult::Quit)));
    assert!(matches!(app.mode, AppMode::List));
    assert!(app.is_restart_requested());
}

#[tokio::test]
async fn confirming_restart_when_idle_starts_waiting_and_keeps_the_loop() {
    // Arrange
    let (mut app, _base_dir) = crate::test_support::new_test_app_with_mock_tmux_client().await;
    app.update_status = Some(crate::app::UpdateStatus::InProgress {
        version: "v9.1.0".to_string(),
    });
    app.mode = AppMode::Confirmation {
        confirmation_intent: ConfirmationIntent::RestartWhenIdle,
        confirmation_message: "Still running: the install of v9.1.0.".to_string(),
        confirmation_title: "Restart When Idle".to_string(),
        restore_view: None,
        session_id: None,
        selected_confirmation_index: 0,
    };

    // Act
    let event_result = handle_confirmation_decision(&mut app, ConfirmationDecision::Confirm).await;

    // Assert
    assert!(matches!(event_result, Ok(EventResult::Continue)));
    assert!(matches!(app.mode, AppMode::List));
    assert!(app.restart_pending.is_some());
    assert!(!app.is_restart_requested());
}

#[tokio::test]
async fn confirming_sync_all_returns_to_the_list() {
    // Arrange
    let (mut app, _base_dir) = crate::test_support::new_test_app_with_mock_tmux_client().await;
    app.mode = AppMode::Confirmation {
        confirmation_intent: ConfirmationIntent::SyncAllSessions,
        confirmation_message: "Sync 1 session with its base branch?".to_string(),
        confirmation_title: "Confirm Sync".to_string(),
        restore_view: None,
        session_id: None,
        selected_confirmation_index: 0,
    };

    // Act
    let event_result = handle_confirmation_decision(&mut app, ConfirmationDecision::Confirm).await;

    // Assert
    assert!(matches!(event_result, Ok(EventResult::Continue)));
    assert!(matches!(app.mode, AppMode::List));
}

#[tokio::test]
async fn test_handle_confirmation_decision_reject_and_cancel_return_to_list() {
    for decision in [ConfirmationDecision::Reject, ConfirmationDecision::Cancel] {
        // Arrange
        let (mut app, _base_dir) = crate::test_support::new_test_app_with_mock_tmux_client().await;
        app.mode = AppMode::Confirmation {
            confirmation_intent: ConfirmationIntent::Quit,
            confirmation_message: "Quit agentty?".to_string(),
            confirmation_title: "Confirm Quit".to_string(),
            restore_view: None,
            session_id: None,
            selected_confirmation_index: 0,
        };

        // Act
        let event_result = handle_confirmation_decision(&mut app, decision).await;

        // Assert
        assert!(matches!(event_result, Ok(EventResult::Continue)));
        assert!(matches!(app.mode, AppMode::List));
    }
}

#[tokio::test]
async fn test_handle_confirmation_decision_confirm_cancels_session_when_context_exists() {
    // Arrange
    let (mut app, _base_dir) = crate::test_support::new_git_test_app_with_mock_tmux_client().await;
    let session_id = app
        .create_session()
        .await
        .expect("failed to create session");
    crate::test_support::set_session_status_for_test(
        &mut app,
        &session_id,
        crate::domain::session::Status::Review,
    );
    app.mode = AppMode::Confirmation {
        confirmation_intent: ConfirmationIntent::CancelSession,
        confirmation_message: "Cancel session \"test\"?".to_string(),
        confirmation_title: "Confirm Cancel".to_string(),
        restore_view: None,
        session_id: Some(session_id.clone().into()),
        selected_confirmation_index: 0,
    };

    // Act
    let event_result = handle_confirmation_decision(&mut app, ConfirmationDecision::Confirm).await;

    // Assert
    assert!(matches!(event_result, Ok(EventResult::Continue)));
    assert!(matches!(app.mode, AppMode::List));
    app.sessions.sync_from_handles();
    assert!(matches!(
        app.sessions.sessions().first(),
        Some(session) if session.id == session_id
            && session.status == crate::domain::session::Status::Canceled
    ));
}

#[tokio::test]
async fn test_handle_confirmation_decision_cancel_restores_view_for_continue_confirmation() {
    // Arrange
    let (mut app, _base_dir) = crate::test_support::new_git_test_app_with_mock_tmux_client().await;
    let session_id = app
        .create_session()
        .await
        .expect("failed to create session");
    app.mode = AppMode::Confirmation {
        confirmation_intent: ConfirmationIntent::ContinueSession,
        confirmation_message: "Create a new draft session with initial context from this session?"
            .to_string(),
        confirmation_title: "Confirm Continue".to_string(),
        restore_view: Some(ConfirmationViewMode {
            scroll_offset: Some(4),
            session_id: session_id.clone().into(),
        }),
        session_id: Some(session_id.clone().into()),
        selected_confirmation_index: 1,
    };

    // Act
    let event_result = handle_confirmation_decision(&mut app, ConfirmationDecision::Cancel).await;

    // Assert
    assert!(matches!(event_result, Ok(EventResult::Continue)));
    assert!(matches!(
        app.mode,
        AppMode::View {
            session_id: ref session_id_in_mode,
            scroll_offset: Some(4),
            ..
        } if session_id_in_mode == &session_id
    ));
}

#[tokio::test]
async fn test_handle_confirmation_decision_cancel_restores_view_for_regenerate_confirmation() {
    // Arrange
    let (mut app, _base_dir) = crate::test_support::new_git_test_app_with_mock_tmux_client().await;
    let session_id = app
        .create_session()
        .await
        .expect("failed to create session");
    app.mode = AppMode::Confirmation {
        confirmation_intent: ConfirmationIntent::RegenerateReview,
        confirmation_message: "Regenerate focused review?".to_string(),
        confirmation_title: "Confirm Regenerate".to_string(),
        restore_view: Some(ConfirmationViewMode {
            scroll_offset: Some(4),
            session_id: session_id.clone().into(),
        }),
        session_id: Some(session_id.clone().into()),
        selected_confirmation_index: 1,
    };

    // Act
    let event_result = handle_confirmation_decision(&mut app, ConfirmationDecision::Cancel).await;

    // Assert
    assert!(matches!(event_result, Ok(EventResult::Continue)));
    assert!(matches!(
        app.mode,
        AppMode::View {
            scroll_offset: Some(4),
            ..
        }
    ));
}

#[tokio::test]
async fn a_refused_cancel_leaves_no_confirmation_to_a_later_cancel() {
    // Arrange
    let mut app = crate::test_support::new_test_app_without_retained_base_dir().await;

    // Act: the confirmed cancel does not proceed, as for a session that is
    // gone.
    let result = handle_cancel_session_confirmation(&mut app, Some("missing-session".into())).await;

    // Assert: a later remote cancel of that session finds no confirmation,
    // so it keeps the worktrees that hold work.
    assert!(matches!(result, Ok(EventResult::Continue)));
    assert!(
        !app.services
            .task_worktree_ledger
            .take_session_cancel("missing-session")
    );
}
