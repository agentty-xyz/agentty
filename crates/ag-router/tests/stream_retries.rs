//! Streams that fail before any output are sent again under the
//! specification's retry policy, for every wire protocol, and streams that
//! fail after output arrived never are: a raw socket server drops or closes
//! each scripted stream where a test needs it.

use std::error::Error;
use std::fmt::Write as _;
use std::io::{BufRead as _, BufReader, Read as _, Write as _};
use std::net::{TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use ag_router::{
    Completion, DeltaObserver, ErrorClass, ModelMessage, ModelRequest, ProviderSpec, ResponseDelta,
    RetryKind, RetryNotice, RetryObserver, RetryPolicy, Router, WireProtocol,
};
use async_trait::async_trait;
use serde_json::{Value, json};

/// How the server ends one scripted stream.
#[derive(Clone, Copy)]
enum Ending {
    /// The body arrives whole and the connection closes cleanly.
    Closed,
    /// The connection closes before the declared body length arrived.
    Dropped,
}

/// One protocol's streams: the events announcing a response before any
/// output, the first output events, and a whole response answering `Ada`.
struct Protocol {
    endpoint: &'static str,
    output: Vec<Value>,
    preamble: Vec<Value>,
    whole: Vec<Value>,
    wire: WireProtocol,
}

impl Protocol {
    /// Returns every wire protocol's streams.
    fn all() -> [Self; 3] {
        [
            Self::responses(),
            Self::chat_completions(),
            Self::anthropic(),
        ]
    }

    fn responses() -> Self {
        let created = json!({"type": "response.created",
            "response": {"id": "resp_1", "status": "in_progress"}});

        Self {
            endpoint: "/v1/responses",
            output: vec![json!({"type": "response.output_text.delta",
                "output_index": 0, "content_index": 0, "delta": "Ad"})],
            preamble: vec![created.clone()],
            wire: WireProtocol::Responses,
            whole: vec![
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
        }
    }

    fn chat_completions() -> Self {
        let role = json!({"id": "chat_1", "model": "model",
            "choices": [{"index": 0, "delta": {"role": "assistant", "content": ""}}]});

        Self {
            endpoint: "/v1/chat/completions",
            output: vec![json!({"choices": [{"index": 0, "delta": {"content": "Ad"}}]})],
            preamble: vec![role.clone()],
            wire: WireProtocol::ChatCompletions,
            whole: vec![
                role,
                json!({"choices": [{"index": 0, "delta": {"content": "Ada"}}]}),
                json!({"choices": [{"index": 0, "delta": {}, "finish_reason": "stop"}]}),
            ],
        }
    }

    fn anthropic() -> Self {
        let start = json!({"type": "message_start", "message": {
            "id": "msg_1", "type": "message", "role": "assistant", "model": "model",
            "content": [], "stop_reason": null,
            "usage": {"input_tokens": 1, "output_tokens": 1}
        }});
        let block = json!({"type": "content_block_start", "index": 0,
            "content_block": {"type": "text", "text": ""}});
        let delta = |text: &str| {
            json!({"type": "content_block_delta", "index": 0,
                "delta": {"type": "text_delta", "text": text}})
        };

        Self {
            endpoint: "/v1/messages",
            output: vec![block.clone(), delta("Ad")],
            preamble: vec![start.clone(), json!({"type": "ping"})],
            wire: WireProtocol::AnthropicMessages,
            whole: vec![
                start,
                block,
                delta("Ada"),
                json!({"type": "content_block_stop", "index": 0}),
                json!({"type": "message_delta", "delta": {"stop_reason": "end_turn"},
                    "usage": {"output_tokens": 2}}),
                json!({"type": "message_stop"}),
            ],
        }
    }

    /// Returns the whole stream, ended as the protocol ends it.
    fn whole_stream(&self) -> String {
        let mut body = sse(&self.whole);
        if self.wire == WireProtocol::ChatCompletions {
            body.push_str("data: [DONE]\n\n");
        }

        body
    }

    /// Returns a router holding one specification of this protocol for the
    /// server at `address`, retrying under a fast default policy.
    fn router(&self, address: &str) -> Router {
        let policy = RetryPolicy::default().with_base_delay(Duration::from_millis(1));

        Router::new([
            ProviderSpec::new("custom", self.wire, format!("http://{address}/v1"))
                .with_retry(policy),
        ])
    }
}

/// Returns `events` as server-sent events.
fn sse(events: &[Value]) -> String {
    events.iter().fold(String::new(), |mut body, event| {
        let _ = write!(body, "data: {event}\n\n");

        body
    })
}

/// A server answering each connection with the next scripted stream.
struct ScriptedServer {
    accepted: Arc<AtomicUsize>,
    address: String,
    /// Set once the test is done, so the server stops at its next accept.
    stopped: Arc<AtomicBool>,
}

impl ScriptedServer {
    /// Starts a server answering every request with `scripts`, one per
    /// connection, in order.
    fn start(scripts: Vec<(String, Ending)>) -> Result<Self, Box<dyn Error>> {
        let listener = TcpListener::bind("127.0.0.1:0")?;
        let address = listener.local_addr()?.to_string();
        let accepted = Arc::new(AtomicUsize::new(0));
        let stopped = Arc::new(AtomicBool::new(false));
        let (counter, stopping) = (Arc::clone(&accepted), Arc::clone(&stopped));
        tokio::task::spawn_blocking(move || {
            for (body, ending) in scripts {
                let Ok((stream, _)) = listener.accept() else {
                    return;
                };
                if stopping.load(Ordering::SeqCst) {
                    return;
                }
                counter.fetch_add(1, Ordering::SeqCst);
                let _ = Self::answer(stream, &body, ending);
            }
        });

        Ok(Self {
            accepted,
            address,
            stopped,
        })
    }

    /// Reads one request from `stream`, then writes `body` as an event
    /// stream ended by `ending`.
    fn answer(stream: TcpStream, body: &str, ending: Ending) -> std::io::Result<()> {
        let mut reader = BufReader::new(stream);
        let mut content_length = 0;
        loop {
            let mut line = String::new();
            reader.read_line(&mut line)?;
            let line = line.trim_end();
            if line.is_empty() {
                break;
            }
            if let Some((name, value)) = line.split_once(':')
                && name.eq_ignore_ascii_case("content-length")
            {
                content_length = value.trim().parse().unwrap_or_default();
            }
        }
        let mut request_body = vec![0; content_length];
        reader.read_exact(&mut request_body)?;
        let declared = match ending {
            Ending::Closed => body.len(),
            Ending::Dropped => body.len() + 1_024,
        };
        let mut stream = reader.into_inner();
        write!(
            stream,
            "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: \
             {declared}\r\nConnection: close\r\n\r\n{body}"
        )?;

        stream.flush()
    }

    /// Returns how many connections the server accepted.
    fn accepted(&self) -> usize {
        self.accepted.load(Ordering::SeqCst)
    }
}

impl Drop for ScriptedServer {
    /// Wakes a server still waiting for a connection, since the runtime
    /// waits for its blocking thread before the test can finish.
    fn drop(&mut self) {
        self.stopped.store(true, Ordering::SeqCst);
        let _ = TcpStream::connect(&self.address);
    }
}

/// Records every retry and streamed delta it is told about.
#[derive(Default)]
struct Recorder {
    deltas: Mutex<Vec<ResponseDelta>>,
    notices: Mutex<Vec<RetryNotice>>,
}

impl Recorder {
    fn deltas(&self) -> Result<Vec<ResponseDelta>, Box<dyn Error>> {
        Ok(self.deltas.lock().map_err(|_| "poisoned")?.clone())
    }

    fn notices(&self) -> Result<Vec<RetryNotice>, Box<dyn Error>> {
        Ok(self.notices.lock().map_err(|_| "poisoned")?.clone())
    }
}

#[async_trait]
impl DeltaObserver for Recorder {
    async fn delta(&self, delta: ResponseDelta) {
        if let Ok(mut deltas) = self.deltas.lock() {
            deltas.push(delta);
        }
    }
}

#[async_trait]
impl RetryObserver for Recorder {
    async fn retrying(&self, notice: RetryNotice) {
        if let Ok(mut notices) = self.notices.lock() {
            notices.push(notice);
        }
    }
}

/// Executes a plain-text request through `router`, reporting deltas and
/// retries to `recorder`.
async fn execute(
    router: &Router,
    recorder: &Arc<Recorder>,
) -> Result<Completion, ag_router::ModelError> {
    let request = ModelRequest::text_chat(
        "custom/model",
        vec![ModelMessage::User("Name someone".to_string())],
        Vec::new(),
    );

    router
        .execute_streamed(request, recorder.clone(), Some(recorder.clone()))
        .await
}

#[tokio::test]
async fn resends_a_stream_that_drops_or_closes_before_any_output() -> Result<(), Box<dyn Error>> {
    for protocol in Protocol::all() {
        for ending in [Ending::Dropped, Ending::Closed] {
            // Arrange
            let server = ScriptedServer::start(vec![
                (sse(&protocol.preamble), ending),
                (protocol.whole_stream(), Ending::Closed),
            ])?;
            let recorder = Arc::new(Recorder::default());

            // Act
            let completion = execute(&protocol.router(&server.address), &recorder).await;

            // Assert
            let endpoint = protocol.endpoint;
            assert!(
                matches!(&completion, Ok(Completion::Text { text, .. }) if text == "Ada"),
                "{endpoint}: {completion:?}"
            );
            assert_eq!(server.accepted(), 2, "{endpoint}");
            let notices = recorder.notices()?;
            assert_eq!(notices.len(), 1, "{endpoint}");
            assert_eq!(notices[0].attempt, 1, "{endpoint}");
            assert_eq!(notices[0].kind, RetryKind::Connection, "{endpoint}");
            assert_eq!(notices[0].status, None, "{endpoint}");
            assert!(notices[0].after <= Duration::from_millis(1), "{endpoint}");
        }
    }

    Ok(())
}

#[tokio::test]
async fn never_resends_a_stream_that_drops_after_output_arrived() -> Result<(), Box<dyn Error>> {
    for protocol in Protocol::all() {
        // Arrange
        let mut partial = protocol.preamble.clone();
        partial.extend(protocol.output.iter().cloned());
        let server = ScriptedServer::start(vec![
            (sse(&partial), Ending::Dropped),
            (protocol.whole_stream(), Ending::Closed),
        ])?;
        let recorder = Arc::new(Recorder::default());

        // Act
        let error = execute(&protocol.router(&server.address), &recorder)
            .await
            .err()
            .ok_or("a stream dropped after output should fail")?;

        // Assert
        let endpoint = protocol.endpoint;
        assert_eq!(error.error_class(), ErrorClass::Transport, "{endpoint}");
        assert_eq!(server.accepted(), 1, "{endpoint}");
        assert!(recorder.notices()?.is_empty(), "{endpoint}");
        assert_eq!(
            recorder.deltas()?,
            vec![ResponseDelta::Text("Ad".to_string())],
            "{endpoint}"
        );
    }

    Ok(())
}

#[tokio::test]
async fn stops_resending_a_dropping_stream_once_connection_retries_run_out()
-> Result<(), Box<dyn Error>> {
    for protocol in Protocol::all() {
        // Arrange
        let dropped = (sse(&protocol.preamble), Ending::Dropped);
        let server = ScriptedServer::start(vec![
            dropped.clone(),
            dropped.clone(),
            dropped,
            (protocol.whole_stream(), Ending::Closed),
        ])?;
        let recorder = Arc::new(Recorder::default());

        // Act
        let error = execute(&protocol.router(&server.address), &recorder)
            .await
            .err()
            .ok_or("a stream that keeps dropping should fail")?;

        // Assert
        let endpoint = protocol.endpoint;
        assert_eq!(error.error_class(), ErrorClass::Transport, "{endpoint}");
        assert_eq!(server.accepted(), 3, "{endpoint}");
        let kinds: Vec<_> = recorder
            .notices()?
            .iter()
            .map(|notice| (notice.attempt, notice.kind))
            .collect();
        assert_eq!(
            kinds,
            vec![(1, RetryKind::Connection), (2, RetryKind::Connection)],
            "{endpoint}"
        );
    }

    Ok(())
}
