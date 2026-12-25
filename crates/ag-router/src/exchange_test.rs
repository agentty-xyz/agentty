//! Exchange recording tests: the files of unstreamed, streamed, retried,
//! and unanswered exchanges, what is withheld from them, who may access
//! them, names that exist already, a recording that ends because it cannot
//! be written or kept up with, and waiting for what is queued.

use std::collections::{BTreeMap, HashMap};
use std::fs;
use std::net::SocketAddr;
#[cfg(unix)]
use std::os::unix::fs::PermissionsExt as _;
use std::path::Path;
use std::sync::{Arc, Mutex, mpsc};
use std::time::Duration;

use reqwest::header::{HeaderMap, HeaderValue};
use serde_json::{Value, json};
use wiremock::matchers::method;
use wiremock::{Mock, MockServer, ResponseTemplate};

use super::{
    ExchangeRecorder, Recording, Reporter, Writer, flush_exchange_recordings, report_to_stderr,
};
use crate::http::{HttpTransport, ProviderRequest, RetryCount, TransportError};
use crate::retry::RetryPolicy;

/// Name of the directory a test recorder writes into.
const RUN: &str = "run";

/// Messages a recorder reported.
type Reports = Arc<Mutex<Vec<String>>>;

/// Returns a temporary directory only the user can access, as a recording
/// requires of a directory that exists.
fn scratch() -> tempfile::TempDir {
    let mut builder = tempfile::Builder::new();
    #[cfg(unix)]
    builder.permissions(fs::Permissions::from_mode(0o700));

    builder.tempdir().expect("temporary directory")
}

/// Returns a reporter and the messages it is told.
fn reporter() -> (Reporter, Reports) {
    let reports = Reports::default();
    let sink = Arc::clone(&reports);
    let reporter: Reporter = Arc::new(move |message| {
        sink.lock().expect("reports lock").push(message.to_string());
    });

    (reporter, reports)
}

/// Returns a transport recording into the directory `run` of `directory`,
/// and what its recorder reports. Dropping the transport waits until the
/// recording is written.
fn recording_into(directory: &Path, run: &str) -> (HttpTransport, Reports) {
    let (reporter, reports) = reporter();
    let recorder = ExchangeRecorder::new(directory.to_path_buf(), run, reporter);
    let transport =
        HttpTransport::with_builder(reqwest::Client::builder(), Duration::from_secs(30))
            .expect("HTTP client builds")
            .recording(Arc::new(recorder));

    (transport, reports)
}

/// Returns a request to `origin` whose endpoint and headers carry made-up
/// values a recording must withhold, each marked with the word `secret`,
/// retried quickly.
fn marked_request(origin: &str) -> ProviderRequest {
    let mut authorization = HeaderValue::from_static("Bearer bearer-secret");
    authorization.set_sensitive(true);
    let mut headers = HeaderMap::new();
    headers.insert("authorization", authorization);
    headers.insert("cookie", HeaderValue::from_static("session=cookie-secret"));
    // A header the router does not know, which nothing marks sensitive.
    headers.insert("x-custom-trace", HeaderValue::from_static("trace-secret"));
    headers.insert("anthropic-version", HeaderValue::from_static("2023-06-01"));
    headers.append("anthropic-beta", HeaderValue::from_static("first"));
    headers.append("anthropic-beta", HeaderValue::from_static("second"));
    let endpoint = origin.replacen("http://", "http://user:url-secret@", 1);

    ProviderRequest::new(
        headers,
        format!("{endpoint}/path-secret/v1/messages?key=query-secret"),
        json!({"model": "model", "messages": [{"role": "user", "content": "Hello"}]}),
    )
    .with_route("messages")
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

/// Starts a server answering every request with `answer`.
async fn server(answer: ResponseTemplate) -> MockServer {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(answer)
        .mount(&server)
        .await;

    server
}

/// Returns a JSON answer.
fn answer() -> ResponseTemplate {
    ResponseTemplate::new(200).set_body_json(json!({"answer": "Ada"}))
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

/// Asserts that no recorded file carries a marked value of [`marked_request`].
fn assert_no_secret(files: &BTreeMap<String, String>) {
    for (name, text) in files {
        assert!(!text.contains("secret"), "{name}: {text}");
    }
}

/// Returns the permission bits of `path`.
#[cfg(unix)]
fn mode(path: &Path) -> u32 {
    fs::metadata(path)
        .expect("path should exist")
        .permissions()
        .mode()
        & 0o777
}

#[tokio::test]
async fn records_an_unstreamed_exchange_without_secrets() {
    // Arrange
    let server = server(
        ResponseTemplate::new(200)
            .insert_header("request-id", "req_1")
            .insert_header("x-ratelimit-remaining-requests", "41")
            .insert_header("set-cookie", "session=response-secret")
            .insert_header("x-account", "account-secret")
            .set_body_json(json!({"answer": "Ada"})),
    )
    .await;
    let scratch = scratch();
    let (transport, reports) = recording_into(scratch.path(), RUN);
    let request = marked_request(&server.uri());

    // Act
    let body = exchange(&transport, &request)
        .await
        .expect("request should succeed");
    drop(transport);

    // Assert
    let files = recorded(&scratch.path().join(RUN));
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
            "headers": {
                "anthropic-beta": "first, second",
                "anthropic-version": "2023-06-01",
                "authorization": "<redacted>",
                "cookie": "<redacted>",
                "x-custom-trace": "<redacted>",
            },
            "origin": server.uri(),
            "route": "messages",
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
    let server = server(ResponseTemplate::new(200).set_body_raw(events, "text/event-stream")).await;
    let scratch = scratch();
    let (transport, _reports) = recording_into(scratch.path(), RUN);

    // Act
    let body = exchange(&transport, &marked_request(&server.uri()))
        .await
        .expect("request should succeed");
    drop(transport);

    // Assert
    let files = recorded(&scratch.path().join(RUN));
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
        .respond_with(answer())
        .mount(&server)
        .await;
    let scratch = scratch();
    let (transport, _reports) = recording_into(scratch.path(), RUN);

    // Act
    exchange(&transport, &marked_request(&server.uri()))
        .await
        .expect("the retried request should succeed");
    drop(transport);

    // Assert
    let files = recorded(&scratch.path().join(RUN));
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
    // Arrange: nothing can listen on port 0, whereas another test's server
    // can take a port freed after binding.
    let address = SocketAddr::from(([127, 0, 0, 1], 0));
    let scratch = scratch();
    let (transport, _reports) = recording_into(scratch.path(), RUN);

    // Act
    let result = exchange(&transport, &marked_request(&format!("http://{address}"))).await;
    drop(transport);

    // Assert
    result.expect_err("a failed connection must fail");
    let files = recorded(&scratch.path().join(RUN));
    let head = recorded_json(&files, "0001-response-head.json");
    assert!(head["error"].is_string(), "{head}");
    assert!(!files.contains_key("0001-response.json"), "{files:?}");
    // Every retry of the failed connection is an exchange of its own.
    assert!(files.contains_key("0002-request.json"), "{files:?}");
    assert_no_secret(&files);
}

#[tokio::test]
async fn names_no_origin_or_route_it_does_not_know() {
    // Arrange
    let scratch = scratch();
    let (transport, _reports) = recording_into(scratch.path(), RUN);
    let request = ProviderRequest::new(
        HeaderMap::new(),
        "path-secret, not a URL".to_string(),
        json!({}),
    )
    .with_retry(
        RetryPolicy::default().with_base_delay(Duration::from_millis(1)),
        None,
    );

    // Act
    let result = exchange(&transport, &request).await;
    drop(transport);

    // Assert
    result.expect_err("an invalid endpoint must fail");
    let files = recorded(&scratch.path().join(RUN));
    assert_eq!(
        recorded_json(&files, "0001-request-head.json"),
        json!({"headers": {}, "origin": "<invalid>", "route": null})
    );
    assert_no_secret(&files);
}

#[cfg(unix)]
#[tokio::test]
async fn creates_directories_and_files_for_the_user_alone() {
    // Arrange
    let server = server(answer()).await;
    let scratch = scratch();
    let directory = scratch.path().join("nested").join("exchanges");
    let (transport, _reports) = recording_into(&directory, RUN);

    // Act
    exchange(&transport, &marked_request(&server.uri()))
        .await
        .expect("request should succeed");
    drop(transport);

    // Assert
    assert_eq!(mode(&scratch.path().join("nested")), 0o700);
    assert_eq!(mode(&directory), 0o700);
    assert_eq!(mode(&directory.join(RUN)), 0o700);
    let files = recorded(&directory.join(RUN));
    assert_eq!(files.len(), 4, "{files:?}");
    for name in files.keys() {
        assert_eq!(mode(&directory.join(RUN).join(name)), 0o600, "{name}");
    }
}

#[cfg(unix)]
#[tokio::test]
async fn refuses_a_directory_other_users_can_access() {
    // Arrange
    let server = server(answer()).await;
    let scratch = scratch();
    fs::set_permissions(scratch.path(), fs::Permissions::from_mode(0o750))
        .expect("permissions should change");
    let (transport, reports) = recording_into(scratch.path(), RUN);

    // Act
    let body = exchange(&transport, &marked_request(&server.uri())).await;
    drop(transport);

    // Assert
    assert_eq!(
        body.expect("request should succeed"),
        br#"{"answer":"Ada"}"#
    );
    let reports = reports.lock().expect("reports lock");
    assert_eq!(reports.len(), 1, "{reports:?}");
    assert!(reports[0].contains("other users"), "{reports:?}");
    assert!(!scratch.path().join(RUN).exists());
    assert_eq!(mode(scratch.path()), 0o750);
}

#[tokio::test]
async fn recorders_of_one_directory_write_apart() {
    // Arrange
    let server = server(answer()).await;
    let scratch = scratch();
    let (first, first_reports) = recording_into(scratch.path(), "100-1");
    let (second, second_reports) = recording_into(scratch.path(), "100-2");
    let request = marked_request(&server.uri());

    // Act
    exchange(&first, &request)
        .await
        .expect("first request should succeed");
    exchange(&second, &request)
        .await
        .expect("second request should succeed");
    drop((first, second));

    // Assert
    for run in ["100-1", "100-2"] {
        let files = recorded(&scratch.path().join(run));
        assert_eq!(files.len(), 4, "{run}: {files:?}");
        assert!(files.contains_key("0001-response.json"), "{run}: {files:?}");
    }
    assert!(first_reports.lock().expect("reports lock").is_empty());
    assert!(second_reports.lock().expect("reports lock").is_empty());
}

#[tokio::test]
async fn refuses_a_run_directory_that_exists() {
    // Arrange
    let server = server(answer()).await;
    let scratch = scratch();
    fs::create_dir(scratch.path().join(RUN)).expect("earlier directory should be created");
    fs::write(
        scratch.path().join(RUN).join("0001-request.json"),
        "earlier",
    )
    .expect("earlier file should write");
    let (transport, reports) = recording_into(scratch.path(), RUN);

    // Act
    let body = exchange(&transport, &marked_request(&server.uri())).await;
    drop(transport);

    // Assert
    assert_eq!(
        body.expect("request should succeed"),
        br#"{"answer":"Ada"}"#
    );
    assert_eq!(reports.lock().expect("reports lock").len(), 1);
    let files = recorded(&scratch.path().join(RUN));
    assert_eq!(
        files.into_iter().collect::<Vec<_>>(),
        [("0001-request.json".to_string(), "earlier".to_string())]
    );
}

#[cfg(unix)]
#[tokio::test]
async fn never_follows_a_link_planted_at_the_next_file_name() {
    // Arrange
    let server = server(answer()).await;
    let scratch = scratch();
    let directory = scratch.path().join("exchanges");
    let target = scratch.path().join("target");
    fs::write(&target, "untouched").expect("target should write");
    let (transport, reports) = recording_into(&directory, RUN);
    let request = marked_request(&server.uri());
    exchange(&transport, &request)
        .await
        .expect("first request should succeed");
    // The writer runs on its own thread; wait for the first exchange.
    while !directory.join(RUN).join("0001-response.json").exists() {
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    std::os::unix::fs::symlink(&target, directory.join(RUN).join("0002-request-head.json"))
        .expect("link should be planted");

    // Act
    let first = exchange(&transport, &request).await;
    let second = exchange(&transport, &request).await;
    drop(transport);

    // Assert
    assert_eq!(
        first.expect("request should succeed"),
        br#"{"answer":"Ada"}"#
    );
    assert_eq!(
        second.expect("request should succeed"),
        br#"{"answer":"Ada"}"#
    );
    assert_eq!(
        fs::read_to_string(&target).expect("target should read"),
        "untouched"
    );
    let reports = reports.lock().expect("reports lock");
    assert_eq!(reports.len(), 1, "{reports:?}");
    assert!(!directory.join(RUN).join("0002-request.json").exists());
    assert!(!directory.join(RUN).join("0003-request.json").exists());
}

#[tokio::test]
async fn reports_a_failure_to_write_once_and_keeps_answering() {
    // Arrange
    let server = server(answer()).await;
    let scratch = scratch();
    let occupied = scratch.path().join("occupied");
    fs::write(&occupied, "a file, not a directory").expect("file should write");
    let (reporter, reports) = reporter();
    let standard_error = move |message: &str| {
        report_to_stderr(message);
        reporter(message);
    };
    let recorder = ExchangeRecorder::new(occupied.clone(), RUN, Arc::new(standard_error));
    let transport =
        HttpTransport::with_builder(reqwest::Client::builder(), Duration::from_secs(30))
            .expect("HTTP client builds")
            .recording(Arc::new(recorder));
    let request = marked_request(&server.uri());

    // Act
    let first = exchange(&transport, &request).await;
    let second = exchange(&transport, &request).await;
    drop(transport);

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
async fn ends_the_recording_when_writing_falls_behind_without_failing_the_request() {
    // Arrange
    let server = server(answer()).await;
    let scratch = scratch();
    let (reporter, reports) = reporter();
    // A queue of one record that nothing drains: the request fills it.
    let (queue, records) = mpsc::sync_channel(1);
    let recording = Arc::new(Recording::new(scratch.path().to_path_buf(), reporter));
    let recorder = Arc::new(ExchangeRecorder::queueing(queue, recording, None));
    let transport =
        HttpTransport::with_builder(reqwest::Client::builder(), Duration::from_secs(30))
            .expect("HTTP client builds")
            .recording(Arc::clone(&recorder));
    let request = marked_request(&server.uri());

    // Act
    let first = exchange(&transport, &request).await;
    let second = exchange(&transport, &request).await;
    drop((transport, recorder));

    // Assert
    assert_eq!(first.expect("first request"), br#"{"answer":"Ada"}"#);
    assert_eq!(second.expect("second request"), br#"{"answer":"Ada"}"#);
    let reports = reports.lock().expect("reports lock");
    assert_eq!(reports.len(), 1, "{reports:?}");
    assert!(reports[0].contains("fell behind"), "{reports:?}");
    assert_eq!(records.try_iter().count(), 1);
    assert_eq!(fs::read_dir(scratch.path()).expect("directory").count(), 0);
}

/// Returns a writer of `recording` into its directory [`RUN`].
fn writer(recording: &Arc<Recording>) -> Writer {
    Writer {
        bodies: HashMap::new(),
        directory: recording.directory.join(RUN),
        is_prepared: false,
        recording: Arc::clone(recording),
    }
}

#[tokio::test]
async fn flush_waits_for_the_records_queued_before_writing_fell_behind() {
    // Arrange
    let server = server(answer()).await;
    let scratch = scratch();
    let (reporter, reports) = reporter();
    // Room for the request, the response head, and its body, but not for
    // the end of the exchange, which ends the recording.
    let (queue, records) = mpsc::sync_channel(3);
    let recording = Arc::new(Recording::new(scratch.path().to_path_buf(), reporter));
    let writer = writer(&recording);
    let recorder = Arc::new(ExchangeRecorder::queueing(queue, recording, None));
    let transport =
        HttpTransport::with_builder(reqwest::Client::builder(), Duration::from_secs(30))
            .expect("HTTP client builds")
            .recording(Arc::clone(&recorder));
    let request = marked_request(&server.uri());
    exchange(&transport, &request)
        .await
        .expect("request should succeed");
    let fell_behind = reports.lock().expect("reports lock").clone();
    // The writer starts only now, with the ended recording's queue full.
    let writing = std::thread::spawn(move || writer.run(&records));

    // Act
    let is_flushed = recorder.flush(Duration::from_secs(3_600));
    // Read while the writer still waits for records.
    let files = recorded(&scratch.path().join(RUN));
    drop((transport, recorder));
    writing.join().expect("writer should end");

    // Assert
    assert!(is_flushed);
    assert_eq!(fell_behind.len(), 1, "{fell_behind:?}");
    assert!(fell_behind[0].contains("fell behind"), "{fell_behind:?}");
    assert_eq!(
        files["0001-request.json"],
        serde_json::to_string(request.payload()).expect("payload should serialize")
    );
    assert_eq!(files["0001-response.json"], r#"{"answer":"Ada"}"#);
    assert_eq!(reports.lock().expect("reports lock").len(), 1);
}

#[tokio::test]
async fn flush_returns_at_once_when_the_writer_ended() {
    // Arrange
    let server = server(answer()).await;
    let scratch = scratch();
    let occupied = scratch.path().join("occupied");
    fs::write(&occupied, "a file, not a directory").expect("file should write");
    let (reporter, reports) = reporter();
    let (queue, records) = mpsc::sync_channel(64);
    let recording = Arc::new(Recording::new(occupied, reporter));
    let writer = writer(&recording);
    let recorder = Arc::new(ExchangeRecorder::queueing(queue, recording, None));
    let transport =
        HttpTransport::with_builder(reqwest::Client::builder(), Duration::from_secs(30))
            .expect("HTTP client builds")
            .recording(Arc::clone(&recorder));
    exchange(&transport, &marked_request(&server.uri()))
        .await
        .expect("request should succeed");
    // The writer cannot write the first of the queued records, and ends
    // with the others unwritten.
    std::thread::spawn(move || writer.run(&records))
        .join()
        .expect("writer should end");

    // Act
    let is_flushed = recorder.flush(Duration::from_secs(3_600));

    // Assert
    assert!(is_flushed);
    let reports = reports.lock().expect("reports lock");
    assert_eq!(reports.len(), 1, "{reports:?}");
    assert!(reports[0].contains("stopped"), "{reports:?}");
}

#[tokio::test]
async fn flush_waits_until_the_last_exchange_is_written() {
    // Arrange
    let server = server(answer()).await;
    let scratch = scratch();
    let (reporter, reports) = reporter();
    let recorder = Arc::new(ExchangeRecorder::new(
        scratch.path().to_path_buf(),
        RUN,
        reporter,
    ));
    let transport =
        HttpTransport::with_builder(reqwest::Client::builder(), Duration::from_secs(30))
            .expect("HTTP client builds")
            .recording(Arc::clone(&recorder));
    let request = marked_request(&server.uri());
    exchange(&transport, &request)
        .await
        .expect("first request should succeed");
    exchange(&transport, &request)
        .await
        .expect("last request should succeed");

    // Act
    let is_flushed = recorder.flush(Duration::from_secs(60));
    // Read while the recorder and its writer thread are alive.
    let files = recorded(&scratch.path().join(RUN));
    let is_flushed_again = recorder.flush(Duration::ZERO);

    // Assert
    assert!(is_flushed);
    assert!(is_flushed_again);
    assert_eq!(files.len(), 8, "{files:?}");
    assert_eq!(files["0002-response.json"], r#"{"answer":"Ada"}"#);
    assert!(reports.lock().expect("reports lock").is_empty());
}

#[tokio::test]
async fn flush_stops_waiting_for_a_writer_that_does_not_write() {
    // Arrange
    let server = server(answer()).await;
    let scratch = scratch();
    let (reporter, reports) = reporter();
    // A queue with room for the exchange that nothing drains.
    let (queue, records) = mpsc::sync_channel(64);
    let recording = Arc::new(Recording::new(scratch.path().to_path_buf(), reporter));
    let recorder = Arc::new(ExchangeRecorder::queueing(queue, recording, None));
    let transport =
        HttpTransport::with_builder(reqwest::Client::builder(), Duration::from_secs(30))
            .expect("HTTP client builds")
            .recording(Arc::clone(&recorder));
    let body = exchange(&transport, &marked_request(&server.uri())).await;

    // Act
    let is_flushed = recorder.flush(Duration::from_millis(50));

    // Assert
    assert!(!is_flushed);
    assert_eq!(
        body.expect("request should succeed"),
        br#"{"answer":"Ada"}"#
    );
    assert!(records.try_iter().count() > 1);
    assert!(reports.lock().expect("reports lock").is_empty());
}

#[tokio::test]
async fn refuses_a_directory_named_through_its_parent() {
    // Arrange
    let server = server(answer()).await;
    let scratch = scratch();
    let directory = scratch.path().join("missing").join("..").join("exchanges");
    let (transport, reports) = recording_into(&directory, RUN);

    // Act
    let body = exchange(&transport, &marked_request(&server.uri())).await;
    drop(transport);

    // Assert
    assert_eq!(
        body.expect("request should succeed"),
        br#"{"answer":"Ada"}"#
    );
    let reports = reports.lock().expect("reports lock");
    assert_eq!(reports.len(), 1, "{reports:?}");
    assert!(reports[0].contains("`..`"), "{reports:?}");
    assert_eq!(fs::read_dir(scratch.path()).expect("directory").count(), 0);
}

#[test]
fn shares_one_recorder_for_a_directory() {
    // Arrange
    let scratch = scratch();
    let (first_reporter, _first_reports) = reporter();
    let (second_reporter, _second_reports) = reporter();

    // Act
    let first = ExchangeRecorder::shared(scratch.path().to_path_buf(), first_reporter);
    let second = ExchangeRecorder::shared(scratch.path().to_path_buf(), second_reporter);
    let other = ExchangeRecorder::shared(scratch.path().join("other"), Arc::new(report_to_stderr));

    let is_flushed = flush_exchange_recordings(Duration::from_secs(60));

    // Assert
    assert!(Arc::ptr_eq(&first, &second));
    assert!(!Arc::ptr_eq(&first, &other));
    assert!(is_flushed, "recorders nothing was queued for are flushed");
}
