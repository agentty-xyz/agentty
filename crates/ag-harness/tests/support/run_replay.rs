//! A captured multi-request turn replayed through the real engine: the
//! router's `responses/encrypted-reasoning-tool-turn` fixture, a tool call
//! and then an answer, each after encrypted reasoning without a summary,
//! served by the router's replay server under every split.

use std::error::Error;
use std::future::poll_fn;
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;

use ag_harness::event::{Item, ItemKind};
use ag_harness::model::ModelClient;
use ag_harness::provider::{ProviderSpec, WireProtocol};
use ag_harness::{EventStream, Harness, OutputMode, RunEvent, RunEventKind, RunOutput, RunRequest};
use futures_core::Stream;
use tokio::time::timeout;

use crate::context_budget_fixture::unbounded_context_budget;
use crate::replay_server::{ReplayServer, Split};

/// Bounds waits that would hang if a run never resolved.
const HANG: Duration = Duration::from_secs(30);

/// Waits for the next event through the `Stream` implementation.
async fn next_event(stream: &mut EventStream) -> Option<RunEvent> {
    poll_fn(|context| Pin::new(&mut *stream).poll_next(context)).await
}

async fn drain(mut stream: EventStream) -> Vec<RunEvent> {
    let mut events = Vec::new();
    while let Some(event) = next_event(&mut stream).await {
        events.push(event);
    }

    events
}

#[tokio::test]
async fn replays_a_captured_tool_turn_without_showing_encrypted_reasoning()
-> Result<(), Box<dyn Error>> {
    for split in Split::all() {
        // Arrange
        let server = ReplayServer::start("responses/encrypted-reasoning-tool-turn", split)?;
        let spec = ProviderSpec::new("gateway", WireProtocol::Responses, server.base_url())
            .for_model("gateway-model");
        let harness = Harness::builder()
            .model(Arc::new(ModelClient::from_spec(spec)?))
            .context_budget(unbounded_context_budget())
            .build()?;

        // Act
        let request =
            RunRequest::new("Name the author of the first program").output(OutputMode::Text);
        let (stream, handle) = harness.run(request).into_parts();
        let (events, outcome) = timeout(HANG, async {
            tokio::join!(drain(stream), handle.outcome())
        })
        .await?;

        // Assert
        let output = RunOutput::Text("Ada Lovelace".to_string());
        assert_eq!(outcome.result.as_ref().ok(), Some(&output), "{split:?}");
        server
            .finished()
            .map_err(|error| format!("{split:?}: {error}"))?;
        let calls: Vec<(&str, &str, &str)> = events
            .iter()
            .filter_map(|event| match &event.kind {
                RunEventKind::ItemCompleted {
                    item: Item::ToolCall(call),
                    ..
                } => Some((
                    call.call_id.as_str(),
                    call.name.as_str(),
                    call.arguments.as_str(),
                )),
                _ => None,
            })
            .collect();
        assert_eq!(
            calls,
            [("call_1", "read", r#"{"path":"README.md"}"#)],
            "{split:?}"
        );
        let shows_reasoning = events.iter().any(|event| {
            matches!(
                &event.kind,
                RunEventKind::ItemStarted {
                    item_kind: ItemKind::Reasoning,
                    ..
                } | RunEventKind::ItemCompleted {
                    item: Item::Reasoning { .. },
                    ..
                }
            )
        });
        assert!(!shows_reasoning, "{split:?}: {events:?}");
    }

    Ok(())
}
