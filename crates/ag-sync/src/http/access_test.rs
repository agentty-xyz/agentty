//! Signed access tokens beside every token that worked before, and the
//! challenge only a request with no credential gets, through the port that
//! verifies them.

use axum::body::Body;
use axum::http::{Method, Request, StatusCode, header};

use crate::access::test_support::FakeAccessTokens;
use crate::body::{CreateMcpToken, CreateToken};
use crate::clock::test_support::TEST_NOW_MS;
use crate::http::test_support::{Answer, TestResult, send, test_router, test_router_with_tokens};
use crate::service::test_support::{Harness, OWNER, STRANGER, octocat};

const INITIALIZE: &str = r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-11-25","capabilities":{},"clientInfo":{"name":"test","version":"1.0"}}}"#;

/// The host the requests reach.
const HOST: &str = "sync.example.invalid";

/// Returns an MCP `POST` of `INITIALIZE` to `/mcp/acme` on [`HOST`] with
/// the `Authorization` header `authorization`, when there is one.
fn mcp(authorization: Option<&str>) -> TestResult<Request<Body>> {
    mcp_at("/mcp/acme", authorization)
}

/// Returns an MCP `POST` of `INITIALIZE` to `path` on [`HOST`] with the
/// `Authorization` header `authorization`, when there is one.
fn mcp_at(path: &str, authorization: Option<&str>) -> TestResult<Request<Body>> {
    let mut builder = Request::builder()
        .method(Method::POST)
        .uri(path)
        .header(header::HOST, HOST)
        .header(header::CONTENT_TYPE, "application/json")
        .header(header::ACCEPT, "application/json, text/event-stream");
    if let Some(authorization) = authorization {
        builder = builder.header(header::AUTHORIZATION, authorization);
    }

    Ok(builder.body(Body::from(INITIALIZE))?)
}

/// Returns a token of `octocat` that lives an hour from the harness's start.
fn octocats_token() -> String {
    FakeAccessTokens::token(OWNER, "octocat", TEST_NOW_MS / 1_000 + 3_600)
}

fn bearer(token: &str) -> String {
    format!("Bearer {token}")
}

fn sign_in_url(path: &str) -> String {
    format!("Bearer resource_metadata=\"https://{HOST}/sign-in/{path}\"")
}

fn assert_plain_challenge(answer: &Answer) {
    assert_eq!(answer.status, StatusCode::UNAUTHORIZED);
    assert_eq!(answer.header(header::WWW_AUTHENTICATE), "Bearer");
}

#[tokio::test]
async fn only_a_request_with_no_credential_is_told_where_to_sign_in() -> TestResult {
    // Arrange
    let harness = Harness::new().await.map_err(|error| format!("{error:?}"))?;
    let router = test_router_with_tokens(harness.service);
    let unknown = format!("ags_{}", "f".repeat(64));

    // Act
    let none = send(&router, mcp(None)?).await?;
    let unknown_token = send(&router, mcp(Some(&bearer(&unknown)))?).await?;
    let malformed = send(&router, mcp(Some("Bearer agp_x"))?).await?;
    let basic = send(&router, mcp(Some("Basic b2N0b2NhdDpodW50ZXIy"))?).await?;
    let empty = send(&router, mcp(Some("Bearer "))?).await?;
    let wrong_signature = send(
        &router,
        mcp(Some(&bearer(&format!("{}x", octocats_token()))))?,
    )
    .await?;
    let foreign = send(&router, mcp(Some("Bearer a.b.c"))?).await?;

    // Assert
    assert_eq!(none.status, StatusCode::UNAUTHORIZED);
    assert_eq!(none.header(header::WWW_AUTHENTICATE), sign_in_url("acme"));
    assert_eq!(none.json()?["error"], "unauthorized");
    for answer in [
        &unknown_token,
        &malformed,
        &basic,
        &empty,
        &wrong_signature,
        &foreign,
    ] {
        assert_plain_challenge(answer);
    }

    Ok(())
}

#[tokio::test]
async fn the_challenge_names_where_to_sign_in_only_where_the_port_has_an_address() -> TestResult {
    // Arrange
    let harness = Harness::new().await.map_err(|error| format!("{error:?}"))?;
    let without_tokens = test_router(harness.service.clone());
    let router = test_router_with_tokens(harness.service);
    let no_host = Request::builder()
        .method(Method::POST)
        .uri("/mcp/acme")
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(INITIALIZE))?;
    let invalid_key = Request::builder()
        .method(Method::POST)
        .uri("/mcp/Not-A-Key")
        .header(header::HOST, HOST)
        .body(Body::from(INITIALIZE))?;

    // Act
    let answers = [
        send(&without_tokens, mcp(None)?).await?,
        send(&router, no_host).await?,
        send(&router, invalid_key).await?,
    ];

    // Assert
    for answer in &answers {
        assert_plain_challenge(answer);
    }

    Ok(())
}

#[tokio::test]
async fn an_access_token_reaches_the_projects_its_account_is_a_member_of() -> TestResult {
    // Arrange
    let harness = Harness::new().await.map_err(|error| format!("{error:?}"))?;
    let router = test_router_with_tokens(harness.service);
    let stranger = FakeAccessTokens::token(STRANGER, "hubot", TEST_NOW_MS / 1_000 + 3_600);

    // Act
    let member = send(&router, mcp(Some(&bearer(&octocats_token())))?).await?;
    let other = send(&router, mcp(Some(&bearer(&stranger)))?).await?;

    // Assert
    assert_eq!(member.status, StatusCode::OK);
    assert_eq!(member.json()?["result"]["serverInfo"]["name"], "sync");
    assert_eq!(other.status, StatusCode::NOT_FOUND);

    Ok(())
}

#[tokio::test]
async fn an_access_token_is_verified_at_the_services_time() -> TestResult {
    // Arrange
    let harness = Harness::new().await.map_err(|error| format!("{error:?}"))?;
    let router = test_router_with_tokens(harness.service.clone());
    let token = octocats_token();
    let before = send(&router, mcp(Some(&bearer(&token)))?).await?;

    // Act
    harness.clock.advance(3_600 * 1_000);
    let after = send(&router, mcp(Some(&bearer(&token)))?).await?;

    // Assert
    assert_eq!(before.status, StatusCode::OK);
    assert_plain_challenge(&after);

    Ok(())
}

#[tokio::test]
async fn an_access_token_without_tokens_to_verify_it_or_with_an_invalid_login_is_refused()
-> TestResult {
    // Arrange
    let harness = Harness::new().await.map_err(|error| format!("{error:?}"))?;
    let without_tokens = test_router(harness.service.clone());
    let router = test_router_with_tokens(harness.service);
    let long_login = FakeAccessTokens::token(OWNER, &"o".repeat(101), TEST_NOW_MS / 1_000 + 3_600);

    // Act
    let answers = [
        send(&without_tokens, mcp(Some(&bearer(&octocats_token())))?).await?,
        send(&router, mcp(Some(&bearer(&long_login)))?).await?,
    ];

    // Assert
    for answer in &answers {
        assert_plain_challenge(answer);
    }

    Ok(())
}

#[tokio::test]
async fn personal_and_ephemeral_tokens_keep_working_beside_access_tokens() -> TestResult {
    // Arrange
    let harness = Harness::new().await.map_err(|error| format!("{error:?}"))?;
    let router = test_router_with_tokens(harness.service.clone());
    let personal = harness
        .service
        .create_token(
            octocat().github_id,
            &CreateToken {
                github_login: "octocat".to_owned(),
                name: "laptop".to_owned(),
            },
        )
        .await
        .map_err(|error| format!("{error:?}"))?;
    let ephemeral = harness
        .service
        .create_mcp_token(
            &harness.project,
            &CreateMcpToken {
                github_login: "octocat".to_owned(),
            },
        )
        .await
        .map_err(|error| format!("{error:?}"))?;

    // Act
    let personal = send(&router, mcp(Some(&bearer(&personal.token)))?).await?;
    let ephemeral = send(&router, mcp(Some(&bearer(&ephemeral.token)))?).await?;

    // Assert
    assert_eq!(personal.status, StatusCode::OK);
    assert_eq!(ephemeral.status, StatusCode::OK);

    Ok(())
}

#[tokio::test]
async fn the_address_that_names_no_project_challenges_like_a_keyed_one() -> TestResult {
    // Arrange
    let harness = Harness::new().await.map_err(|error| format!("{error:?}"))?;
    let without_tokens = test_router(harness.service.clone());
    let router = test_router_with_tokens(harness.service);
    let unknown = format!("ags_{}", "f".repeat(64));

    // Act
    let none = send(&router, mcp_at("/mcp", None)?).await?;
    let wrong = send(&router, mcp_at("/mcp", Some(&bearer(&unknown)))?).await?;
    let no_tokens = send(&without_tokens, mcp_at("/mcp", None)?).await?;

    // Assert
    assert_eq!(none.status, StatusCode::UNAUTHORIZED);
    assert_eq!(none.header(header::WWW_AUTHENTICATE), sign_in_url("-"));
    assert_plain_challenge(&wrong);
    assert_plain_challenge(&no_tokens);

    Ok(())
}

#[tokio::test]
async fn an_access_token_reaches_the_address_that_names_no_project_whatever_its_projects()
-> TestResult {
    // Arrange
    let harness = Harness::new().await.map_err(|error| format!("{error:?}"))?;
    let router = test_router_with_tokens(harness.service);
    let stranger = FakeAccessTokens::token(STRANGER, "hubot", TEST_NOW_MS / 1_000 + 3_600);

    // Act
    let member = send(&router, mcp_at("/mcp", Some(&bearer(&octocats_token())))?).await?;
    let other = send(&router, mcp_at("/mcp", Some(&bearer(&stranger)))?).await?;

    // Assert
    assert_eq!(member.status, StatusCode::OK);
    assert_eq!(member.json()?["result"]["serverInfo"]["name"], "sync");
    assert_eq!(other.status, StatusCode::OK);

    Ok(())
}

/// The `prompts/get` request of the repository setup prompt.
const GET_SETUP_PROMPT: &str =
    r#"{"jsonrpc":"2.0","id":1,"method":"prompts/get","params":{"name":"setup_repository"}}"#;

/// Returns the text the setup prompt answers a caller holding `authorization`
/// through `router`.
async fn setup_prompt(router: &axum::Router, authorization: &str) -> TestResult<String> {
    let request = Request::builder()
        .method(Method::POST)
        .uri("/mcp/acme")
        .header(header::HOST, HOST)
        .header(header::CONTENT_TYPE, "application/json")
        .header(header::ACCEPT, "application/json, text/event-stream")
        .header(header::AUTHORIZATION, authorization)
        .body(Body::from(GET_SETUP_PROMPT))?;
    let answer = send(router, request).await?;

    Ok(answer.json()?["result"]["messages"][0]["content"]["text"]
        .as_str()
        .unwrap_or_default()
        .to_owned())
}

#[tokio::test]
async fn the_setup_prompt_tells_agents_to_sign_in_only_where_the_host_offers_it() -> TestResult {
    // Arrange
    let harness = Harness::new().await.map_err(|error| format!("{error:?}"))?;
    let created = harness
        .service
        .create_token(
            OWNER,
            &CreateToken {
                github_login: "octocat".to_owned(),
                name: "laptop".to_owned(),
            },
        )
        .await
        .map_err(|error| format!("{error:?}"))?;
    let with_sign_in = test_router_with_tokens(harness.service.clone());
    let without_sign_in = test_router(harness.service);

    // Act
    let signed_in = setup_prompt(&with_sign_in, &bearer(&created.token)).await?;
    let stored = setup_prompt(&without_sign_in, &bearer(&created.token)).await?;

    // Assert
    assert!(
        signed_in.contains("the client signs in to Sync by itself"),
        "{signed_in}"
    );
    assert!(!signed_in.contains("keep its `headers`"), "{signed_in}");
    assert!(
        stored.contains("keep its `headers` as they are"),
        "{stored}"
    );
    assert!(!stored.contains("signs in to Sync by itself"), "{stored}");

    Ok(())
}
