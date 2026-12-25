//! Platform sign-in, polling, account check, sign-out, and link tests
//! against a scripted platform client.

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use mockall::predicate::eq;

use super::{Platform, PlatformUpdate, SIGNED_OUT_BY_PLATFORM, platform_instance_name};
use crate::app::platform_sign_in::test_support::{
    PLATFORM_URL, TOKEN, authorization, signed_in, token,
};
use crate::app::{App, AppEvent, AppRuntimeEvent, Tab};
use crate::domain::setting::SettingName;
use crate::infra::browser::MockBrowserClient;
use crate::infra::platform::{
    DeviceAuthorization, MockPlatformClient, PlatformAccount, PlatformClient, PlatformError,
};
use crate::infra::terminal_clipboard::MockTerminalClipboard;
use crate::presentation::platform::{
    PlatformAccess, PlatformAccountView, PlatformSignInView, PlatformState,
};
use crate::test_support;

/// Name this Agentty asks to be shown as.
const INSTANCE_NAME: &str = "Agentty on box";

/// Returns the account, with Sync when `sync` is set.
fn account(sync: bool) -> PlatformAccount {
    PlatformAccount {
        login: "octocat".to_string(),
        sync,
    }
}

/// Builds an app offering the Platform tab over `client`, with link actions
/// through `browser` and `clipboard`.
async fn platform_app_with(
    client: impl PlatformClient + 'static,
    browser: MockBrowserClient,
    clipboard: MockTerminalClipboard,
) -> (App, tempfile::TempDir) {
    let (mut app, base_dir) = test_support::new_test_app().await;
    app.platform = Platform::new(
        Arc::new(browser),
        Arc::new(clipboard),
        app.services.sync_access_slot(),
    );
    app.enable_platform(
        Arc::new(client),
        PLATFORM_URL.to_string(),
        INSTANCE_NAME.to_string(),
    )
    .await;

    (app, base_dir)
}

/// Builds an app offering the Platform tab over `client`, with no link
/// action expected.
async fn platform_app(client: impl PlatformClient + 'static) -> (App, tempfile::TempDir) {
    platform_app_with(
        client,
        MockBrowserClient::new(),
        MockTerminalClipboard::new(),
    )
    .await
}

/// Stores a sign-in issued by `platform_url`.
async fn store_sign_in(app: &App, platform_url: &str) {
    store_sign_in_value(
        app,
        serde_json::json!({ "access_token": TOKEN, "platform_url": platform_url }),
    )
    .await;
}

/// Stores `stored` as the saved sign-in.
async fn store_sign_in_value(app: &App, stored: serde_json::Value) {
    app.services
        .db()
        .settings()
        .upsert_setting(SettingName::PlatformSignIn, &stored.to_string())
        .await
        .expect("sign-in should save");
}

/// Reads the stored sign-in.
async fn stored_sign_in(app: &App) -> Option<String> {
    app.services
        .db()
        .settings()
        .get_setting(SettingName::PlatformSignIn)
        .await
        .expect("setting should load")
}

/// Signs `app` in with the test token and `access`.
fn sign_in_directly(app: &mut App, login: Option<&str>, access: PlatformAccess) {
    app.platform.token = Some(token());
    app.platform.publish_sync_access();
    app.platform.view.state = PlatformState::SignedIn(PlatformAccountView {
        access,
        ..PlatformAccountView::checking(login.map(str::to_string))
    });
}

/// Applies background app events until `is_done` holds, failing after five
/// seconds.
async fn apply_events_until(app: &mut App, is_done: fn(&App) -> bool) {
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

/// Returns the signed-in account view.
fn account_view(app: &App) -> Option<&PlatformAccountView> {
    app.platform.view().account()
}

/// Returns whether the platform admits the signed-in account.
fn is_admitted(app: &App) -> bool {
    account_view(app).is_some_and(|account| account.access == PlatformAccess::Admitted)
}

/// Returns whether the signed-in account is on the waitlist.
fn is_waitlisted(app: &App) -> bool {
    account_view(app).is_some_and(|account| account.access == PlatformAccess::Waitlisted)
}

/// Returns the shown sign-out or sign-in outcome while signed out.
fn signed_out_notice(app: &App) -> Option<&str> {
    match &app.platform.view().state {
        PlatformState::SignedOut { notice } => notice.as_deref(),
        _ => None,
    }
}

/// Returns the notice under a waiting sign-in.
fn sign_in_notice(app: &App) -> Option<String> {
    match &app.platform.view().state {
        PlatformState::SigningIn(sign_in) => sign_in.notice.clone(),
        _ => None,
    }
}

#[test]
fn instance_name_names_the_computer_without_control_characters_and_within_the_limit() {
    // Arrange
    let long_host = "x".repeat(80);
    let cases = [
        ("box", "Agentty on box".to_string()),
        (" box\u{1b}[2J \n", "Agentty on box[2J".to_string()),
        ("", "Agentty".to_string()),
        ("\u{7}", "Agentty".to_string()),
        (long_host.as_str(), format!("Agentty on {}", "x".repeat(53))),
    ];

    for (host_name, expected) in cases {
        // Act
        let name = platform_instance_name(host_name);

        // Assert
        assert_eq!(name, expected);
    }
}

#[tokio::test]
async fn enabling_without_a_sign_in_for_this_platform_shows_signed_out_and_calls_nothing() {
    // Arrange: a sign-in from another platform must never reach this one.
    let (mut app, _base_dir) = test_support::new_test_app().await;
    store_sign_in(&app, "https://other.example").await;

    // Act
    app.enable_platform(
        Arc::new(MockPlatformClient::new()),
        PLATFORM_URL.to_string(),
        INSTANCE_NAME.to_string(),
    )
    .await;
    app.tabs.set(Tab::Platform);

    // Assert
    assert!(app.platform.is_enabled());
    assert_eq!(app.tabs.current(), Tab::Platform);
    assert_eq!(app.platform.view().platform_url, PLATFORM_URL);
    assert_eq!(
        app.platform.view().state,
        PlatformState::SignedOut { notice: None }
    );
    // The frame renders the Platform tab from this state.
    assert_eq!(
        app.view_snapshot()
            .platform
            .map(|view| view.platform.state.clone()),
        Some(PlatformState::SignedOut { notice: None })
    );
}

#[tokio::test]
async fn nothing_happens_without_a_client_a_token_or_a_matching_state() {
    // Arrange: the platform is not enabled.
    let (mut app, _base_dir) = test_support::new_test_app().await;
    let hidden = app.view_snapshot().platform.is_none();

    // Act
    app.activate_platform();
    let without_client = app.platform.view().state.clone();
    app.platform.view.state = PlatformState::SignedIn(PlatformAccountView {
        access: PlatformAccess::Admitted,
        ..PlatformAccountView::checking(None)
    });
    app.activate_platform();
    let without_token = account_view(&app).cloned();
    app.platform.view.state = PlatformState::SignedOut { notice: None };
    app.set_platform_access(PlatformAccess::Waitlisted);
    app.set_platform_link_notice(Some("Link copied.".to_string()));

    // Assert
    assert!(hidden);
    assert_eq!(without_client, PlatformState::SignedOut { notice: None });
    assert_eq!(
        without_token.map(|account| account.access),
        Some(PlatformAccess::Admitted)
    );
    assert_eq!(
        app.platform.view().state,
        PlatformState::SignedOut { notice: None }
    );
}

#[tokio::test]
async fn a_sign_in_that_cannot_be_saved_lasts_until_agentty_quits() {
    // Arrange
    let (mut app, _base_dir, pool) = test_support::new_git_test_app_with_pool().await;
    app.enable_platform(
        Arc::new(MockPlatformClient::new()),
        PLATFORM_URL.to_string(),
        INSTANCE_NAME.to_string(),
    )
    .await;
    pool.close().await;

    // Act
    app.apply_platform_update(PlatformUpdate::SignInFinished {
        request_id: 0,
        result: Ok(signed_in()),
    })
    .await;

    // Assert.
    assert!(app.platform.token.is_some());
    assert!(matches!(
        account_view(&app).map(|account| &account.access),
        Some(PlatformAccess::Unavailable { message }) if message.starts_with("Could not save")
    ));
}

#[tokio::test]
async fn a_sign_in_saved_by_v0_25_0_with_keep_on_is_checked_at_launch_and_stays() {
    // Arrange: that version stored `keep_on` beside the token.
    let mut client = MockPlatformClient::new();
    client
        .expect_account()
        .withf(|token| token.expose() == TOKEN)
        .times(1)
        .returning(|_| Ok(account(false)));
    let (mut app, _base_dir) = test_support::new_test_app().await;
    store_sign_in_value(
        &app,
        serde_json::json!({
            "access_token": TOKEN,
            "keep_on": true,
            "platform_url": PLATFORM_URL,
        }),
    )
    .await;
    let stored = stored_sign_in(&app).await;

    // Act
    app.enable_platform(
        Arc::new(client),
        PLATFORM_URL.to_string(),
        INSTANCE_NAME.to_string(),
    )
    .await;
    let checking = account_view(&app).cloned();
    apply_events_until(&mut app, is_admitted).await;

    // Assert
    assert_eq!(checking, Some(PlatformAccountView::checking(None)));
    assert_eq!(
        account_view(&app).cloned(),
        Some(PlatformAccountView {
            access: PlatformAccess::Admitted,
            ..PlatformAccountView::checking(Some("octocat".to_string()))
        })
    );
    assert_eq!(stored_sign_in(&app).await, stored);
}

#[tokio::test]
async fn sign_in_asks_for_a_code_shows_it_and_reports_a_denial() {
    // Arrange
    let mut client = MockPlatformClient::new();
    client
        .expect_start_device_authorization()
        .with(eq(INSTANCE_NAME))
        .times(1)
        .returning(|_| Ok(authorization(1, 600)));
    client
        .expect_poll_device_token()
        .times(1)
        .returning(|_| Err(PlatformError::AccessDenied));
    let (mut app, _base_dir) = platform_app(client).await;

    // Act
    app.activate_platform();
    let requesting = app.platform.view().state.clone();
    apply_events_until(&mut app, |app| {
        matches!(app.platform.view().state, PlatformState::SigningIn(_))
    })
    .await;
    let signing_in = app.platform.view().state.clone();
    apply_events_until(&mut app, |app| signed_out_notice(app).is_some()).await;

    // Assert
    assert_eq!(requesting, PlatformState::Requesting);
    assert_eq!(
        signing_in,
        PlatformState::SigningIn(PlatformSignInView {
            link: "https://platform.example/device?user_code=BCDF-GHJK".to_string(),
            notice: None,
            user_code: "BCDF-GHJK".to_string(),
        })
    );
    assert_eq!(
        signed_out_notice(&app),
        Some("The sign-in was denied in the browser.")
    );
}

#[tokio::test]
async fn a_platform_that_refuses_to_start_a_sign_in_is_reported() {
    // Arrange
    let mut client = MockPlatformClient::new();
    client
        .expect_start_device_authorization()
        .times(1)
        .returning(|_| Err(PlatformError::Unreachable));
    let (mut app, _base_dir) = platform_app(client).await;

    // Act
    app.activate_platform();
    apply_events_until(&mut app, |app| signed_out_notice(app).is_some()).await;

    // Assert
    assert_eq!(
        signed_out_notice(&app),
        Some("Sign-in failed: Could not reach the platform.")
    );
}

#[tokio::test]
async fn cancelling_a_sign_in_stops_its_polling_and_drops_its_late_results() {
    // Arrange
    let mut client = MockPlatformClient::new();
    client.expect_start_device_authorization().returning(|_| {
        Ok(DeviceAuthorization {
            verification_uri_complete: None,
            ..authorization(5, 600)
        })
    });
    client
        .expect_poll_device_token()
        .returning(|_| Err(PlatformError::AuthorizationPending));
    let (mut app, _base_dir) = platform_app(client).await;
    app.activate_platform();
    apply_events_until(&mut app, |app| {
        matches!(app.platform.view().state, PlatformState::SigningIn(_))
    })
    .await;
    let link = match &app.platform.view().state {
        PlatformState::SigningIn(sign_in) => Some(sign_in.link.clone()),
        _ => None,
    };

    // Act
    app.activate_platform();
    for request_id in 0..=1 {
        app.apply_platform_update(PlatformUpdate::SignInFinished {
            request_id,
            result: Ok(signed_in()),
        })
        .await;
        app.apply_platform_update(PlatformUpdate::Authorized {
            request_id,
            authorization: Box::new(authorization(5, 600)),
        })
        .await;
        app.apply_platform_update(PlatformUpdate::Refreshed {
            request_id,
            result: Ok(account(false)),
        })
        .await;
    }
    let notice = signed_out_notice(&app).map(str::to_string);
    // A sign-in still running when the app closes stops with it.
    app.activate_platform();

    // Assert
    assert_eq!(link.as_deref(), Some("https://platform.example/device"));
    assert_eq!(notice.as_deref(), Some("Sign-in cancelled."));
    assert_eq!(stored_sign_in(&app).await, None);
}

#[tokio::test]
async fn failed_sign_ins_say_why_in_plain_words() {
    // Arrange
    let cases = [
        (
            PlatformError::ExpiredToken,
            "The sign-in code expired before it was approved. Press Enter to try again.",
        ),
        (
            PlatformError::Unreachable,
            "Sign-in failed: Could not reach the platform.",
        ),
    ];
    let (mut app, _base_dir) = platform_app(MockPlatformClient::new()).await;

    for (error, expected) in cases {
        // Act
        app.apply_platform_update(PlatformUpdate::SignInFinished {
            request_id: 0,
            result: Err(error),
        })
        .await;

        // Assert
        assert_eq!(signed_out_notice(&app), Some(expected));
    }
}

#[tokio::test]
async fn approved_sign_in_saves_the_token_and_a_waitlisted_account_keeps_it() {
    // Arrange
    let mut client = MockPlatformClient::new();
    client
        .expect_account()
        .times(2)
        .returning(|_| Err(PlatformError::Waitlisted));
    let (mut app, _base_dir) = platform_app(client).await;

    // Act
    app.apply_platform_update(PlatformUpdate::SignInFinished {
        request_id: 0,
        result: Ok(signed_in()),
    })
    .await;
    apply_events_until(&mut app, is_waitlisted).await;
    let waitlisted = account_view(&app).cloned();
    app.activate_platform();
    let rechecking = account_view(&app).map(|account| account.access.clone());
    apply_events_until(&mut app, is_waitlisted).await;

    // Assert
    let stored: serde_json::Value =
        serde_json::from_str(&stored_sign_in(&app).await.expect("sign-in should be saved"))
            .expect("stored sign-in should parse");
    assert_eq!(
        stored,
        serde_json::json!({ "access_token": TOKEN, "platform_url": PLATFORM_URL })
    );
    assert_eq!(
        waitlisted,
        Some(PlatformAccountView {
            access: PlatformAccess::Waitlisted,
            ..PlatformAccountView::checking(Some("octocat".to_string()))
        })
    );
    assert_eq!(rechecking, Some(PlatformAccess::Checking));
    assert!(app.platform.token.is_some());
}

#[tokio::test]
async fn a_revoked_token_signs_this_agentty_out_and_forgets_the_token() {
    // Arrange
    let mut client = MockPlatformClient::new();
    client
        .expect_account()
        .times(1)
        .returning(|_| Err(PlatformError::InvalidToken));
    let (mut app, _base_dir) = test_support::new_test_app().await;
    store_sign_in(&app, PLATFORM_URL).await;
    app.enable_platform(
        Arc::new(client),
        PLATFORM_URL.to_string(),
        INSTANCE_NAME.to_string(),
    )
    .await;

    // Act
    apply_events_until(&mut app, |app| signed_out_notice(app).is_some()).await;

    // Assert
    assert_eq!(signed_out_notice(&app), Some(SIGNED_OUT_BY_PLATFORM));
    assert_eq!(stored_sign_in(&app).await, Some(String::new()));
    assert!(app.platform.token.is_none());
}

#[tokio::test]
async fn enter_checks_an_admitted_account_again_and_shows_each_answer() {
    // Arrange
    let answers = Mutex::new(VecDeque::from([
        Ok(account(true)),
        Err(PlatformError::Unreachable),
        Err(PlatformError::Waitlisted),
    ]));
    let mut client = MockPlatformClient::new();
    client.expect_account().times(3).returning(move |_| {
        answers
            .lock()
            .expect("answers lock")
            .pop_front()
            .expect("an answer for every check")
    });
    let (mut app, _base_dir) = platform_app(client).await;
    sign_in_directly(&mut app, Some("octocat"), PlatformAccess::Admitted);
    let mut shown = Vec::new();

    // Act
    for _ in 0..3 {
        app.activate_platform();
        // A second `Enter` while the check runs starts no other one.
        app.activate_platform();
        apply_events_until(&mut app, |app| {
            account_view(app).is_some_and(|account| account.access != PlatformAccess::Checking)
        })
        .await;
        shown.push(account_view(&app).map(|account| (account.access.clone(), account.sync)));
    }

    // Assert: a check without an account answer turns Sync off.
    assert_eq!(
        shown,
        [
            Some((PlatformAccess::Admitted, true)),
            Some((
                PlatformAccess::Unavailable {
                    message: PlatformError::Unreachable.to_string(),
                },
                false
            )),
            Some((PlatformAccess::Waitlisted, false)),
        ]
    );
}

#[tokio::test]
async fn sign_out_forgets_the_token_at_once_and_tells_the_platform() {
    // Arrange
    let mut client = MockPlatformClient::new();
    client
        .expect_revoke_token()
        .withf(|token| token.expose() == TOKEN)
        .times(1)
        .returning(|_| Ok(()));
    let (mut app, _base_dir) = platform_app(client).await;
    store_sign_in(&app, PLATFORM_URL).await;
    sign_in_directly(&mut app, Some("octocat"), PlatformAccess::Waitlisted);

    // Act
    app.sign_out_platform().await;
    let signing_out = app.platform.view().state.clone();
    let forgotten = stored_sign_in(&app).await;
    // A new sign-in waits until the platform answered the sign-out.
    app.activate_platform();
    let while_signing_out = app.platform.view().state.clone();
    apply_events_until(&mut app, |app| {
        signed_out_notice(app) == Some("Signed out.")
    })
    .await;
    app.sign_out_platform().await;

    // Assert
    assert_eq!(signing_out, PlatformState::SigningOut { notice: None });
    assert_eq!(while_signing_out, signing_out);
    assert_eq!(forgotten, Some(String::new()));
    assert!(app.platform.token.is_none());
}

#[tokio::test]
async fn sign_out_warns_when_the_saved_sign_in_cannot_be_removed() {
    // Arrange
    let mut client = MockPlatformClient::new();
    client.expect_revoke_token().times(1).returning(|_| Ok(()));
    let (mut app, _base_dir, pool) = test_support::new_git_test_app_with_pool().await;
    app.enable_platform(
        Arc::new(client),
        PLATFORM_URL.to_string(),
        INSTANCE_NAME.to_string(),
    )
    .await;
    sign_in_directly(&mut app, Some("octocat"), PlatformAccess::Admitted);
    pool.close().await;

    // Act
    app.sign_out_platform().await;
    let signing_out = app.platform.view().state.clone();
    apply_events_until(&mut app, |app| {
        signed_out_notice(app).is_some_and(|notice| notice.starts_with("Signed out."))
    })
    .await;

    // Assert
    let warning = "The saved sign-in could not be removed, so it returns when Agentty restarts.";
    assert_eq!(
        signing_out,
        PlatformState::SigningOut {
            notice: Some(warning.to_string())
        }
    );
    assert_eq!(
        signed_out_notice(&app),
        Some(format!("Signed out. {warning}").as_str())
    );
}

#[tokio::test]
async fn sign_out_says_when_the_platform_did_not_confirm_it() {
    // Arrange
    let cases = [
        (Ok(()), "Signed out.".to_string()),
        (Err(PlatformError::InvalidToken), "Signed out.".to_string()),
        (
            Err(PlatformError::Waitlisted),
            format!(
                "Signed out on this computer, but the platform did not confirm it: {}",
                PlatformError::Waitlisted
            ),
        ),
    ];
    let (mut app, _base_dir) = platform_app(MockPlatformClient::new()).await;

    for (result, expected) in cases {
        app.platform.view.state = PlatformState::SigningOut { notice: None };

        // Act
        app.apply_platform_update(PlatformUpdate::SignedOut {
            request_id: 0,
            result,
        })
        .await;
        app.apply_platform_update(PlatformUpdate::SignedOut {
            request_id: 7,
            result: Ok(()),
        })
        .await;

        // Assert
        assert_eq!(signed_out_notice(&app), Some(expected.as_str()));
    }
}

#[tokio::test]
async fn sign_in_page_opens_and_copies_through_the_app_links() {
    // Arrange
    let link = "https://platform.example/device?user_code=BCDF-GHJK";
    let mut browser = MockBrowserClient::new();
    browser
        .expect_open()
        .with(eq(link))
        .times(1)
        .return_const(());
    let mut clipboard = MockTerminalClipboard::new();
    clipboard
        .expect_copy_through_tmux()
        .with(eq(link))
        .times(2)
        .return_const(false);
    let answers = Mutex::new(VecDeque::from([true, false]));
    clipboard
        .expect_copy_through_terminal()
        .with(eq(link))
        .times(2)
        .returning(move |_| {
            answers
                .lock()
                .expect("answers lock")
                .pop_front()
                .unwrap_or_default()
        });
    let (mut app, _base_dir) =
        platform_app_with(MockPlatformClient::new(), browser, clipboard).await;
    app.open_platform_link();
    app.copy_platform_link();
    app.apply_platform_update(PlatformUpdate::Authorized {
        request_id: 0,
        authorization: Box::new(authorization(5, 600)),
    })
    .await;

    // Act
    app.open_platform_link();
    app.copy_platform_link();
    let notice_while_copying = sign_in_notice(&app);
    apply_events_until(&mut app, |app| sign_in_notice(app).is_some()).await;
    let copied = sign_in_notice(&app);
    app.copy_platform_link();
    apply_events_until(&mut app, |app| sign_in_notice(app).is_some()).await;
    let not_copied = sign_in_notice(&app);
    app.apply_app_events(AppEvent::PlatformLinkCopied {
        is_copied: true,
        request_id: 1,
    })
    .await;

    // Assert
    assert_eq!(notice_while_copying, None);
    assert_eq!(copied.as_deref(), Some("Link copied."));
    assert_eq!(
        not_copied.as_deref(),
        Some("Could not copy the link; select it instead.")
    );
    assert_eq!(sign_in_notice(&app), not_copied);
}

/// Verifies an account answer applied while no account is signed in does
/// not sign one in.
#[tokio::test]
async fn an_account_answer_while_signed_out_signs_nobody_in() {
    // Arrange
    let (mut app, _base_dir) = platform_app(MockPlatformClient::new()).await;
    let signed_out = app.platform.view().state.clone();

    // Act
    app.apply_platform_update(PlatformUpdate::Refreshed {
        request_id: 0,
        result: Ok(account(false)),
    })
    .await;

    // Assert
    assert!(matches!(signed_out, PlatformState::SignedOut { .. }));
    assert_eq!(app.platform.view().state, signed_out);
}

#[tokio::test]
async fn sync_access_slot_tracks_sign_in_and_sync_state() {
    // Arrange
    let (mut app, _base_dir) = platform_app_with(
        MockPlatformClient::new(),
        MockBrowserClient::new(),
        MockTerminalClipboard::new(),
    )
    .await;
    let slot = app.services.sync_access_slot();
    let initial = slot.lock().expect("slot lock").is_some();

    // Act
    sign_in_directly(&mut app, Some("octocat"), PlatformAccess::Checking);
    let before_sync = slot.lock().expect("slot lock").is_some();
    app.apply_platform_update(PlatformUpdate::Refreshed {
        request_id: 0,
        result: Ok(account(true)),
    })
    .await;
    let ticket = slot
        .lock()
        .expect("slot lock")
        .as_ref()
        .expect("sync access")
        .ticket;
    app.platform.disable_sync(ticket);
    let after_disable = slot.lock().expect("slot lock").is_some();
    app.apply_platform_update(PlatformUpdate::Refreshed {
        request_id: 0,
        result: Ok(account(true)),
    })
    .await;
    let after_reenable = slot.lock().expect("slot lock").is_some();
    app.apply_platform_update(PlatformUpdate::Refreshed {
        request_id: 0,
        result: Err(PlatformError::InvalidToken),
    })
    .await;
    let after_sign_out = slot.lock().expect("slot lock").is_some();

    // Assert
    assert!(!initial);
    assert!(!before_sync);
    assert!(!after_disable);
    assert!(after_reenable);
    assert!(!after_sign_out);
}
