//! Tests of the Sync project each project names, and the picker that
//! chooses it, against a scripted platform.

use std::collections::HashMap;
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;

use super::{SyncProjectChoices, load_saved_sync_projects};
use crate::app::platform::PlatformUpdate;
use crate::app::platform_sync::SyncTicket;
use crate::app::{App, AppRuntimeEvent};
use crate::domain::setting::SettingName;
use crate::infra::platform::{
    MockPlatformClient, PlatformAccount, PlatformError, SyncError, SyncProject, SyncProjects,
};
use crate::presentation::app_mode::AppMode;
use crate::presentation::sync_project_picker::SyncProjectPickerState;
use crate::test_support;

/// Platform origin the tests sign in to.
const PLATFORM_URL: &str = "https://platform.example";

/// Builds the project row of `key`.
fn project(key: &str) -> SyncProject {
    SyncProject {
        key: key.to_string(),
        name: key.to_uppercase(),
        repository: Some(format!("github.com/agentty-xyz/{key}")),
    }
}

/// Builds a platform whose account has Sync on when `sync` is set and whose
/// project lists answer `lists` in order.
fn platform(sync: bool, lists: Vec<Result<SyncProjects, SyncError>>) -> MockPlatformClient {
    let mut client = MockPlatformClient::new();
    client.expect_account().returning(move |_| {
        Ok(PlatformAccount {
            login: "octocat".to_string(),
            remote_control: None,
            sync,
        })
    });
    let lists = std::sync::Mutex::new(std::collections::VecDeque::from(lists));
    client
        .expect_list_sync_projects()
        .returning(move |_| lists.lock().expect("lists").pop_front().expect("a list"));

    client
}

/// Builds an app signed in to `client`, with its account check answered.
/// Boxed, since the app makes a large future.
fn signed_in_app(
    client: MockPlatformClient,
    saved: Option<&str>,
) -> Pin<Box<impl Future<Output = (App, tempfile::TempDir)> + '_>> {
    Box::pin(connect_app(client, saved))
}

/// Builds the app [`signed_in_app`] returns.
async fn connect_app(client: MockPlatformClient, saved: Option<&str>) -> (App, tempfile::TempDir) {
    let (mut app, base_dir) = test_support::new_test_app().await;
    if let Some(saved) = saved {
        app.services
            .db()
            .settings()
            .upsert_project_setting(app.active_project_id(), SettingName::SyncProject, saved)
            .await
            .expect("the Sync project should save");
    }
    let stored = serde_json::json!({ "access_token": "agp_token", "platform_url": PLATFORM_URL });
    app.services
        .db()
        .settings()
        .upsert_setting(SettingName::PlatformSignIn, &stored.to_string())
        .await
        .expect("sign-in should save");
    app.enable_platform(
        Arc::new(client),
        PLATFORM_URL.to_string(),
        "Agentty on box".to_string(),
    )
    .await;
    drive_until(&mut app, |app| {
        app.platform
            .view()
            .account()
            .is_some_and(|account| account.login.is_some())
    })
    .await;

    (app, base_dir)
}

/// Applies background events until `is_done` holds, failing after five
/// seconds.
async fn drive_until(app: &mut App, is_done: impl Fn(&App) -> bool) {
    let wait = async {
        while !is_done(app) {
            match app.next_runtime_event().await {
                AppRuntimeEvent::App(event) => app.apply_app_events(*event).await,
                AppRuntimeEvent::Session(command) => {
                    app.apply_session_runtime_command(*command).await;
                }
            }
        }
    };

    tokio::time::timeout(Duration::from_secs(5), wait)
        .await
        .expect("the awaited state should arrive");
}

/// Returns the state of the open picker.
fn picker_state(app: &App) -> Option<SyncProjectPickerState> {
    match &app.mode {
        AppMode::SyncProjectPicker { picker } => Some(picker.state.clone()),
        _ => None,
    }
}

/// Returns whether the open picker still waits for its list.
fn is_loading(app: &App) -> bool {
    picker_state(app) == Some(SyncProjectPickerState::Loading)
}

/// Opens the picker and waits for its list.
async fn open_picker(app: &mut App) {
    app.open_sync_project_picker();
    drive_until(app, |app| !is_loading(app)).await;
}

/// Returns the setting the active project saved.
async fn saved_setting(app: &App) -> Option<String> {
    app.services
        .db()
        .settings()
        .get_project_setting(app.active_project_id(), SettingName::SyncProject)
        .await
        .expect("the setting should load")
}

#[test]
fn saved_choices_keep_only_the_projects_that_name_a_key() {
    // Arrange
    let saved = HashMap::from([(1, "agentty".to_string()), (2, String::new())]);

    // Act
    let choices = SyncProjectChoices::from_saved(saved);

    // Assert
    assert_eq!(choices.key(1), Some("agentty"));
    assert_eq!(choices.key(2), None);
    assert!(!choices.is_stale(1));
}

#[tokio::test]
async fn a_project_names_no_sync_project_until_one_is_chosen() {
    // Arrange
    let (app, _base_dir) = signed_in_app(platform(true, Vec::new()), None).await;

    // Act
    let row = app.sync_project_row();
    let of_project = app.sync_project_of(app.active_project_id()).await;

    // Assert
    assert_eq!(row.key, None);
    assert!(!row.is_stale);
    assert_eq!(row.project_name, app.projects.project_name());
    assert_eq!(of_project, None);
}

#[tokio::test]
async fn saved_choices_load_at_launch_and_an_empty_one_names_none() {
    // Arrange
    let (app, _base_dir) = signed_in_app(platform(true, Vec::new()), Some("agentty")).await;
    app.services
        .db()
        .settings()
        .upsert_project_setting(app.active_project_id(), SettingName::SyncProject, "")
        .await
        .expect("the Sync project should save");

    // Act
    let loaded = load_saved_sync_projects(app.services.db()).await;
    let of_project = app.sync_project_of(app.active_project_id()).await;

    // Assert
    assert_eq!(app.sync_project_row().key, Some("agentty"));
    assert_eq!(loaded.key(app.active_project_id()), None);
    assert_eq!(of_project, None);
}

#[tokio::test]
async fn the_picker_opens_only_while_sync_is_on() {
    // Arrange
    let (mut app, _base_dir) = signed_in_app(platform(false, Vec::new()), None).await;

    // Act
    app.open_sync_project_picker();

    // Assert
    assert!(matches!(app.mode, AppMode::List));
}

#[tokio::test]
async fn the_picker_lists_the_projects_and_chooses_one() {
    // Arrange
    let lists = vec![Ok(SyncProjects {
        more_projects: 0,
        projects: vec![project("agentty"), project("notes")],
    })];
    let (mut app, _base_dir) = signed_in_app(platform(true, lists), None).await;

    // Act
    app.open_sync_project_picker();
    let waiting = is_loading(&app);
    drive_until(&mut app, |app| !is_loading(app)).await;
    app.apply_platform_update(PlatformUpdate::SyncProjectsListed {
        request_id: 99,
        result: Err(SyncError::SyncDisabled),
        ticket: SyncTicket::default(),
    })
    .await;
    if let AppMode::SyncProjectPicker { picker } = &mut app.mode {
        picker.select_next();
        picker.select_next();
    }
    app.choose_sync_project().await;

    // Assert
    assert!(waiting);
    assert!(matches!(app.mode, AppMode::List));
    assert_eq!(saved_setting(&app).await, Some("notes".to_string()));
    assert_eq!(app.sync_project_row().key, Some("notes"));
    assert_eq!(
        app.sync_project_of(app.active_project_id()).await,
        Some("notes".to_string())
    );
}

#[tokio::test]
async fn choosing_none_clears_the_choice_and_its_stale_mark() {
    // Arrange
    let lists = vec![Ok(SyncProjects {
        more_projects: 0,
        projects: vec![project("agentty")],
    })];
    let (mut app, _base_dir) = signed_in_app(platform(true, lists), Some("gone")).await;

    // Act
    open_picker(&mut app).await;
    let is_stale = app.sync_project_row().is_stale;
    app.choose_sync_project().await;

    // Assert
    assert!(is_stale);
    assert_eq!(saved_setting(&app).await, Some(String::new()));
    assert_eq!(app.sync_project_row().key, None);
    assert!(!app.sync_project_row().is_stale);
    assert_eq!(app.sync_project_of(app.active_project_id()).await, None);
}

#[tokio::test]
async fn a_list_that_still_names_the_choice_clears_its_stale_mark() {
    // Arrange
    let lists = vec![Ok(SyncProjects {
        more_projects: 0,
        projects: vec![project("agentty")],
    })];
    let (mut app, _base_dir) = signed_in_app(platform(true, lists), Some("agentty")).await;
    let project_id = app.active_project_id();
    app.platform.sync_projects_mut().set_stale(project_id, true);
    let was_stale = app.sync_project_row().is_stale;

    // Act
    open_picker(&mut app).await;

    // Assert
    assert!(was_stale);
    assert!(!app.sync_project_row().is_stale);
    app.close_sync_project_picker();
    assert!(matches!(app.mode, AppMode::List));
}

#[tokio::test]
async fn a_list_that_cannot_be_read_shows_why_and_chooses_nothing() {
    // Arrange
    let lists = vec![Err(SyncError::Failed(PlatformError::Unreachable))];
    let (mut app, _base_dir) = signed_in_app(platform(true, lists), Some("agentty")).await;

    // Act
    open_picker(&mut app).await;
    app.choose_sync_project().await;

    // Assert
    assert_eq!(
        picker_state(&app),
        Some(SyncProjectPickerState::Failed(
            "Could not list the account's Sync projects: Could not reach the platform.".to_string()
        ))
    );
    assert_eq!(saved_setting(&app).await, Some("agentty".to_string()));
    assert!(app.platform.sync_access().is_some());
}

#[tokio::test]
async fn a_platform_without_sync_ends_it_in_the_picker() {
    // Arrange
    let lists = vec![Err(SyncError::SyncDisabled)];
    let (mut app, _base_dir) = signed_in_app(platform(true, lists), None).await;

    // Act
    open_picker(&mut app).await;

    // Assert
    assert_eq!(
        picker_state(&app),
        Some(SyncProjectPickerState::Failed(
            "The platform no longer offers Sync to this account.".to_string()
        ))
    );
    assert!(app.platform.sync_access().is_none());
}

#[tokio::test]
async fn the_answer_of_a_closed_picker_is_dropped() {
    // Arrange
    let lists = vec![Ok(SyncProjects::default())];
    let (mut app, _base_dir) = signed_in_app(platform(true, lists), None).await;

    // Act
    app.open_sync_project_picker();
    app.close_sync_project_picker();
    app.close_sync_project_picker();
    app.choose_sync_project().await;
    let ticket = SyncTicket::default();
    app.apply_platform_update(PlatformUpdate::SyncProjectsListed {
        request_id: 1,
        result: Ok(SyncProjects::default()),
        ticket,
    })
    .await;

    // Assert
    assert!(matches!(app.mode, AppMode::List));
}

#[tokio::test]
async fn a_choice_that_cannot_be_saved_stays_in_the_picker() {
    // Arrange
    let lists = vec![Ok(SyncProjects {
        more_projects: 0,
        projects: vec![project("agentty")],
    })];
    let (mut app, _base_dir, pool) = test_support::new_git_test_app_with_pool().await;
    let stored = serde_json::json!({ "access_token": "agp_token", "platform_url": PLATFORM_URL });
    app.services
        .db()
        .settings()
        .upsert_setting(SettingName::PlatformSignIn, &stored.to_string())
        .await
        .expect("sign-in should save");
    app.enable_platform(
        Arc::new(platform(true, lists)),
        PLATFORM_URL.to_string(),
        "Agentty on box".to_string(),
    )
    .await;
    drive_until(&mut app, |app| app.platform.sync_access().is_some()).await;
    open_picker(&mut app).await;
    if let AppMode::SyncProjectPicker { picker } = &mut app.mode {
        picker.select_next();
    }
    pool.close().await;

    // Act
    app.choose_sync_project().await;

    // Assert
    assert!(matches!(
        picker_state(&app),
        Some(SyncProjectPickerState::Failed(message)) if message.starts_with("Could not save the choice")
    ));
    assert_eq!(app.sync_project_row().key, None);
}

#[tokio::test]
async fn a_cut_list_keeps_the_choice_and_leaves_a_stale_mark_alone() {
    // Arrange
    let lists = vec![Ok(SyncProjects {
        more_projects: 2,
        projects: vec![project("agentty")],
    })];
    let (mut app, _base_dir) = signed_in_app(platform(true, lists), Some("gone")).await;
    let project_id = app.active_project_id();
    app.platform.sync_projects_mut().set_stale(project_id, true);

    // Act
    open_picker(&mut app).await;
    let highlighted = match &app.mode {
        AppMode::SyncProjectPicker { picker } => picker.highlighted().cloned(),
        _ => None,
    };
    let is_stale = app.sync_project_row().is_stale;
    app.choose_sync_project().await;

    // Assert
    assert_eq!(
        highlighted.and_then(|option| option.key),
        Some("gone".to_string())
    );
    assert_eq!(saved_setting(&app).await, Some("gone".to_string()));
    assert!(is_stale);
}

#[tokio::test]
async fn a_list_answered_under_another_sign_in_is_not_believed() {
    // Arrange
    let lists = vec![Ok(SyncProjects::default())];
    let (mut app, _base_dir) = signed_in_app(platform(true, lists), Some("gone")).await;
    let ticket = app
        .platform
        .sync_access()
        .map(|access| access.ticket)
        .expect("Sync should be on");
    app.open_sync_project_picker();

    // Act
    app.apply_platform_update(PlatformUpdate::SyncProjectsListed {
        request_id: 1,
        result: Ok(SyncProjects::default()),
        ticket: SyncTicket {
            sign_in: ticket.sign_in + 1,
            ..ticket
        },
    })
    .await;

    // Assert
    assert_eq!(
        picker_state(&app),
        Some(SyncProjectPickerState::Failed(
            "The platform no longer offers Sync to this account.".to_string()
        ))
    );
    assert!(!app.sync_project_row().is_stale);
}
