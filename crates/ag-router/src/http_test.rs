//! HTTP transport tests for body limits, error classification, timeouts, and
//! the default policy's connection and rate-limit retries.

use std::io;
use std::io::{Read as _, Write as _};
use std::net::TcpListener;
use std::time::Duration;

use reqwest::header::{AUTHORIZATION, HeaderMap, HeaderValue};
use serde_json::Value;
use wiremock::matchers::header;
use wiremock::{Mock, MockServer, ResponseTemplate};

use super::test_support::{FakeProxy, PostJson as _, serve_chunked, serve_chunked_status};
use super::{
    BodyTimedOut, ERROR_BODY_LIMIT_BYTES, HttpTransport, ProviderRequest, RequestBound, RetryClock,
    RetryCount, SUCCESS_BODY_LIMIT_BYTES, TransportError, append_success_chunk,
    has_context_overflow_marker, is_quota_exceeded, stream_failure_status,
};
use crate::model;
use crate::retry::RetryPolicy;

const REQUEST_TIMEOUT: Duration = Duration::from_mins(3);
/// Rate-limit retries a fixture server answers before it reports a reset
/// too far ahead to wait for.
const RATE_LIMIT_RETRIES: usize = 2;

/// Returns a production transport whose retries do not wait.
fn transport(request_timeout: Duration) -> HttpTransport {
    HttpTransport {
        clock: RetryClock {
            sleep: |_| tokio::time::sleep(Duration::ZERO),
            ..RetryClock::system()
        },
        ..HttpTransport::with_builder(reqwest::Client::builder, request_timeout)
            .expect("HTTP client builds")
    }
}

/// Returns an authenticated request with an empty body to `address`.
fn request(address: std::net::SocketAddr) -> ProviderRequest {
    let mut headers = HeaderMap::new();
    headers.insert(AUTHORIZATION, HeaderValue::from_static("Bearer test-key"));

    ProviderRequest::new(headers, format!("http://{address}"), serde_json::json!({}))
}

/// Returns a request to `address` whose query and `api-key` header carry
/// secrets, as a gateway's may.
fn gateway_request(address: std::net::SocketAddr) -> ProviderRequest {
    let mut headers = HeaderMap::new();
    headers.insert("api-key", HeaderValue::from_static("header-secret"));

    ProviderRequest::new(
        headers,
        format!("http://{address}/v1?key=query-secret"),
        serde_json::json!({}),
    )
}

/// Returns the display of `error` and every source, joined by `: `.
fn error_chain(error: &(dyn std::error::Error + 'static)) -> String {
    let mut chain = error.to_string();
    let mut source = error.source();
    while let Some(error) = source {
        chain.push_str(": ");
        chain.push_str(&error.to_string());
        source = error.source();
    }

    chain
}

#[tokio::test]
async fn refuses_a_redirect_so_secrets_never_reach_its_target() {
    // Arrange
    let target = TcpListener::bind("127.0.0.1:0").expect("target listener should bind");
    let target_address = target
        .local_addr()
        .expect("target listener should have an address");
    let response = format!(
        "HTTP/1.1 308 Permanent Redirect\r\nLocation: http://{target_address}/v1\r\n\
         Content-Length: 0\r\nConnection: close\r\n\r\n"
    );
    let (address, server) = serve_once(response.into_bytes());
    let client = transport(Duration::from_secs(5));

    // Act
    let result = client.post_json::<Value>(&gateway_request(address)).await;
    server.await.expect("server should finish");

    // Assert
    let error = result.expect_err("a redirect must fail");
    assert!(
        matches!(error, TransportError::Redirected(status) if status.as_u16() == 308),
        "{error:?}"
    );
    target
        .set_nonblocking(true)
        .expect("target listener should poll without blocking");
    assert_eq!(
        target.accept().map(drop).map_err(|error| error.kind()),
        Err(io::ErrorKind::WouldBlock),
        "the redirect target must receive no request"
    );
    let model_error = error.into_model_error("Gateway", &[]);
    assert_eq!(model_error.http_status(), Some(308));
    assert_eq!(model_error.error_class(), model::ErrorClass::Provider);
    assert!(!error_chain(&model_error).contains(&target_address.to_string()));
}

#[tokio::test]
async fn transport_failures_never_name_the_url() {
    // Arrange: nothing can listen on port 0, whereas another test's server
    // can take a port freed after binding.
    let unreachable = std::net::SocketAddr::from(([127, 0, 0, 1], 0));
    let body = "{\"partial\":";
    let truncated = format!(
        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len() + 10
    );
    let (address, server) = serve_once(truncated.into_bytes());
    let client = transport(REQUEST_TIMEOUT);

    // Act
    let connection_error = client
        .post_json::<Value>(&gateway_request(unreachable))
        .await
        .map(drop)
        .expect_err("a failed connection must fail");
    let chunk_error = client
        .post_json::<Value>(&gateway_request(address))
        .await
        .map(drop)
        .expect_err("a body cut short must fail");
    server.await.expect("server should finish");

    // Assert
    for error in [connection_error, chunk_error] {
        assert!(matches!(error, TransportError::Transport(_)), "{error:?}");
        let chain = error_chain(&error);
        assert!(!chain.contains("query-secret"), "{chain}");
        assert!(!chain.contains("header-secret"), "{chain}");
    }
}

#[test]
fn rejects_success_chunk_that_exceeds_remaining_capacity() {
    // Arrange
    let mut body = vec![0; SUCCESS_BODY_LIMIT_BYTES - 1];

    // Act
    let error = append_success_chunk(&mut body, &[0, 1])
        .expect_err("chunk exceeding the limit should fail");

    // Assert
    assert!(matches!(error, TransportError::ResponseBodyTooLarge));
}

#[test]
fn wraps_transport_error_with_its_source() {
    // Arrange
    let source = io::Error::other("connection reset");

    // Act
    let error = TransportError::transport(source);

    // Assert
    assert_eq!(
        error.to_string(),
        "model API transport failed: connection reset"
    );
    assert_eq!(
        std::error::Error::source(&error)
            .expect("transport failure should retain its source")
            .to_string(),
        "connection reset"
    );
}

#[test]
fn normalizes_transport_error_classification() {
    // Arrange
    let transport_error = TransportError::transport(io::Error::other("offline"));
    let oversized = TransportError::ResponseBodyTooLarge;
    let invalid = TransportError::InvalidResponse(
        serde_json::from_str::<Value>("{").expect_err("truncated JSON should fail"),
    );

    // Act
    let error = transport_error.into_model_error("Provider", &[]);
    let oversized = oversized.into_model_error("Provider", &[]);
    let invalid = invalid.into_model_error("Provider", &[]);

    // Assert
    assert_eq!(error.error_class(), model::ErrorClass::Transport);
    assert_eq!(error.http_status(), None);
    assert_eq!(
        error.to_string(),
        "model request failed: model API transport failed: offline"
    );
    assert_eq!(oversized.error_class(), model::ErrorClass::ResponseTooLarge);
    assert_eq!(
        invalid.error_class(),
        model::ErrorClass::InvalidProviderResponse
    );
    assert_eq!(error.retry_after(), None);
    assert!(!error.is_quota_exceeded());
    assert_eq!(oversized.retry_after(), None);
}

#[test]
fn recognizes_a_spent_quota_by_status_and_rate_limit_body() {
    // Arrange
    let cases = [
        (reqwest::StatusCode::PAYMENT_REQUIRED, "", true),
        (
            reqwest::StatusCode::TOO_MANY_REQUESTS,
            r#"{"error":{"code":"insufficient_quota"}}"#,
            true,
        ),
        (
            reqwest::StatusCode::TOO_MANY_REQUESTS,
            "You Exceeded Your Current Quota, please check your plan",
            true,
        ),
        (
            reqwest::StatusCode::TOO_MANY_REQUESTS,
            r#"{"error":{"type":"exceeded_current_quota_error"}}"#,
            true,
        ),
        (reqwest::StatusCode::TOO_MANY_REQUESTS, "slow down", false),
        (
            reqwest::StatusCode::FORBIDDEN,
            r#"{"error":{"code":"insufficient_quota"}}"#,
            false,
        ),
    ];

    for (status, body, expected) in cases {
        // Act
        let quota_exceeded = is_quota_exceeded(status, body);

        // Assert
        assert_eq!(quota_exceeded, expected, "{status} {body}");
    }
}

#[tokio::test]
async fn keeps_the_retry_after_of_an_unsuccessful_response() {
    // Arrange
    let response = b"HTTP/1.1 503 Service Unavailable\r\n\
                     Content-Length: 4\r\n\
                     Retry-After: 7\r\n\
                     Connection: close\r\n\r\n\
                     busy"
        .to_vec();
    let (address, server) = serve_once(response);
    let client = transport(REQUEST_TIMEOUT);
    let request = request(address).with_retry(RetryPolicy::none(), None);

    // Act
    let result = client.post_json::<Value>(&request).await;
    server.await.expect("server should finish");
    let error = result
        .expect_err("HTTP error should fail")
        .into_model_error("Provider", &[]);
    let wrapped = error.with_metadata(model::CompletionMetadata::new("stop"));

    // Assert
    assert_eq!(wrapped.http_status(), Some(503));
    assert_eq!(wrapped.retry_after(), Some(Duration::from_secs(7)));
    assert!(!wrapped.is_quota_exceeded());
}

#[tokio::test]
async fn reports_a_spent_quota_rate_limit_without_retrying() {
    // Arrange
    let body = r#"{"error":{"code":"insufficient_quota"}}"#;
    let response = format!(
        "HTTP/1.1 429 Too Many Requests\r\nContent-Length: {}\r\nRetry-After: 0\r\nConnection: \
         close\r\n\r\n{body}",
        body.len()
    )
    .into_bytes();
    let (address, server) = serve_once(response);
    let client = transport(REQUEST_TIMEOUT);

    // Act
    let result = client.post_json::<Value>(&request(address)).await;
    server.await.expect("server should finish");
    let error = result
        .expect_err("HTTP error should fail")
        .into_model_error("Provider", &[]);

    // Assert
    assert_eq!(error.http_status(), Some(429));
    assert!(error.is_quota_exceeded());
}

/// Serves one raw HTTP response to the first request on a local listener.
fn serve_once(response: Vec<u8>) -> (std::net::SocketAddr, tokio::task::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").expect("listener should bind");
    let address = listener
        .local_addr()
        .expect("listener should have an address");
    let server = tokio::task::spawn_blocking(move || {
        let (mut stream, _) = listener.accept().expect("server should accept a request");
        let mut request = [0; 2_048];
        assert!(
            stream
                .read(&mut request)
                .expect("server should read request")
                > 0
        );
        let _ = stream.write_all(&response);
    });

    (address, server)
}

#[tokio::test]
async fn truncates_an_oversized_error_body_summary() {
    // Arrange
    let body = "word ".repeat(ERROR_BODY_LIMIT_BYTES);
    let response = format!(
        "HTTP/1.1 400 Bad Request\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    let (address, server) = serve_once(response.into_bytes());
    let client = transport(REQUEST_TIMEOUT);

    // Act
    let result = client.post_json::<Value>(&request(address)).await;
    server.await.expect("server should finish");

    // Assert
    let error = result.expect_err("HTTP error should fail");
    assert!(
        matches!(
            &error,
            TransportError::Http { body, status, .. }
                if *status == reqwest::StatusCode::BAD_REQUEST
                    && body.starts_with("word word")
                    && body.ends_with(" ...")
                    && body.len() <= ERROR_BODY_LIMIT_BYTES + 4
        ),
        "{error:?}"
    );
}

#[tokio::test]
async fn rejects_a_success_body_whose_declared_length_exceeds_the_limit() {
    // Arrange
    let response = format!(
        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        SUCCESS_BODY_LIMIT_BYTES + 1
    );
    let (address, server) = serve_once(response.into_bytes());
    let client = transport(REQUEST_TIMEOUT);

    // Act
    let result = client.post_json::<Value>(&request(address)).await;
    server.await.expect("server should finish");

    // Assert
    assert!(matches!(result, Err(TransportError::ResponseBodyTooLarge)));
}

#[test]
fn context_overflow_markers_match_case_insensitively() {
    // Arrange
    let shared = "Error code: CONTEXT_LENGTH_EXCEEDED";
    let provider = "Your input Exceeds The Context Window of this model";

    // Act / Assert
    assert!(has_context_overflow_marker(shared, &[]));
    assert!(has_context_overflow_marker(
        provider,
        &["exceeds the context window".to_string()]
    ));
    assert!(!has_context_overflow_marker(provider, &[]));
}

#[test]
fn stream_failures_classify_by_their_code_and_message() {
    // Arrange
    let failure = |code: Option<&str>| TransportError::StreamFailed {
        code: code.map(str::to_string),
        kind: None,
        message: Some("try later".to_string()),
        status: None,
        usage: None,
    };

    // Act
    let description = failure(None).to_string();
    let overflow = failure(Some("context_length_exceeded")).into_model_error("Gateway", &[]);
    let unknown = failure(None).into_model_error("Gateway", &[]);

    // Assert
    assert_eq!(description, "model API stream reported a failure");
    assert!(overflow.is_context_overflow());
    assert_eq!(unknown.error_class(), model::ErrorClass::Provider);
    assert_eq!(unknown.http_status(), None);
    assert!(unknown.metadata().is_none());
    assert!(error_chain(&unknown).contains("Gateway response failed with `unknown`: try later"));
}

#[test]
fn stream_failure_names_stand_for_the_status_of_a_transient_failure() {
    // Arrange
    let cases = [
        ((Some("504"), None), Some(504)),
        ((Some("429"), None), Some(429)),
        ((Some("529"), None), Some(529)),
        ((Some("rate_limit_exceeded"), None), Some(429)),
        ((Some("server_error"), None), Some(500)),
        ((None, Some("overloaded_error")), Some(529)),
        // A code decides alone, so a transient type never overrides it.
        ((Some("unlisted"), Some("timeout")), None),
        ((Some("400"), Some("api_error")), None),
        (
            (Some("content_policy_violation"), Some("server_error")),
            None,
        ),
        ((Some("400"), Some("invalid_request_error")), None),
        ((Some("content_policy_violation"), None), None),
        ((None, None), None),
    ];

    for ((code, kind), expected) in cases {
        // Act
        let status = stream_failure_status(code, kind).map(|status| status.as_u16());

        // Assert
        assert_eq!(status, expected, "{code:?} {kind:?}");
    }
}

#[test]
fn a_stream_failure_type_is_read_for_quota_and_overflow_markers() {
    // Arrange
    let failure = |code: &str, kind: &str, status: Option<u16>| TransportError::StreamFailed {
        code: Some(code.to_string()),
        kind: Some(kind.to_string()),
        message: Some("out of credits".to_string()),
        status: status.and_then(|status| reqwest::StatusCode::from_u16(status).ok()),
        usage: None,
    };

    // Act
    let quota = failure("429", "insufficient_quota", Some(429)).into_model_error("Gateway", &[]);
    let overflow = failure("400", "context_length_exceeded", None).into_model_error("Gateway", &[]);
    let named = TransportError::StreamFailed {
        code: None,
        kind: Some("server_error".to_string()),
        message: None,
        status: Some(reqwest::StatusCode::INTERNAL_SERVER_ERROR),
        usage: None,
    }
    .into_model_error("Gateway", &[]);

    // Assert
    assert!(quota.is_quota_exceeded());
    assert_eq!(quota.http_status(), Some(429));
    assert!(overflow.is_context_overflow());
    assert_eq!(named.http_status(), Some(500));
    assert!(error_chain(&named).contains("Gateway response failed with `server_error`"));
}

#[test]
fn a_stream_failure_with_usage_keeps_it_with_the_status_it_stands_for() {
    // Arrange
    let usage = model::CompletionUsage::default()
        .with_input_tokens(Some(12))
        .with_output_tokens(Some(3));
    let failure = TransportError::StreamFailed {
        code: Some("504".to_string()),
        kind: Some("upstream_error".to_string()),
        message: Some("Upstream idle timeout exceeded".to_string()),
        status: Some(reqwest::StatusCode::GATEWAY_TIMEOUT),
        usage: Some(Box::new(usage)),
    };

    // Act
    let error = failure.into_model_error("Gateway", &[]);

    // Assert
    assert_eq!(error.error_class(), model::ErrorClass::Provider);
    assert_eq!(error.http_status(), Some(504));
    let metadata = error.metadata().expect("the failed response's metadata");
    assert_eq!(metadata.finish_reason(), "error");
    assert_eq!(metadata.usage(), Some(&usage));
    assert!(
        error_chain(&error)
            .contains("Gateway response failed with `504`: Upstream idle timeout exceeded")
    );
}

#[test]
fn a_client_that_cannot_be_built_is_an_error_naming_why_instead_of_a_panic() {
    // Arrange
    let builder = || reqwest::Client::builder().use_preconfigured_tls(());

    // Act
    let error = HttpTransport::with_builder(builder, REQUEST_TIMEOUT)
        .err()
        .expect("a client without usable TLS cannot be built");

    // Assert
    let message = error.to_string();
    assert!(
        message.starts_with("cannot build the HTTP client for model requests: "),
        "{message}"
    );
    assert!(message.contains("TLS"), "{message}");
}

/// Pause between the chunks of a body that keeps streaming.
const STREAM_CHUNK_GAP: Duration = Duration::from_millis(100);
/// Chunks of a body that keeps streaming: ten gaps run for a second.
const STREAM_CHUNKS: usize = 10;

/// Reads through `http` a body whose server is silent for each of `gaps`
/// before it sends a `0`, returning the body once the last one arrived.
///
/// The gaps pass on Tokio's clock, which the caller must have paused, and
/// each only once the chunk before it was read, so no delay of the machine
/// counts as silence. The running server keeps the clock from advancing on
/// its own, so the read stops before the server does, at the last chunk
/// rather than at the end of the body.
async fn read_with_gaps(
    http: &HttpTransport,
    gaps: impl IntoIterator<Item = Duration>,
) -> Result<Vec<u8>, TransportError> {
    let (sender, frames) = std::sync::mpsc::channel();
    let (address, server) = serve_chunked("text/plain", frames, Duration::ZERO);

    let read = async move {
        let mut response = http
            .send(&request(address), &mut RetryCount::default())
            .await?;
        let mut body = Vec::new();
        for gap in gaps {
            let (chunk, ()) = tokio::join!(response.chunk(), async {
                tokio::time::advance(gap).await;
                sender
                    .send("0".to_string())
                    .expect("server should wait for a chunk");
            });
            let chunk = chunk.map_err(TransportError::reqwest)?;
            body.extend_from_slice(&chunk.expect("the body should not have ended"));
        }

        Ok(body)
    }
    .await;
    server.await.expect("stream server should finish");

    read
}

/// Returns whether `error` is a timed-out read or request.
fn is_timeout(error: &TransportError) -> bool {
    matches!(
        error,
        TransportError::Transport(source)
            if source
                .downcast_ref::<reqwest::Error>()
                .is_some_and(reqwest::Error::is_timeout)
    )
}

#[tokio::test(start_paused = true)]
async fn a_streamed_response_that_keeps_streaming_is_never_cut_off_by_wall_time() {
    // Arrange
    let idle_timeout = STREAM_CHUNK_GAP * 4;
    let streaming =
        HttpTransport::streaming(idle_timeout, idle_timeout).expect("HTTP client builds");
    let bounded = transport(idle_timeout);
    let gaps = [STREAM_CHUNK_GAP; STREAM_CHUNKS];

    // Act
    let streamed = read_with_gaps(&streaming, gaps).await;
    let cut_off = read_with_gaps(&bounded, gaps).await;

    // Assert
    assert_eq!(
        streaming.bound,
        RequestBound::Progress {
            idle: idle_timeout,
            progress: idle_timeout
        }
    );
    assert_eq!(
        streamed.expect("a body that keeps streaming must not be cut off"),
        [b'0'; STREAM_CHUNKS]
    );
    let error = cut_off.expect_err("a whole-request bound cuts the same body off");
    assert!(is_timeout(&error), "expected a timeout, got {error}");
}

#[tokio::test(start_paused = true)]
async fn a_streamed_response_silent_past_its_idle_timeout_fails_as_timed_out() {
    // Arrange
    // Silence alone fails it, long before the progress timeout.
    let streaming = HttpTransport::streaming(STREAM_CHUNK_GAP, Duration::from_mins(30))
        .expect("HTTP client builds");

    // Act
    let result = read_with_gaps(&streaming, [STREAM_CHUNK_GAP * 5]).await;

    // Assert
    let error = result.expect_err("a silent stream must fail");
    assert!(is_timeout(&error), "expected a timeout, got {error}");
}

/// Window the whole-body tests bound a trickled body with.
const BODY_WINDOW: Duration = Duration::from_millis(300);
/// Pause before each chunk of a trickled body.
const TRICKLE_GAP: Duration = Duration::from_millis(50);
/// Chunks of a trickled body: at least ten seconds of them, so the body is
/// still arriving when the window of a client that reads it late ends. The
/// server stops as soon as the client gives up.
const TRICKLE_CHUNKS: usize = 200;

/// Returns the chunks of a trickled body: `frame` over and over, the way a
/// gateway keeps a slow body's connection busy, followed by `tail`.
fn trickle(frame: &str, tail: &str) -> Vec<String> {
    std::iter::repeat_n(frame.to_string(), TRICKLE_CHUNKS)
        .chain([tail.to_string()])
        .collect()
}

#[tokio::test]
async fn a_whole_body_read_through_a_streaming_transport_ends_at_its_progress_timeout() {
    // Arrange
    // The idle timeout is far off, so only the window ends the trickled body.
    let streaming =
        HttpTransport::streaming(REQUEST_TIMEOUT, BODY_WINDOW).expect("HTTP client builds");
    // A body that ends is read under a bound no slow machine reaches.
    let patient =
        HttpTransport::streaming(REQUEST_TIMEOUT, REQUEST_TIMEOUT).expect("HTTP client builds");
    let bounded = transport(REQUEST_TIMEOUT);
    let (trickled, trickled_server) =
        serve_chunked("application/json", trickle(" ", "[0]"), TRICKLE_GAP);
    let (quick, quick_server) =
        serve_chunked("application/json", ["[1]".to_string()], Duration::ZERO);
    let (whole, whole_server) =
        serve_chunked("application/json", ["[2]".to_string()], Duration::ZERO);
    let mut retries = RetryCount::default();

    // Act
    // The trickled body is read right after it starts, so no other request
    // delays its read.
    let mut trickled = streaming
        .send(&request(trickled), &mut retries)
        .await
        .map_err(|error| error.to_string())
        .expect("the trickled body should start");
    let cut_off = streaming.decode_body::<Vec<u8>>(&mut trickled).await;
    let mut quick = patient
        .send(&request(quick), &mut retries)
        .await
        .map_err(|error| error.to_string())
        .expect("the quick body should start");
    let mut whole = bounded
        .send(&request(whole), &mut retries)
        .await
        .map_err(|error| error.to_string())
        .expect("the bounded body should start");
    let read = patient.decode_body::<Vec<u8>>(&mut quick).await;
    let bounded_read = bounded.decode_body::<Vec<u8>>(&mut whole).await;
    drop((trickled, quick, whole));
    for server in [trickled_server, quick_server, whole_server] {
        server.await.expect("body server should finish");
    }

    // Assert
    let error = cut_off.expect_err("a trickled body must not be read forever");
    assert!(
        matches!(&error, TransportError::Transport(source) if source.is::<BodyTimedOut>()),
        "expected a body timeout, got {error}"
    );
    assert_eq!(read.expect("a quick body should decode"), vec![1]);
    assert_eq!(bounded_read.expect("a bounded body should decode"), vec![2]);
}

#[tokio::test]
async fn an_error_body_read_through_a_streaming_transport_ends_at_its_idle_timeout() {
    // Arrange
    // The client itself has no idle timeout, so only the bound on the whole
    // error body can end the read, however slowly the server gets to run.
    let streaming = HttpTransport {
        bound: RequestBound::Progress {
            idle: BODY_WINDOW,
            progress: Duration::from_mins(30),
        },
        ..transport(REQUEST_TIMEOUT)
    };
    // Only the opening is sure to arrive in time: no count of the chunks
    // after it is.
    let (address, server) = serve_chunked_status(
        "400 Bad Request",
        "text/plain",
        "opening ",
        trickle("x ", "end"),
        TRICKLE_GAP,
    );

    // Act
    let result = streaming
        .send(&request(address), &mut RetryCount::default())
        .await;
    server.await.expect("error server should finish");

    // Assert
    let error = result.err().expect("an error status must fail");
    assert!(
        matches!(
            &error,
            TransportError::Http { body, status, .. }
                if *status == reqwest::StatusCode::BAD_REQUEST
                    && body.starts_with("opening ")
                    && body.ends_with("[error body read failed: the response body did not finish within 300ms]")
        ),
        "{error}"
    );
}

#[tokio::test]
async fn retries_transport_failure_before_decoding_success() {
    // Arrange
    let listener = TcpListener::bind("127.0.0.1:0").expect("retry listener should bind");
    let address = listener
        .local_addr()
        .expect("retry listener should have an address");
    let success_body =
        r#"{"choices":[{"finish_reason":"stop","message":{"content":"{\"message\":\"ok\"}"}}]}"#;
    let server = tokio::task::spawn_blocking(move || {
        let (mut failed_stream, _) = listener
            .accept()
            .expect("retry listener should accept the failed request");
        let mut request = [0; 2_048];
        assert!(
            failed_stream
                .read(&mut request)
                .expect("failed request should be read")
                > 0,
            "failed request should not be empty"
        );
        drop(failed_stream);

        let (mut stream, _) = listener
            .accept()
            .expect("retry listener should accept the successful request");
        assert!(
            stream
                .read(&mut request)
                .expect("successful request should be read")
                > 0,
            "successful request should not be empty"
        );
        write!(
            stream,
            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
            success_body.len(),
            success_body
        )
        .expect("success response should be written");
    });
    let client = transport(REQUEST_TIMEOUT);

    // Act
    let body = client
        .post_json::<Value>(&request(address))
        .await
        .expect("transport retry should recover");
    server.await.expect("retry server should finish");

    // Assert
    assert_eq!(body["choices"][0]["finish_reason"], "stop");
}

#[tokio::test]
async fn timed_out_request_is_reported_without_a_retry() {
    // Arrange
    let listener = TcpListener::bind("127.0.0.1:0").expect("timeout listener should bind");
    let address = listener
        .local_addr()
        .expect("timeout listener should have an address");
    let (release, released) = std::sync::mpsc::channel::<()>();
    let server = tokio::task::spawn_blocking(move || {
        listener
            .set_nonblocking(true)
            .expect("listener should poll without blocking");
        let mut accepted = Vec::new();
        while released.try_recv().is_err() {
            match listener.accept() {
                Ok((stream, _)) => accepted.push(stream),
                Err(error) => {
                    assert_eq!(error.kind(), io::ErrorKind::WouldBlock, "listener failed");
                    std::thread::sleep(Duration::from_millis(5));
                }
            }
        }

        accepted.len()
    });
    let client = transport(Duration::from_millis(50));

    // Act
    let error = client
        .post_json::<Value>(&gateway_request(address))
        .await
        .map(|_| ())
        .expect_err("a stalled server must time out");
    tokio::time::sleep(Duration::from_millis(200)).await;
    release
        .send(())
        .expect("server should be waiting for release");
    let connections = server.await.expect("timeout server should finish");

    // Assert
    assert!(is_timeout(&error), "expected a timeout, got {error}");
    assert!(!error_chain(&error).contains("query-secret"));
    assert_eq!(connections, 1, "a timeout must not be retried");
}

#[tokio::test]
async fn retains_http_status_when_error_body_read_fails() {
    // Arrange
    let listener =
        TcpListener::bind("127.0.0.1:0").expect("truncated-response listener should bind");
    let address = listener
        .local_addr()
        .expect("truncated-response listener should have an address");
    let server = tokio::task::spawn_blocking(move || {
        for attempt in 0..=RATE_LIMIT_RETRIES {
            // Only the final response's `Retry-After` should be surfaced.
            let retry_after = if attempt == RATE_LIMIT_RETRIES {
                1_200
            } else {
                0
            };
            let (mut stream, _) = listener
                .accept()
                .expect("truncated-response listener should accept a request");
            let mut request = [0; 2_048];
            let bytes_read = stream
                .read(&mut request)
                .expect("truncated-response server should read the request");
            assert!(
                bytes_read > 0,
                "truncated-response request should not be empty"
            );
            let response = format!(
                "HTTP/1.1 429 Too Many Requests\r\nContent-Length: 64\r\nRetry-After: \
                 {retry_after}\r\nConnection: close\r\n\r\npartial error body"
            );
            stream
                .write_all(response.as_bytes())
                .expect("truncated-response server should write the response");
        }
    });
    let client = transport(REQUEST_TIMEOUT);

    // Act
    let result = client.post_json::<Value>(&request(address)).await;
    server
        .await
        .expect("truncated-response server should finish");

    // Assert
    let error = result.expect_err("truncated HTTP error response should fail");
    assert!(matches!(
        &error,
        TransportError::Http { status, .. }
            if *status == reqwest::StatusCode::TOO_MANY_REQUESTS
    ));
    assert!(error.to_string().contains("error body read failed"));
    let source = std::error::Error::source(&error)
        .and_then(<dyn std::error::Error>::downcast_ref::<reqwest::Error>)
        .expect("HTTP failure should retain its status-bearing source");
    assert_eq!(
        source.status(),
        Some(reqwest::StatusCode::TOO_MANY_REQUESTS)
    );
    let error = error.into_model_error("Provider", &[]);
    assert_eq!(error.retry_after(), Some(Duration::from_mins(20)));
    assert!(!error.is_quota_exceeded());
}

#[tokio::test]
async fn reports_error_body_read_failure_without_partial_body() {
    // Arrange
    let listener = TcpListener::bind("127.0.0.1:0").expect("listener should bind");
    let address = listener
        .local_addr()
        .expect("listener should have an address");
    let server = tokio::task::spawn_blocking(move || {
        let (mut stream, _) = listener.accept().expect("server should accept a request");
        let mut request = [0; 2_048];
        assert!(
            stream
                .read(&mut request)
                .expect("server should read request")
                > 0
        );
        stream
            .write_all(
                b"HTTP/1.1 500 Internal Server Error\r\n\
                  Content-Length: 64\r\n\
                  Connection: close\r\n\r\n",
            )
            .expect("server should write headers");
    });
    let client = transport(REQUEST_TIMEOUT);
    let request = request(address).with_retry(RetryPolicy::none(), None);

    // Act
    let result = client.post_json::<Value>(&request).await;
    server.await.expect("server should finish");
    let error = result.expect_err("empty truncated response should fail");

    // Assert
    assert!(matches!(
        &error,
        TransportError::Http { status, .. }
            if *status == reqwest::StatusCode::INTERNAL_SERVER_ERROR
    ));
    assert!(error.to_string().contains("[error body read failed:"));
}

#[tokio::test]
async fn a_request_to_a_loopback_endpoint_goes_there_past_a_configured_proxy() {
    // Arrange
    let proxy = FakeProxy::start();
    let transport = HttpTransport::with_builder(|| proxy.client_builder(), REQUEST_TIMEOUT)
        .expect("HTTP client builds");
    let server = MockServer::start().await;
    Mock::given(header("authorization", "Bearer test-key"))
        .respond_with(ResponseTemplate::new(200).set_body_json([7]))
        .mount(&server)
        .await;
    let request = request(*server.address()).with_retry(RetryPolicy::none(), None);

    // Act
    let answer = transport.post_json::<Vec<u8>>(&request).await;

    // Assert
    assert_eq!(answer.expect("the server's answer"), [7]);
    assert_eq!(proxy.request_lines(), Vec::<String>::new());
}

#[tokio::test]
async fn a_request_over_https_goes_through_the_configured_proxy() {
    for (endpoint, expected) in [
        (
            "https://models.example/v1",
            "CONNECT models.example:443 HTTP/1.1",
        ),
        ("https://127.0.0.1/v1", "CONNECT 127.0.0.1:443 HTTP/1.1"),
    ] {
        // Arrange
        let proxy = FakeProxy::start();
        let transport = HttpTransport::with_builder(|| proxy.client_builder(), REQUEST_TIMEOUT)
            .expect("HTTP client builds");
        let request = ProviderRequest::new(HeaderMap::new(), endpoint.to_string(), Value::Null)
            .with_retry(RetryPolicy::none(), None);

        // Act
        let answer = transport.post_json::<Value>(&request).await;

        // Assert
        assert!(answer.is_err(), "{endpoint}");
        assert_eq!(proxy.request_lines(), [expected]);
    }
}

#[test]
fn plain_http_to_another_host_keeps_the_client_of_the_configured_proxy() {
    // Arrange
    let transport = transport(REQUEST_TIMEOUT);

    // Act
    let remote = transport.client_for("http://models.example/v1");
    let loopback = transport.client_for("http://127.0.0.1:8000/v1");

    // Assert
    assert!(std::ptr::eq(remote, &raw const transport.client));
    assert!(std::ptr::eq(loopback, &raw const transport.direct_client));
}
