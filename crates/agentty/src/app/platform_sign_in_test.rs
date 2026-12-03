//! Device sign-in flow, failure wording, and saved sign-in tests against a
//! scripted platform client.

use std::time::Duration;

use super::{
    SignOutAnswer, forget_sign_in, load_sign_in, save_sign_in, sign_in_failure_text, sign_in_link,
    sign_in_with_device_code, sign_out_on_platform, sign_out_text, wait_for_sign_in,
};
use crate::app::platform_sign_in::test_support::{
    PLATFORM_URL, TOKEN, authorization, polling_client, signed_in, token,
};
use crate::domain::setting::SettingName;
use crate::infra::db::{AppRepositories, Database};
use crate::infra::platform::{MockPlatformClient, PlatformError};

#[tokio::test(start_paused = true)]
async fn polling_waits_the_interval_and_adds_five_seconds_after_slow_down() {
    // Arrange
    let client = polling_client(vec![
        Err(PlatformError::AuthorizationPending),
        Err(PlatformError::SlowDown),
        Err(PlatformError::Unreachable),
        Ok(signed_in()),
    ]);
    let started = tokio::time::Instant::now();

    // Act
    let result = wait_for_sign_in(&client, &authorization(5, 600)).await;

    // Assert: 5 s, 5 s, then 10 s twice after `slow_down`.
    assert_eq!(result, Ok(signed_in()));
    assert_eq!(started.elapsed(), Duration::from_secs(30));
}

#[tokio::test(start_paused = true)]
async fn polling_honours_retry_after_and_the_code_lifetime() {
    // Arrange
    let answers = || {
        vec![
            Err(PlatformError::RateLimited {
                retry_after: Some(Duration::from_secs(600)),
            }),
            Err(PlatformError::RateLimited { retry_after: None }),
            Ok(signed_in()),
        ]
    };
    let started = tokio::time::Instant::now();

    // Act
    let result = wait_for_sign_in(&polling_client(answers()), &authorization(5, 3600)).await;
    let elapsed = started.elapsed();
    let expired = wait_for_sign_in(&polling_client(answers()), &authorization(5, 600)).await;

    // Assert: 5 s, the asked 600 s, then the grown 15 s interval; a wait
    // past the code's lifetime ends the sign-in.
    assert_eq!(result, Ok(signed_in()));
    assert_eq!(elapsed, Duration::from_secs(620));
    assert_eq!(expired, Err(PlatformError::ExpiredToken));
}

#[tokio::test(start_paused = true)]
async fn polling_ends_on_denial_expiry_or_an_unexpected_error() {
    // Arrange: the last code expires before its third poll.
    let cases = [
        (
            vec![Err(PlatformError::AccessDenied)],
            600,
            PlatformError::AccessDenied,
        ),
        (
            vec![Err(PlatformError::ExpiredToken)],
            600,
            PlatformError::ExpiredToken,
        ),
        (
            vec![Err(PlatformError::InvalidResponse)],
            600,
            PlatformError::InvalidResponse,
        ),
        (
            vec![
                Err(PlatformError::AuthorizationPending),
                Err(PlatformError::AuthorizationPending),
            ],
            12,
            PlatformError::ExpiredToken,
        ),
    ];

    for (answers, expires_in, expected) in cases {
        let client = polling_client(answers);

        // Act
        let result = wait_for_sign_in(&client, &authorization(5, expires_in)).await;

        // Assert
        assert_eq!(result, Err(expected));
    }
}

#[tokio::test(start_paused = true)]
async fn device_sign_in_shows_the_code_before_it_waits_for_approval() {
    // Arrange
    let mut client = polling_client(vec![
        Err(PlatformError::AuthorizationPending),
        Ok(signed_in()),
    ]);
    client
        .expect_start_device_authorization()
        .withf(|client_name| client_name == "Agentty on box")
        .times(1)
        .returning(|_| Ok(authorization(5, 600)));
    let started = tokio::time::Instant::now();
    let mut shown = None;

    // Act
    let result = sign_in_with_device_code(&client, "Agentty on box", |authorization| {
        shown = Some((authorization.user_code.clone(), started.elapsed()));
    })
    .await;

    // Assert
    assert_eq!(result, Ok(signed_in()));
    assert_eq!(shown, Some(("BCDF-GHJK".to_string(), Duration::ZERO)));
    assert_eq!(started.elapsed(), Duration::from_secs(10));
}

#[tokio::test]
async fn device_sign_in_that_cannot_start_shows_nothing_and_polls_nothing() {
    // Arrange
    let mut client = MockPlatformClient::new();
    client
        .expect_start_device_authorization()
        .returning(|_| Err(PlatformError::Unreachable));
    let mut is_shown = false;

    // Act
    let result = sign_in_with_device_code(&client, "Agentty on box", |_| is_shown = true).await;

    // Assert
    assert_eq!(result, Err(PlatformError::Unreachable));
    assert!(!is_shown);
}

#[test]
fn sign_in_link_prefers_the_page_that_carries_the_code() {
    // Arrange
    let with_code = authorization(5, 600);
    let mut without_code = authorization(5, 600);
    without_code.verification_uri_complete = None;

    // Act
    let complete = sign_in_link(&with_code);
    let plain = sign_in_link(&without_code);

    // Assert
    assert_eq!(
        complete,
        "https://platform.example/device?user_code=BCDF-GHJK"
    );
    assert_eq!(plain, "https://platform.example/device");
}

#[test]
fn failed_sign_ins_read_in_plain_words() {
    // Arrange
    let cases = [
        (
            PlatformError::AccessDenied,
            "The sign-in was denied in the browser.",
        ),
        (
            PlatformError::ExpiredToken,
            "The sign-in code expired before it was approved.",
        ),
        (
            PlatformError::Unreachable,
            "Sign-in failed: Could not reach the platform.",
        ),
    ];

    for (error, expected) in cases {
        // Act
        let text = sign_in_failure_text(&error);

        // Assert
        assert_eq!(text, expected);
    }
}

#[tokio::test]
async fn a_saved_sign_in_is_read_back_only_for_the_platform_that_issued_it() {
    // Arrange
    let repositories = AppRepositories::from(Database::open_in_memory().await.expect("database"));
    let settings = repositories.settings();
    save_sign_in(settings, PLATFORM_URL, &token(), true)
        .await
        .expect("sign-in should save");

    // Act
    let this_platform = load_sign_in(settings, PLATFORM_URL).await;
    let other_platform = load_sign_in(settings, "https://other.example").await;

    // Assert
    let saved = this_platform.expect("the issuing platform's sign-in");
    assert_eq!(saved.access_token, TOKEN);
    assert!(saved.keep_on);
    assert!(other_platform.is_none());
}

#[tokio::test]
async fn a_cleared_empty_or_unreadable_sign_in_reads_as_none() {
    // Arrange
    let repositories = AppRepositories::from(Database::open_in_memory().await.expect("db"));
    let settings = repositories.settings();
    let unreadable = [
        "",
        "not json",
        r#"{"access_token":"","platform_url":"https://platform.example"}"#,
    ];

    for value in unreadable {
        settings
            .upsert_setting(SettingName::PlatformSignIn, value)
            .await
            .expect("setting should save");

        // Act
        let loaded = load_sign_in(settings, PLATFORM_URL).await;

        // Assert
        assert!(loaded.is_none(), "{value}");
    }

    save_sign_in(settings, PLATFORM_URL, &token(), false)
        .await
        .expect("sign-in should save");
    forget_sign_in(settings, repositories.platform_tasks(), PLATFORM_URL)
        .await
        .expect("sign-in should clear");
    assert!(load_sign_in(settings, PLATFORM_URL).await.is_none());
}

#[tokio::test]
async fn forgetting_a_sign_in_that_cannot_be_written_reports_it() {
    // Arrange
    let database = Database::open_in_memory().await.expect("database");
    database.pool().close().await;
    let repositories = AppRepositories::from(database);

    // Act
    let forgotten = forget_sign_in(
        repositories.settings(),
        repositories.platform_tasks(),
        PLATFORM_URL,
    )
    .await;

    // Assert
    assert!(forgotten.is_err());
}

#[tokio::test]
async fn signing_out_removes_the_registration_then_revokes_the_token() {
    // Arrange
    let mut client = MockPlatformClient::new();
    let mut order = mockall::Sequence::new();
    client
        .expect_remove_instance()
        .withf(|token, instance_id| token.expose() == TOKEN && instance_id == "fingerprint")
        .times(1)
        .in_sequence(&mut order)
        .returning(|_, _| Ok(()));
    client
        .expect_revoke_token()
        .withf(|token| token.expose() == TOKEN)
        .times(1)
        .in_sequence(&mut order)
        .returning(|_| Ok(()));

    // Act
    let answer = sign_out_on_platform(&client, &token(), Some("fingerprint")).await;

    // Assert
    assert_eq!(
        answer,
        SignOutAnswer {
            removed: Ok(()),
            revoked: Ok(()),
        }
    );
    assert_eq!(answer.into_result(), Ok(()));
}

#[tokio::test]
async fn signing_out_without_a_registration_only_revokes_and_revokes_despite_a_failed_removal() {
    // Arrange
    let mut unregistered = MockPlatformClient::new();
    unregistered
        .expect_revoke_token()
        .times(1)
        .returning(|_| Err(PlatformError::InvalidToken));
    let mut refused = MockPlatformClient::new();
    refused
        .expect_remove_instance()
        .times(1)
        .returning(|_, _| Err(PlatformError::Unreachable));
    refused.expect_revoke_token().times(1).returning(|_| Ok(()));

    // Act
    let without = sign_out_on_platform(&unregistered, &token(), None).await;
    let failed = sign_out_on_platform(&refused, &token(), Some("fingerprint")).await;

    // Assert
    assert_eq!(without.removed, Ok(()));
    assert_eq!(without.into_result(), Err(PlatformError::InvalidToken));
    assert_eq!(failed.revoked, Ok(()));
    assert_eq!(failed.into_result(), Err(PlatformError::Unreachable));
}

#[test]
fn a_sign_out_reads_as_confirmed_unless_the_platform_did_not_answer() {
    // Arrange
    let cases = [
        (Ok(()), "Signed out."),
        (Err(PlatformError::InvalidToken), "Signed out."),
        (
            Err(PlatformError::Unreachable),
            "Signed out on this computer, but the platform did not confirm it: Could not reach \
             the platform.",
        ),
    ];

    for (result, expected) in cases {
        // Act
        let text = sign_out_text(&result);

        // Assert
        assert_eq!(text, expected);
    }
}
