//! `agentty auth login` flow tests against a scripted platform, a scripted
//! browser, and an in-memory database.

use ag_remote::StaticKeypair;
use mockall::predicate::eq;

use super::{EXIT_DENIED, EXIT_EXPIRED, EXIT_UNCONFIRMED, LoginRequest, login, logout};
use crate::app::AppError;
use crate::app::platform_sign_in::test_support::{PLATFORM_URL, TOKEN, authorization, signed_in};
use crate::app::platform_sign_in::{load_sign_in, save_sign_in};
use crate::domain::setting::SettingName;
use crate::infra::browser::MockBrowserClient;
use crate::infra::db::{AppRepositories, Database};
use crate::infra::platform::{AccessToken, MockPlatformClient, PlatformAccount, PlatformError};

/// Token a sign-in saved before the command ran holds.
const OLD_TOKEN: &str = "agp_old-token";
/// Page the scripted platform offers to approve the code on.
const SIGN_IN_PAGE: &str = "https://platform.example/device?user_code=BCDF-GHJK";

/// A command run: its database and what it printed.
struct Run {
    code: Result<u8, AppError>,
    err: String,
    out: String,
    repositories: AppRepositories,
}

impl Run {
    /// Returns the exit code of a command that ended with one.
    fn exit(&self) -> u8 {
        *self.code.as_ref().expect("exit code")
    }
}

/// Returns the request the tests send.
fn request(force: bool, open_browser: bool) -> LoginRequest<'static> {
    LoginRequest {
        client_name: "Agentty on box",
        force,
        open_browser,
        platform_url: PLATFORM_URL,
    }
}

/// Returns an account that is admitted.
fn account() -> PlatformAccount {
    PlatformAccount {
        login: "octocat".to_string(),
        remote_control: None,
        sync: false,
    }
}

/// Returns a client that issues the code and approves it at the first poll.
fn approving_client() -> MockPlatformClient {
    let mut client = MockPlatformClient::new();
    client
        .expect_start_device_authorization()
        .with(eq("Agentty on box"))
        .times(1)
        .returning(|_| Ok(authorization(1, 600)));
    client
        .expect_poll_device_token()
        .times(1)
        .returning(|_| Ok(signed_in()));

    client
}

/// Returns a client that issues the code and answers the first poll with
/// `error`.
fn failing_poll_client(error: PlatformError) -> MockPlatformClient {
    let mut client = MockPlatformClient::new();
    client
        .expect_start_device_authorization()
        .returning(|_| Ok(authorization(1, 2)));
    client
        .expect_poll_device_token()
        .returning(move |_| Err(error.clone()));

    client
}

/// Expects exactly one revocation of the token `expected`.
fn expect_revoked(client: &mut MockPlatformClient, expected: &'static str) {
    client
        .expect_revoke_token()
        .withf(move |token| token.expose() == expected)
        .times(1)
        .returning(|_| Ok(()));
}

/// Opens an empty database.
async fn empty_repositories() -> AppRepositories {
    AppRepositories::from(Database::open_in_memory().await.expect("database"))
}

/// Opens a database that holds a sign-in of `OLD_TOKEN` for this platform.
async fn signed_in_repositories() -> AppRepositories {
    let repositories = empty_repositories().await;
    save_sign_in(
        repositories.settings(),
        PLATFORM_URL,
        &AccessToken::new(OLD_TOKEN.to_string()),
        true,
    )
    .await
    .expect("sign-in should save");

    repositories
}

/// Runs the command over `repositories`.
async fn run(
    request: LoginRequest<'_>,
    client: MockPlatformClient,
    browser: MockBrowserClient,
    repositories: AppRepositories,
) -> Run {
    let (mut out, mut err) = (Vec::new(), Vec::new());
    let code = login(
        request,
        &client,
        &browser,
        repositories.settings(),
        &mut out,
        &mut err,
    )
    .await;

    Run {
        code,
        err: String::from_utf8(err).expect("stderr text"),
        out: String::from_utf8(out).expect("stdout text"),
        repositories,
    }
}

/// Returns the token the database saved.
async fn saved_token(run: &Run) -> Option<String> {
    load_sign_in(run.repositories.settings(), PLATFORM_URL)
        .await
        .map(|saved| saved.access_token)
}

#[tokio::test]
async fn login_prints_the_page_and_code_waits_and_saves_the_sign_in_for_the_terminal_ui() {
    // Arrange
    let mut client = approving_client();
    client
        .expect_account()
        .times(1)
        .returning(|_| Ok(account()));

    // Act
    let run = run(
        request(false, false),
        client,
        MockBrowserClient::new(),
        empty_repositories().await,
    )
    .await;

    // Assert: the token reaches the database only, with keep on off.
    assert_eq!(run.exit(), 0);
    assert!(run.out.contains(SIGN_IN_PAGE), "{}", run.out);
    assert!(run.out.contains("BCDF-GHJK"), "{}", run.out);
    assert!(run.out.contains("expires in 10 minutes"), "{}", run.out);
    assert!(
        run.out
            .ends_with("Signed in to https://platform.example as octocat.\n"),
        "{}",
        run.out
    );
    assert!(!run.out.contains(TOKEN) && !run.err.contains(TOKEN));
    assert_eq!(saved_token(&run).await.as_deref(), Some(TOKEN));
    assert!(
        !load_sign_in(run.repositories.settings(), PLATFORM_URL)
            .await
            .expect("saved sign-in")
            .keep_on
    );
}

#[tokio::test]
async fn login_opens_the_browser_on_the_page_only_when_asked() {
    // Arrange
    let mut browser = MockBrowserClient::new();
    browser
        .expect_open()
        .with(eq(SIGN_IN_PAGE))
        .times(1)
        .return_const(());
    let mut client = approving_client();
    client.expect_account().returning(|_| Ok(account()));

    // Act
    let run = run(
        request(false, true),
        client,
        browser,
        empty_repositories().await,
    )
    .await;

    // Assert
    assert_eq!(run.exit(), 0);
}

#[tokio::test]
async fn login_says_when_the_account_is_on_the_waitlist_and_keeps_the_sign_in() {
    // Arrange
    let mut client = approving_client();
    client
        .expect_account()
        .returning(|_| Err(PlatformError::Waitlisted));

    // Act
    let run = run(
        request(false, false),
        client,
        MockBrowserClient::new(),
        empty_repositories().await,
    )
    .await;

    // Assert
    assert_eq!(run.exit(), 0);
    assert!(
        run.out.ends_with(
            "Signed in to https://platform.example as octocat, but the account is on the \
             platform's waitlist and has no access yet.\n"
        ),
        "{}",
        run.out
    );
    assert_eq!(saved_token(&run).await.as_deref(), Some(TOKEN));
}

#[tokio::test]
async fn login_stays_signed_in_when_the_account_cannot_be_checked() {
    // Arrange
    let mut client = approving_client();
    client
        .expect_account()
        .returning(|_| Err(PlatformError::Unreachable));

    // Act
    let run = run(
        request(false, false),
        client,
        MockBrowserClient::new(),
        empty_repositories().await,
    )
    .await;

    // Assert
    assert_eq!(run.exit(), 0);
    assert!(
        run.out.ends_with(
            "Signed in to https://platform.example as octocat. Could not check the account: Could \
             not reach the platform.\n"
        ),
        "{}",
        run.out
    );
    assert_eq!(saved_token(&run).await.as_deref(), Some(TOKEN));
}

#[tokio::test]
async fn login_with_an_accepted_sign_in_says_so_and_asks_the_platform_for_no_code() {
    // Arrange
    let cases: [(Result<PlatformAccount, PlatformError>, &str); 2] = [
        (
            Ok(account()),
            "Already signed in to https://platform.example as octocat.\n",
        ),
        (
            Err(PlatformError::Waitlisted),
            "Already signed in to https://platform.example, but the account is on the platform's \
             waitlist and has no access yet.\n",
        ),
    ];

    for (answer, expected) in cases {
        let mut client = MockPlatformClient::new();
        client
            .expect_account()
            .withf(|token| token.expose() == OLD_TOKEN)
            .times(1)
            .return_once(move |_| answer);

        // Act
        let run = run(
            request(false, false),
            client,
            MockBrowserClient::new(),
            signed_in_repositories().await,
        )
        .await;

        // Assert: nothing is requested, revoked, or replaced.
        assert_eq!(run.exit(), 0);
        assert_eq!(
            run.out,
            format!("{expected}Use --force to sign in again.\n")
        );
        assert_eq!(saved_token(&run).await.as_deref(), Some(OLD_TOKEN));
    }
}

#[tokio::test]
async fn a_saved_sign_in_the_platform_cannot_confirm_is_an_error_not_a_success() {
    // Arrange
    let mut client = MockPlatformClient::new();
    client
        .expect_account()
        .times(1)
        .returning(|_| Err(PlatformError::Unreachable));

    // Act
    let run = run(
        request(false, false),
        client,
        MockBrowserClient::new(),
        signed_in_repositories().await,
    )
    .await;

    // Assert
    let error = run.code.as_ref().expect_err("an unconfirmed sign-in");
    assert!(
        error
            .to_string()
            .ends_with("Could not reach the platform. Try again, or use --force to sign in again."),
        "{error}"
    );
    assert_eq!(run.out, "");
    assert_eq!(saved_token(&run).await.as_deref(), Some(OLD_TOKEN));
}

#[tokio::test]
async fn login_replaces_a_sign_in_the_platform_no_longer_accepts() {
    // Arrange
    let mut client = approving_client();
    client
        .expect_account()
        .withf(|token| token.expose() == OLD_TOKEN)
        .times(1)
        .returning(|_| Err(PlatformError::InvalidToken));
    client
        .expect_account()
        .withf(|token| token.expose() == TOKEN)
        .times(1)
        .returning(|_| Ok(account()));
    expect_revoked(&mut client, OLD_TOKEN);

    // Act
    let run = run(
        request(false, false),
        client,
        MockBrowserClient::new(),
        signed_in_repositories().await,
    )
    .await;

    // Assert
    assert_eq!(run.exit(), 0);
    assert!(
        run.out
            .starts_with("The sign-in saved for https://platform.example is no longer accepted"),
        "{}",
        run.out
    );
    assert_eq!(saved_token(&run).await.as_deref(), Some(TOKEN));
}

#[tokio::test]
async fn a_forced_login_signs_in_again_and_revokes_the_sign_in_it_replaces() {
    // Arrange: the saved sign-in is not even checked.
    let mut client = approving_client();
    client
        .expect_account()
        .withf(|token| token.expose() == TOKEN)
        .times(1)
        .returning(|_| Ok(account()));
    expect_revoked(&mut client, OLD_TOKEN);

    // Act
    let run = run(
        request(true, false),
        client,
        MockBrowserClient::new(),
        signed_in_repositories().await,
    )
    .await;

    // Assert: keep on of the replaced sign-in does not carry over.
    assert_eq!(run.exit(), 0);
    assert_eq!(saved_token(&run).await.as_deref(), Some(TOKEN));
    assert!(
        !load_sign_in(run.repositories.settings(), PLATFORM_URL)
            .await
            .expect("saved sign-in")
            .keep_on
    );
}

#[tokio::test]
async fn a_denied_login_exits_3_and_saves_nothing() {
    // Arrange
    let client = failing_poll_client(PlatformError::AccessDenied);

    // Act
    let run = run(
        request(false, false),
        client,
        MockBrowserClient::new(),
        empty_repositories().await,
    )
    .await;

    // Assert
    assert_eq!(run.exit(), EXIT_DENIED);
    assert_eq!(run.err, "The sign-in was denied in the browser.\n");
    assert_eq!(saved_token(&run).await, None);
}

#[tokio::test]
async fn an_unapproved_code_expires_with_exit_4_after_its_lifetime() {
    // Arrange
    let client = failing_poll_client(PlatformError::AuthorizationPending);
    let started = std::time::Instant::now();

    // Act
    let run = run(
        request(false, false),
        client,
        MockBrowserClient::new(),
        empty_repositories().await,
    )
    .await;

    // Assert: the code's own lifetime, 2 s, ends the wait.
    assert_eq!(run.exit(), EXIT_EXPIRED);
    assert!(started.elapsed() >= std::time::Duration::from_secs(2));
    assert_eq!(
        run.err,
        "The sign-in code expired before it was approved. Run `agentty auth login` again.\n"
    );
    assert_eq!(saved_token(&run).await, None);
}

#[tokio::test]
async fn a_login_the_platform_cannot_serve_is_an_error() {
    // Arrange
    let mut refusing = MockPlatformClient::new();
    refusing
        .expect_start_device_authorization()
        .returning(|_| Err(PlatformError::Unreachable));
    let failing = failing_poll_client(PlatformError::InvalidResponse);

    for client in [refusing, failing] {
        // Act
        let run = run(
            request(false, false),
            client,
            MockBrowserClient::new(),
            empty_repositories().await,
        )
        .await;

        // Assert
        let error = run.code.as_ref().expect_err("a failed sign-in");
        assert!(error.to_string().starts_with("Sign-in failed: "), "{error}");
        assert_eq!(saved_token(&run).await, None);
    }
}

#[tokio::test]
async fn a_sign_in_that_cannot_be_saved_fails_and_revokes_its_token() {
    // Arrange
    let mut client = approving_client();
    expect_revoked(&mut client, TOKEN);
    let database = Database::open_in_memory().await.expect("database");
    database.pool().close().await;
    let repositories = AppRepositories::from(database);
    let (mut out, mut err) = (Vec::new(), Vec::new());

    // Act
    let code = login(
        request(false, false),
        &client,
        &MockBrowserClient::new(),
        repositories.settings(),
        &mut out,
        &mut err,
    )
    .await;

    // Assert
    let error = code.expect_err("a sign-in nothing remembers");
    assert_eq!(
        error.to_string(),
        "Could not save the sign-in, so this computer is not signed in."
    );
    assert!(!String::from_utf8(out).expect("stdout text").contains(TOKEN));
}

/// Saves an instance key as the terminal UI would and returns the
/// identifier the platform knows it by.
async fn save_instance_key(repositories: &AppRepositories) -> String {
    let instance_key = StaticKeypair::generate().expect("instance key");
    let stored = format!(
        "{}:{}",
        hex::encode(instance_key.private_bytes()),
        instance_key.public().to_hex()
    );
    repositories
        .settings()
        .upsert_setting(SettingName::RemoteInstanceKey, &stored)
        .await
        .expect("instance key should save");

    instance_key.public().fingerprint()
}

/// Opens a database that holds a sign-in of `OLD_TOKEN` for this platform
/// and refuses to change a setting afterwards, so the sign-in cannot be
/// removed.
async fn unremovable_sign_in_repositories() -> AppRepositories {
    let database = Database::open_in_memory().await.expect("database");
    let repositories = AppRepositories::from(database.clone());
    save_sign_in(
        repositories.settings(),
        PLATFORM_URL,
        &AccessToken::new(OLD_TOKEN.to_string()),
        true,
    )
    .await
    .expect("sign-in should save");
    sqlx::query(
        "CREATE TRIGGER keep_settings BEFORE UPDATE ON setting BEGIN SELECT RAISE(ABORT, 'kept'); \
         END",
    )
    .execute(database.pool())
    .await
    .expect("trigger should be created");

    repositories
}

/// Runs `logout` over `repositories`.
async fn run_logout(client: MockPlatformClient, repositories: AppRepositories) -> Run {
    let (mut out, mut err) = (Vec::new(), Vec::new());
    let code = logout(PLATFORM_URL, &client, &repositories, &mut out, &mut err).await;

    Run {
        code,
        err: String::from_utf8(err).expect("stderr text"),
        out: String::from_utf8(out).expect("stdout text"),
        repositories,
    }
}

#[tokio::test]
async fn logout_without_a_saved_sign_in_says_so_and_asks_the_platform_for_nothing() {
    // Arrange: the scripted platform fails the test on any request.
    let client = MockPlatformClient::new();

    // Act
    let run = run_logout(client, empty_repositories().await).await;

    // Assert
    assert_eq!(run.exit(), 0);
    assert_eq!(run.out, "Not signed in to https://platform.example.\n");
    assert_eq!(run.err, "");
}

#[tokio::test]
async fn logout_leaves_a_sign_in_saved_for_another_platform_alone() {
    // Arrange
    let repositories = empty_repositories().await;
    save_sign_in(
        repositories.settings(),
        "https://other.example",
        &AccessToken::new(OLD_TOKEN.to_string()),
        true,
    )
    .await
    .expect("sign-in should save");

    // Act
    let run = run_logout(MockPlatformClient::new(), repositories).await;

    // Assert
    assert_eq!(run.exit(), 0);
    assert_eq!(run.out, "Not signed in to https://platform.example.\n");
    let other = load_sign_in(run.repositories.settings(), "https://other.example").await;
    assert_eq!(
        other.map(|saved| saved.access_token).as_deref(),
        Some(OLD_TOKEN)
    );
}

#[tokio::test]
async fn logout_revokes_the_token_and_removes_the_sign_in_with_its_keep_on() {
    // Arrange: no instance key was ever saved, so nothing is registered.
    let mut client = MockPlatformClient::new();
    expect_revoked(&mut client, OLD_TOKEN);

    // Act
    let run = run_logout(client, signed_in_repositories().await).await;

    // Assert
    assert_eq!(run.exit(), 0);
    assert_eq!(run.out, "Signed out.\n");
    assert_eq!(run.err, "");
    assert_eq!(saved_token(&run).await, None);
}

#[tokio::test]
async fn logout_removes_the_registration_before_revoking_the_token() {
    // Arrange
    let repositories = signed_in_repositories().await;
    let instance_id = save_instance_key(&repositories).await;
    let mut order = mockall::Sequence::new();
    let mut client = MockPlatformClient::new();
    client
        .expect_remove_instance()
        .withf(move |token, id| token.expose() == OLD_TOKEN && id == instance_id)
        .times(1)
        .in_sequence(&mut order)
        .returning(|_, _| Ok(()));
    client
        .expect_revoke_token()
        .withf(|token| token.expose() == OLD_TOKEN)
        .times(1)
        .in_sequence(&mut order)
        .returning(|_| Ok(()));

    // Act
    let run = run_logout(client, repositories).await;

    // Assert
    assert_eq!(run.exit(), 0);
    assert_eq!(run.out, "Signed out.\n");
    assert_eq!(saved_token(&run).await, None);
}

#[tokio::test]
async fn logout_with_an_unreadable_instance_key_only_revokes_the_token() {
    // Arrange: no registration can be named, so none is removed.
    let repositories = signed_in_repositories().await;
    repositories
        .settings()
        .upsert_setting(SettingName::RemoteInstanceKey, "not a key")
        .await
        .expect("setting should save");
    let mut client = MockPlatformClient::new();
    expect_revoked(&mut client, OLD_TOKEN);

    // Act
    let run = run_logout(client, repositories).await;

    // Assert
    assert_eq!(run.exit(), 0);
    assert_eq!(run.out, "Signed out.\n");
}

#[tokio::test]
async fn logout_treats_a_token_the_platform_no_longer_accepts_as_revoked() {
    // Arrange
    let mut client = MockPlatformClient::new();
    client
        .expect_revoke_token()
        .times(1)
        .returning(|_| Err(PlatformError::InvalidToken));

    // Act
    let run = run_logout(client, signed_in_repositories().await).await;

    // Assert
    assert_eq!(run.exit(), 0);
    assert_eq!(run.out, "Signed out.\n");
    assert_eq!(saved_token(&run).await, None);
}

#[tokio::test]
async fn logout_signs_out_here_and_exits_3_when_the_platform_cannot_be_reached() {
    // Arrange
    let repositories = signed_in_repositories().await;
    save_instance_key(&repositories).await;
    let mut client = MockPlatformClient::new();
    client
        .expect_remove_instance()
        .returning(|_, _| Err(PlatformError::Unreachable));
    client
        .expect_revoke_token()
        .times(1)
        .returning(|_| Err(PlatformError::Unreachable));

    // Act
    let run = run_logout(client, repositories).await;

    // Assert: the credentials are gone, and the output says the token may
    // live on without printing it.
    assert_eq!(run.exit(), EXIT_UNCONFIRMED);
    assert_eq!(saved_token(&run).await, None);
    assert!(
        run.err.starts_with(
            "Signed out on this computer, but the platform did not confirm it: Could not reach \
             the platform.\nThe token may stay valid on the platform until you revoke it from \
             your account page there.\n"
        ),
        "{}",
        run.err
    );
    assert_eq!(run.out, "");
    assert!(
        run.err.ends_with(
            "The platform did not confirm removing this computer's registration: Could not reach \
             the platform.\nIt stays on your account until you remove it from your account page \
             there.\n"
        ),
        "{}",
        run.err
    );
    assert!(!run.out.contains(OLD_TOKEN) && !run.err.contains(OLD_TOKEN));
}

#[tokio::test]
async fn logout_signs_out_here_and_exits_3_when_the_platform_refuses_the_revocation() {
    // Arrange
    let mut client = MockPlatformClient::new();
    client.expect_revoke_token().times(1).returning(|_| {
        Err(PlatformError::Rejected {
            message: None,
            status: 500,
        })
    });

    // Act
    let run = run_logout(client, signed_in_repositories().await).await;

    // Assert
    assert_eq!(run.exit(), EXIT_UNCONFIRMED);
    assert_eq!(saved_token(&run).await, None);
    assert!(run.err.contains("(500)"), "{}", run.err);
    assert!(run.err.contains("may stay valid"), "{}", run.err);
    assert_eq!(run.out, "");
}

#[tokio::test]
async fn logout_exits_3_for_a_registration_that_stays_but_not_for_one_a_waitlisted_account_never_had()
 {
    // Arrange
    let refused = |error: PlatformError| {
        let mut client = MockPlatformClient::new();
        client
            .expect_remove_instance()
            .returning(move |_, _| Err(error.clone()));
        client.expect_revoke_token().returning(|_| Ok(()));

        client
    };

    for (error, stays) in [
        (PlatformError::Unreachable, true),
        (PlatformError::Waitlisted, false),
        (PlatformError::InvalidToken, false),
    ] {
        let repositories = signed_in_repositories().await;
        save_instance_key(&repositories).await;

        // Act
        let run = run_logout(refused(error), repositories).await;

        // Assert: the token is revoked and the sign-in gone either way.
        assert_eq!(run.exit(), if stays { EXIT_UNCONFIRMED } else { 0 });
        assert_eq!(run.out, "Signed out.\n");
        assert_eq!(run.err.contains("registration"), stays, "{}", run.err);
        assert_eq!(saved_token(&run).await, None);
    }
}

#[tokio::test]
async fn logout_that_cannot_remove_the_sign_in_reports_the_token_even_when_nothing_is_confirmed() {
    // Arrange
    let repositories = unremovable_sign_in_repositories().await;
    save_instance_key(&repositories).await;
    let mut client = MockPlatformClient::new();
    client
        .expect_remove_instance()
        .returning(|_, _| Err(PlatformError::Unreachable));
    client
        .expect_revoke_token()
        .times(1)
        .returning(|_| Err(PlatformError::Unreachable));

    // Act
    let run = run_logout(client, repositories).await;

    // Assert
    let error = run.code.as_ref().expect_err("a sign-in that stays");
    assert!(
        error
            .to_string()
            .contains("The platform did not revoke the token."),
        "{error}"
    );
}

#[tokio::test]
async fn logout_that_cannot_remove_the_sign_in_fails_but_still_revokes_the_token() {
    // Arrange
    let repositories = unremovable_sign_in_repositories().await;
    let mut client = MockPlatformClient::new();
    expect_revoked(&mut client, OLD_TOKEN);

    // Act
    let run = run_logout(client, repositories).await;

    // Assert
    let error = run.code.as_ref().expect_err("a sign-in that stays");
    assert_eq!(
        error.to_string(),
        "Could not remove the saved sign-in for https://platform.example, so this computer is \
         still signed in. The platform revoked the token, so it no longer works."
    );
    assert_eq!(run.out, "");
}

#[tokio::test]
async fn logout_that_cannot_remove_the_sign_in_says_when_the_token_may_stay_valid() {
    // Arrange
    let repositories = unremovable_sign_in_repositories().await;
    let mut client = MockPlatformClient::new();
    client
        .expect_revoke_token()
        .returning(|_| Err(PlatformError::Unreachable));

    // Act
    let run = run_logout(client, repositories).await;

    // Assert
    let error = run.code.as_ref().expect_err("a sign-in that stays");
    assert!(
        error.to_string().ends_with(
            "The platform did not revoke the token. The token may stay valid on the platform \
             until you revoke it from your account page there."
        ),
        "{error}"
    );
}
