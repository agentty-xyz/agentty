//! A router records its provider exchanges only when asked to: for every
//! wire protocol, the request as sent and the raw streamed response, each
//! attempt apart and numbered across routers, with no secret on disk.

use std::collections::BTreeMap;
use std::error::Error;
use std::fmt::Write as _;
use std::fs;
use std::path::Path;
use std::time::Duration;

use ag_router::{
    Auth, Completion, ModelMessage, ModelRequest, ProviderSpec, RetryPolicy, Router, WireProtocol,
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

/// Returns a router of one `wire` specification for `server` whose
/// authentication, extra header, and query carry secrets.
fn router(wire: WireProtocol, server: &MockServer) -> Router {
    Router::new([
        ProviderSpec::new("custom", wire, format!("{}/v1", server.uri()))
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

/// Returns the text of every file in `directory` by name.
fn recorded(directory: &Path) -> Result<BTreeMap<String, String>, Box<dyn Error>> {
    let mut files = BTreeMap::new();
    for entry in fs::read_dir(directory)? {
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
        let directory = tempfile::tempdir()?;
        let router = router(wire, &server).with_exchange_recording(directory.path());

        // Act
        let answer = ask(&router).await?;

        // Assert
        assert_eq!(answer, "Ada", "{wire:?}");
        let files = recorded(directory.path())?;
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
        let directory = tempfile::tempdir()?;
        let router = router(wire, &server).with_exchange_recording(directory.path());

        // Act
        let answer = ask(&router).await?;

        // Assert
        assert_eq!(answer, "Ada", "{wire:?}");
        let files = recorded(directory.path())?;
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
    let directory = tempfile::tempdir()?;
    let first = router(wire, &server).with_exchange_recording(directory.path());
    let second = router(wire, &server).with_exchange_recording(directory.path());

    // Act
    ask(&first).await?;
    ask(&second).await?;

    // Assert
    let files = recorded(directory.path())?;
    assert_eq!(files.len(), 8, "{files:?}");
    assert!(files.contains_key("0002-response.sse"), "{files:?}");

    Ok(())
}

#[tokio::test]
async fn writes_nothing_unless_recording_is_asked_for() -> Result<(), Box<dyn Error>> {
    // Arrange
    let [(wire, _, whole), ..] = protocols();
    let server = MockServer::start().await;
    mount(&server, &sse(&whole), 2).await;
    let scratch = tempfile::tempdir()?;
    let directory = scratch.path().join("exchanges");
    let recording = router(wire, &server).with_exchange_recording(&directory);
    let plain = router(wire, &server);

    // Act
    let answer = ask(&plain).await?;

    // Assert
    assert_eq!(answer, "Ada");
    assert!(!directory.exists());
    assert_eq!(fs::read_dir(scratch.path())?.count(), 0);
    drop(recording);

    Ok(())
}
