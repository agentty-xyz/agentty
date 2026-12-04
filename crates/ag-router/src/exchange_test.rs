//! Exchange recording tests: the files of unstreamed, streamed, retried,
//! and unanswered exchanges, withheld secrets, numbering after earlier
//! recordings, and a failure to write that is reported once.

use std::collections::BTreeMap;
use std::fs;
use std::net::TcpListener;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use reqwest::header::{HeaderMap, HeaderValue};
use serde_json::{Value, json};
use wiremock::matchers::method;
use wiremock::{Mock, MockServer, ResponseTemplate};

use super::ExchangeRecorder;
use crate::http::{HttpTransport, ProviderRequest, RetryCount, TransportError};
use crate::retry::RetryPolicy;

/// Messages a recorder reported.
type Reports = Arc<Mutex<Vec<String>>>;

/// Returns a transport recording into `directory`, and what its recorder
/// reports.
fn recording_transport(directory: &Path) -> (HttpTransport, Reports) {
    let reports = Reports::default();
    let reported = Arc::clone(&reports);
    let recorder = ExchangeRecorder::new(
        directory.to_path_buf(),
        Box::new(move |message| {
            reported
                .lock()
                .expect("reports lock")
                .push(message.to_string());
        }),
    );
    let transport = HttpTransport::new(Duration::from_secs(30)).recording(Arc::new(recorder));

    (transport, reports)
}

/// Returns a request to `origin` whose endpoint and headers carry secrets,
/// retried quickly.
fn secret_request(origin: &str) -> ProviderRequest {
    let mut authorization = HeaderValue::from_static("Bearer bearer-secret");
    authorization.set_sensitive(true);
    let mut gateway_key = HeaderValue::from_static("gateway-secret");
    gateway_key.set_sensitive(true);
    let mut headers = HeaderMap::new();
    headers.insert("authorization", authorization);
    headers.insert("x-gateway-key", gateway_key);
    headers.insert("cookie", HeaderValue::from_static("session=cookie-secret"));
    headers.append("anthropic-beta", HeaderValue::from_static("first"));
    headers.append("anthropic-beta", HeaderValue::from_static("second"));
    let endpoint = origin.replacen("http://", "http://user:url-secret@", 1);

    ProviderRequest::new(
        headers,
        format!("{endpoint}/v1/messages?key=query-secret"),
        json!({"model": "model", "messages": [{"role": "user", "content": "Hello"}]}),
    )
    .with_retry(
        RetryPolicy::default().with_base_delay(Duration::from_millis(1)),
        None,
    )
}

/// Sends `request` and reads its whole response body.
async fn exchange(
    transport: &HttpTransport,
    request: &ProviderRequest,
) -> Result<Vec<u8>, TransportError> {
    let mut response = transport.send(request, &mut RetryCount::default()).await?;
    let mut body = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(TransportError::reqwest)? {
        body.extend_from_slice(&chunk);
    }

    Ok(body)
}

/// Returns the text of every file in `directory` by name.
fn recorded(directory: &Path) -> BTreeMap<String, String> {
    fs::read_dir(directory)
        .expect("recording directory should exist")
        .map(|entry| {
            let entry = entry.expect("directory entry should read");
            let text = fs::read_to_string(entry.path()).expect("recorded file should be text");

            (entry.file_name().to_string_lossy().into_owned(), text)
        })
        .collect()
}

/// Returns the JSON recorded in the file `name`.
fn recorded_json(files: &BTreeMap<String, String>, name: &str) -> Value {
    serde_json::from_str(&files[name]).expect("recorded file should be JSON")
}

/// Asserts that no recorded file carries a secret of [`secret_request`].
fn assert_no_secret(files: &BTreeMap<String, String>) {
    for (name, text) in files {
        assert!(!text.contains("secret"), "{name}: {text}");
    }
}

#[tokio::test]
async fn records_an_unstreamed_exchange_without_secrets() {
    // Arrange
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header("request-id", "req_1")
                .insert_header("x-ratelimit-remaining-requests", "41")
                .insert_header("set-cookie", "session=response-secret")
                .insert_header("x-account", "account-secret")
                .set_body_json(json!({"answer": "Ada"})),
        )
        .mount(&server)
        .await;
    let directory = tempfile::tempdir().expect("temporary directory");
    let directory = directory.path().join("exchanges");
    let (transport, reports) = recording_transport(&directory);
    let request = secret_request(&server.uri());

    // Act
    let body = exchange(&transport, &request)
        .await
        .expect("request should succeed");

    // Assert
    let files = recorded(&directory);
    assert_eq!(
        files.keys().map(String::as_str).collect::<Vec<_>>(),
        [
            "0001-request-head.json",
            "0001-request.json",
            "0001-response-head.json",
            "0001-response.json",
        ]
    );
    assert_eq!(
        recorded_json(&files, "0001-request-head.json"),
        json!({
            "endpoint": format!("{}/v1/messages", server.uri()),
            "headers": {
                "anthropic-beta": "first, second",
                "authorization": "<redacted>",
                "cookie": "<redacted>",
                "x-gateway-key": "<redacted>",
            },
        })
    );
    assert_eq!(
        files["0001-request.json"],
        serde_json::to_string(request.payload()).expect("payload should serialize")
    );
    let head = recorded_json(&files, "0001-response-head.json");
    assert_eq!(head["status"], 200);
    assert_eq!(head["headers"]["request-id"], "req_1");
    assert_eq!(head["headers"]["x-ratelimit-remaining-requests"], "41");
    assert_eq!(head["headers"]["content-type"], "application/json");
    assert!(head["headers"].get("x-account").is_none(), "{head}");
    assert_eq!(files["0001-response.json"].as_bytes(), body);
    assert_no_secret(&files);
    assert!(reports.lock().expect("reports lock").is_empty());
}

#[tokio::test]
async fn records_the_raw_events_of_a_streamed_response() {
    // Arrange
    let events =
        "event: delta\ndata: {\"text\":\"Ad\"}\n\ndata: {\"text\":\"a\"}\n\ndata: [DONE]\n\n";
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(ResponseTemplate::new(200).set_body_raw(events, "text/event-stream"))
        .mount(&server)
        .await;
    let directory = tempfile::tempdir().expect("temporary directory");
    let (transport, _reports) = recording_transport(directory.path());

    // Act
    let body = exchange(&transport, &secret_request(&server.uri()))
        .await
        .expect("request should succeed");

    // Assert
    let files = recorded(directory.path());
    assert_eq!(body, events.as_bytes());
    assert_eq!(files["0001-response.sse"], events);
    assert_no_secret(&files);
}

#[tokio::test]
async fn numbers_each_attempt_of_a_retried_request() {
    // Arrange
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(
            ResponseTemplate::new(503)
                .insert_header("retry-after", "0")
                .set_body_raw("overloaded", "text/plain"),
        )
        .up_to_n_times(1)
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"answer": "Ada"})))
        .mount(&server)
        .await;
    let directory = tempfile::tempdir().expect("temporary directory");
    let (transport, _reports) = recording_transport(directory.path());

    // Act
    exchange(&transport, &secret_request(&server.uri()))
        .await
        .expect("the retried request should succeed");

    // Assert
    let files = recorded(directory.path());
    assert_eq!(files.len(), 8, "{files:?}");
    let refused = recorded_json(&files, "0001-response-head.json");
    assert_eq!(refused["status"], 503);
    assert_eq!(refused["headers"]["retry-after"], "0");
    assert_eq!(files["0001-response.txt"], "overloaded");
    assert_eq!(files["0001-request.json"], files["0002-request.json"]);
    assert_eq!(
        recorded_json(&files, "0002-response-head.json")["status"],
        200
    );
    assert_eq!(files["0002-response.json"], r#"{"answer":"Ada"}"#);
}

#[tokio::test]
async fn records_the_failure_of_an_unanswered_request() {
    // Arrange
    let listener = TcpListener::bind("127.0.0.1:0").expect("listener should bind");
    let address = listener.local_addr().expect("listener address");
    drop(listener);
    let directory = tempfile::tempdir().expect("temporary directory");
    let (transport, _reports) = recording_transport(directory.path());

    // Act
    let result = exchange(&transport, &secret_request(&format!("http://{address}"))).await;

    // Assert
    result.expect_err("a refused connection must fail");
    let files = recorded(directory.path());
    let head = recorded_json(&files, "0001-response-head.json");
    assert!(head["error"].is_string(), "{head}");
    assert!(!files.contains_key("0001-response.json"), "{files:?}");
    // Every retry of the refused connection is an exchange of its own.
    assert!(files.contains_key("0002-request.json"), "{files:?}");
    assert_no_secret(&files);
}

#[tokio::test]
async fn continues_the_numbering_of_an_earlier_recording() {
    // Arrange
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({})))
        .mount(&server)
        .await;
    let directory = tempfile::tempdir().expect("temporary directory");
    for name in ["0007-request.json", "notes.txt", "draft-0009.json"] {
        fs::write(directory.path().join(name), "{}").expect("earlier file should write");
    }
    let (transport, _reports) = recording_transport(directory.path());

    // Act
    exchange(&transport, &secret_request(&server.uri()))
        .await
        .expect("request should succeed");

    // Assert
    let files = recorded(directory.path());
    assert!(files.contains_key("0008-response.json"), "{files:?}");
    assert!(!files.contains_key("0001-request.json"), "{files:?}");
}

#[tokio::test]
async fn reports_a_failure_to_write_once_and_keeps_answering() {
    // Arrange
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"answer": "Ada"})))
        .mount(&server)
        .await;
    let scratch = tempfile::tempdir().expect("temporary directory");
    let occupied = scratch.path().join("occupied");
    fs::write(&occupied, "a file, not a directory").expect("file should write");
    let (transport, reports) = recording_transport(&occupied);
    let request = secret_request(&server.uri());

    // Act
    let first = exchange(&transport, &request).await;
    let second = exchange(&transport, &request).await;

    // Assert
    assert_eq!(first.expect("first request"), br#"{"answer":"Ada"}"#);
    assert_eq!(second.expect("second request"), br#"{"answer":"Ada"}"#);
    let reports = reports.lock().expect("reports lock");
    assert_eq!(reports.len(), 1, "{reports:?}");
    assert!(
        reports[0].starts_with("Recording provider exchanges to `"),
        "{reports:?}"
    );
    assert_eq!(
        fs::read_to_string(&occupied).expect("file should read"),
        "a file, not a directory"
    );
}

#[tokio::test]
async fn stops_recording_a_response_once_writing_failed() {
    // Arrange
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"answer": "Ada"})))
        .mount(&server)
        .await;
    let directory = tempfile::tempdir().expect("temporary directory");
    let (transport, reports) = recording_transport(directory.path());
    let request = secret_request(&server.uri());
    // A directory where the response head belongs fails that write only.
    fs::create_dir(directory.path().join("0001-response-head.json"))
        .expect("blocking directory should be created");

    // Act
    let body = exchange(&transport, &request).await;

    // Assert
    assert_eq!(
        body.expect("request should succeed"),
        br#"{"answer":"Ada"}"#
    );
    assert_eq!(reports.lock().expect("reports lock").len(), 1);
    assert!(!directory.path().join("0001-response.json").exists());
    assert!(directory.path().join("0001-request.json").exists());
}

#[tokio::test]
async fn shares_one_recorder_for_a_directory_and_reports_on_standard_error() {
    // Arrange
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({})))
        .mount(&server)
        .await;
    let scratch = tempfile::tempdir().expect("temporary directory");
    let occupied = scratch.path().join("occupied");
    fs::write(&occupied, "").expect("file should write");
    let recorder = ExchangeRecorder::shared(occupied.clone());
    let transport = HttpTransport::new(Duration::from_secs(30)).recording(Arc::clone(&recorder));

    // Act
    let body = exchange(&transport, &secret_request(&server.uri())).await;

    // Assert
    assert_eq!(body.expect("request should succeed"), b"{}");
    assert!(Arc::ptr_eq(&recorder, &ExchangeRecorder::shared(occupied)));
}
