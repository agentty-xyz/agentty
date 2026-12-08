//! Sync queue picker key handling tests.

use std::collections::BTreeSet;
use std::sync::Arc;

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

use super::handle;
use crate::app::{App, AppRuntimeEvent};
use crate::domain::setting::SettingName;
use crate::infra::platform::{MockPlatformClient, PlatformAccount, SyncError, SyncQueue};
use crate::presentation::app_mode::AppMode;
use crate::presentation::sync_queue_picker::{
    SyncQueuePicker, SyncQueuePickerState, SyncQueueRow, SyncQueueSummary,
};
use crate::runtime::EventResult;
use crate::test_support;

fn key(code: KeyCode) -> KeyEvent {
    KeyEvent::new(code, KeyModifiers::NONE)
}

fn ready_queue_summary() -> SyncQueueSummary {
    SyncQueueSummary {
        ready: vec![
            SyncQueueRow {
                human_input_what: None,
                milestone_number: 25,
                milestone_title: "Sync".to_string(),
                number: 1,
                title: "First".to_string(),
            },
            SyncQueueRow {
                human_input_what: None,
                milestone_number: 25,
                milestone_title: "Sync".to_string(),
                number: 2,
                title: "Second".to_string(),
            },
        ],
        ..SyncQueueSummary::default()
    }
}

async fn signed_in_queue_app() -> (App, tempfile::TempDir) {
    let mut client = MockPlatformClient::new();
    client.expect_account().returning(|_| {
        Ok(PlatformAccount {
            login: "octocat".to_string(),
            remote_control: None,
            sync: true,
        })
    });
    client
        .expect_sync_queue()
        .returning(|_, _, _| Ok(SyncQueue::default()));
    client
        .expect_start_sync_work()
        .returning(|_, _| Err(SyncError::SyncDisabled));
    let (mut app, base_dir) = test_support::new_test_app().await;
    app.services
        .db()
        .settings()
        .upsert_setting(
            SettingName::PlatformSignIn,
            &serde_json::json!({
                "access_token": "agp_tok",
                "platform_url": "https://platform.example",
            })
            .to_string(),
        )
        .await
        .expect("sign-in");
    app.enable_platform(
        Arc::new(client),
        "https://platform.example".to_string(),
        "Agentty on box".to_string(),
    )
    .await;
    while app.platform.sync_access().is_none() {
        match app.next_runtime_event().await {
            AppRuntimeEvent::App(event) => app.apply_app_events(*event).await,
            AppRuntimeEvent::Session(command) => {
                app.apply_session_runtime_command(*command).await;
            }
        }
    }

    (app, base_dir)
}

#[tokio::test]
async fn keys_move_toggle_filter_confirm_and_close_queue_picker() {
    // Arrange
    let (mut app, _base_dir) = Box::pin(signed_in_queue_app()).await;
    let mut picker = SyncQueuePicker::loading(
        1,
        app.active_project_id(),
        "agentty".to_string(),
        "agentty".to_string(),
        Some("github.com/agentty-xyz/agentty".to_string()),
        true,
    );
    picker.show_queue(ready_queue_summary());
    app.mode = AppMode::SyncQueuePicker {
        picker: Box::new(picker),
    };

    // Act
    handle(&mut app, key(KeyCode::Char('j'))).await;
    handle(&mut app, key(KeyCode::Char(' '))).await;
    handle(&mut app, key(KeyCode::Up)).await;
    handle(&mut app, key(KeyCode::Char('k'))).await;
    handle(&mut app, key(KeyCode::Down)).await;
    handle(&mut app, key(KeyCode::Char('x'))).await;

    let selected = match &app.mode {
        AppMode::SyncQueuePicker { picker } => match &picker.state {
            SyncQueuePickerState::Ready {
                highlighted,
                selected_numbers,
                ..
            } => Some((*highlighted, selected_numbers.clone())),
            _ => None,
        },
        _ => None,
    };
    assert_eq!(selected, Some((1, BTreeSet::from([2]))));

    // Close via q and ignore when not in SyncQueuePicker
    let res_close = handle(&mut app, key(KeyCode::Char('q'))).await;
    assert!(matches!(res_close, EventResult::Continue));
    assert!(matches!(app.mode, AppMode::List));
    let res_noop = handle(&mut app, key(KeyCode::Char('j'))).await;
    assert!(matches!(res_noop, EventResult::Continue));

    // Toggle filter and Enter/Esc branches
    let mut filter_picker = SyncQueuePicker::loading(
        2,
        app.active_project_id(),
        "agentty".to_string(),
        "agentty".to_string(),
        Some("github.com/agentty-xyz/agentty".to_string()),
        true,
    );
    filter_picker.show_queue(ready_queue_summary());
    app.mode = AppMode::SyncQueuePicker {
        picker: Box::new(filter_picker),
    };
    handle(&mut app, key(KeyCode::Char('f'))).await;
    assert!(matches!(
        &app.mode,
        AppMode::SyncQueuePicker { picker } if !picker.filter_to_repository
    ));
    let mut confirm_picker = SyncQueuePicker::loading(
        3,
        app.active_project_id(),
        "agentty".to_string(),
        "agentty".to_string(),
        None,
        false,
    );
    confirm_picker.show_queue(ready_queue_summary());
    app.mode = AppMode::SyncQueuePicker {
        picker: Box::new(confirm_picker),
    };
    handle(&mut app, key(KeyCode::Enter)).await;
    handle(&mut app, key(KeyCode::Esc)).await;
    assert!(matches!(app.mode, AppMode::List));
}
