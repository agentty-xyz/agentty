//! Which upstream Sync endpoints are reached past a configured proxy.

use std::net::SocketAddr;
use std::sync::Arc;

use reqwest::{Client, ClientBuilder, Proxy};
use serde_json::{Value, json};
use wiremock::matchers::{header, method};
use wiremock::{Mock, MockServer, ResponseTemplate};

use super::{ACCESS_TOKEN, BASE_NOW_MS, FakeClock, StaticHeldTaskSource, grant_with};
use crate::infra::platform::{AccessToken, MockPlatformClient};
use crate::infra::sync_mcp_proxy::{
    BearerSecret, ProxyError, SyncMcpProxy, SyncMcpProxyConfig, UpstreamHttp,
};

/// Returns a client builder that sends everything through `proxy`, as the
/// proxy variables of the environment do.
fn through(proxy: &MockServer) -> ClientBuilder {
    Client::builder().proxy(Proxy::all(proxy.uri()).expect("proxy URL"))
}

/// Lists the tools of the endpoint `mcp_url` with `proxy` configured.
async fn list_tools(mcp_url: String, proxy: &MockServer) -> Result<Value, ProxyError> {
    let mut platform = MockPlatformClient::new();
    platform
        .expect_mint_sync_mcp_token()
        .returning(move |_, _| Ok(grant_with("ags_one", &mcp_url, BASE_NOW_MS + 600_000)));
    let config = SyncMcpProxyConfig {
        access_token: AccessToken::new(ACCESS_TOKEN.to_string()),
        clock: Arc::new(FakeClock::new(BASE_NOW_MS)),
        held_tasks: StaticHeldTaskSource::new(None),
        platform: Arc::new(platform),
        project: "agentty".to_string(),
    };
    let session_proxy = SyncMcpProxy::start_with_parts(
        config,
        BearerSecret::generate().expect("secret"),
        UpstreamHttp::with_builder(|| through(proxy)).expect("clients"),
        SocketAddr::from(([127, 0, 0, 1], 0)),
    )
    .await
    .expect("proxy should start");

    session_proxy
        .forward_json(json!({ "id": 1, "jsonrpc": "2.0", "method": "tools/list" }))
        .await
}

#[tokio::test]
async fn a_loopback_endpoint_gets_the_token_directly_past_a_configured_proxy() {
    // Arrange
    let proxy = MockServer::start().await;
    let upstream = MockServer::start().await;
    let answer = json!({ "id": 1, "jsonrpc": "2.0", "result": { "tools": [] } });
    Mock::given(method("POST"))
        .and(header("authorization", "Bearer ags_one"))
        .respond_with(ResponseTemplate::new(200).set_body_json(&answer))
        .expect(1)
        .mount(&upstream)
        .await;

    // Act
    let listed = list_tools(upstream.uri(), &proxy).await;

    // Assert
    assert_eq!(listed.expect("the endpoint's answer"), answer);
    assert_eq!(proxy.received_requests().await.expect("requests").len(), 0);
}

#[tokio::test]
async fn an_https_endpoint_is_reached_through_the_configured_proxy() {
    // Arrange
    let proxy = MockServer::start().await;

    // Act
    let listed = list_tools("https://sync.example/mcp".to_string(), &proxy).await;

    // Assert
    let tunnels = proxy.received_requests().await.expect("requests");
    assert!(matches!(listed, Err(ProxyError::Upstream(_))));
    assert_eq!(tunnels.len(), 1);
    assert_eq!(tunnels[0].method.as_str(), "CONNECT");
    assert_eq!(tunnels[0].url.as_str(), "sync.example:443");
}
