//! One rule for every base URL a key goes to: `https`, or plain `http` on
//! this machine. Without a key, plain `http` goes anywhere.

use std::error::Error;
use std::sync::Arc;

use ag_router::chatgpt::{ChatGptAuthError, ChatGptLogin};
use ag_router::{
    Auth, CredentialSource, InvalidBaseUrl, LocalServer, LocalServerError, ModelError,
    ProviderSpec, WireProtocol,
};
use async_trait::async_trait;
use serde_json::json;
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

/// What a refused base URL is told to be.
const REQUIREMENT: &str = "base URL must use https or a loopback address when a key goes with it";

/// Sign-in whose token no test here asks for.
struct UnusedSignIn;

#[async_trait]
impl CredentialSource for UnusedSignIn {
    async fn bearer_token(&self) -> Result<String, Box<dyn Error + Send + Sync>> {
        Err("no request is sent".into())
    }
}

/// Returns every way a request can carry a key.
fn keys() -> [Auth; 3] {
    [
        Auth::Bearer("made-up".to_string()),
        Auth::Header {
            name: "api-key".to_string(),
            value: "made-up".to_string(),
        },
        Auth::Credential(Arc::new(UnusedSignIn)),
    ]
}

fn validate(base_url: &str, auth: Auth) -> Result<(), ModelError> {
    ProviderSpec::new("custom", WireProtocol::ChatCompletions, base_url)
        .with_auth(auth)
        .validate()
}

/// Returns the address of `server` in a form that reaches it but is no
/// loopback address.
fn beyond_loopback(server: &MockServer) -> String {
    format!("http://0.0.0.0:{}/v1", server.address().port())
}

#[test]
fn a_specification_with_a_key_needs_https_or_loopback() {
    for auth in keys() {
        // Act
        let https = validate("https://models.example/v1", auth.clone());
        let loopback = validate("http://127.0.0.1:8080/v1", auth.clone());
        let refusal = validate("http://models.example/v1", auth);

        // Assert
        assert!(https.is_ok(), "{https:?}");
        assert!(loopback.is_ok(), "{loopback:?}");
        assert!(
            matches!(
                &refusal,
                Err(ModelError::InvalidProviderConfig { reason }) if reason == REQUIREMENT
            ),
            "{refusal:?}"
        );
    }
}

#[test]
fn a_specification_without_a_key_takes_plain_http_anywhere() {
    // Act
    let validated = validate("http://models.example/v1", Auth::None);

    // Assert
    assert!(validated.is_ok(), "{validated:?}");
}

#[tokio::test]
async fn a_local_server_is_queried_beyond_loopback_only_without_a_key() {
    // Arrange
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/v1/models"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"data": [{"id": "model"}]})))
        .mount(&server)
        .await;
    let base_url = beyond_loopback(&server);
    let keyed = LocalServer::new(base_url.as_str(), Some("made-up".to_string()))
        .expect("local server builds");
    let keyless = LocalServer::new(base_url.as_str(), None).expect("local server builds");

    // Act
    let refusals = [
        keyed.inventory().await.err(),
        keyed.running_model("model").await.err(),
        keyed.running_context_window("model").await.err(),
    ];
    let requests = server.received_requests().await.expect("recorded requests");
    let inventory = keyless.inventory().await.expect("a listing");

    // Assert
    for refusal in refusals {
        let refusal = refusal.expect("a keyed query is refused");
        assert!(matches!(refusal, LocalServerError::CleartextKey));
        assert_eq!(refusal.to_string(), REQUIREMENT);
    }
    assert!(requests.is_empty(), "{requests:?}");
    assert_eq!(inventory.models.len(), 1);
}

#[tokio::test]
async fn a_local_server_query_follows_no_redirect() {
    // Arrange
    let target = MockServer::start().await;
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .respond_with(
            ResponseTemplate::new(307)
                .insert_header("location", format!("{}/v1/models", target.uri()).as_str()),
        )
        .mount(&server)
        .await;
    let keyed = LocalServer::new(format!("{}/v1", server.uri()), Some("made-up".to_string()))
        .expect("local server builds");

    // Act
    let error = keyed
        .inventory()
        .await
        .expect_err("a redirect is not followed");

    // Assert
    assert!(
        matches!(error, LocalServerError::Status { status: 307, .. }),
        "{error:?}"
    );
    let requests = target.received_requests().await.expect("recorded requests");
    assert!(requests.is_empty(), "{requests:?}");
}

#[tokio::test]
async fn a_sign_in_sends_no_code_to_a_refused_authorization_server() {
    // Arrange
    let server = MockServer::start().await;
    let login = ChatGptLogin::new("http://127.0.0.1:1455/auth/callback", None)
        .with_issuer(beyond_loopback(&server));
    let url = url::Url::parse(&login.authorize_url()).expect("authorize URL");
    let state = url
        .query_pairs()
        .find_map(|(name, value)| (name == "state").then(|| value.into_owned()))
        .expect("state");

    // Act
    let refusal = login
        .finish(&format!("state={state}&code=made-up&client_id=client"))
        .await
        .expect_err("the exchange is refused");

    // Assert
    assert!(matches!(
        refusal,
        ChatGptAuthError::InvalidIssuer(InvalidBaseUrl::CleartextKey)
    ));
    assert!(!refusal.to_string().contains("0.0.0.0"), "{refusal}");
    let requests = server.received_requests().await.expect("recorded requests");
    assert!(requests.is_empty(), "{requests:?}");
}
