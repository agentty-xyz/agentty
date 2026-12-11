//! `OpenAI`-compatible embeddings tests against an in-process server: the
//! request each constructor sends, ordering, batching, retries, failures, and
//! what no error or `Debug` output may carry.

use std::io::{Read as _, Write as _};
use std::net::{TcpListener, TcpStream};
use std::num::{NonZeroU32, NonZeroUsize};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use serde_json::{Value, json};
use wiremock::matchers::{bearer_token, body_json, method, path};
use wiremock::{Mock, MockServer, Request, ResponseTemplate};

use super::{COMPATIBLE_ID, MAX_BATCH_INPUTS, OpenAiEmbeddings, embedding_model, response_bound};
use crate::embedding::{EmbeddingError, EmbeddingProvider, EmbeddingRequest, EmbeddingRouter};
use crate::http::HttpTransport;
use crate::model::ModelError;
use crate::provider_spec::{ProviderSpec, WireProtocol};
use crate::retry::{Jitter, RetryNotice, RetryObserver, RetryPolicy};

const KEY: &str = "test-key-4f2a";
const SECRET_TEXT: &str = "quarterly numbers stay private";

fn nonzero(value: u32) -> NonZeroU32 {
    NonZeroU32::new(value).expect("fixture is not zero")
}

fn strings(texts: &[&str]) -> Vec<String> {
    texts.iter().map(ToString::to_string).collect()
}

/// A retry policy that waits no time between attempts.
fn quick_retries() -> RetryPolicy {
    RetryPolicy::default()
        .with_base_delay(Duration::ZERO)
        .with_jitter(Jitter::None)
}

/// A provider for the model `bge` served by `server`, whose vectors hold four
/// values, authenticated with [`KEY`].
fn compatible(server: &MockServer) -> OpenAiEmbeddings {
    OpenAiEmbeddings::compatible(
        format!("{}/v1", server.uri()),
        Some(KEY.to_string()),
        "bge",
        nonzero(4),
        nonzero(16),
    )
    .expect("valid provider")
    .with_retry(RetryPolicy::none())
}

/// The vector `echo` answers for `text`: its first byte, then zeros.
fn vector_of(text: &str) -> Vec<f32> {
    vec![text.bytes().next().map_or(0.0, f32::from), 0.0, 0.0, 0.0]
}

/// Answers each request with one vector per input, listed in reverse order,
/// reporting one input token per text.
fn echo(request: &Request) -> ResponseTemplate {
    let body: Value = request.body_json().expect("JSON body");
    let inputs = body["input"].as_array().expect("input array");
    let data: Vec<Value> = inputs
        .iter()
        .enumerate()
        .rev()
        .map(|(index, text)| {
            json!({
                "object": "embedding",
                "index": index,
                "embedding": vector_of(text.as_str().expect("text")),
            })
        })
        .collect();

    ResponseTemplate::new(200).set_body_json(json!({
        "object": "list",
        "data": data,
        "model": "bge",
        "usage": {"prompt_tokens": inputs.len(), "total_tokens": inputs.len()},
    }))
}

/// Starts a server answering every embeddings request with `echo`.
async fn echo_server() -> MockServer {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v1/embeddings"))
        .respond_with(echo)
        .mount(&server)
        .await;

    server
}

/// Starts a server answering every embeddings request with `response`.
async fn server_answering(response: ResponseTemplate) -> MockServer {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v1/embeddings"))
        .respond_with(response)
        .mount(&server)
        .await;

    server
}

fn body_of(request: &Request) -> Value {
    request.body_json().expect("JSON body")
}

async fn received(server: &MockServer) -> Vec<Request> {
    server.received_requests().await.expect("recorded requests")
}

#[tokio::test]
async fn openai_preset_sends_the_request_and_returns_vectors_in_input_order() {
    // Arrange
    let server = MockServer::start().await;
    let first = vec![0.25_f32; 1536];
    let second = vec![0.5_f32; 1536];
    Mock::given(method("POST"))
        .and(path("/v1/embeddings"))
        .and(bearer_token(KEY))
        .and(body_json(json!({
            "encoding_format": "float",
            "input": ["alpha", "bravo"],
            "model": "text-embedding-3-small",
        })))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "object": "list",
            "data": [
                {"object": "embedding", "index": 1, "embedding": second},
                {"object": "embedding", "index": 0, "embedding": first},
            ],
            "model": "text-embedding-3-small",
            "usage": {"prompt_tokens": 5, "total_tokens": 5},
        })))
        .expect(1)
        .mount(&server)
        .await;
    let provider = Arc::new(
        OpenAiEmbeddings::openai(
            format!("{}/v1", server.uri()),
            KEY,
            "text-embedding-3-small",
            None,
        )
        .expect("valid provider"),
    );
    let router = EmbeddingRouter::new([provider as Arc<dyn EmbeddingProvider>]);

    // Act
    let answer = router
        .embed(&EmbeddingRequest::new(
            "openai/text-embedding-3-small",
            ["alpha", "bravo"],
        ))
        .await
        .expect("embeds");

    // Assert
    assert_eq!(answer.vectors(), [first, second]);
    assert_eq!(answer.usage().input_tokens(), 5);
    assert_eq!(answer.usage().cost_micro_usd(), Some(1));
    assert_eq!(
        answer.model().stable_id(),
        "openai/text-embedding-3-small@1"
    );
}

#[test]
fn openai_models_are_named_and_priced() {
    // Arrange
    let models = [
        ("text-embedding-3-small", 1536, 20_000),
        ("text-embedding-3-large", 3072, 130_000),
        ("text-embedding-ada-002", 1536, 100_000),
    ];

    for (name, dimensions, price) in models {
        // Act
        let provider = OpenAiEmbeddings::openai("https://api.openai.com/v1", KEY, name, None)
            .expect("valid provider");

        // Assert
        let model = provider.model();
        assert_eq!(model.id(), format!("openai/{name}"));
        assert_eq!(model.dimensions().get(), dimensions);
        assert_eq!(model.max_input_tokens().get(), 8192);
        assert_eq!(model.price_micro_usd_per_million_tokens(), Some(price));
    }
}

#[tokio::test]
async fn shortened_vectors_are_requested_and_get_their_own_revision() {
    // Arrange
    let server = echo_server().await;
    let provider = OpenAiEmbeddings::openai(
        format!("{}/v1", server.uri()),
        KEY,
        "text-embedding-3-large",
        Some(nonzero(4)),
    )
    .expect("valid provider");

    // Act
    let answer = provider.embed(&strings(&["alpha"])).await.expect("embeds");

    // Assert
    assert_eq!(provider.model().dimensions().get(), 4);
    assert_eq!(
        provider.model().stable_id(),
        "openai/text-embedding-3-large@1-d4"
    );
    assert_eq!(answer.vectors().len(), 1);
    assert_eq!(body_of(&received(&server).await[0])["dimensions"], 4);
}

#[tokio::test]
async fn native_dimensions_are_not_requested() {
    // Arrange
    let server = echo_server().await;
    let provider = OpenAiEmbeddings::openai(
        format!("{}/v1", server.uri()),
        KEY,
        "text-embedding-3-small",
        Some(nonzero(1536)),
    )
    .expect("valid provider");

    // Act
    let _ = provider.embed(&strings(&["alpha"])).await;

    // Assert
    assert_eq!(provider.model().revision(), "1");
    assert!(
        body_of(&received(&server).await[0])
            .get("dimensions")
            .is_none()
    );
}

#[test]
fn openai_preset_rejects_what_openai_does_not_offer() {
    // Arrange
    let cases = [
        ("text-embedding-4", None),
        ("text-embedding-ada-002", Some(256)),
        ("text-embedding-3-small", Some(2000)),
    ];

    for (model, dimensions) in cases {
        // Act
        let error = OpenAiEmbeddings::openai(
            "https://api.openai.com/v1",
            KEY,
            model,
            dimensions.map(nonzero),
        )
        .expect_err("rejected");

        // Assert
        assert!(matches!(error, ModelError::InvalidProviderConfig { .. }));
    }
}

#[tokio::test]
async fn compatible_model_works_without_a_price_or_a_key() {
    // Arrange
    let server = echo_server().await;
    let provider = Arc::new(
        OpenAiEmbeddings::compatible(
            format!("{}/v1", server.uri()),
            None,
            "BAAI/bge-small",
            nonzero(4),
            nonzero(16),
        )
        .expect("valid provider"),
    );
    let router = EmbeddingRouter::new([provider as Arc<dyn EmbeddingProvider>]);

    // Act
    let answer = router
        .embed(&EmbeddingRequest::new(
            "openai-compatible/BAAI/bge-small",
            ["alpha"],
        ))
        .await
        .expect("embeds");

    // Assert
    assert_eq!(answer.vectors(), [vector_of("alpha")]);
    assert_eq!(answer.usage().cost_micro_usd(), None);
    let sent = received(&server).await;
    assert!(sent[0].headers.get("authorization").is_none());
    assert_eq!(body_of(&sent[0])["model"], "BAAI/bge-small");
    assert!(body_of(&sent[0]).get("dimensions").is_none());
}

#[tokio::test]
async fn compatible_provider_sends_its_key_header_and_dimensions_when_set() {
    // Arrange
    let server = echo_server().await;
    let provider = compatible(&server)
        .with_dimensions_parameter(true)
        .with_header("x-request-source", "tests")
        .expect("valid header");

    // Act
    let _ = provider.embed(&strings(&["alpha"])).await;

    // Assert
    let sent = received(&server).await;
    assert_eq!(
        sent[0]
            .headers
            .get("authorization")
            .map(|value| value.to_str().ok()),
        Some(Some(format!("Bearer {KEY}").as_str()))
    );
    assert_eq!(
        sent[0]
            .headers
            .get("x-request-source")
            .map(|value| value.to_str().ok()),
        Some(Some("tests"))
    );
    assert_eq!(body_of(&sent[0])["dimensions"], 4);
}

#[test]
fn price_and_revision_are_set_after_construction() {
    // Arrange
    let provider = OpenAiEmbeddings::compatible(
        "http://localhost:11434/v1",
        None,
        "bge",
        nonzero(4),
        nonzero(16),
    )
    .expect("valid provider");

    // Act
    let provider = provider
        .with_price_micro_usd_per_million_tokens(Some(7))
        .with_revision("2024-06")
        .expect("valid revision");

    // Assert
    assert_eq!(
        provider.model().stable_id(),
        "openai-compatible/bge@2024-06"
    );
    assert_eq!(
        provider.model().price_micro_usd_per_million_tokens(),
        Some(7)
    );
    assert!(matches!(
        provider.with_revision(" "),
        Err(ModelError::InvalidProviderConfig { .. })
    ));
}

#[test]
fn invalid_configuration_is_rejected_without_quoting_secrets() {
    // Arrange
    let compatible = |base_url: &str, key: Option<&str>, model: &str| {
        OpenAiEmbeddings::compatible(
            base_url,
            key.map(ToString::to_string),
            model,
            nonzero(4),
            nonzero(16),
        )
    };

    // Act
    let errors = [
        compatible("not a url", None, "bge"),
        compatible("https://user:hunter2@example.com/v1", None, "bge"),
        compatible("https://example.com/v1?key=hunter2", None, "bge"),
        compatible("https://example.com/v1", Some(" "), "bge"),
        compatible("https://example.com/v1", Some("two\nlines"), "bge"),
        compatible("https://example.com/v1", None, ""),
        compatible("https://example.com/v1", None, "two words"),
        compatible("https://example.com/v1", None, "name@revision"),
    ];

    // Assert
    for result in errors {
        let error = result.expect_err("rejected");
        assert!(matches!(error, ModelError::InvalidProviderConfig { .. }));
        assert!(!error.to_string().contains("hunter2"));
    }
    let provider = compatible("https://example.com/v1", None, "bge").expect("valid provider");
    assert!(
        provider
            .with_header("authorization", "Bearer other")
            .is_err()
    );
}

#[tokio::test]
async fn texts_are_batched_and_joined_in_input_order() {
    // Arrange
    let server = echo_server().await;
    let provider = compatible(&server).with_max_batch_inputs(NonZeroUsize::new(2).expect("two"));
    let texts = strings(&["alpha", "bravo", "charlie", "delta", "echo"]);

    // Act
    let answer = provider.embed(&texts).await.expect("embeds");

    // Assert
    let expected: Vec<Vec<f32>> = texts.iter().map(|text| vector_of(text)).collect();
    assert_eq!(answer.vectors(), expected);
    assert_eq!(answer.input_tokens(), 5);
    let inputs: Vec<Value> = received(&server)
        .await
        .iter()
        .map(|request| body_of(request)["input"].clone())
        .collect();
    assert_eq!(
        inputs,
        [
            json!(["alpha", "bravo"]),
            json!(["charlie", "delta"]),
            json!(["echo"]),
        ]
    );
}

#[tokio::test]
async fn no_texts_send_no_request() {
    // Arrange
    let server = echo_server().await;

    // Act
    let answer = compatible(&server).embed(&[]).await.expect("embeds");

    // Assert
    assert_eq!(answer.vectors().len(), 0);
    assert!(received(&server).await.is_empty());
}

#[tokio::test]
async fn shortened_presets_always_ask_for_their_dimensions() {
    // Arrange
    let server = echo_server().await;
    let provider = OpenAiEmbeddings::openai(
        format!("{}/v1", server.uri()),
        KEY,
        "text-embedding-3-small",
        Some(nonzero(4)),
    )
    .expect("valid provider")
    .with_dimensions_parameter(false);

    // Act
    let _ = provider.embed(&strings(&["alpha"])).await;

    // Assert
    assert_eq!(body_of(&received(&server).await[0])["dimensions"], 4);
}

#[tokio::test]
async fn bytes_of_text_bound_a_batch() {
    // Arrange
    let server = echo_server().await;
    let provider = compatible(&server);
    let large = |letter: &str, bytes: usize| letter.repeat(bytes);
    let texts = vec![
        "a".to_string(),
        large("b", 400_000),
        large("c", 200_000),
        large("d", 100_000),
        large("e", 100_000),
    ];

    // Act
    let answer = provider.embed(&texts).await.expect("embeds");

    // Assert
    assert_eq!(answer.vectors().len(), 5);
    let sizes: Vec<usize> = received(&server)
        .await
        .iter()
        .map(|request| body_of(request)["input"].as_array().map_or(0, Vec::len))
        .collect();
    assert_eq!(sizes, [1, 1, 2, 1]);
}

#[test]
fn response_size_bounds_the_batch() {
    // Arrange
    let large = OpenAiEmbeddings::openai(
        "https://api.openai.com/v1",
        KEY,
        "text-embedding-3-large",
        None,
    )
    .expect("valid provider");

    // Act
    let small = response_bound(nonzero(4));
    let big = response_bound(nonzero(3072));
    let bounded = large.with_max_batch_inputs(NonZeroUsize::new(5000).expect("nonzero"));

    // Assert
    assert_eq!(small, MAX_BATCH_INPUTS);
    assert!((1..MAX_BATCH_INPUTS).contains(&big));
    assert_eq!(bounded.batch_inputs, big);
    assert_eq!(response_bound(nonzero(u32::MAX)), 1);
}

#[tokio::test]
async fn rate_limit_is_waited_out_and_retried() {
    // Arrange
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v1/embeddings"))
        .respond_with(
            ResponseTemplate::new(429)
                .insert_header("retry-after", "0")
                .set_body_string("rate limit reached"),
        )
        .up_to_n_times(1)
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/v1/embeddings"))
        .respond_with(echo)
        .mount(&server)
        .await;
    let provider = compatible(&server).with_retry(quick_retries());

    // Act
    let answer = provider.embed(&strings(&["alpha"])).await.expect("embeds");

    // Assert
    assert_eq!(answer.vectors(), [vector_of("alpha")]);
    assert_eq!(received(&server).await.len(), 2);
}

#[tokio::test]
async fn rate_limit_without_retries_fails_with_its_status() {
    // Arrange
    let server = server_answering(ResponseTemplate::new(429).set_body_string("slow down")).await;
    let provider = compatible(&server);

    // Act
    let error = provider
        .embed(&strings(&[SECRET_TEXT]))
        .await
        .expect_err("fails");

    // Assert
    assert!(matches!(
        error,
        EmbeddingError::Provider { status: Some(429) }
    ));
    assert_eq!(error.http_status(), Some(429));
    assert_eq!(received(&server).await.len(), 1);
}

#[tokio::test]
async fn spent_quota_is_not_retried() {
    // Arrange
    let server = server_answering(
        ResponseTemplate::new(429).set_body_json(json!({"error": {"code": "insufficient_quota"}})),
    )
    .await;
    let provider = compatible(&server).with_retry(quick_retries());

    // Act
    let error = provider
        .embed(&strings(&["alpha"]))
        .await
        .expect_err("fails");

    // Assert
    assert_eq!(error.http_status(), Some(429));
    assert_eq!(received(&server).await.len(), 1);
}

#[tokio::test]
async fn server_errors_are_retried_under_the_policy() {
    // Arrange
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v1/embeddings"))
        .respond_with(ResponseTemplate::new(500))
        .up_to_n_times(1)
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/v1/embeddings"))
        .respond_with(echo)
        .mount(&server)
        .await;
    let notices = Arc::new(RecordedRetries::default());
    let provider = compatible(&server)
        .with_retry(quick_retries())
        .with_retry_observer(notices.clone());

    // Act
    let answer = provider.embed(&strings(&["alpha"])).await.expect("embeds");

    // Assert
    assert_eq!(answer.vectors().len(), 1);
    assert_eq!(notices.statuses(), [Some(500)]);
}

#[tokio::test]
async fn persistent_server_errors_fail_with_the_status_after_the_budget() {
    // Arrange
    let server = server_answering(ResponseTemplate::new(503)).await;
    let provider = compatible(&server).with_retry(quick_retries().with_max_attempts(2));

    // Act
    let error = provider
        .embed(&strings(&["alpha"]))
        .await
        .expect_err("fails");

    // Assert
    assert!(matches!(
        error,
        EmbeddingError::Provider { status: Some(503) }
    ));
    assert_eq!(received(&server).await.len(), 2);
}

#[tokio::test]
async fn failures_carry_neither_the_text_nor_the_key() {
    // Arrange
    let server = server_answering(
        ResponseTemplate::new(401).set_body_string(format!("bad key {KEY} for {SECRET_TEXT}")),
    )
    .await;
    let provider = compatible(&server);

    // Act
    let error = provider
        .embed(&strings(&[SECRET_TEXT]))
        .await
        .expect_err("fails");

    // Assert
    let shown = format!("{error} {error:?} {provider:?}");
    assert_eq!(error.http_status(), Some(401));
    assert!(!shown.contains(KEY));
    assert!(!shown.contains(SECRET_TEXT));
    assert!(shown.contains("openai-compatible/bge@1"));
}

#[tokio::test]
async fn malformed_answers_are_invalid_responses() {
    // Arrange
    let vector = vec![0.0_f32; 4];
    let bodies = [
        "not json".to_string(),
        "{}".to_string(),
        json!({"data": [{"embedding": "AAAA", "index": 0}]}).to_string(),
        json!({"data": [{"embedding": vector, "index": -1}]}).to_string(),
        json!({"data": []}).to_string(),
        json!({"data": [{"embedding": vector, "index": 0}, {"embedding": vector, "index": 0}]})
            .to_string(),
        json!({"data": [{"embedding": vector, "index": 0}, {"embedding": vector, "index": 5}]})
            .to_string(),
    ];

    for body in bodies {
        let server = server_answering(
            ResponseTemplate::new(200).set_body_raw(body.clone(), "application/json"),
        )
        .await;
        let provider = compatible(&server);

        // Act
        let error = provider
            .embed(&strings(&["alpha", "bravo"]))
            .await
            .expect_err("fails");

        // Assert
        assert!(
            matches!(error, EmbeddingError::InvalidResponse),
            "{body} gave {error:?}"
        );
    }
}

#[tokio::test]
async fn vectors_of_the_wrong_length_are_rejected_by_the_router() {
    // Arrange
    let server = server_answering(ResponseTemplate::new(200).set_body_json(json!({
        "data": [{"embedding": [0.5, 0.5], "index": 0}],
        "usage": {"prompt_tokens": 1},
    })))
    .await;
    let provider = Arc::new(compatible(&server));
    let router = EmbeddingRouter::new([provider as Arc<dyn EmbeddingProvider>]);

    // Act
    let error = router
        .embed(&EmbeddingRequest::new("openai-compatible/bge", ["alpha"]))
        .await
        .expect_err("fails");

    // Assert
    assert!(matches!(error, EmbeddingError::InvalidResponse));
}

#[tokio::test]
async fn an_answer_without_usage_counts_no_tokens() {
    // Arrange
    let server = server_answering(ResponseTemplate::new(200).set_body_json(json!({
        "data": [{"embedding": [1.0, 0.0, 0.0, 0.0], "index": 0}],
    })))
    .await;
    let provider = compatible(&server);

    // Act
    let answer = provider.embed(&strings(&["alpha"])).await.expect("embeds");

    // Assert
    assert_eq!(answer.input_tokens(), 0);
}

#[tokio::test]
async fn redirects_are_not_followed() {
    // Arrange
    let target = MockServer::start().await;
    let server = server_answering(
        ResponseTemplate::new(307)
            .insert_header("location", format!("{}/v1/embeddings", target.uri())),
    )
    .await;
    let provider = compatible(&server).with_retry(quick_retries());

    // Act
    let error = provider
        .embed(&strings(&["alpha"]))
        .await
        .expect_err("fails");

    // Assert
    assert_eq!(error.http_status(), Some(307));
    assert!(received(&target).await.is_empty());
    assert_eq!(received(&server).await.len(), 1);
}

/// Starts a server rejecting a request as over the model's window when it
/// holds a text named in `overflowing` or, with none named, several texts,
/// and a request with the text `boom` as unavailable.
async fn overflow_server(overflowing: &'static [&'static str]) -> MockServer {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v1/embeddings"))
        .respond_with(move |request: &Request| {
            let body = body_of(request);
            let inputs = body["input"].as_array().expect("input array");
            let has = |name: &str| inputs.iter().any(|text| text == name);
            if has("boom") {
                ResponseTemplate::new(503)
            } else if overflowing.iter().any(|name| has(name))
                || (overflowing.is_empty() && inputs.len() > 1)
            {
                ResponseTemplate::new(400).set_body_json(json!({"error": {
                    "message": "This model's maximum context length is 16 tokens",
                }}))
            } else {
                echo(request)
            }
        })
        .mount(&server)
        .await;

    server
}

#[tokio::test]
async fn a_text_over_the_models_window_is_found_by_halving_the_batch() {
    // Arrange
    let server = overflow_server(&["too long"]).await;

    // Act
    let single = compatible(&server)
        .embed(&strings(&["too long"]))
        .await
        .expect_err("fails");
    let batched = compatible(&server)
        .embed(&strings(&["alpha", "bravo", "too long", "delta", "echo"]))
        .await
        .expect_err("fails");
    let first = compatible(&server)
        .embed(&strings(&["too long", "alpha", "bravo"]))
        .await
        .expect_err("fails");

    let last = compatible(&server)
        .embed(&strings(&["alpha", "too long"]))
        .await
        .expect_err("fails");

    // Assert
    for (error, index) in [(single, 0), (batched, 2), (first, 0), (last, 1)] {
        assert!(
            matches!(
                error,
                EmbeddingError::InputTooLong { index: found, max_input_tokens: 16, .. } if found == index
            ),
            "{error:?}"
        );
    }
}

#[tokio::test]
async fn a_rejected_batch_whose_texts_pass_one_by_one_fails_with_the_status() {
    // Arrange
    let server = overflow_server(&[]).await;
    let provider = compatible(&server);

    // Act
    let error = provider
        .embed(&strings(&["alpha", "bravo", "charlie"]))
        .await
        .expect_err("fails");

    // Assert
    assert_eq!(error.http_status(), Some(400));
}

#[tokio::test]
async fn other_failures_while_locating_a_text_end_the_search() {
    // Arrange
    let server = overflow_server(&["alpha"]).await;
    let boom_last = strings(&["delta", "boom"]);
    let boom_first = strings(&["boom", "alpha", "delta", "echo"]);

    // Act
    let last = compatible(&server)
        .embed(&boom_last)
        .await
        .expect_err("fails");
    let first = compatible(&server)
        .embed(&boom_first)
        .await
        .expect_err("fails");

    // Assert
    assert_eq!(last.http_status(), Some(503));
    assert_eq!(first.http_status(), Some(503));
}

/// Starts a server on a local port that answers its first `broken`
/// connections with response headers and half a body, then hangs up, and
/// every later connection with a whole answer. Returns its base URL.
fn server_hanging_up(broken: usize) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
    let address = listener.local_addr().expect("address");
    std::thread::spawn(move || {
        let body =
            r#"{"data":[{"embedding":[1.0,0.0,0.0,0.0],"index":0}],"usage":{"prompt_tokens":1}}"#;
        for (index, stream) in listener.incoming().enumerate() {
            let mut stream = stream.expect("connection");
            read_request(&mut stream);
            let (length, sent) = if index < broken {
                (body.len() + 100, &body[..20])
            } else {
                (body.len(), body)
            };
            let head = format!(
                "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: \
                 {length}\r\n\r\n"
            );
            let _ = stream.write_all(head.as_bytes());
            let _ = stream.write_all(sent.as_bytes());
        }
    });

    format!("http://{address}/v1")
}

/// Reads one HTTP request with a body from `stream`.
fn read_request(stream: &mut TcpStream) {
    let mut request = Vec::new();
    let mut buffer = [0; 1_024];
    loop {
        let read = stream.read(&mut buffer).expect("read");
        request.extend_from_slice(&buffer[..read]);
        let text = String::from_utf8_lossy(&request);
        let Some((head, body)) = text.split_once("\r\n\r\n") else {
            continue;
        };
        let length = head
            .lines()
            .filter_map(|line| line.split_once(':'))
            .find(|(name, _)| name.eq_ignore_ascii_case("content-length"))
            .and_then(|(_, value)| value.trim().parse::<usize>().ok())
            .unwrap_or_default();
        if body.len() >= length {
            return;
        }
    }
}

#[tokio::test]
async fn an_interrupted_answer_is_requested_again_under_the_retry_budget() {
    // Arrange
    let base_url = server_hanging_up(1);
    let provider = |retry| {
        OpenAiEmbeddings::compatible(&base_url, None, "bge", nonzero(4), nonzero(16))
            .expect("valid provider")
            .with_retry(retry)
    };

    // Act
    let retried = provider(quick_retries())
        .embed(&strings(&["alpha"]))
        .await
        .expect("embeds");
    let base_url_without_retries = server_hanging_up(1);
    let abandoned = OpenAiEmbeddings::compatible(
        &base_url_without_retries,
        None,
        "bge",
        nonzero(4),
        nonzero(16),
    )
    .expect("valid provider")
    .with_retry(RetryPolicy::none())
    .embed(&strings(&["alpha"]))
    .await
    .expect_err("fails");

    // Assert
    assert_eq!(retried.vectors(), [[1.0, 0.0, 0.0, 0.0]]);
    assert!(matches!(
        abandoned,
        EmbeddingError::Provider { status: None }
    ));
}

#[tokio::test]
async fn an_unreachable_server_fails_without_a_status() {
    // Arrange
    let address = TcpListener::bind("127.0.0.1:0")
        .expect("bind")
        .local_addr()
        .expect("address");
    let provider = OpenAiEmbeddings::compatible(
        format!("http://{address}/v1"),
        None,
        "bge",
        nonzero(4),
        nonzero(16),
    )
    .expect("valid provider")
    .with_retry(RetryPolicy::none());

    // Act
    let error = provider
        .embed(&strings(&["alpha"]))
        .await
        .expect_err("fails");

    // Assert
    assert!(matches!(error, EmbeddingError::Provider { status: None }));
}

/// Remembers the status of each retry it is told about.
#[derive(Default)]
struct RecordedRetries {
    notices: Mutex<Vec<RetryNotice>>,
}

impl RecordedRetries {
    fn statuses(&self) -> Vec<Option<u16>> {
        self.notices
            .lock()
            .expect("notices lock")
            .iter()
            .map(|notice| notice.status)
            .collect()
    }
}

#[async_trait]
impl RetryObserver for RecordedRetries {
    async fn retrying(&self, notice: RetryNotice) {
        self.notices.lock().expect("notices lock").push(notice);
    }
}

#[test]
fn a_client_that_cannot_be_built_is_a_provider_configuration_error() {
    // Arrange
    let spec = ProviderSpec::new(
        COMPATIBLE_ID,
        WireProtocol::ChatCompletions,
        "http://127.0.0.1:1/v1",
    );
    let model = embedding_model(
        format!("{COMPATIBLE_ID}/bge"),
        "1".to_string(),
        nonzero(4),
        nonzero(16),
    )
    .expect("valid model");
    let unavailable = HttpTransport::with_builder(
        reqwest::Client::builder().use_preconfigured_tls(()),
        Duration::from_secs(1),
    );

    // Act
    let error = OpenAiEmbeddings::build_over(spec, model, "bge", false, unavailable)
        .expect_err("an unbuildable client fails construction");

    // Assert
    assert!(
        matches!(&error, ModelError::InvalidProviderConfig { reason }
            if reason.starts_with("cannot build the HTTP client for model requests: ")),
        "{error}"
    );
}
