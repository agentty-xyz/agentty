//! HTTP transport tests for retries under a provider's [`RetryPolicy`]:
//! retried and final statuses, `Retry-After` forms and caps, jitter,
//! exhausted and mixed budgets, observer reports, and cancellation during a
//! wait.

use std::io::{Read as _, Write as _};
use std::net::TcpListener;
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime};

use async_trait::async_trait;
use reqwest::header::HeaderMap;
use serde_json::{Value, json};
use tokio::sync::Notify;
use wiremock::matchers::method;
use wiremock::{Mock, MockServer, ResponseTemplate};

use super::test_support::PostJson as _;
use super::{HttpTransport, ProviderRequest, RetryClock, RetryCount, TransportError};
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
            jitter: || 0.5,
            now,
            sleep: |_| tokio::time::sleep(Duration::ZERO),
        },
        ..HttpTransport::new(REQUEST_TIMEOUT)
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
async fn honors_retry_after_on_each_transient_status_within_the_cap() {
    // Arrange
    let cases = [
        (429, "30", Duration::from_secs(30)),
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
        let mut response = ResponseTemplate::new(429);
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
        ResponseTemplate::new(429).insert_header("Retry-After", "Wed, 21 Oct 2026 07:28:45 GMT"),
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
        message: None,
        status: status.map(|status| reqwest::StatusCode::from_u16(status).expect("valid status")),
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
            .retry_stream(&request, &failure, &mut RetryCount::default())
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
async fn cancelling_during_a_backoff_stops_promptly() {
    // Arrange
    let server = MockServer::start().await;
    respond(&server, ResponseTemplate::new(429), u64::MAX).await;
    let observer = Arc::new(RecordingObserver::default());
    let policy = RetryPolicy::default()
        .with_base_delay(Duration::from_hours(1))
        .with_max_backoff(Duration::from_hours(1));
    let request = request(&server, policy, &observer);
    let transport = HttpTransport::new(REQUEST_TIMEOUT);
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
