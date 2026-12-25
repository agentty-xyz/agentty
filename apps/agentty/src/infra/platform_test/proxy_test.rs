//! Which platforms are reached past a configured proxy.

use reqwest::{Client, ClientBuilder, Proxy};
use serde_json::json;
use wiremock::matchers::{header, method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

use super::{TOKEN, token};
use crate::infra::platform::{HttpPlatformClient, PlatformClient as _, PlatformError};

/// Returns a client builder that sends everything through `proxy`, as the
/// proxy variables of the environment do.
fn through(proxy: &MockServer) -> ClientBuilder {
    Client::builder().proxy(Proxy::all(proxy.uri()).expect("proxy URL"))
}

#[tokio::test]
async fn a_loopback_platform_gets_the_token_directly_past_a_configured_proxy() {
    // Arrange
    let proxy = MockServer::start().await;
    let platform = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api/v1/account"))
        .and(header("authorization", format!("Bearer {TOKEN}")))
        .respond_with(
            ResponseTemplate::new(200).set_body_json(json!({ "account": { "login": "octocat" } })),
        )
        .expect(1)
        .mount(&platform)
        .await;
    let client =
        HttpPlatformClient::with_builder(&platform.uri(), through(&proxy)).expect("client");

    // Act
    let account = client.account(&token()).await;

    // Assert
    assert_eq!(account.expect("the platform's answer").login, "octocat");
    assert_eq!(proxy.received_requests().await.expect("requests").len(), 0);
}

#[tokio::test]
async fn an_https_platform_is_reached_through_the_configured_proxy() {
    // Arrange
    let proxy = MockServer::start().await;
    let client = HttpPlatformClient::with_builder("https://platform.example", through(&proxy))
        .expect("client");

    // Act
    let account = client.account(&token()).await;

    // Assert
    let tunnels = proxy.received_requests().await.expect("requests");
    assert!(matches!(account, Err(PlatformError::Unreachable)));
    assert_eq!(tunnels.len(), 1);
    assert_eq!(tunnels[0].method.as_str(), "CONNECT");
    assert_eq!(tunnels[0].url.as_str(), "platform.example:443");
}
