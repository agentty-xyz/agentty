//! Platform tab E2E tests against a fake platform server: device sign-in,
//! checking the account again, the waitlist, and sign-out.

use serde_json::json;
use testty::assertion;
use testty::region::Region;
use wiremock::matchers::{header, method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

use crate::common;
use crate::common::FeatureTest;

/// Token the fake platform issues.
const TOKEN: &str = "agp_e2e-token";
/// Code the fake platform asks the user to confirm.
const USER_CODE: &str = "BCDF-GHJK";

/// Starts a fake platform that issues a sign-in code, answers the first
/// token poll as pending and the next with a token, and answers account
/// requests with an admitted account.
async fn fake_platform() -> MockServer {
    let server = MockServer::start().await;
    let uri = server.uri();
    Mock::given(method("POST"))
        .and(path("/api/v1/device/authorizations"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "device_code": "e2e-device-code",
            "user_code": USER_CODE,
            "verification_uri": format!("{uri}/device"),
            "verification_uri_complete": format!("{uri}/device?user_code={USER_CODE}"),
            "expires_in": 600,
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
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "access_token": TOKEN,
            "token_type": "bearer",
            "account": { "login": "octocat" },
        })))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v1/account"))
        .and(header("authorization", format!("Bearer {TOKEN}").as_str()))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "account": { "login": "octocat" },
        })))
        .mount(&server)
        .await;

    server
}

/// Launch arguments offering the platform at `server` in the Platform tab.
fn platform_args(server: &MockServer) -> [String; 2] {
    ["--platform-url".to_string(), server.uri()]
}

/// Verify a launch offers the Platform tab, where `Enter` signs in with a
/// device code and then checks the account again, here while the platform
/// answers no more, and `l` signs out and only asks the platform to revoke
/// the token.
#[tokio::test]
async fn platform_tab_sign_in() -> Result<(), Box<dyn std::error::Error>> {
    // Arrange
    let server = fake_platform().await;
    // The account answers the sign-in's check, then fails the next one.
    Mock::given(method("GET"))
        .and(path("/api/v1/account"))
        .respond_with(
            ResponseTemplate::new(200).set_body_json(json!({ "account": { "login": "octocat" } })),
        )
        .up_to_n_times(1)
        .with_priority(1)
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v1/account"))
        .respond_with(ResponseTemplate::new(503))
        .expect(1)
        .with_priority(2)
        .mount(&server)
        .await;
    Mock::given(method("DELETE"))
        .and(path("/api/v1/token"))
        .and(header("authorization", format!("Bearer {TOKEN}").as_str()))
        .respond_with(ResponseTemplate::new(204))
        .expect(1)
        .mount(&server)
        .await;

    // Act, Assert
    FeatureTest::new("platform_tab_sign_in")
        .with_git()
        .with_terminal_size(160, 50)
        .args(platform_args(&server))
        .run(
            |scenario| {
                scenario
                    .compose(&common::wait_for_agentty_startup())
                    .compose(&common::switch_to_tab_reverse("Platform"))
                    .wait_for_text("Account Signed out", 5000)
                    .capture_labeled("signed_out", "The Platform tab offers sign-in")
                    .press_key("Enter")
                    .wait_for_text(USER_CODE, 5000)
                    .capture_labeled("code", "Enter shows the code and the page")
                    .wait_for_text("Enter: check again", 10000)
                    .capture_labeled("signed_in", "The approved sign-in shows the account")
                    .press_key("Enter")
                    .wait_for_text("Press Enter to try again.", 5000)
                    .capture_labeled("checked_again", "Enter checks the account again")
                    .press_key("l")
                    .wait_for_text("Signed out.", 5000)
                    .capture_labeled("signed_out_again", "l signs out")
            },
            |_frame, report| {
                Box::pin(async move {
                    let signed_out = common::frame_from_capture(&report.captures[0]);
                    let full = Region::full(signed_out.cols(), signed_out.rows());
                    assertion::assert_text_in_region(&signed_out, "Settings | Platform", &full);
                    assertion::assert_text_in_region(
                        &signed_out,
                        "Sign in to connect this Agentty to your platform account.",
                        &full,
                    );
                    assertion::assert_text_in_region(&signed_out, "Enter: sign in", &full);

                    let code = common::frame_from_capture(&report.captures[1]);
                    assertion::assert_text_in_region(&code, "/device?user_code=BCDF-GHJK", &full);
                    assertion::assert_text_in_region(&code, "o: open page", &full);
                    assertion::assert_text_in_region(&code, "c: copy link", &full);

                    let signed_in = common::frame_from_capture(&report.captures[2]);
                    assertion::assert_text_in_region(&signed_in, "Account octocat", &full);
                    assertion::assert_text_in_region(&signed_in, "l: sign out", &full);

                    let checked_again = common::frame_from_capture(&report.captures[3]);
                    assertion::assert_text_in_region(&checked_again, "Account octocat", &full);
                    assertion::assert_text_in_region(&checked_again, "503", &full);

                    let signed_out_again = common::frame_from_capture(&report.captures[4]);
                    assertion::assert_text_in_region(
                        &signed_out_again,
                        "Account Signed out",
                        &full,
                    );
                })
            },
        )
        .await?;
    server.verify().await;
    let deleted = server
        .received_requests()
        .await
        .unwrap_or_default()
        .iter()
        .filter(|request| request.method.as_str() == "DELETE")
        .map(|request| request.url.path().to_string())
        .collect::<Vec<_>>();
    assert_eq!(deleted, ["/api/v1/token"]);

    Ok(())
}

/// Verify a waitlisted account stays signed in, says so in plain words, and
/// checks again on `Enter`, here once the platform admits the account.
#[tokio::test]
async fn platform_tab_waitlist() -> Result<(), Box<dyn std::error::Error>> {
    // Arrange
    let server = fake_platform().await;
    Mock::given(method("GET"))
        .and(path("/api/v1/account"))
        .respond_with(ResponseTemplate::new(403).set_body_json(json!({
            "error": "waitlisted",
            "message": "This account is on the waitlist.",
        })))
        .up_to_n_times(1)
        .with_priority(1)
        .mount(&server)
        .await;

    // Act, Assert
    FeatureTest::new("platform_tab_waitlist")
        .with_git()
        .with_terminal_size(160, 40)
        .args(platform_args(&server))
        .run(
            |scenario| {
                scenario
                    .compose(&common::wait_for_agentty_startup())
                    .compose(&common::switch_to_tab_reverse("Platform"))
                    .press_key("Enter")
                    .wait_for_text("waitlist", 10000)
                    .capture_labeled("waitlisted", "The account waits for access")
                    .press_key("Enter")
                    .step(common::wait_for_frame_text(
                        &["Enter: check again"],
                        &["waitlist", "Checking the account"],
                    ))
                    .capture_labeled("checked_again", "Enter checks again")
            },
            |_frame, report| {
                Box::pin(async move {
                    let waitlisted = common::frame_from_capture(&report.captures[0]);
                    let full = Region::full(waitlisted.cols(), waitlisted.rows());
                    assertion::assert_text_in_region(&waitlisted, "Account octocat", &full);
                    assertion::assert_text_in_region(&waitlisted, "has no access yet", &full);
                    assertion::assert_text_in_region(
                        &waitlisted,
                        "Enter: check again | l: sign out",
                        &full,
                    );

                    let checked_again = common::frame_from_capture(&report.captures[1]);
                    assertion::assert_text_in_region(&checked_again, "Account octocat", &full);
                    assertion::assert_not_visible(&checked_again, "waitlist");
                })
            },
        )
        .await?;

    Ok(())
}
