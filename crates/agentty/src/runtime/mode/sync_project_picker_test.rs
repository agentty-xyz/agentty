//! Sync project picker key dispatch tests.

use std::sync::Arc;

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

use super::handle;
use crate::domain::setting::SettingName;
use crate::infra::platform::{MockPlatformClient, PlatformAccount};
use crate::presentation::app_mode::AppMode;
use crate::presentation::sync_project_picker::{SyncProjectOption, SyncProjectPicker};
use crate::runtime::EventResult;
use crate::test_support;

/// Builds a key press of `code`.
fn key(code: KeyCode) -> KeyEvent {
    KeyEvent::new(code, KeyModifiers::NONE)
}

/// Returns the name of the highlighted row of the open picker.
fn highlighted(app: &crate::app::App) -> Option<String> {
    match &app.mode {
        AppMode::SyncProjectPicker { picker } => {
            picker.highlighted().map(|option| option.name.clone())
        }
        _ => None,
    }
}

#[tokio::test]
async fn keys_move_choose_and_close() {
    // Arrange
    let mut client = MockPlatformClient::new();
    client.expect_account().returning(|_| {
        Ok(PlatformAccount {
            login: "octocat".to_string(),
            remote_control: None,
            sync: true,
        })
    });
    let (mut app, _base_dir) = test_support::new_test_app().await;
    app.enable_platform(
        Arc::new(client),
        "https://platform.example".to_string(),
        "Agentty on box".to_string(),
    )
    .await;
    let mut picker = SyncProjectPicker::loading(
        1,
        app.active_project_id(),
        "agentty".to_string(),
        None,
        false,
    );
    picker.show_projects(
        ["agentty", "notes"]
            .into_iter()
            .map(|key| SyncProjectOption {
                key: Some(key.to_string()),
                name: key.to_string(),
                repository: None,
            })
            .collect(),
        0,
    );
    app.mode = AppMode::SyncProjectPicker {
        picker: Box::new(picker),
    };

    // Act
    handle(&mut app, key(KeyCode::Char('j'))).await;
    let after_j = highlighted(&app);
    handle(&mut app, key(KeyCode::Down)).await;
    let after_down = highlighted(&app);
    handle(&mut app, key(KeyCode::Char('k'))).await;
    handle(&mut app, key(KeyCode::Up)).await;
    handle(&mut app, key(KeyCode::Char('x'))).await;
    let after_up = highlighted(&app);
    handle(&mut app, key(KeyCode::Down)).await;
    let result = handle(&mut app, key(KeyCode::Enter)).await;
    let saved = app
        .services
        .db()
        .settings()
        .get_project_setting(app.active_project_id(), SettingName::SyncProject)
        .await
        .expect("the setting should load");

    // Assert
    assert_eq!(after_j.as_deref(), Some("agentty"));
    assert_eq!(after_down.as_deref(), Some("notes"));
    assert_eq!(after_up.as_deref(), Some("None"));
    assert!(matches!(result, EventResult::Continue));
    assert!(matches!(app.mode, AppMode::List));
    assert_eq!(saved, Some("agentty".to_string()));
}

#[tokio::test]
async fn escape_and_q_close_the_picker_without_a_choice() {
    // Arrange
    let (mut app, _base_dir) = test_support::new_test_app().await;
    for code in [KeyCode::Esc, KeyCode::Char('q')] {
        app.mode = AppMode::SyncProjectPicker {
            picker: Box::new(SyncProjectPicker::loading(
                1,
                app.active_project_id(),
                "agentty".to_string(),
                None,
                false,
            )),
        };

        // Act
        handle(&mut app, key(code)).await;

        // Assert
        assert!(matches!(app.mode, AppMode::List));
    }
}

#[tokio::test]
async fn keys_outside_the_picker_do_nothing() {
    // Arrange
    let (mut app, _base_dir) = test_support::new_test_app().await;

    // Act
    let result = handle(&mut app, key(KeyCode::Enter)).await;

    // Assert
    assert!(matches!(result, EventResult::Continue));
    assert!(matches!(app.mode, AppMode::List));
}
