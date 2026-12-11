//! HTTP transport tests for retries under a provider's [`RetryPolicy`]:
//! retried and final statuses, `Retry-After` forms and caps, jitter,
//! rate limits waited out until their reset, exhausted and mixed budgets,
//! observer reports, and cancellation during a wait.

use std::io::{Read as _, Write as _};
use std::net::TcpListener;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime};

use async_trait::async_trait;
use reqwest::header::HeaderMap;
use serde_json::{Value, json};
use tokio::sync::Notify;
use wiremock::matchers::method;
use wiremock::{Mock, MockServer, ResponseTemplate};

use super::test_support::{PostJson as _, read_request};
use super::{HttpTransport, ProviderRequest, RetryClock, RetryCount, TransportError};
use crate::chat_completion::ChatCompletionBackend;
use crate::model;
use crate::provider_spec::{ProviderSpec, WireProtocol};
use crate::retry::{Jitter, RetryKind, RetryNotice, RetryObserver, RetryPolicy};
use crate::stream::StreamClosed;

const REQUEST_TIMEOUT: Duration = Duration::from_secs(30);

/// Records every retry it is told about, and wakes a waiter on the first.
#[derive(Default)]
struct RecordingObserver {
    notices: Mutex<Vec<RetryNotice>>,
    reported: Notify,
}

impl RecordingObserver {
    /// Returns the retries reported so far.
    fn notices(&self) -> Vec<RetryNotice> {
        self.notices.lock().expect("notices lock").clone()
    }

    /// Returns the wait of each retry reported so far.
    fn delays(&self) -> Vec<Duration> {
        self.notices().iter().map(|notice| notice.after).collect()
    }
}

#[async_trait]
impl RetryObserver for RecordingObserver {
    async fn retrying(&self, notice: RetryNotice) {
        self.notices.lock().expect("notices lock").push(notice);
        self.reported.notify_one();
    }
}

/// Fixed wall-clock time HTTP dates are read against.
fn now() -> SystemTime {
    httpdate::parse_http_date("Wed, 21 Oct 2026 07:28:00 GMT").expect("fixture date parses")
}

/// Returns a transport whose retries never wait, read `now` as the time,
/// and sample jitter at its midpoint.
fn instant_transport() -> HttpTransport {
    HttpTransport {
        clock: RetryClock {
            instant: Instant::now,
            jitter: || 0.5,
            now,
            sleep: |_| tokio::time::sleep(Duration::ZERO),
        },
        ..HttpTransport::with_builder(reqwest::Client::builder(), REQUEST_TIMEOUT)
            .expect("HTTP client builds")
    }
}

/// Returns a request to `endpoint` retried under `policy`, reported to
/// `observer`.
fn request_to(
    endpoint: String,
    policy: RetryPolicy,
    observer: &Arc<RecordingObserver>,
) -> ProviderRequest {
    ProviderRequest::new(HeaderMap::new(), endpoint, json!({}))
        .with_retry(policy, Some(observer.clone()))
}

/// Returns a request to `server` retried under `policy`, reported to
/// `observer`.
fn request(
    server: &MockServer,
    policy: RetryPolicy,
    observer: &Arc<RecordingObserver>,
) -> ProviderRequest {
    request_to(server.uri(), policy, observer)
}

/// Answers the next `times` requests to `server` with `response`.
async fn respond(server: &MockServer, response: ResponseTemplate, times: u64) {
    Mock::given(method("POST"))
        .respond_with(response)
        .up_to_n_times(times)
        .mount(server)
        .await;
}

/// Answers every later request to `server` with a JSON success.
async fn succeed(server: &MockServer) {
    Mock::given(method("POST"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"ok": true})))
        .mount(server)
        .await;
}

/// The default policy's first status backoff, one second, spread by its
/// equal jitter at the transport's midpoint sample.
const FIRST_BACKOFF: Duration = Duration::from_millis(750);

#[tokio::test]
async fn retries_each_transient_status_by_default_then_succeeds() {
    // Arrange
    let cases = [
        (429, RetryKind::RateLimited),
        (500, RetryKind::ServerError),
        (502, RetryKind::ServerError),
        (503, RetryKind::ServerError),
        (504, RetryKind::ServerError),
        (529, RetryKind::Overloaded),
    ];

    for (status, kind) in cases {
        let server = MockServer::start().await;
        respond(&server, ResponseTemplate::new(status), 1).await;
        succeed(&server).await;
        let observer = Arc::new(RecordingObserver::default());

        // Act
        let body = instant_transport()
            .post_json::<Value>(&request(&server, RetryPolicy::default(), &observer))
            .await
            .expect("the retry should succeed");

        // Assert
        assert_eq!(body, json!({"ok": true}), "{status}");
        assert_eq!(
            observer.notices(),
            vec![RetryNotice {
                after: FIRST_BACKOFF,
                attempt: 1,
                kind,
                status: Some(status),
            }],
            "{status}"
        );
    }
}

#[tokio::test]
async fn fails_at_once_on_statuses_the_policy_does_not_retry() {
    // Arrange
    let quota =
        ResponseTemplate::new(429).set_body_string(r#"{"error":{"code":"insufficient_quota"}}"#);
    let default = RetryPolicy::default();
    let cases = [
        (
            default.with_retried(RetryKind::ServerError, false),
            ResponseTemplate::new(500),
            500,
        ),
        (
            default.with_retried(RetryKind::Overloaded, false),
            ResponseTemplate::new(529),
            529,
        ),
        (RetryPolicy::none(), ResponseTemplate::new(429), 429),
        (default, quota, 429),
        (default, ResponseTemplate::new(400), 400),
        (
            default,
            ResponseTemplate::new(402).insert_header("Retry-After", "1"),
            402,
        ),
        (default, ResponseTemplate::new(501), 501),
    ];

    for (policy, response, status) in cases {
        let server = MockServer::start().await;
        respond(&server, response, 1).await;
        succeed(&server).await;
        let observer = Arc::new(RecordingObserver::default());

        // Act
        let error = instant_transport()
            .post_json::<Value>(&request(&server, policy, &observer))
            .await
            .expect_err("an unretried status should fail");

        // Assert
        assert!(
            matches!(&error, TransportError::Http { status: got, .. } if got.as_u16() == status),
            "{error:?}"
        );
        assert!(observer.notices().is_empty(), "{status}");
        let requests = server.received_requests().await.expect("recording on");
        assert_eq!(requests.len(), 1, "{status}");
    }
}

#[tokio::test]
async fn honors_retry_after_on_each_server_error_and_overload_within_the_cap() {
    // Arrange
    let cases = [
        (503, "30", Duration::from_secs(30)),
        (
            503,
            "Wed, 21 Oct 2026 07:28:45 GMT",
            Duration::from_secs(45),
        ),
        (529, "600", Duration::from_mins(1)),
        (500, "Wed, 21 Oct 2026 09:00:00 GMT", Duration::from_mins(1)),
        (502, "Wed, 21 Oct 2015 07:28:00 GMT", FIRST_BACKOFF),
        (504, "0", FIRST_BACKOFF),
    ];

    for (status, retry_after, expected) in cases {
        let server = MockServer::start().await;
        respond(
            &server,
            ResponseTemplate::new(status).insert_header("Retry-After", retry_after),
            1,
        )
        .await;
        succeed(&server).await;
        let observer = Arc::new(RecordingObserver::default());

        // Act
        instant_transport()
            .post_json::<Value>(&request(&server, RetryPolicy::default(), &observer))
            .await
            .expect("the retry should succeed");

        // Assert
        assert_eq!(observer.delays(), vec![expected], "{retry_after}");
    }
}

#[tokio::test]
async fn jitter_spreads_the_backoff_but_never_shortens_a_retry_after() {
    // Arrange
    let cases = [
        (Jitter::None, None, Duration::from_secs(1)),
        (Jitter::Equal, None, Duration::from_millis(750)),
        (Jitter::Full, None, Duration::from_millis(500)),
        (Jitter::Full, Some("3"), Duration::from_secs(3)),
    ];

    for (jitter, retry_after, expected) in cases {
        let server = MockServer::start().await;
        let mut response = ResponseTemplate::new(503);
        if let Some(retry_after) = retry_after {
            response = response.insert_header("Retry-After", retry_after);
        }
        respond(&server, response, 1).await;
        succeed(&server).await;
        let observer = Arc::new(RecordingObserver::default());
        let policy = RetryPolicy::default().with_jitter(jitter);

        // Act
        instant_transport()
            .post_json::<Value>(&request(&server, policy, &observer))
            .await
            .expect("the retry should succeed");

        // Assert
        assert_eq!(observer.delays(), vec![expected], "{jitter:?}");
    }
}

/// A reset 23 seconds ahead, waited out with the default policy's margin
/// of one second spread by equal jitter at the midpoint sample.
const RESET_WAIT: Duration = Duration::from_millis(23_750);

/// The `Date` a fixture provider stamps its responses with, two minutes
/// ahead of the transport's [`now`]: resets given as a time are read
/// against it, so the transport's slow clock does not lengthen the wait.
const PROVIDER_DATE: &str = "Wed, 21 Oct 2026 07:30:00 GMT";

/// A `429` body as a gateway sends it, echoing the upstream's spent limit
/// and its reset 23 seconds after [`PROVIDER_DATE`] as Unix milliseconds in
/// its error metadata.
const ECHOED_RESET_BODY: &str = r#"{"error":{"message":"Rate limit exceeded: limited to 20 requests per minute for this model. Please retry shortly.","code":429,"metadata":{"headers":{"X-RateLimit-Limit":"20","X-RateLimit-Remaining":"0","X-RateLimit-Reset":"1792567823000"},"provider_name":null}}}"#;

/// Returns a `429` stamped with [`PROVIDER_DATE`].
fn rate_limited() -> ResponseTemplate {
    ResponseTemplate::new(429).insert_header("Date", PROVIDER_DATE)
}

#[tokio::test]
async fn waits_out_a_rate_limit_until_each_form_of_reported_reset() {
    // Arrange
    let header =
        |name: &'static str, value: &'static str| rate_limited().insert_header(name, value);
    let cases = [
        header("Retry-After", "23"),
        header("Retry-After", "Wed, 21 Oct 2026 07:30:23 GMT"),
        header("X-RateLimit-Reset", "1792567823"),
        header("X-RateLimit-Reset", "1792567823000"),
        header("x-ratelimit-reset-requests", "23s"),
        header("x-ratelimit-reset-tokens", "0m23s"),
        header("anthropic-ratelimit-requests-reset", "2026-10-21T07:30:23Z"),
        rate_limited().set_body_string(ECHOED_RESET_BODY),
    ];

    for (case, response) in cases.into_iter().enumerate() {
        let server = MockServer::start().await;
        respond(&server, response, 1).await;
        succeed(&server).await;
        let observer = Arc::new(RecordingObserver::default());

        // Act
        let body = instant_transport()
            .post_json::<Value>(&request(&server, RetryPolicy::default(), &observer))
            .await
            .expect("the retry after the reset should succeed");

        // Assert
        assert_eq!(body, json!({"ok": true}), "case {case}");
        assert_eq!(
            observer.notices(),
            vec![RetryNotice {
                after: RESET_WAIT,
                attempt: 1,
                kind: RetryKind::RateLimited,
                status: Some(429),
            }],
            "case {case}"
        );
    }
}

#[tokio::test]
async fn backs_off_up_to_thirty_seconds_while_a_rate_limit_reports_no_reset() {
    // Arrange
    let server = MockServer::start().await;
    respond(&server, ResponseTemplate::new(429), 8).await;
    succeed(&server).await;
    let observer = Arc::new(RecordingObserver::default());

    // Act
    instant_transport()
        .post_json::<Value>(&request(&server, RetryPolicy::default(), &observer))
        .await
        .expect("the limit should clear within the total wait");

    // Assert
    let milliseconds: Vec<_> = observer.delays().iter().map(Duration::as_millis).collect();
    assert_eq!(
        milliseconds,
        [750, 1_500, 3_000, 6_000, 12_000, 22_500, 22_500, 22_500]
    );
    let attempts: Vec<_> = observer
        .notices()
        .iter()
        .map(|notice| notice.attempt)
        .collect();
    assert_eq!(attempts, [1, 2, 3, 4, 5, 6, 7, 8]);
}

#[tokio::test]
async fn fails_at_once_with_the_reset_when_a_rate_limit_resets_too_late() {
    // Arrange
    let default = RetryPolicy::default();
    let brief = default.with_max_rate_limit_wait(Duration::from_secs(10));
    let twenty_minutes = Duration::from_mins(20);
    let cases = [
        (default, "Retry-After", "1200", twenty_minutes, "20m 0s"),
        (
            default,
            "Retry-After",
            "7260",
            Duration::from_mins(121),
            "2h 1m",
        ),
        (
            default,
            "X-RateLimit-Reset",
            "1792569000000",
            twenty_minutes,
            "20m 0s",
        ),
        (
            brief,
            "x-ratelimit-reset-requests",
            "44.5s",
            Duration::from_millis(44_500),
            "45s",
        ),
    ];

    for (policy, name, value, reset, expected) in cases {
        let server = MockServer::start().await;
        respond(
            &server,
            rate_limited()
                .insert_header(name, value)
                .set_body_string("Rate limit exceeded"),
            u64::MAX,
        )
        .await;
        let observer = Arc::new(RecordingObserver::default());

        // Act
        let error = instant_transport()
            .post_json::<Value>(&request(&server, policy, &observer))
            .await
            .expect_err("a reset past the bounds should fail");

        // Assert
        assert!(observer.notices().is_empty(), "{value}");
        let requests = server.received_requests().await.expect("recording on");
        assert_eq!(requests.len(), 1, "{value}");
        let model_error = error.into_model_error("Provider", &[]);
        assert_eq!(model_error.retry_after(), Some(reset), "{value}");
        assert!(
            model_error.to_string().ends_with(&format!(
                "Provider returned HTTP 429 Too Many Requests: Rate limit exceeded; the rate \
                 limit resets in {expected}"
            )),
            "{model_error}"
        );
    }
}

#[tokio::test]
async fn fails_once_the_total_rate_limit_wait_is_spent() {
    // Arrange
    let server = MockServer::start().await;
    respond(
        &server,
        ResponseTemplate::new(429).insert_header("Retry-After", "59"),
        u64::MAX,
    )
    .await;
    let observer = Arc::new(RecordingObserver::default());

    // Act
    let error = instant_transport()
        .post_json::<Value>(&request(&server, RetryPolicy::default(), &observer))
        .await
        .expect_err("a limit that never clears should fail");

    // Assert
    // Fifteen waits fit the fifteen-minute total; the sixteenth reset lies
    // past what is left of it.
    assert_eq!(observer.delays(), vec![Duration::from_millis(59_750); 15]);
    let requests = server.received_requests().await.expect("recording on");
    assert_eq!(requests.len(), 16);
    let model_error = error.into_model_error("Provider", &[]);
    assert_eq!(model_error.http_status(), Some(429));
    assert_eq!(model_error.retry_after(), Some(Duration::from_secs(59)));
    assert!(
        model_error
            .to_string()
            .ends_with("; the rate limit resets in 59s"),
        "{model_error}"
    );
}

#[tokio::test]
async fn charges_backoff_past_a_reset_already_over_to_the_backoff_share() {
    // Arrange
    let server = MockServer::start().await;
    respond(
        &server,
        ResponseTemplate::new(429).insert_header("Retry-After", "0"),
        u64::MAX,
    )
    .await;
    let observer = Arc::new(RecordingObserver::default());

    // Act
    let error = instant_transport()
        .post_json::<Value>(&request(&server, RetryPolicy::default(), &observer))
        .await
        .expect_err("a limit that never clears should fail");

    // Assert
    assert!(
        matches!(&error, TransportError::Http { status, .. } if status.as_u16() == 429),
        "{error:?}"
    );
    // The first wait is the reset's margin; every later one is backoff,
    // which ends with its five-minute share rather than the total.
    let delays = observer.delays();
    assert_eq!(delays.len(), 18);
    assert_eq!(delays[0], Duration::from_millis(750));
    assert_eq!(delays[1..].iter().sum::<Duration>(), Duration::from_mins(5));
}

#[tokio::test]
async fn fails_after_five_minutes_of_backoff_when_no_reset_is_reported() {
    // Arrange
    let server = MockServer::start().await;
    respond(&server, ResponseTemplate::new(429), u64::MAX).await;
    let observer = Arc::new(RecordingObserver::default());

    // Act
    let error = instant_transport()
        .post_json::<Value>(&request(&server, RetryPolicy::default(), &observer))
        .await
        .expect_err("a limit that never clears should fail");

    // Assert
    assert!(
        matches!(&error, TransportError::Http { status, .. } if status.as_u16() == 429),
        "{error:?}"
    );
    let delays = observer.delays();
    assert_eq!(delays.len(), 18);
    assert_eq!(delays.iter().sum::<Duration>(), Duration::from_mins(5));
    assert_eq!(delays.last(), Some(&Duration::from_millis(6_750)));
}

#[tokio::test]
async fn stops_retrying_a_rate_limit_whose_waits_shrink_to_nothing() {
    // Arrange
    let server = MockServer::start().await;
    respond(&server, ResponseTemplate::new(429), u64::MAX).await;
    let observer = Arc::new(RecordingObserver::default());
    let policy = RetryPolicy::default().with_jitter(Jitter::Full);
    let transport = HttpTransport {
        clock: RetryClock {
            instant: Instant::now,
            jitter: || 0.0,
            now,
            sleep: |_| tokio::time::sleep(Duration::ZERO),
        },
        ..HttpTransport::with_builder(reqwest::Client::builder(), REQUEST_TIMEOUT)
            .expect("HTTP client builds")
    };

    // Act
    let error = transport
        .post_json::<Value>(&request(&server, policy, &observer))
        .await
        .expect_err("a limit that never clears should fail");

    // Assert
    assert!(
        matches!(&error, TransportError::Http { status, .. } if status.as_u16() == 429),
        "{error:?}"
    );
    assert_eq!(observer.delays(), vec![Duration::ZERO; 30]);
    let model_error = error.into_model_error("Provider", &[]);
    assert_eq!(model_error.retry_after(), None);
    assert!(!model_error.to_string().contains("resets"), "{model_error}");
}

#[tokio::test]
async fn rate_limit_waits_leave_the_server_error_attempts_unspent() {
    // Arrange
    let server = MockServer::start().await;
    respond(&server, ResponseTemplate::new(429), 3).await;
    respond(&server, ResponseTemplate::new(503), 1).await;
    succeed(&server).await;
    let observer = Arc::new(RecordingObserver::default());
    let policy = RetryPolicy::default().with_max_attempts(2);

    // Act
    instant_transport()
        .post_json::<Value>(&request(&server, policy, &observer))
        .await
        .expect("the retries should recover");

    // Assert
    let retries: Vec<_> = observer
        .notices()
        .iter()
        .map(|notice| (notice.attempt, notice.kind, notice.after))
        .collect();
    assert_eq!(
        retries,
        vec![
            (1, RetryKind::RateLimited, Duration::from_millis(750)),
            (2, RetryKind::RateLimited, Duration::from_millis(1_500)),
            (3, RetryKind::RateLimited, Duration::from_secs(3)),
            (4, RetryKind::ServerError, FIRST_BACKOFF),
        ]
    );
}

#[tokio::test]
async fn reports_the_last_status_once_attempts_are_exhausted() {
    // Arrange
    let server = MockServer::start().await;
    respond(
        &server,
        ResponseTemplate::new(503).insert_header("Retry-After", "2"),
        u64::MAX,
    )
    .await;
    let observer = Arc::new(RecordingObserver::default());
    let policy = RetryPolicy::default().with_max_attempts(3);

    // Act
    let error = instant_transport()
        .post_json::<Value>(&request(&server, policy, &observer))
        .await
        .expect_err("exhausted retries should fail");

    // Assert
    assert!(
        matches!(&error, TransportError::Http { status, .. } if status.as_u16() == 503),
        "{error:?}"
    );
    let requests = server.received_requests().await.expect("recording on");
    assert_eq!(requests.len(), 3);
    let retries: Vec<_> = observer
        .notices()
        .iter()
        .map(|notice| (notice.attempt, notice.after))
        .collect();
    assert_eq!(
        retries,
        vec![(1, Duration::from_secs(2)), (2, Duration::from_secs(2))]
    );
    let model_error = error.into_model_error("Provider", &[]);
    assert_eq!(model_error.retry_after(), Some(Duration::from_secs(2)));
}

#[tokio::test]
async fn surfaces_an_http_date_retry_after_on_the_final_error() {
    // Arrange
    let server = MockServer::start().await;
    respond(
        &server,
        rate_limited().insert_header("Retry-After", "Wed, 21 Oct 2026 07:30:45 GMT"),
        1,
    )
    .await;
    let observer = Arc::new(RecordingObserver::default());

    // Act
    let error = instant_transport()
        .post_json::<Value>(&request(&server, RetryPolicy::none(), &observer))
        .await
        .expect_err("an unretried rate limit should fail");

    // Assert
    let model_error = error.into_model_error("Provider", &[]);
    assert_eq!(model_error.http_status(), Some(429));
    assert_eq!(model_error.retry_after(), Some(Duration::from_secs(45)));
}

#[tokio::test]
async fn counts_connection_and_status_retries_on_separate_budgets() {
    // Arrange
    let listener = TcpListener::bind("127.0.0.1:0").expect("listener should bind");
    let address = listener
        .local_addr()
        .expect("listener should have an address");
    let server = tokio::task::spawn_blocking(move || {
        let responses: [Option<&[u8]>; 4] = [
            None,
            Some(
                b"HTTP/1.1 429 Too Many Requests\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
            ),
            None,
            Some(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{}"),
        ];
        for response in responses {
            let (mut stream, _) = listener.accept().expect("server should accept a request");
            let mut request = [0; 2_048];
            assert!(stream.read(&mut request).expect("request should be read") > 0);
            if let Some(response) = response {
                stream
                    .write_all(response)
                    .expect("response should be written");
            }
        }
    });
    let observer = Arc::new(RecordingObserver::default());
    let policy = RetryPolicy::default()
        .with_max_attempts(2)
        .with_max_connection_retries(2);

    // Act
    let body = instant_transport()
        .post_json::<Value>(&request_to(format!("http://{address}"), policy, &observer))
        .await
        .expect("the retries should recover");
    server.await.expect("server should finish");

    // Assert
    assert_eq!(body, json!({}));
    let retries: Vec<_> = observer
        .notices()
        .iter()
        .map(|notice| (notice.attempt, notice.kind, notice.status))
        .collect();
    assert_eq!(
        retries,
        vec![
            (1, RetryKind::Connection, None),
            (2, RetryKind::RateLimited, Some(429)),
            (3, RetryKind::Connection, None),
        ]
    );
}

#[tokio::test]
async fn reports_a_connection_retry_without_a_status() {
    // Arrange
    let refused = TcpListener::bind("127.0.0.1:0")
        .expect("listener should bind")
        .local_addr()
        .expect("listener should have an address");
    let observer = Arc::new(RecordingObserver::default());
    let request = request_to(
        format!("http://{refused}"),
        RetryPolicy::default(),
        &observer,
    );

    // Act
    let error = instant_transport()
        .post_json::<Value>(&request)
        .await
        .expect_err("a refused connection should fail");

    // Assert
    assert!(matches!(error, TransportError::Transport(_)), "{error:?}");
    let connection_retry = |attempt| RetryNotice {
        after: FIRST_BACKOFF,
        attempt,
        kind: RetryKind::Connection,
        status: None,
    };
    assert_eq!(
        observer.notices(),
        vec![connection_retry(1), connection_retry(2)]
    );
}

#[tokio::test]
async fn resends_only_streams_that_failed_transiently_without_timing_out() {
    // Arrange
    // Building the transport first installs the TLS provider a client needs.
    let transport = instant_transport();
    let silent = TcpListener::bind("127.0.0.1:0").expect("listener should bind");
    let timed_out = reqwest::Client::new()
        .post(format!(
            "http://{}",
            silent
                .local_addr()
                .expect("listener should have an address")
        ))
        .timeout(Duration::from_millis(1))
        .send()
        .await
        .expect_err("a silent server should time the request out");
    assert!(timed_out.is_timeout());
    let failed = |status: Option<u16>, code: &str| TransportError::StreamFailed {
        code: Some(code.to_string()),
        kind: None,
        message: None,
        status: status.map(|status| reqwest::StatusCode::from_u16(status).expect("valid status")),
        usage: None,
    };
    let closed = || TransportError::transport(StreamClosed);
    let cases = [
        (
            RetryPolicy::default(),
            closed(),
            Some(RetryKind::Connection),
        ),
        (RetryPolicy::none(), closed(), None),
        (
            RetryPolicy::default(),
            failed(Some(529), "overloaded_error"),
            Some(RetryKind::Overloaded),
        ),
        (
            RetryPolicy::default(),
            failed(Some(500), "api_error"),
            Some(RetryKind::ServerError),
        ),
        (
            RetryPolicy::default(),
            failed(Some(429), "insufficient_quota"),
            None,
        ),
        (
            RetryPolicy::default(),
            failed(Some(429), "rate_limit_error"),
            Some(RetryKind::RateLimited),
        ),
        (
            RetryPolicy::default().with_max_rate_limit_wait(Duration::ZERO),
            failed(Some(429), "rate_limit_error"),
            None,
        ),
        (RetryPolicy::default(), failed(Some(400), "invalid"), None),
        (RetryPolicy::default(), failed(None, "server_error"), None),
        (
            RetryPolicy::default(),
            TransportError::reqwest(timed_out),
            None,
        ),
        (
            RetryPolicy::default(),
            TransportError::transport(std::io::Error::other("unrelated")),
            None,
        ),
        (
            RetryPolicy::default(),
            TransportError::ResponseBodyTooLarge,
            None,
        ),
    ];

    for (policy, failure, expected) in cases {
        let observer = Arc::new(RecordingObserver::default());
        let request = request_to("http://unused".to_string(), policy, &observer);

        // Act
        let resent = transport
            .retry_stream(&request, &failure, true, &mut RetryCount::default())
            .await;

        // Assert
        let kinds: Vec<_> = observer
            .notices()
            .iter()
            .map(|notice| notice.kind)
            .collect();
        assert_eq!(resent, expected.is_some(), "{failure:?}");
        assert_eq!(
            kinds,
            expected.into_iter().collect::<Vec<_>>(),
            "{failure:?}"
        );
    }
}

#[tokio::test]
async fn resends_after_output_only_a_failure_the_provider_reported() {
    // Arrange
    let transport = instant_transport();
    let usage = model::CompletionUsage::default().with_input_tokens(Some(7));
    let reported = TransportError::StreamFailed {
        code: Some("504".to_string()),
        kind: None,
        message: Some("Upstream idle timeout exceeded".to_string()),
        status: Some(reqwest::StatusCode::GATEWAY_TIMEOUT),
        usage: Some(Box::new(usage)),
    };
    let dropped = TransportError::transport(StreamClosed);
    let observer = Arc::new(RecordingObserver::default());
    let request = request_to(
        "http://unused".to_string(),
        RetryPolicy::default(),
        &observer,
    );
    let mut retries = RetryCount::default();

    // Act
    let resent_reported = transport
        .retry_stream(&request, &reported, false, &mut retries)
        .await;
    let resent_dropped = transport
        .retry_stream(&request, &dropped, false, &mut retries)
        .await;

    // Assert
    assert!(resent_reported);
    assert!(!resent_dropped);
    let notices = observer.notices();
    assert_eq!(notices.len(), 1);
    assert_eq!(notices[0].kind, RetryKind::ServerError);
    assert_eq!(notices[0].status, Some(504));
    assert_eq!(reported.discarded_usage(), Some(usage));
    assert_eq!(dropped.discarded_usage(), None);
}

#[tokio::test]
async fn keeps_a_discarded_response_that_reported_usage_or_had_started_its_output() {
    // Arrange
    let transport = instant_transport();
    let usage = model::CompletionUsage::default().with_input_tokens(Some(7));
    let failed = |status: Option<reqwest::StatusCode>, usage: Option<model::CompletionUsage>| {
        TransportError::StreamFailed {
            code: Some("504".to_string()),
            kind: None,
            message: None,
            status,
            usage: usage.map(Box::new),
        }
    };
    let transient = Some(reqwest::StatusCode::GATEWAY_TIMEOUT);
    let unknown = |output_chars| model::DiscardedResponse::new(None, Some(output_chars));
    // Each failure with whether its output had not started, the characters
    // it had streamed, whether it is sent again, and the response kept.
    let cases = [
        (
            failed(transient, Some(usage)),
            (true, 0),
            true,
            Some(model::DiscardedResponse::new(Some(usage), Some(0))),
        ),
        (failed(transient, None), (true, 0), true, None),
        (
            failed(transient, None),
            (false, 12),
            true,
            Some(unknown(12)),
        ),
        // A failure that ends the call keeps its usage as its own.
        (failed(None, Some(usage)), (false, 12), false, None),
        (failed(None, None), (false, 12), false, Some(unknown(12))),
        (
            TransportError::transport(StreamClosed),
            (false, 5),
            false,
            Some(unknown(5)),
        ),
        (
            TransportError::RepetitiveOutput,
            (false, 9),
            false,
            Some(unknown(9)),
        ),
        (TransportError::ResponseBodyTooLarge, (true, 0), false, None),
    ];

    for (failure, streamed, resent, kept) in cases {
        let observer = Arc::new(RecordingObserver::default());
        let request = request_to(
            "http://unused".to_string(),
            RetryPolicy::default(),
            &observer,
        );
        let mut discarded = Vec::new();

        // Act
        let sent_again = transport
            .discard_stream(
                &request,
                &failure,
                streamed,
                &mut discarded,
                &mut RetryCount::default(),
            )
            .await;

        // Assert
        assert_eq!(sent_again, resent, "{failure:?}");
        assert_eq!(
            discarded,
            kept.into_iter().collect::<Vec<_>>(),
            "{failure:?}"
        );
    }
}

#[tokio::test]
async fn cancelling_while_waiting_for_a_rate_limit_reset_stops_promptly() {
    // Arrange
    let server = MockServer::start().await;
    respond(
        &server,
        ResponseTemplate::new(429).insert_header("Retry-After", "100"),
        u64::MAX,
    )
    .await;
    let observer = Arc::new(RecordingObserver::default());
    let request = request(&server, RetryPolicy::default(), &observer);
    let transport = HttpTransport::with_builder(reqwest::Client::builder(), REQUEST_TIMEOUT)
        .expect("HTTP client builds");
    let mut retries = RetryCount::default();

    // Act
    let finished = tokio::select! {
        result = transport.send(&request, &mut retries) => Some(result.map(drop)),
        () = observer.reported.notified() => None,
    };

    // Assert
    assert!(finished.is_none(), "the wait must not finish: {finished:?}");
    let delays = observer.delays();
    assert_eq!(delays.len(), 1);
    assert!(delays[0] >= Duration::from_secs(100), "{delays:?}");
    let requests = server.received_requests().await.expect("recording on");
    assert_eq!(requests.len(), 1, "a cancelled retry must not be sent");
}

#[tokio::test]
async fn cancelling_during_a_backoff_stops_promptly() {
    // Arrange
    let server = MockServer::start().await;
    respond(&server, ResponseTemplate::new(429), u64::MAX).await;
    let observer = Arc::new(RecordingObserver::default());
    let policy = RetryPolicy::default()
        .with_base_delay(Duration::from_hours(1))
        .with_max_backoff(Duration::from_hours(1));
    let request = request(&server, policy, &observer);
    let transport = HttpTransport::with_builder(reqwest::Client::builder(), REQUEST_TIMEOUT)
        .expect("HTTP client builds");
    let mut retries = RetryCount::default();

    // Act
    let finished = tokio::select! {
        result = transport.send(&request, &mut retries) => Some(result.map(drop)),
        () = observer.reported.notified() => None,
    };

    // Assert
    assert!(
        finished.is_none(),
        "the backoff must not finish: {finished:?}"
    );
    assert_eq!(observer.notices().len(), 1);
    let requests = server.received_requests().await.expect("recording on");
    assert_eq!(requests.len(), 1, "a cancelled retry must not be sent");
}

#[tokio::test]
async fn stops_reading_a_silent_stream_soon_after_its_provider_reported_a_failure() {
    // Arrange
    let listener = TcpListener::bind("127.0.0.1:0").expect("listener should bind");
    let address = listener.local_addr().expect("listener has an address");
    let (release, released) = std::sync::mpsc::channel::<()>();
    let head = "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\n";
    std::thread::spawn(move || -> std::io::Result<()> {
        // The first stream reports a failure and then stays open in silence.
        let (mut silent, _) = listener.accept()?;
        read_request(&mut silent)?;
        let failed = json!({"choices": [], "error": {"code": 504, "message": "Timed out"}});
        write!(silent, "{head}data: {failed}\n\n")?;
        silent.flush()?;
        let (mut answered, _) = listener.accept()?;
        read_request(&mut answered)?;
        let text = json!({"choices": [{"index": 0, "delta": {"content": "Ada"},
            "finish_reason": "stop"}]});
        write!(answered, "{head}data: {text}\n\ndata: [DONE]\n\n")?;
        drop(answered);
        let _ = released.recv();
        drop(silent);

        Ok(())
    });
    let observer = Arc::new(RecordingObserver::default());
    let spec = ProviderSpec::new(
        "custom",
        WireProtocol::ChatCompletions,
        format!("http://{address}/v1"),
    );
    let backend = ChatCompletionBackend::new(
        &spec,
        "model".to_string(),
        HeaderMap::new(),
        Arc::new(instant_transport()),
        Some(observer.clone()),
        None,
    );
    let request = model::ModelRequest::text_chat(
        "custom/model",
        vec![model::ModelMessage::User("Name someone".to_string())],
        Vec::new(),
    );

    // Act
    let generated = backend.generate(&request, &mut RetryCount::default()).await;
    drop(release);

    // Assert
    // The failed response reported no usage before the reading stopped.
    let answered = match generated {
        Ok(model::GeneratedResponse::Output {
            metadata, output, ..
        }) => Some((output, metadata.discarded_usage().to_vec())),
        _ => None,
    };
    assert_eq!(answered, Some(("Ada".to_string(), Vec::new())));
    let notices = observer.notices();
    assert_eq!(notices.len(), 1);
    assert_eq!(notices[0].status, Some(504));
}
