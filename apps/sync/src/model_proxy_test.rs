//! Which addresses a download reaches past a configured proxy, across the
//! redirects of its source.

use std::time::Duration;

use reqwest::{Client, Proxy};
use wiremock::matchers::path;
use wiremock::{Mock, MockServer, ResponseTemplate};

use super::{Downloader, Source};

/// Returns the downloader for `source` with `proxy` configured, as the proxy
/// variables of the environment do.
fn downloader(source: &str, proxy: &MockServer) -> Downloader {
    let _ = rustls::crypto::aws_lc_rs::default_provider().install_default();
    let source = Source::parse(source).expect("a source");

    Downloader::with_builder(&source, Duration::from_secs(30), || {
        Client::builder().proxy(Proxy::all(proxy.uri()).expect("proxy URL"))
    })
    .expect("the clients build")
}

/// Starts a source that redirects `/file` to `location`.
async fn redirecting(location: &str) -> MockServer {
    let server = MockServer::start().await;
    Mock::given(path("/file"))
        .respond_with(ResponseTemplate::new(302).insert_header("location", location))
        .mount(&server)
        .await;

    server
}

/// Asserts that `proxy` was asked for one tunnel, to `authority`.
async fn assert_tunnel(proxy: &MockServer, authority: &str) {
    let tunnels = proxy.received_requests().await.expect("requests");

    assert_eq!(tunnels.len(), 1);
    assert_eq!(tunnels[0].method.as_str(), "CONNECT");
    assert_eq!(tunnels[0].url.as_str(), authority);
}

#[tokio::test]
async fn a_loopback_source_is_reached_directly_past_a_configured_proxy() {
    // Arrange
    let proxy = MockServer::start().await;
    let source = redirecting("/moved").await;
    Mock::given(path("/moved"))
        .respond_with(ResponseTemplate::new(200).set_body_string("model"))
        .mount(&source)
        .await;
    let downloader = downloader(&source.uri(), &proxy);

    // Act
    let answer = downloader.get(&format!("{}/file", source.uri())).await;

    // Assert
    let body = answer.expect("the source's answer").text().await;
    assert_eq!(body.expect("the body"), "model");
    assert_eq!(proxy.received_requests().await.expect("requests").len(), 0);
}

#[tokio::test]
async fn an_https_source_is_reached_through_the_configured_proxy() {
    // Arrange
    let proxy = MockServer::start().await;
    let downloader = downloader("https://models.example", &proxy);

    // Act
    let answer = downloader.get("https://models.example/file").await;

    // Assert
    assert!(answer.is_err());
    assert_tunnel(&proxy, "models.example:443").await;
}

#[tokio::test]
async fn a_redirect_of_a_loopback_source_to_another_host_uses_the_configured_proxy() {
    // Arrange
    let proxy = MockServer::start().await;
    let source = redirecting("https://files.example/model").await;
    let downloader = downloader(&source.uri(), &proxy);

    // Act
    let answer = downloader.get(&format!("{}/file", source.uri())).await;

    // Assert
    assert!(answer.is_err());
    assert_tunnel(&proxy, "files.example:443").await;
}

#[tokio::test]
async fn plain_http_to_another_host_keeps_the_client_of_the_configured_proxy() {
    // Arrange
    let proxy = MockServer::start().await;
    let downloader = downloader("http://127.0.0.1:8080", &proxy);

    // Act
    let remote = downloader.client_for("http://files.example/model");
    let loopback = downloader.client_for("http://127.0.0.1:8080/model");

    // Assert
    assert!(std::ptr::eq(remote, &raw const downloader.client));
    assert!(std::ptr::eq(loopback, &raw const downloader.direct_client));
}
