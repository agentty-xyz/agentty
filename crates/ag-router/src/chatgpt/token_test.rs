//! `ChatGPT` token endpoint request, decoding, and failure-mapping tests.

use std::time::Duration;

use wiremock::matchers::{body_string, header, method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

use super::{
    TOKEN_BODY_LIMIT_BYTES, TokenResponse, build_client, http_client, http_client_with_timeout,
    request_tokens,
};
use crate::chatgpt::error::ChatGptAuthError;
use crate::http::ERROR_BODY_LIMIT_BYTES;
use crate::http::test_support::FakeProxy;

const TOKEN_PATH: &str = "/api/accounts/oauth/token";

async fn token_server(response: ResponseTemplate) -> MockServer {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path(TOKEN_PATH))
        .respond_with(response)
        .mount(&server)
        .await;

    server
}

async fn request(server: &MockServer) -> Result<TokenResponse, ChatGptAuthError> {
    request_tokens(
        &http_client(&server.uri()).expect("HTTP client builds"),
        &server.uri(),
        &[("grant_type", "refresh_token")],
    )
    .await
}

#[tokio::test]
async fn posts_the_form_and_decodes_a_successful_grant() {
    // Arrange
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path(TOKEN_PATH))
        .and(header("content-type", "application/x-www-form-urlencoded"))
        .and(body_string(
            "grant_type=refresh_token&refresh_token=a+b%26c",
        ))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "access_token": "access",
            "expires_in": 3600,
            "id_token": "id",
            "refresh_token": "refresh",
            "scope": "openid chatgpt.tokens.use.direct"
        })))
        .expect(1)
        .mount(&server)
        .await;

    // Act
    let grant = request_tokens(
        &http_client(&server.uri()).expect("HTTP client builds"),
        &format!("{}/", server.uri()),
        &[("grant_type", "refresh_token"), ("refresh_token", "a b&c")],
    )
    .await
    .expect("grant decodes");

    // Assert
    assert_eq!(grant.access_token, "access");
    assert_eq!(grant.expires_in, 3600);
    assert_eq!(grant.id_token.as_deref(), Some("id"));
    assert_eq!(grant.refresh_token.as_deref(), Some("refresh"));
    assert_eq!(
        grant.scope.as_deref(),
        Some("openid chatgpt.tokens.use.direct")
    );
}

#[tokio::test]
async fn rejects_a_successful_response_with_an_invalid_body() {
    // Arrange
    let server = token_server(ResponseTemplate::new(200).set_body_string("{}")).await;

    // Act
    let result = request(&server).await;

    // Assert
    assert!(matches!(
        result,
        Err(ChatGptAuthError::InvalidTokenResponse(_))
    ));
}

#[tokio::test]
async fn maps_dead_refresh_token_codes_to_sign_in_required() {
    // Arrange
    let codes = [
        "invalid_grant",
        "invalid_refresh_token",
        "refresh_token_expired",
        "refresh_token_invalidated",
        "refresh_token_reused",
        "token_expired",
    ];

    for code in codes {
        let server = token_server(
            ResponseTemplate::new(400).set_body_json(serde_json::json!({"error": code})),
        )
        .await;

        // Act
        let result = request(&server).await;

        // Assert
        assert!(
            matches!(&result, Err(ChatGptAuthError::SignInRequired { code: returned }) if returned == code),
            "{code}"
        );
    }
}

#[tokio::test]
async fn reports_other_failures_with_a_bounded_body() {
    // Arrange
    let other_code = token_server(
        ResponseTemplate::new(500).set_body_json(serde_json::json!({"error": "server_error"})),
    )
    .await;
    let long_body = token_server(
        ResponseTemplate::new(502).set_body_string("x".repeat(ERROR_BODY_LIMIT_BYTES + 10)),
    )
    .await;

    // Act
    let other_code_result = request(&other_code).await;
    let long_body_result = request(&long_body).await;

    // Assert
    assert!(matches!(
        other_code_result,
        Err(ChatGptAuthError::TokenRequest { status: 500, ref body })
            if body == r#"{"error":"server_error"}"#
    ));
    assert!(matches!(
        long_body_result,
        Err(ChatGptAuthError::TokenRequest { status: 502, ref body })
            if body.len() == ERROR_BODY_LIMIT_BYTES
    ));
}

#[tokio::test]
async fn sends_no_grant_to_the_target_of_a_redirect() {
    for status in [307, 308] {
        // Arrange
        let target = MockServer::start().await;
        let server = token_server(
            ResponseTemplate::new(status)
                .insert_header("location", format!("{}{TOKEN_PATH}", target.uri()).as_str()),
        )
        .await;

        // Act
        let result = request(&server).await;

        // Assert
        assert!(
            matches!(
                result,
                Err(ChatGptAuthError::TokenRequest { status: answered, .. }) if answered == status
            ),
            "{status}"
        );
        let requests = target.received_requests().await.expect("recorded requests");
        assert!(requests.is_empty(), "{requests:?}");
    }
}

#[tokio::test]
async fn rejects_an_oversized_grant_without_reading_it_all() {
    // Arrange
    let server = token_server(
        ResponseTemplate::new(200).set_body_string("x".repeat(TOKEN_BODY_LIMIT_BYTES + 1)),
    )
    .await;

    // Act
    let result = request(&server).await;

    // Assert
    assert!(matches!(
        result,
        Err(ChatGptAuthError::TokenResponseTooLarge)
    ));
}

#[tokio::test]
async fn gives_up_on_a_token_endpoint_that_stops_responding() {
    // Arrange
    let server = token_server(
        ResponseTemplate::new(200)
            .set_body_string("{}")
            .set_delay(Duration::from_secs(5)),
    )
    .await;

    // Act
    let result = request_tokens(
        &http_client_with_timeout(&server.uri(), Duration::from_millis(100))
            .expect("HTTP client builds"),
        &server.uri(),
        &[],
    )
    .await;

    // Assert
    assert!(matches!(
        result,
        Err(ChatGptAuthError::Transport(ref error)) if error.is_timeout()
    ));
}

#[tokio::test]
async fn reports_an_unreachable_token_endpoint_as_transport_failure() {
    // Arrange: the discard port, which nothing listens on. A port freed just
    // before the request can be taken by another test in between.
    let issuer = "http://127.0.0.1:9";

    // Act
    let result = request_tokens(
        &http_client(issuer).expect("HTTP client builds"),
        issuer,
        &[],
    )
    .await;

    // Assert
    assert!(matches!(result, Err(ChatGptAuthError::Transport(_))));
}

#[test]
fn a_client_that_cannot_be_built_is_an_http_client_error_instead_of_a_panic() {
    // Arrange
    let builder = reqwest::Client::builder().use_preconfigured_tls(());

    // Act
    let result = build_client("https://auth.example", builder);

    // Assert
    assert!(matches!(result, Err(ChatGptAuthError::HttpClient(_))));
}

#[tokio::test]
async fn a_loopback_issuer_gets_the_grant_directly_past_a_configured_proxy() {
    // Arrange
    let proxy = FakeProxy::start();
    let server = token_server(ResponseTemplate::new(200).set_body_json(serde_json::json!({
        "access_token": "access",
        "expires_in": 3600
    })))
    .await;
    let issuer = server.uri();
    let http = build_client(&issuer, proxy.client_builder()).expect("HTTP client builds");

    // Act
    let grant = request_tokens(&http, &issuer, &[]).await;

    // Assert
    assert_eq!(grant.expect("the issuer's grant").access_token, "access");
    assert_eq!(proxy.request_lines(), Vec::<String>::new());
}

#[tokio::test]
async fn any_other_issuer_gets_the_grant_through_the_configured_proxy() {
    // Arrange
    let proxy = FakeProxy::start();
    let issuer = "https://auth.example";
    let http = build_client(issuer, proxy.client_builder()).expect("HTTP client builds");

    // Act
    let result = request_tokens(&http, issuer, &[]).await;

    // Assert
    assert!(matches!(result, Err(ChatGptAuthError::Transport(_))));
    assert_eq!(proxy.request_lines(), ["CONNECT auth.example:443 HTTP/1.1"]);
}
