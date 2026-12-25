//! What a local model server's errors say: the server's origin and the kind
//! of failure, never the rest of its base URL.

use std::error::Error;
use std::fmt::Write as _;

use ag_router::{LocalServer, LocalServerError, ModelError, ProviderSpec, WireProtocol};
use serde_json::json;
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

/// Path of the endpoint, which no error repeats.
const ENDPOINT_PATH: &str = "/unnamed-path/v1";
/// What a refused base URL is told to be, by a query and by a model request.
const REQUIREMENT: &str =
    "base URL must be an absolute http(s) URL without credentials, query, or fragment";

/// Returns everything `error` can print: its message, its debug text, and
/// the messages of its sources.
fn printed(error: &LocalServerError) -> String {
    let mut text = format!("{error}\n{error:?}");
    let mut source = error.source();
    while let Some(cause) = source {
        let _ = write!(text, "\n{cause}");
        source = cause.source();
    }

    text
}

/// Returns the errors that listing models and reading a model's window end
/// with at `base_url`, or fails when one of them succeeds.
async fn errors(base_url: &str) -> Result<[LocalServerError; 3], Box<dyn Error>> {
    let server = LocalServer::new(base_url, Some("local-key".to_string()))?;
    let window = server.running_context_window("model").await;

    Ok([
        server.inventory().await.err().ok_or("a listing")?,
        server.running_model("model").await.err().ok_or("a model")?,
        window.err().ok_or("a window")?,
    ])
}

/// Asserts that `error` names `origin` once and nothing of the endpoint's
/// path.
fn assert_names_only(origin: &str, error: &LocalServerError) {
    let message = error.to_string();
    let printed = printed(error);

    assert_eq!(message.matches(origin).count(), 1, "{message}");
    assert!(!printed.contains("unnamed-path"), "{printed}");
    assert!(!printed.contains("local-key"), "{printed}");
}

#[tokio::test]
async fn a_base_url_a_model_request_refuses_is_refused_before_any_request() {
    // Arrange
    let server = MockServer::start().await;
    let address = server.address();
    let base_urls = [
        format!("http://unnamed-user@{address}/v1"),
        format!("http://unnamed-user:unnamed-word@{address}/v1"),
        format!("http://:unnamed-word@{address}/v1"),
        format!("http://{address}/v1?name=unnamed-query"),
        format!("http://{address}/v1#unnamed-fragment"),
        format!("unnamed-scheme://{address}/v1"),
        format!("unnamed-user:unnamed-word@{address}/v1"),
        "http://unnamed-user:unnamed-word@".to_string(),
    ];

    for base_url in base_urls {
        // Act
        let errors = errors(&base_url).await.expect("every query fails");
        let refusal =
            ProviderSpec::new("local", WireProtocol::ChatCompletions, base_url.as_str()).validate();

        // Assert
        for error in &errors {
            assert!(matches!(error, LocalServerError::InvalidBaseUrl));
            assert_eq!(error.to_string(), REQUIREMENT);
            assert!(!printed(error).contains("unnamed"), "{error:?}");
        }
        assert!(
            matches!(
                &refusal,
                Err(ModelError::InvalidProviderConfig { reason }) if reason == REQUIREMENT
            ),
            "{refusal:?}"
        );
    }
    let requests = server.received_requests().await.expect("recorded requests");
    assert!(requests.is_empty(), "{requests:?}");
}

#[tokio::test]
async fn an_unreachable_server_is_named_by_its_origin() {
    // Arrange: nothing can listen on port 0.
    let origin = "http://127.0.0.1:0";

    // Act
    let errors = errors(&format!("{origin}{ENDPOINT_PATH}"))
        .await
        .expect("every query fails");

    // Assert
    for error in &errors {
        assert!(matches!(error, LocalServerError::Request { .. }));
        assert_names_only(origin, error);
    }
}

#[tokio::test]
async fn a_server_answering_an_error_status_is_named_by_its_origin() {
    // Arrange
    let server = MockServer::start().await;

    // Act
    let errors = errors(&format!("{}{ENDPOINT_PATH}", server.uri()))
        .await
        .expect("every query fails");

    // Assert
    for error in &errors {
        assert_eq!(
            error.to_string(),
            format!("{} returned HTTP 404", server.uri())
        );
        assert_names_only(&server.uri(), error);
    }
}

#[tokio::test]
async fn a_server_answering_something_else_than_a_listing_is_named_by_its_origin() {
    // Arrange
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path(format!("{ENDPOINT_PATH}/models")))
        .respond_with(ResponseTemplate::new(200).set_body_string("<html>Sign in</html>"))
        .mount(&server)
        .await;

    // Act
    let errors = errors(&format!("{}{ENDPOINT_PATH}", server.uri()))
        .await
        .expect("every query fails");

    // Assert
    for error in &errors {
        assert!(matches!(error, LocalServerError::Request { .. }));
        assert_names_only(&server.uri(), error);
    }
}

#[tokio::test]
async fn a_failed_model_load_names_the_server_by_its_origin() {
    // Arrange: the model is not loaded, and loading it fails.
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/unnamed-path/api/ps"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"models": []})))
        .mount(&server)
        .await;
    let local_server = LocalServer::new(format!("{}{ENDPOINT_PATH}", server.uri()), None)
        .expect("local server builds");

    // Act
    let error = local_server
        .running_model("model")
        .await
        .expect_err("the model does not load");

    // Assert
    assert!(matches!(
        error,
        LocalServerError::Status { status: 404, .. }
    ));
    assert_names_only(&server.uri(), &error);
}
