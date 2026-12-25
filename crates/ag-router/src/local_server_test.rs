//! Local server client construction tests.

use wiremock::matchers::{header, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

use super::LocalServer;
use crate::http::test_support::FakeProxy;

#[test]
fn a_client_that_cannot_be_built_is_an_error_instead_of_a_panic() {
    // Arrange
    let builder = reqwest::Client::builder().use_preconfigured_tls(());

    // Act
    let error = LocalServer::with_builder("http://127.0.0.1:11434/v1", None, builder)
        .err()
        .expect("a client without usable TLS cannot be built");

    // Assert
    assert!(
        error
            .to_string()
            .starts_with("cannot build the HTTP client for model requests: "),
        "{error}"
    );
}

#[tokio::test]
async fn a_loopback_server_is_queried_directly_past_a_configured_proxy() {
    // Arrange
    let proxy = FakeProxy::start();
    let server = MockServer::start().await;
    Mock::given(path("/v1/models"))
        .and(header("authorization", "Bearer local-key"))
        .respond_with(
            ResponseTemplate::new(200).set_body_json(serde_json::json!({"data": [{"id": "qwen"}]})),
        )
        .mount(&server)
        .await;
    let local = LocalServer::with_builder(
        format!("{}/v1", server.uri()),
        Some("local-key".to_string()),
        proxy.client_builder(),
    )
    .expect("HTTP client builds");

    // Act
    let inventory = local.inventory().await.expect("the server's models");

    // Assert
    assert_eq!(inventory.models[0].id, "qwen");
    assert_eq!(proxy.request_lines(), Vec::<String>::new());
}

#[tokio::test]
async fn any_other_server_is_queried_through_the_configured_proxy() {
    // Arrange
    let proxy = FakeProxy::start();
    let local = LocalServer::with_builder("http://models.example/v1", None, proxy.client_builder())
        .expect("HTTP client builds");

    // Act
    let inventory = local.inventory().await;

    // Assert
    assert!(inventory.is_err());
    assert_eq!(
        proxy.request_lines(),
        [
            "GET http://models.example/api/tags HTTP/1.1",
            "GET http://models.example/v1/models HTTP/1.1",
        ]
    );
}
