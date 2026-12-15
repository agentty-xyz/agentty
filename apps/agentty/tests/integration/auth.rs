//! `agentty auth login` and `agentty auth logout`: the device sign-in and
//! sign-out without the terminal UI against a fake platform, their printed
//! steps, exit codes, the sign-in login saves for the terminal UI and logout
//! removes, and the browser login opens on request.

use std::os::unix::fs::PermissionsExt as _;
use std::path::PathBuf;
use std::process::Output;

use ag_remote::StaticKeypair;
use ag_session::SettingName;
use agentty::infra::db::{AppRepositories, DB_DIR, DB_FILE, Database, acquire_instance_lock};
use assert_cmd::cargo::cargo_bin;
use serde_json::{Value, json};
use tempfile::TempDir;
use wiremock::matchers::{header, method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

type TestResult<T = ()> = Result<T, Box<dyn std::error::Error + Send + Sync>>;

/// Token the fake platform issues.
const TOKEN: &str = "agp_cli-token";
/// Token a sign-in saved earlier holds.
const OLD_TOKEN: &str = "agp_old-cli-token";
/// Code the fake platform asks the user to confirm.
const USER_CODE: &str = "BCDF-GHJK";

/// An isolated Agentty root and home with a stub browser opener on `PATH`.
struct Fixture {
    agentty_root: PathBuf,
    home: PathBuf,
    opened: PathBuf,
    root: TempDir,
}

impl Fixture {
    /// Creates the directories and a stub `open` and `xdg-open` that record
    /// the page they were asked to open.
    fn new() -> TestResult<Self> {
        let root = tempfile::tempdir()?;
        let base = root.path().canonicalize()?;
        let home = base.join("home");
        let agentty_root = home.join(".agentty");
        std::fs::create_dir_all(&agentty_root)?;
        let bin = base.join("bin");
        std::fs::create_dir_all(&bin)?;
        let opened = base.join("opened.txt");
        for opener in ["open", "xdg-open"] {
            let script = bin.join(opener);
            std::fs::write(
                &script,
                format!(
                    "#!/bin/sh\nprintf '%s\\n' \"$1\" >> '{}'\n",
                    opened.display()
                ),
            )?;
            std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755))?;
        }

        Ok(Self {
            agentty_root,
            home,
            opened,
            root,
        })
    }

    /// Runs `agentty auth login` against `server` with `arguments` after it.
    async fn login(&self, server: &MockServer, arguments: &[&str]) -> TestResult<Output> {
        self.run_auth("login", &server.uri(), arguments).await
    }

    /// Runs `agentty auth logout` against `server`.
    async fn logout(&self, server: &MockServer) -> TestResult<Output> {
        self.logout_at(&server.uri()).await
    }

    /// Runs `agentty auth logout` against the platform at `platform_url`.
    async fn logout_at(&self, platform_url: &str) -> TestResult<Output> {
        self.run_auth("logout", platform_url, &[]).await
    }

    /// Runs `agentty auth <action>` against the platform at `platform_url`
    /// with `arguments` after it.
    async fn run_auth(
        &self,
        action: &str,
        platform_url: &str,
        arguments: &[&str],
    ) -> TestResult<Output> {
        let bin = self.root.path().canonicalize()?.join("bin");
        let output = tokio::process::Command::new(cargo_bin("agentty"))
            .args(["auth", action, "--platform-url", platform_url])
            .args(arguments)
            .env("AGENTTY_ROOT", &self.agentty_root)
            .env("HOME", &self.home)
            .env("PATH", bin)
            .kill_on_drop(true)
            .output()
            .await?;

        Ok(output)
    }

    /// Returns the sign-in the terminal UI would read, once no process owns
    /// the database.
    async fn saved_sign_in(&self) -> TestResult<Option<Value>> {
        let database = Database::open(&self.agentty_root.join(DB_DIR).join(DB_FILE)).await?;
        let repositories = AppRepositories::from(database);
        let saved = repositories
            .settings()
            .get_setting(SettingName::PlatformSignIn)
            .await?;

        Ok(saved
            .filter(|saved| !saved.is_empty())
            .map(|saved| serde_json::from_str(&saved))
            .transpose()?)
    }

    /// Saves `token` as the sign-in for `server`, as the terminal UI does.
    async fn save_sign_in(&self, server: &MockServer, token: &str) -> TestResult {
        self.save_sign_in_at(&server.uri(), token).await
    }

    /// Saves `token` as the sign-in for the platform at `platform_url`.
    async fn save_sign_in_at(&self, platform_url: &str, token: &str) -> TestResult {
        let database = Database::open(&self.agentty_root.join(DB_DIR).join(DB_FILE)).await?;
        let saved = json!({
            "access_token": token,
            "keep_on": true,
            "platform_url": platform_url,
        });
        AppRepositories::from(database)
            .settings()
            .upsert_setting(SettingName::PlatformSignIn, &saved.to_string())
            .await?;

        Ok(())
    }

    /// Saves an instance key as the terminal UI does and returns the
    /// identifier the platform knows it by.
    async fn save_instance_key(&self) -> TestResult<String> {
        let database = Database::open(&self.agentty_root.join(DB_DIR).join(DB_FILE)).await?;
        let instance_key = StaticKeypair::generate()?;
        let stored = format!(
            "{}:{}",
            hex::encode(instance_key.private_bytes()),
            instance_key.public().to_hex()
        );
        AppRepositories::from(database)
            .settings()
            .upsert_setting(SettingName::RemoteInstanceKey, &stored)
            .await?;

        Ok(instance_key.public().fingerprint())
    }

    /// Returns the pages the stub opener was asked to open.
    fn opened_pages(&self) -> String {
        std::fs::read_to_string(&self.opened).unwrap_or_default()
    }
}

/// Starts a fake platform that issues a sign-in code, answers the first
/// token poll as pending, then answers `decision`, and answers the account
/// of `TOKEN` with `account`.
async fn fake_platform(decision: ResponseTemplate, account: ResponseTemplate) -> MockServer {
    fake_platform_expiring_in(4, decision, account).await
}

/// Starts the platform of [`fake_platform`] with a sign-in code that expires
/// after `expires_in` seconds.
async fn fake_platform_expiring_in(
    expires_in: u64,
    decision: ResponseTemplate,
    account: ResponseTemplate,
) -> MockServer {
    let server = MockServer::start().await;
    let uri = server.uri();
    Mock::given(method("POST"))
        .and(path("/api/v1/device/authorizations"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "device_code": "cli-device-code",
            "user_code": USER_CODE,
            "verification_uri": format!("{uri}/device"),
            "verification_uri_complete": format!("{uri}/device?user_code={USER_CODE}"),
            "expires_in": expires_in,
            "interval": 1,
        })))
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/api/v1/device/token"))
        .respond_with(
            ResponseTemplate::new(400).set_body_json(json!({ "error": "authorization_pending" })),
        )
        .up_to_n_times(1)
        .with_priority(1)
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/api/v1/device/token"))
        .respond_with(decision)
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v1/account"))
        .and(header("authorization", format!("Bearer {TOKEN}").as_str()))
        .respond_with(account)
        .mount(&server)
        .await;

    server
}

/// Answers the token poll with the token of `TOKEN`.
fn approved() -> ResponseTemplate {
    ResponseTemplate::new(200).set_body_json(json!({
        "access_token": TOKEN,
        "token_type": "bearer",
        "account": { "login": "octocat" },
    }))
}

/// Answers the account as admitted.
fn admitted() -> ResponseTemplate {
    ResponseTemplate::new(200).set_body_json(json!({ "account": { "login": "octocat" } }))
}

/// Returns what `output` printed to standard output.
fn stdout(output: &Output) -> String {
    String::from_utf8_lossy(&output.stdout).into_owned()
}

/// Returns what `output` printed to standard error.
fn stderr(output: &Output) -> String {
    String::from_utf8_lossy(&output.stderr).into_owned()
}

#[tokio::test]
async fn login_prints_the_code_opens_the_browser_on_request_and_signs_the_terminal_ui_in()
-> TestResult {
    // Arrange
    let fixture = Fixture::new()?;
    let server = fake_platform(approved(), admitted()).await;

    // Act
    let output = fixture.login(&server, &["--open"]).await?;

    // Assert
    let text = stdout(&output);
    assert_eq!(output.status.code(), Some(0), "{text}{}", stderr(&output));
    assert!(text.contains(USER_CODE), "{text}");
    assert!(
        text.contains(&format!("{}/device?user_code={USER_CODE}", server.uri())),
        "{text}"
    );
    assert!(text.contains("as octocat."), "{text}");
    assert_eq!(
        fixture.opened_pages().trim(),
        format!("{}/device?user_code={USER_CODE}", server.uri())
    );
    assert!(!text.contains(TOKEN) && !stderr(&output).contains(TOKEN));
    let saved = fixture.saved_sign_in().await?.expect("a saved sign-in");
    assert_eq!(saved["access_token"], TOKEN);
    assert_eq!(saved["keep_on"], false);

    Ok(())
}

#[tokio::test]
async fn login_without_open_leaves_the_browser_alone_and_a_second_login_changes_nothing()
-> TestResult {
    // Arrange
    let fixture = Fixture::new()?;
    let server = fake_platform(approved(), admitted()).await;
    let first = fixture.login(&server, &[]).await?;

    // Act
    let second = fixture.login(&server, &[]).await?;

    // Assert
    assert_eq!(first.status.code(), Some(0));
    assert_eq!(fixture.opened_pages(), "");
    assert_eq!(second.status.code(), Some(0));
    assert!(
        stdout(&second).starts_with("Already signed in to"),
        "{}",
        stdout(&second)
    );
    assert!(stdout(&second).contains("Use --force to sign in again."));
    assert_eq!(
        fixture.saved_sign_in().await?.expect("a saved sign-in")["access_token"],
        TOKEN
    );

    Ok(())
}

#[tokio::test]
async fn a_forced_login_replaces_the_saved_sign_in_and_revokes_the_old_token() -> TestResult {
    // Arrange
    let fixture = Fixture::new()?;
    let server = fake_platform(approved(), admitted()).await;
    Mock::given(method("DELETE"))
        .and(path("/api/v1/token"))
        .and(header(
            "authorization",
            format!("Bearer {OLD_TOKEN}").as_str(),
        ))
        .respond_with(ResponseTemplate::new(204))
        .expect(1)
        .mount(&server)
        .await;
    fixture.save_sign_in(&server, OLD_TOKEN).await?;

    // Act
    let output = fixture.login(&server, &["--force"]).await?;

    // Assert: the server verifies the revocation when it drops.
    assert_eq!(output.status.code(), Some(0), "{}", stderr(&output));
    let saved = fixture.saved_sign_in().await?.expect("a saved sign-in");
    assert_eq!(saved["access_token"], TOKEN);
    assert_eq!(saved["keep_on"], false);

    Ok(())
}

#[tokio::test]
async fn a_waitlisted_account_is_signed_in_and_told_so() -> TestResult {
    // Arrange
    let fixture = Fixture::new()?;
    let server = fake_platform(
        approved(),
        ResponseTemplate::new(403).set_body_json(json!({
            "error": "waitlisted",
            "message": "This account is on the waitlist.",
        })),
    )
    .await;

    // Act
    let output = fixture.login(&server, &[]).await?;

    // Assert
    assert_eq!(output.status.code(), Some(0), "{}", stderr(&output));
    assert!(stdout(&output).contains("waitlist"), "{}", stdout(&output));
    assert_eq!(
        fixture.saved_sign_in().await?.expect("a saved sign-in")["access_token"],
        TOKEN
    );

    Ok(())
}

#[tokio::test]
async fn a_denied_sign_in_exits_3() -> TestResult {
    // Arrange
    let fixture = Fixture::new()?;
    let platform = fake_platform(
        ResponseTemplate::new(400).set_body_json(json!({ "error": "access_denied" })),
        admitted(),
    )
    .await;

    // Act
    let denied = fixture.login(&platform, &[]).await?;

    // Assert
    assert_eq!(denied.status.code(), Some(3));
    assert!(stderr(&denied).contains("denied"), "{}", stderr(&denied));
    assert!(fixture.saved_sign_in().await?.is_none());

    Ok(())
}

#[tokio::test]
async fn an_unapproved_code_exits_4() -> TestResult {
    // Arrange: the code expires after the first pending poll.
    let fixture = Fixture::new()?;
    let platform = fake_platform_expiring_in(
        2,
        ResponseTemplate::new(400).set_body_json(json!({ "error": "authorization_pending" })),
        admitted(),
    )
    .await;

    // Act
    let expired = fixture.login(&platform, &[]).await?;

    // Assert
    assert_eq!(expired.status.code(), Some(4));
    assert!(stderr(&expired).contains("expired"), "{}", stderr(&expired));
    assert!(fixture.saved_sign_in().await?.is_none());

    Ok(())
}

#[tokio::test]
async fn an_unreachable_platform_fails_with_exit_1_and_a_reason() -> TestResult {
    // Arrange
    let fixture = Fixture::new()?;
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/api/v1/device/authorizations"))
        .respond_with(ResponseTemplate::new(500))
        .mount(&server)
        .await;

    // Act
    let output = fixture.login(&server, &[]).await?;

    // Assert
    assert_eq!(output.status.code(), Some(1));
    assert!(
        stderr(&output).starts_with("Sign-in failed: "),
        "{}",
        stderr(&output)
    );
    assert!(fixture.saved_sign_in().await?.is_none());

    Ok(())
}

#[tokio::test]
async fn login_needs_the_agentty_root_to_itself() -> TestResult {
    // Arrange
    let fixture = Fixture::new()?;
    let server = fake_platform(approved(), admitted()).await;
    let _terminal_ui = acquire_instance_lock(&fixture.agentty_root).await?;

    // Act
    let output = fixture.login(&server, &[]).await?;

    // Assert
    assert_eq!(output.status.code(), Some(1));
    assert!(
        stderr(&output).contains("Another Agentty instance is already using this Agentty root"),
        "{}",
        stderr(&output)
    );
    assert_eq!(stdout(&output), "");

    Ok(())
}

/// Starts a fake platform that revokes `token` exactly once, which the
/// server verifies when it drops.
async fn revoking_platform(token: &str) -> MockServer {
    let server = MockServer::start().await;
    Mock::given(method("DELETE"))
        .and(path("/api/v1/token"))
        .and(header("authorization", format!("Bearer {token}").as_str()))
        .respond_with(ResponseTemplate::new(204))
        .expect(1)
        .mount(&server)
        .await;

    server
}

#[tokio::test]
async fn logout_revokes_the_token_removes_the_sign_in_and_prints_no_token() -> TestResult {
    // Arrange
    let fixture = Fixture::new()?;
    let server = revoking_platform(OLD_TOKEN).await;
    fixture.save_sign_in(&server, OLD_TOKEN).await?;

    // Act
    let output = fixture.logout(&server).await?;

    // Assert: the server verifies the revocation when it drops.
    assert_eq!(output.status.code(), Some(0), "{}", stderr(&output));
    assert_eq!(stdout(&output), "Signed out.\n");
    assert_eq!(stderr(&output), "");
    assert!(fixture.saved_sign_in().await?.is_none());

    Ok(())
}

#[tokio::test]
async fn logout_removes_this_agenttys_registration_before_revoking() -> TestResult {
    // Arrange
    let fixture = Fixture::new()?;
    let server = revoking_platform(OLD_TOKEN).await;
    fixture.save_sign_in(&server, OLD_TOKEN).await?;
    let instance_id = fixture.save_instance_key().await?;
    Mock::given(method("DELETE"))
        .and(path(format!("/api/v1/instances/{instance_id}")))
        .and(header(
            "authorization",
            format!("Bearer {OLD_TOKEN}").as_str(),
        ))
        .respond_with(ResponseTemplate::new(204))
        .expect(1)
        .mount(&server)
        .await;

    // Act
    let output = fixture.logout(&server).await?;

    // Assert: the server verifies both requests when it drops.
    assert_eq!(output.status.code(), Some(0), "{}", stderr(&output));
    assert_eq!(stdout(&output), "Signed out.\n");
    assert!(fixture.saved_sign_in().await?.is_none());

    Ok(())
}

#[tokio::test]
async fn logout_when_not_signed_in_says_so_exits_0_and_contacts_no_platform() -> TestResult {
    // Arrange: the server fails when it drops if anything reached it.
    let fixture = Fixture::new()?;
    let server = MockServer::start().await;
    Mock::given(method("DELETE"))
        .respond_with(ResponseTemplate::new(204))
        .expect(0)
        .mount(&server)
        .await;

    // Act
    let output = fixture.logout(&server).await?;

    // Assert
    assert_eq!(output.status.code(), Some(0), "{}", stderr(&output));
    assert_eq!(
        stdout(&output),
        format!("Not signed in to {}.\n", server.uri())
    );
    assert_eq!(stderr(&output), "");

    Ok(())
}

#[tokio::test]
async fn a_second_logout_finds_nothing_to_sign_out_of() -> TestResult {
    // Arrange
    let fixture = Fixture::new()?;
    let server = revoking_platform(OLD_TOKEN).await;
    fixture.save_sign_in(&server, OLD_TOKEN).await?;
    let first = fixture.logout(&server).await?;

    // Act
    let second = fixture.logout(&server).await?;

    // Assert
    assert_eq!(first.status.code(), Some(0));
    assert_eq!(second.status.code(), Some(0));
    assert!(stdout(&second).starts_with("Not signed in to"));

    Ok(())
}

#[tokio::test]
async fn logout_signs_out_here_when_the_platform_is_offline_and_exits_3() -> TestResult {
    // Arrange: nothing listens on the platform's address.
    let fixture = Fixture::new()?;
    let address = std::net::TcpListener::bind("127.0.0.1:0")?.local_addr()?;
    let platform_url = format!("http://{address}");
    fixture.save_sign_in_at(&platform_url, OLD_TOKEN).await?;

    // Act
    let output = fixture.logout_at(&platform_url).await?;

    // Assert
    assert_eq!(output.status.code(), Some(3), "{}", stdout(&output));
    assert!(fixture.saved_sign_in().await?.is_none());
    assert!(
        stderr(&output).starts_with(
            "Signed out on this computer, but the platform did not confirm it: Could not reach \
             the platform."
        ),
        "{}",
        stderr(&output)
    );
    assert!(
        stderr(&output).contains("The token may stay valid on the platform until you revoke it"),
        "{}",
        stderr(&output)
    );
    assert!(!stdout(&output).contains(OLD_TOKEN) && !stderr(&output).contains(OLD_TOKEN));

    Ok(())
}

#[tokio::test]
async fn logout_signs_out_here_when_the_platform_refuses_and_exits_3() -> TestResult {
    // Arrange
    let fixture = Fixture::new()?;
    let server = MockServer::start().await;
    Mock::given(method("DELETE"))
        .and(path("/api/v1/token"))
        .respond_with(ResponseTemplate::new(500))
        .mount(&server)
        .await;
    fixture.save_sign_in(&server, OLD_TOKEN).await?;

    // Act
    let output = fixture.logout(&server).await?;

    // Assert
    assert_eq!(output.status.code(), Some(3), "{}", stdout(&output));
    assert!(fixture.saved_sign_in().await?.is_none());
    assert!(
        stderr(&output).contains("may stay valid"),
        "{}",
        stderr(&output)
    );

    Ok(())
}

#[tokio::test]
async fn logout_treats_a_token_the_platform_no_longer_accepts_as_signed_out() -> TestResult {
    // Arrange
    let fixture = Fixture::new()?;
    let server = MockServer::start().await;
    Mock::given(method("DELETE"))
        .and(path("/api/v1/token"))
        .respond_with(ResponseTemplate::new(401).set_body_json(json!({ "error": "invalid_token" })))
        .mount(&server)
        .await;
    fixture.save_sign_in(&server, OLD_TOKEN).await?;

    // Act
    let output = fixture.logout(&server).await?;

    // Assert
    assert_eq!(output.status.code(), Some(0), "{}", stderr(&output));
    assert_eq!(stdout(&output), "Signed out.\n");
    assert!(fixture.saved_sign_in().await?.is_none());

    Ok(())
}

#[tokio::test]
async fn logout_needs_the_agentty_root_to_itself() -> TestResult {
    // Arrange
    let fixture = Fixture::new()?;
    let server = MockServer::start().await;
    Mock::given(method("DELETE"))
        .respond_with(ResponseTemplate::new(204))
        .expect(0)
        .mount(&server)
        .await;
    let _terminal_ui = acquire_instance_lock(&fixture.agentty_root).await?;

    // Act
    let output = fixture.logout(&server).await?;

    // Assert
    assert_eq!(output.status.code(), Some(1));
    assert!(
        stderr(&output).contains("Another Agentty instance is already using this Agentty root"),
        "{}",
        stderr(&output)
    );
    assert_eq!(stdout(&output), "");

    Ok(())
}

#[tokio::test]
async fn logout_exits_3_when_the_platform_keeps_the_registration_it_could_not_remove() -> TestResult
{
    // Arrange
    let fixture = Fixture::new()?;
    let server = revoking_platform(OLD_TOKEN).await;
    fixture.save_sign_in(&server, OLD_TOKEN).await?;
    let instance_id = fixture.save_instance_key().await?;
    Mock::given(method("DELETE"))
        .and(path(format!("/api/v1/instances/{instance_id}")))
        .respond_with(ResponseTemplate::new(500))
        .expect(1)
        .mount(&server)
        .await;

    // Act
    let output = fixture.logout(&server).await?;

    // Assert: the token is revoked and the sign-in gone, but the account
    // keeps the registration.
    assert_eq!(output.status.code(), Some(3), "{}", stdout(&output));
    assert_eq!(stdout(&output), "Signed out.\n");
    assert!(
        stderr(&output).contains("did not confirm removing this computer's registration"),
        "{}",
        stderr(&output)
    );
    assert!(fixture.saved_sign_in().await?.is_none());

    Ok(())
}
