//! Which GitHub APIs are reached past a configured proxy.

use reqwest::{Client, ClientBuilder, Proxy, StatusCode};
use wiremock::matchers::{header, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

use super::{Diff, GithubClient, GithubError, PullRequestHost as _, PullRequestRef};

/// The route of the sample pull request.
const PULL_ROUTE: &str = "/repos/octo-org/widgets/pulls/7";

/// Returns a client builder that sends everything through `proxy`, as the
/// proxy variables of the environment do.
fn through(proxy: &MockServer) -> ClientBuilder {
    Client::builder().proxy(Proxy::all(proxy.uri()).expect("proxy URL"))
}

/// Reads the diff of the sample pull request from the API at `api_url` with
/// `proxy` configured.
async fn diff(api_url: &str, proxy: &MockServer) -> Result<Diff, GithubError> {
    let client = GithubClient::with_builder(api_url, "test-token".to_owned(), through(proxy))
        .expect("a valid API URL");
    let pull_request = PullRequestRef {
        number: 7,
        owner: "octo-org".to_owned(),
        repository: "widgets".to_owned(),
    };

    client.diff(&pull_request).await
}

/// Starts an API that redirects the sample pull request to `location`.
async fn redirecting(location: &str) -> MockServer {
    let api = MockServer::start().await;
    Mock::given(path(PULL_ROUTE))
        .respond_with(ResponseTemplate::new(302).insert_header("location", location))
        .mount(&api)
        .await;

    api
}

#[tokio::test]
async fn a_loopback_api_and_its_redirects_get_the_token_directly_past_a_configured_proxy() {
    // Arrange
    let proxy = MockServer::start().await;
    let api = redirecting("/moved").await;
    Mock::given(path("/moved"))
        .and(header("authorization", "Bearer test-token"))
        .respond_with(ResponseTemplate::new(200).set_body_string("+line"))
        .expect(1)
        .mount(&api)
        .await;

    // Act
    let diff = diff(&api.uri(), &proxy).await;

    // Assert
    assert!(matches!(diff, Ok(Diff::Text(text)) if text == "+line"));
    assert_eq!(proxy.received_requests().await.expect("requests").len(), 0);
}

#[tokio::test]
async fn a_loopback_api_is_not_followed_to_another_host() {
    // Arrange
    let proxy = MockServer::start().await;
    let api = redirecting("https://github.example/moved").await;

    // Act
    let diff = diff(&api.uri(), &proxy).await;

    // Assert
    assert!(
        matches!(diff, Err(GithubError::Refused { status, .. }) if status == StatusCode::FOUND)
    );
    assert_eq!(proxy.received_requests().await.expect("requests").len(), 0);
}

#[tokio::test]
async fn an_https_api_is_reached_through_the_configured_proxy() {
    // Arrange
    let proxy = MockServer::start().await;

    // Act
    let diff = diff("https://github.example", &proxy).await;

    // Assert
    let tunnels = proxy.received_requests().await.expect("requests");
    assert!(matches!(diff, Err(GithubError::Unreachable { .. })));
    assert_eq!(tunnels.len(), 1);
    assert_eq!(tunnels[0].method.as_str(), "CONNECT");
    assert_eq!(tunnels[0].url.as_str(), "github.example:443");
}
