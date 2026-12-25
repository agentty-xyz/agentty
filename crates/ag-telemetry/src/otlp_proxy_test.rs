//! Which collectors are reached past a configured proxy.

use reqwest::Proxy;
use reqwest::blocking::Client;
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

use super::OtlpExport;

/// Posts to the collector at `endpoint` with a proxy at `proxy_url`
/// configured, as the proxy variables of the environment do, and returns the
/// answer's status, if there is one.
async fn export(endpoint: String, proxy_url: String) -> Option<u16> {
    tokio::task::spawn_blocking(move || {
        let _ = rustls::crypto::aws_lc_rs::default_provider().install_default();
        let builder = Client::builder().proxy(Proxy::all(proxy_url).expect("proxy URL"));
        let client = OtlpExport::client(&endpoint, builder).expect("client");

        client
            .post(endpoint)
            .send()
            .ok()
            .map(|answer| answer.status().as_u16())
    })
    .await
    .expect("export worker")
}

/// Starts a collector that redirects its traces to `location` and accepts
/// what arrives at `/moved`.
async fn redirecting(location: &str) -> MockServer {
    let collector = MockServer::start().await;
    Mock::given(path("/v1/traces"))
        .respond_with(ResponseTemplate::new(307).insert_header("location", location))
        .mount(&collector)
        .await;
    Mock::given(method("POST"))
        .and(path("/moved"))
        .respond_with(ResponseTemplate::new(202))
        .mount(&collector)
        .await;

    collector
}

#[tokio::test]
async fn a_loopback_collector_is_reached_directly_past_a_configured_proxy() {
    for (location, expected) in [
        ("/moved", 202),
        // The client has no proxy for another host, so it stops there.
        ("https://collector.example/moved", 307),
    ] {
        // Arrange
        let proxy = MockServer::start().await;
        let collector = redirecting(location).await;

        // Act
        let status = export(format!("{}/v1/traces", collector.uri()), proxy.uri()).await;

        // Assert
        assert_eq!(status, Some(expected), "{location}");
        assert_eq!(proxy.received_requests().await.expect("requests").len(), 0);
    }
}

#[tokio::test]
async fn an_https_collector_is_reached_through_the_configured_proxy() {
    // Arrange
    let proxy = MockServer::start().await;

    // Act
    let status = export(
        "https://collector.example/v1/traces".to_string(),
        proxy.uri(),
    )
    .await;

    // Assert
    let tunnels = proxy.received_requests().await.expect("requests");
    assert_eq!(status, None);
    assert_eq!(tunnels.len(), 1);
    assert_eq!(tunnels[0].method.as_str(), "CONNECT");
    assert_eq!(tunnels[0].url.as_str(), "collector.example:443");
}
