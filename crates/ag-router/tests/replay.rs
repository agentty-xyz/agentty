//! Replays provider responses captured in the exchange-recording format
//! through the router and checks each decoded result against its committed
//! expectation: text, reasoning, tool calls, usage, finish reason, and the
//! classification of each retry and failure.
//!
//! Every fixture under `fixtures/replay/<protocol>/<case>/` is replayed
//! with each body served whole; the stream decoder's unit test reads the
//! same bodies cut at every byte. `fixtures/replay/README.md` lists where
//! the fixtures come from and how to turn a capture into one.

#[path = "support/replay_scrub.rs"]
mod replay_scrub;
#[path = "support/replay_server.rs"]
mod replay_server;

use std::error::Error;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use ag_router::{
    Completion, CompletionMetadata, CompletionUsage, DeltaObserver, Jitter, ModelError,
    ModelMessage, ModelRequest, ProviderSpec, ReasoningView, ResponseDelta, RetryNotice,
    RetryObserver, RetryPolicy, Router, ToolCall, ToolDefinition, WireProtocol,
};
use async_trait::async_trait;
use serde_json::{Map, Value, json};

use crate::replay_scrub::{key_shaped, scrub_capture};
use crate::replay_server::ReplayServer;

/// Sources a fixture's expectation may name: written by hand in the
/// recorded format, or scrubbed from a live capture.
const SOURCES: [&str; 2] = ["reconstructed", "recorded"];

#[tokio::test]
async fn replays_every_fixture_as_its_expectation_records() -> Result<(), Box<dyn Error>> {
    let cases = cases()?;
    assert!(cases.len() >= 3, "{cases:?}");
    let mut mismatches = Vec::new();

    for case in cases {
        // Arrange
        let expectation: Value = serde_json::from_str(&fs::read_to_string(
            root().join(&case).join("expected.json"),
        )?)?;
        let source = expectation["source"].as_str().unwrap_or_default();
        assert!(SOURCES.contains(&source), "{case}: source `{source}`");
        let expected = expectation["responses"]
            .as_array()
            .ok_or(format!("{case}: no expected responses"))?;

        // Act
        let (decoded, server) = replay(&case, Some(expected.len())).await?;

        // Assert
        if decoded != *expected {
            mismatches.push(format!(
                "{case} decoded:\n{}",
                serde_json::to_string_pretty(&decoded)?
            ));
        }
        server
            .finished()
            .map_err(|error| format!("{case}: {error}"))?;
    }

    assert!(mismatches.is_empty(), "{}", mismatches.join("\n\n"));

    Ok(())
}

#[test]
fn replay_fixtures_carry_no_key_shaped_strings() -> Result<(), Box<dyn Error>> {
    // Arrange
    let mut files = Vec::new();
    let mut directories = vec![root()];
    while let Some(directory) = directories.pop() {
        for entry in fs::read_dir(directory)? {
            let path = entry?.path();
            if path.is_dir() {
                directories.push(path);
            } else {
                files.push(path);
            }
        }
    }

    // Act
    let mut flagged = Vec::new();
    for path in &files {
        let text =
            fs::read_to_string(path).map_err(|error| format!("{}: {error}", path.display()))?;
        if let Some((line, marker)) = key_shaped(&text) {
            flagged.push(format!("{}:{line}: `{marker}`", path.display()));
        }
    }

    // Assert
    assert!(files.len() > 10, "{files:?}");
    assert!(flagged.is_empty(), "{flagged:?}");

    Ok(())
}

#[test]
fn the_key_check_flags_credentials_and_key_prefixes_only() {
    // Arrange
    let keyed = [
        "Incorrect API key provided: sk-proj-abc123",
        r#"{"authorization":"x"}"#,
        "Bearer abc",
        r#"{"x-api-key":"k"}"#,
        "invalid api_key",
        "key=AIzaSyA0",
        "token ghp_abc",
        "-----BEGIN CERTIFICATE-----",
    ];
    let plain = ["task-1", "risk_level", "desk-sk", "sk-", "the bearer"];

    // Act
    let flagged: Vec<bool> = keyed
        .iter()
        .chain(&plain)
        .map(|text| key_shaped(text).is_some())
        .collect();
    let located = key_shaped("{\n\"note\": \"fine\",\n\"key\": \"sk-abc1\"\n}");

    // Assert
    assert_eq!(flagged, [[true; 8].as_slice(), &[false; 5]].concat());
    assert_eq!(located, Some((3, "sk-")));
}

#[test]
fn scrubbing_keeps_bodies_but_hides_ids_blobs_headers_and_requests() -> Result<(), Box<dyn Error>> {
    // Arrange
    let capture = tempfile::tempdir()?;
    let fixture = tempfile::tempdir()?;
    let blob = "gAAAAB".repeat(40);
    // The second event's data spans two `data:` lines; `call_0` is too
    // short to scrub.
    let streamed = format!(
        "event: response.created\ndata: \
         {{\"type\":\"response.created\",\"response\":{{\"id\":\"resp_abc12345\"}}}}\n\ndata: \
         {{\"item\":{{\"id\":\"rs_x1234567\",\ndata: \
         \"type\":\"reasoning\",\"encrypted_content\":\"{blob}\"}},\"previous\":\"resp_abc12345\"\
         }}\n\n: comment \"unbalanced\n\ndata: \
         {{\"id\":\"chatcmpl-Q7r8s9t0\",\"call_id\":\"call_0\",\"text\":\"keep \
         \\\"resp_abc12345\\\"\"}}\n\n"
    );
    write_capture(capture.path(), 1, "sse", streamed.as_bytes())?;
    let unstreamed = "{\n  \"id\": \"msg_Zq81kLm2\",\n  \"content\": [\n    {\"type\": \
                      \"thinking\", \"signature\": \"c2lnbmF0dXJl\"},\n    {\"type\": \
                      \"redacted_thinking\", \"data\": \"cmVkYWN0ZWQ=\"},\n    {\"type\": \
                      \"tool_use\", \"id\": \"toolu_Q8x1mN0p\", \"signature\": \"\"}\n  ]\n}\n";
    write_capture(capture.path(), 2, "json", unstreamed.as_bytes())?;
    fs::write(
        capture.path().join("0002-response-head.json"),
        r#"{"status":529,"headers":{"content-type":"application/json","x-request-id":"req_secret"}}"#,
    )?;

    // Act
    let exchanges = scrub_capture(capture.path(), fixture.path())?;

    // Assert
    assert_eq!(exchanges, 2);
    let read = |name: &str| fs::read_to_string(fixture.path().join(name));
    assert_eq!(
        read("0001-request-head.json")?,
        "{\n  \"route\": \"responses\"\n}\n"
    );
    assert_eq!(
        serde_json::from_str::<Value>(&read("0002-response-head.json")?)?,
        json!({"status": 529, "headers": {"content-type": "application/json"}})
    );
    assert_eq!(
        read("0001-response.sse")?,
        "event: response.created\ndata: \
         {\"type\":\"response.created\",\"response\":{\"id\":\"resp_1\"}}\n\ndata: \
         {\"item\":{\"id\":\"rs_1\",\ndata: \
         \"type\":\"reasoning\",\"encrypted_content\":\"<opaque 240 \
         bytes>\"},\"previous\":\"resp_1\"}\n\n: comment \"unbalanced\n\ndata: \
         {\"id\":\"chatcmpl-1\",\"call_id\":\"call_0\",\"text\":\"keep \
         \\\"resp_abc12345\\\"\"}\n\n"
    );
    assert_eq!(
        read("0002-response.json")?,
        "{\n  \"id\": \"msg_1\",\n  \"content\": [\n    {\"type\": \"thinking\", \"signature\": \
         \"<opaque 12 bytes>\"},\n    {\"type\": \"redacted_thinking\", \"data\": \"<opaque 12 \
         bytes>\"},\n    {\"type\": \"tool_use\", \"id\": \"toolu_1\", \"signature\": \"\"}\n  \
         ]\n}\n"
    );
    let mut names: Vec<String> = fs::read_dir(fixture.path())?
        .map(|entry| Ok(entry?.file_name().to_string_lossy().into_owned()))
        .collect::<Result<_, std::io::Error>>()?;
    names.sort();
    assert_eq!(
        names,
        [
            "0001-request-head.json",
            "0001-response-head.json",
            "0001-response.sse",
            "0002-request-head.json",
            "0002-response-head.json",
            "0002-response.json",
        ]
    );

    Ok(())
}

#[test]
fn scrubbing_drops_the_request_a_response_echoes() -> Result<(), Box<dyn Error>> {
    // Arrange
    let capture = tempfile::tempdir()?;
    let fixture = tempfile::tempdir()?;
    let echo = r#""instructions":"You are a private assistant.","tools":[{"type":"function","name":"read"}],"metadata":{"team":"x"},"user":"someone","prompt_cache_key":"session-9","safety_identifier":"hashed-user""#;
    let created = |echo: &str| {
        format!(
            r#"{{"type":"response.created","response":{{"status":"in_progress",{echo}"model":"m"}}}}"#
        )
    };
    let delta = r#"{"type":"response.output_text.delta","delta":"Ada"}"#;
    let events = |echo: &str| {
        format!(
            "event: response.created\ndata: {}\n\ndata: {delta}\n\n",
            created(echo)
        )
    };
    write_capture(
        capture.path(),
        1,
        "sse",
        events(&format!("{echo},")).as_bytes(),
    )?;
    let unstreamed = format!("{{\"object\":\"response\",{echo},\"output\":[]}}\n");
    write_capture(capture.path(), 2, "json", unstreamed.as_bytes())?;

    // Act
    scrub_capture(capture.path(), fixture.path())?;

    // Assert
    let read = |name: &str| fs::read_to_string(fixture.path().join(name));
    assert_eq!(read("0001-response.sse")?, events(""));
    assert_eq!(
        read("0002-response.json")?,
        "{\"object\":\"response\",\"output\":[]}\n"
    );

    Ok(())
}

#[test]
fn scrubbing_refuses_an_echo_it_cannot_drop_from_a_cut_off_response() -> Result<(), Box<dyn Error>>
{
    // Arrange
    let streamed = tempfile::tempdir()?;
    let cut_off = r#"{"type":"response.created","response":{"status":"in_progress","instructions":"You are a private assistant.","tools":[{"type":"fun"#;
    write_capture(
        streamed.path(),
        1,
        "sse",
        format!(": keep-alive\n\nevent: response.created\ndata: {cut_off}").as_bytes(),
    )?;
    let unstreamed = tempfile::tempdir()?;
    write_capture(
        unstreamed.path(),
        1,
        "json",
        b"{\n  \"object\": \"response\",\n  \"prompt_cache_key\": \"session-9\",\n  \"out",
    )?;
    let fixtures = tempfile::tempdir()?;

    // Act
    let refusals = [
        (streamed.path(), fixtures.path().join("streamed")),
        (unstreamed.path(), fixtures.path().join("unstreamed")),
    ]
    .map(|(capture, fixture)| {
        scrub_capture(capture, &fixture).map_or_else(|error| error.to_string(), |_| String::new())
    });

    // Assert
    let [streamed, unstreamed] = &refusals;
    assert!(
        streamed.contains("`0001-response.sse` line 4") && streamed.contains("`instructions`"),
        "{streamed}"
    );
    assert!(
        unstreamed.contains("`0001-response.json` line 3")
            && unstreamed.contains("`prompt_cache_key`"),
        "{unstreamed}"
    );
    assert_eq!(fs::read_dir(fixtures.path())?.count(), 0);

    Ok(())
}

#[test]
fn scrubbing_refuses_a_key_an_occupied_fixture_and_a_body_that_is_not_text()
-> Result<(), Box<dyn Error>> {
    // Arrange
    let keyed = tempfile::tempdir()?;
    write_capture(
        keyed.path(),
        1,
        "json",
        b"{\n\"error\": {\"message\": \"Incorrect API key provided: sk-live0123\"}\n}\n",
    )?;
    let binary = tempfile::tempdir()?;
    write_capture(binary.path(), 1, "txt", &[0x66, 0xff, 0x6f])?;
    let plain = tempfile::tempdir()?;
    write_capture(plain.path(), 1, "txt", b"plain")?;
    let fixtures = tempfile::tempdir()?;
    let occupied = fixtures.path().join("occupied");
    fs::create_dir(&occupied)?;
    fs::write(occupied.join("expected.json"), "{}")?;

    // Act
    let refusals = [
        (keyed.path(), fixtures.path().join("keyed")),
        (binary.path(), fixtures.path().join("binary")),
        (plain.path(), occupied),
    ]
    .map(|(capture, fixture)| {
        scrub_capture(capture, &fixture).map_or_else(|error| error.to_string(), |_| String::new())
    });

    // Assert
    let [key, text, occupation] = &refusals;
    assert!(
        key.contains("`0001-response.json` line 2") && key.contains("sk-"),
        "{key}"
    );
    assert!(text.contains("is not UTF-8"), "{text}");
    assert!(occupation.contains("is not empty"), "{occupation}");
    assert!(!fixtures.path().join("keyed").exists());
    assert!(!fixtures.path().join("binary").exists());

    Ok(())
}

/// Scrubs the capture `REPLAY_CAPTURE` names, a run directory of
/// `AG_HARNESS_EXCHANGE_DIR`, into the fixture `REPLAY_CASE` names, such as
/// `chat_completions/gateway-drops-usage`, and writes the expectation its
/// replay decodes, for review before it is committed.
#[tokio::test]
#[ignore = "writes a fixture from the capture REPLAY_CAPTURE names"]
async fn scrub_a_capture_into_a_fixture() -> Result<(), Box<dyn Error>> {
    // Arrange
    let capture = PathBuf::from(std::env::var("REPLAY_CAPTURE")?);
    let case = std::env::var("REPLAY_CASE")?;
    let fixture = root().join(&case);

    // Act
    scrub_capture(&capture, &fixture)?;
    let (decoded, server) = replay(&case, None).await?;

    // Assert
    server.finished()?;
    let expectation = json!({
        "source": "recorded",
        "covers": "Replace with what this capture shows and the fix it guards.",
        "responses": decoded,
    });
    fs::write(
        fixture.join("expected.json"),
        format!("{}\n", serde_json::to_string_pretty(&expectation)?),
    )?;

    Ok(())
}

/// Returns the directory of every replay fixture.
fn root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/replay")
}

/// Returns every fixture case as `<protocol>/<case>`, sorted.
fn cases() -> Result<Vec<String>, Box<dyn Error>> {
    let mut cases = Vec::new();
    for protocol in fs::read_dir(root())? {
        let protocol = protocol?.path();
        if !protocol.is_dir() {
            continue;
        }
        for case in fs::read_dir(&protocol)? {
            let case = case?.path();
            let names = (protocol.file_name(), case.file_name());
            if let (Some(protocol), Some(case)) = names {
                cases.push(format!(
                    "{}/{}",
                    protocol.to_string_lossy(),
                    case.to_string_lossy()
                ));
            }
        }
    }
    cases.sort();

    Ok(cases)
}

/// Replays `case`, executing one request `calls` times, or until every
/// exchange was requested, and returns what each call decoded with the
/// server.
async fn replay(
    case: &str,
    calls: Option<usize>,
) -> Result<(Vec<Value>, ReplayServer), Box<dyn Error>> {
    let wire = match case.split_once('/').map(|(protocol, _)| protocol) {
        Some("chat_completions") => WireProtocol::ChatCompletions,
        Some("responses") => WireProtocol::Responses,
        Some("anthropic_messages") => WireProtocol::AnthropicMessages,
        _ => return Err(format!("{case}: unknown protocol directory").into()),
    };
    let server = ReplayServer::start(&root().join(case))?;
    let policy = RetryPolicy::default()
        .with_base_delay(Duration::from_millis(1))
        .with_jitter(Jitter::None);
    let router =
        Router::new([ProviderSpec::new("replay", wire, server.base_url()).with_retry(policy)])?;
    let mut decoded = Vec::new();
    while calls.map_or(server.finished().is_err(), |calls| decoded.len() < calls) {
        if decoded.len() > 16 {
            return Err(format!("{case}: the capture was not used up").into());
        }
        let recorder = Arc::new(Recorder::default());
        let result = router
            .execute_streamed(request(), recorder.clone(), Some(recorder.clone()))
            .await;
        decoded.push(recorder.decoded(result));
    }

    Ok((decoded, server))
}

/// Returns the plain-text request every replay sends, offering one tool.
fn request() -> ModelRequest {
    let read = ToolDefinition::new(
        "read",
        "Read one file.",
        json!({
            "type": "object",
            "properties": {"path": {"type": "string"}},
            "required": ["path"]
        }),
    );

    ModelRequest::text_chat(
        "replay/model",
        vec![ModelMessage::User(
            "Name the author of the first program".to_string(),
        )],
        vec![read],
    )
}

/// Records the deltas and retries of one call.
#[derive(Default)]
struct Recorder {
    deltas: Mutex<Vec<ResponseDelta>>,
    notices: Mutex<Vec<RetryNotice>>,
}

impl Recorder {
    /// Returns what the call decoded: the completion or failure, the text
    /// it streamed, and each retry.
    fn decoded(&self, result: Result<Completion, ModelError>) -> Value {
        let mut decoded = match result {
            Ok(Completion::Text {
                text,
                metadata,
                reasoning_content,
            }) => {
                let mut value = json!({"completion": "text", "text": text});
                value["reasoning"] = reasoning(reasoning_content.as_deref());
                with_metadata(value, &metadata)
            }
            Ok(Completion::Output {
                value: output,
                metadata,
                reasoning_content,
            }) => {
                let mut value = json!({"completion": "output", "output": output});
                value["reasoning"] = reasoning(reasoning_content.as_deref());
                with_metadata(value, &metadata)
            }
            Ok(Completion::ToolCalls { calls, metadata }) => {
                let calls: Vec<Value> = calls.iter().map(tool_call).collect();
                with_metadata(
                    json!({"completion": "tool_calls", "tool_calls": calls}),
                    &metadata,
                )
            }
            Ok(Completion::Truncated {
                calls,
                metadata,
                reasoning_content,
                text,
            }) => {
                let calls: Vec<Value> = calls.iter().map(tool_call).collect();
                let mut value =
                    json!({"completion": "truncated", "text": text, "tool_calls": calls});
                value["reasoning"] = reasoning(reasoning_content.as_deref());
                with_metadata(value, &metadata)
            }
            Err(error) => {
                let value = json!({"error": {
                    "class": format!("{:?}", error.error_class()),
                    "status": error.http_status(),
                    "context_overflow": error.is_context_overflow(),
                    "quota_exceeded": error.is_quota_exceeded(),
                    "message": error.to_string(),
                }});
                match error.metadata() {
                    Some(metadata) => with_metadata(value, metadata),
                    None => value,
                }
            }
        };
        decoded["streamed"] = self.streamed();
        decoded["retries"] = self
            .notices
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .iter()
            .map(|notice| json!({"kind": format!("{:?}", notice.kind), "status": notice.status}))
            .collect();

        decoded
    }

    /// Returns the streamed text, reasoning, and tool arguments, each
    /// joined in arrival order.
    fn streamed(&self) -> Value {
        let mut streamed = Map::new();
        for delta in self
            .deltas
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .iter()
        {
            let (kind, text) = match delta {
                ResponseDelta::Text(text) => ("text", text.as_str()),
                ResponseDelta::Reasoning(text) => ("reasoning", text.as_str()),
                ResponseDelta::ToolArguments { arguments, .. } => {
                    ("tool_arguments", arguments.as_str())
                }
                _ => ("other", ""),
            };
            let joined = streamed.entry(kind).or_insert_with(|| json!(""));
            *joined = json!(format!("{}{text}", joined.as_str().unwrap_or_default()));
        }

        Value::Object(streamed)
    }
}

#[async_trait]
impl DeltaObserver for Recorder {
    async fn delta(&self, delta: ResponseDelta) {
        self.deltas
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(delta);
    }
}

#[async_trait]
impl RetryObserver for Recorder {
    async fn retrying(&self, notice: RetryNotice) {
        self.notices
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(notice);
    }
}

/// Returns `value` with the finish reason, usage, and discarded usage of
/// `metadata`.
fn with_metadata(mut value: Value, metadata: &CompletionMetadata) -> Value {
    value["finish_reason"] = json!(metadata.finish_reason());
    value["usage"] = metadata
        .usage()
        .map_or(Value::Null, |usage| self::usage(*usage));
    value["discarded_usage"] = metadata
        .discarded_usage()
        .iter()
        .map(|usage| self::usage(*usage))
        .collect();

    value
}

/// Returns the counts `usage` reports, leaving out those it does not.
fn usage(usage: CompletionUsage) -> Value {
    let counts = [
        ("input", usage.input_tokens()),
        ("output", usage.output_tokens()),
        ("reasoning", usage.reasoning_tokens()),
        ("cache_hit", usage.cache_hit_tokens()),
        ("cache_miss", usage.cache_miss_tokens()),
        ("cache_write", usage.cache_write_tokens()),
        ("total", usage.total_tokens()),
        ("cost_micro_usd", usage.cost_micro_usd()),
    ];

    counts
        .into_iter()
        .filter_map(|(name, count)| Some((name.to_string(), json!(count?))))
        .collect::<Map<_, _>>()
        .into()
}

/// Returns a tool call's identity, arguments, and readable reasoning.
fn tool_call(call: &ToolCall) -> Value {
    json!({
        "id": call.id(),
        "name": call.name(),
        "arguments": call.arguments().cloned().unwrap_or_else(|| json!(call.arguments_json())),
        "malformed": call.malformed_reason(),
        "assistant_text": call.assistant_text(),
        "reasoning": reasoning(call.reasoning_content()),
    })
}

/// Returns what a reader sees of replayed reasoning: its text, the summary
/// of encrypted or signed reasoning, or `opaque` for reasoning without
/// readable text.
fn reasoning(content: Option<&str>) -> Value {
    match content.map(ag_router::reasoning_view) {
        None => Value::Null,
        Some(ReasoningView::Text(text)) => json!({"text": text}),
        Some(ReasoningView::Summary(summary)) => json!({"summary": summary}),
        Some(ReasoningView::Opaque) => json!("opaque"),
    }
}

/// Writes exchange `number` of a raw capture into `directory`: a request
/// head with the endpoint and withheld headers a recording writes, a
/// request body, a response head with headers a fixture drops, and the
/// `response` body with its file `extension`.
fn write_capture(
    directory: &Path,
    number: u32,
    extension: &str,
    response: &[u8],
) -> Result<(), Box<dyn Error>> {
    let prefix = format!("{number:04}");
    let request_head = json!({
        "origin": "https://gateway.internal:8443",
        "route": "responses",
        "headers": {"authorization": "<redacted>", "x-gateway-key": "<redacted>"},
    });
    fs::write(
        directory.join(format!("{prefix}-request-head.json")),
        request_head.to_string(),
    )?;
    fs::write(
        directory.join(format!("{prefix}-request.json")),
        r#"{"model":"m","input":"a private prompt"}"#,
    )?;
    fs::write(
        directory.join(format!("{prefix}-response-head.json")),
        r#"{"status":200,"headers":{"content-type":"text/event-stream","x-request-id":"req_1","date":"Sat, 12 Dec 2026 10:00:00 GMT"}}"#,
    )?;
    fs::write(
        directory.join(format!("{prefix}-response.{extension}")),
        response,
    )?;

    Ok(())
}
