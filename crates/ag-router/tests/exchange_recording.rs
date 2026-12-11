//! A router records its provider exchanges only when asked to: for every
//! wire protocol, the request as sent and the raw streamed response, each
//! attempt apart and numbered across routers, with no secret on disk.

use std::collections::BTreeMap;
use std::error::Error;
use std::fmt::Write as _;
use std::fs;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use ag_router::{
    Auth, Completion, HttpClientError, ModelMessage, ModelRequest, ProviderSpec, RetryPolicy,
    Router, WireProtocol,
};
use serde_json::{Value, json};
use wiremock::matchers::method;
use wiremock::{Mock, MockServer, ResponseTemplate};

const PROMPT: &str = "Name the author of the first program";

/// Returns each wire protocol with the events announcing a response and
/// the events of a whole response answering `Ada`.
fn protocols() -> [(WireProtocol, Vec<Value>, Vec<Value>); 3] {
    let created = json!({"type": "response.created",
        "response": {"id": "resp_1", "status": "in_progress"}});
    let role = json!({"id": "chat_1", "model": "model",
        "choices": [{"index": 0, "delta": {"role": "assistant", "content": ""}}]});
    let start = json!({"type": "message_start", "message": {
        "id": "msg_1", "type": "message", "role": "assistant", "model": "model",
        "content": [], "stop_reason": null,
        "usage": {"input_tokens": 1, "output_tokens": 1}
    }});

    [
        (
            WireProtocol::Responses,
            vec![created.clone()],
            vec![
                created,
                json!({"type": "response.output_item.done", "item": {
                    "type": "message", "id": "msg_1", "role": "assistant",
                    "status": "completed",
                    "content": [{"type": "output_text", "text": "Ada", "annotations": []}]
                }}),
                json!({"type": "response.completed", "response": {
                    "id": "resp_1", "model": "model", "output": [], "status": "completed"
                }}),
            ],
        ),
        (
            WireProtocol::ChatCompletions,
            vec![role.clone()],
            vec![
                role,
                json!({"choices": [{"index": 0, "delta": {"content": "Ada"}}]}),
                json!({"choices": [{"index": 0, "delta": {}, "finish_reason": "stop"}]}),
            ],
        ),
        (
            WireProtocol::AnthropicMessages,
            vec![start.clone()],
            vec![
                start,
                json!({"type": "content_block_start", "index": 0,
                    "content_block": {"type": "text", "text": ""}}),
                json!({"type": "content_block_delta", "index": 0,
                    "delta": {"type": "text_delta", "text": "Ada"}}),
                json!({"type": "content_block_stop", "index": 0}),
                json!({"type": "message_delta", "delta": {"stop_reason": "end_turn"},
                    "usage": {"output_tokens": 2}}),
                json!({"type": "message_stop"}),
            ],
        ),
    ]
}

/// Returns `events` as server-sent events.
fn sse(events: &[Value]) -> String {
    events.iter().fold(String::new(), |mut body, event| {
        let _ = write!(body, "data: {event}\n\n");

        body
    })
}

/// Mounts `stream` on `server` as the answer to its next `times` requests.
async fn mount(server: &MockServer, stream: &str, times: u64) {
    Mock::given(method("POST"))
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header("x-request-id", "req_1")
                .insert_header("set-cookie", "session=cookie-secret")
                .set_body_raw(stream.to_string(), "text/event-stream"),
        )
        .up_to_n_times(times)
        .mount(server)
        .await;
}

/// Returns a router of one `wire` specification for `server` whose base
/// path, authentication, extra header, and query carry secrets.
fn router(wire: WireProtocol, server: &MockServer) -> Result<Router, HttpClientError> {
    Router::new([
        ProviderSpec::new("custom", wire, format!("{}/path-secret/v1", server.uri()))
            .with_auth(Auth::Bearer("bearer-secret".to_string()))
            .with_header("x-gateway-key", "header-secret")
            .with_query("key", "query-secret")
            .with_retry(RetryPolicy::default().with_base_delay(Duration::from_millis(1))),
    ])
}

/// Asks `router` the [`PROMPT`] and returns its text answer.
async fn ask(router: &Router) -> Result<String, Box<dyn Error>> {
    let request = ModelRequest::text_chat(
        "custom/model",
        vec![ModelMessage::User(PROMPT.to_string())],
        Vec::new(),
    );
    match router.execute(request).await? {
        Completion::Text { text, .. } => Ok(text),
        other => Err(format!("unexpected completion: {other:?}").into()),
    }
}

/// Returns a temporary directory only the user can access, as a recording
/// requires of a directory that exists.
fn scratch() -> std::io::Result<tempfile::TempDir> {
    let mut builder = tempfile::Builder::new();
    #[cfg(unix)]
    builder.permissions(std::os::unix::fs::PermissionsExt::from_mode(0o700));

    builder.tempdir()
}

/// Waits until `done` holds, for as long as a writer thread may take.
async fn wait_until(mut done: impl FnMut() -> bool) {
    for _ in 0..1_000 {
        if done() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
}

/// Returns the text of every file by name in the one directory the process
/// recorded into inside `directory`, once the file `last` holds `content`:
/// a writer thread writes the files after the request returned.
async fn recorded(
    directory: &Path,
    last: &str,
    content: &str,
) -> Result<BTreeMap<String, String>, Box<dyn Error>> {
    let run = |directory: &Path| Some(fs::read_dir(directory).ok()?.next()?.ok()?.path());
    wait_until(|| {
        run(directory)
            .and_then(|run| fs::read_to_string(run.join(last)).ok())
            .is_some_and(|text| text == content)
    })
    .await;
    let mut files = BTreeMap::new();
    for entry in fs::read_dir(run(directory).ok_or("nothing was recorded")?)? {
        let entry = entry?;
        files.insert(
            entry.file_name().to_string_lossy().into_owned(),
            fs::read_to_string(entry.path())?,
        );
    }

    Ok(files)
}

#[tokio::test]
async fn records_a_streamed_exchange_of_every_protocol_without_secrets()
-> Result<(), Box<dyn Error>> {
    for (wire, _, whole) in protocols() {
        // Arrange
        let mut stream = sse(&whole);
        if wire == WireProtocol::ChatCompletions {
            stream.push_str("data: [DONE]\n\n");
        }
        let server = MockServer::start().await;
        mount(&server, &stream, 1).await;
        let directory = scratch()?;
        let router = router(wire, &server)?.with_exchange_recording(directory.path());

        // Act
        let answer = ask(&router).await?;

        // Assert
        assert_eq!(answer, "Ada", "{wire:?}");
        let files = recorded(directory.path(), "0001-response.sse", &stream).await?;
        assert_eq!(
            files.keys().map(String::as_str).collect::<Vec<_>>(),
            [
                "0001-request-head.json",
                "0001-request.json",
                "0001-response-head.json",
                "0001-response.sse",
            ],
            "{wire:?}"
        );
        let sent = server.received_requests().await.unwrap_or_default();
        assert_eq!(files["0001-request.json"].as_bytes(), sent[0].body);
        assert!(files["0001-request.json"].contains(PROMPT), "{wire:?}");
        assert_eq!(files["0001-response.sse"], stream, "{wire:?}");
        let request_head = serde_json::from_str::<Value>(&files["0001-request-head.json"])?;
        assert_eq!(request_head["headers"]["authorization"], "<redacted>");
        assert_eq!(request_head["headers"]["x-gateway-key"], "<redacted>");
        assert_eq!(request_head["origin"], server.uri());
        assert!(
            ["responses", "chat/completions", "messages"]
                .map(Some)
                .contains(&request_head["route"].as_str()),
            "{wire:?}"
        );
        let response_head = serde_json::from_str::<Value>(&files["0001-response-head.json"])?;
        assert_eq!(response_head["status"], 200);
        assert_eq!(response_head["headers"]["x-request-id"], "req_1");
        for (name, text) in &files {
            assert!(!text.contains("secret"), "{wire:?} {name}: {text}");
        }
    }

    Ok(())
}

#[tokio::test]
async fn records_a_stream_sent_again_as_a_separate_exchange() -> Result<(), Box<dyn Error>> {
    for (wire, preamble, whole) in protocols() {
        // Arrange
        let mut stream = sse(&whole);
        if wire == WireProtocol::ChatCompletions {
            stream.push_str("data: [DONE]\n\n");
        }
        let server = MockServer::start().await;
        mount(&server, &sse(&preamble), 1).await;
        mount(&server, &stream, 1).await;
        let directory = scratch()?;
        let router = router(wire, &server)?.with_exchange_recording(directory.path());

        // Act
        let answer = ask(&router).await?;

        // Assert
        assert_eq!(answer, "Ada", "{wire:?}");
        let files = recorded(directory.path(), "0002-response.sse", &stream).await?;
        assert_eq!(files.len(), 8, "{wire:?} {files:?}");
        assert_eq!(files["0001-response.sse"], sse(&preamble), "{wire:?}");
        assert_eq!(files["0002-response.sse"], stream, "{wire:?}");
    }

    Ok(())
}

#[tokio::test]
async fn numbers_the_exchanges_of_every_router_recording_into_one_directory()
-> Result<(), Box<dyn Error>> {
    // Arrange
    let [(wire, _, whole), ..] = protocols();
    let server = MockServer::start().await;
    mount(&server, &sse(&whole), 2).await;
    let directory = scratch()?;
    let first = router(wire, &server)?.with_exchange_recording(directory.path());
    let second = router(wire, &server)?.with_exchange_recording(directory.path());

    // Act
    ask(&first).await?;
    ask(&second).await?;

    // Assert
    let files = recorded(directory.path(), "0002-response.sse", &sse(&whole)).await?;
    assert_eq!(files.len(), 8, "{files:?}");
    assert_eq!(fs::read_dir(directory.path())?.count(), 1);

    Ok(())
}

#[tokio::test]
async fn flushing_leaves_the_last_exchange_on_disk() -> Result<(), Box<dyn Error>> {
    // Arrange
    let [(wire, _, whole), ..] = protocols();
    let server = MockServer::start().await;
    mount(&server, &sse(&whole), 1).await;
    let directory = scratch()?;
    let router = router(wire, &server)?.with_exchange_recording(directory.path());
    ask(&router).await?;

    // Act
    let is_flushed = ag_router::flush_exchange_recordings(Duration::from_secs(60));

    // Assert
    assert!(is_flushed);
    let run = fs::read_dir(directory.path())?
        .next()
        .ok_or("nothing was recorded")??
        .path();
    assert_eq!(
        fs::read_to_string(run.join("0001-response.sse"))?,
        sse(&whole)
    );

    Ok(())
}

#[tokio::test]
async fn tells_a_host_reporter_once_why_the_recording_ended() -> Result<(), Box<dyn Error>> {
    // Arrange
    let [(wire, _, whole), ..] = protocols();
    let server = MockServer::start().await;
    mount(&server, &sse(&whole), 2).await;
    let scratch = scratch()?;
    let occupied = scratch.path().join("occupied");
    fs::write(&occupied, "a file, not a directory")?;
    let reports = Arc::new(Mutex::new(Vec::new()));
    let reported = Arc::clone(&reports);
    let router =
        router(wire, &server)?.with_reported_exchange_recording(&occupied, move |message| {
            if let Ok(mut reports) = reported.lock() {
                reports.push(message.to_string());
            }
        });

    // Act
    let first = ask(&router).await?;
    wait_until(|| reports.lock().is_ok_and(|reports| !reports.is_empty())).await;
    let second = ask(&router).await?;

    // Assert
    assert_eq!((first.as_str(), second.as_str()), ("Ada", "Ada"));
    let reports = reports.lock().map_err(|_| "poisoned")?;
    assert_eq!(reports.len(), 1, "{reports:?}");
    assert!(reports[0].contains("stopped"), "{reports:?}");
    assert_eq!(fs::read_to_string(&occupied)?, "a file, not a directory");

    Ok(())
}

#[tokio::test]
async fn writes_nothing_unless_recording_is_asked_for() -> Result<(), Box<dyn Error>> {
    // Arrange
    let [(wire, _, whole), ..] = protocols();
    let server = MockServer::start().await;
    mount(&server, &sse(&whole), 2).await;
    let scratch = scratch()?;
    let directory = scratch.path().join("exchanges");
    let recording = router(wire, &server)?.with_exchange_recording(&directory);
    let plain = router(wire, &server)?;

    // Act
    let answer = ask(&plain).await?;

    // Assert
    assert_eq!(answer, "Ada");
    assert!(!directory.exists());
    assert_eq!(fs::read_dir(scratch.path())?.count(), 0);
    drop(recording);

    Ok(())
}
