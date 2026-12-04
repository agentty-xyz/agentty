//! Lifecycle correlator tests: the facts events resolve to, and that every
//! way a lifecycle ends leaves the correlator empty.

use std::sync::{Arc, Mutex};

use super::{Correlation, LifecycleCorrelator};
use crate::error::ErrorKind;
use crate::lifecycle::{
    LifecycleEmitter, LifecycleEvent, ModelResponseType, ToolErrorType, ToolUnavailableReason,
    TurnErrorType,
};
use crate::model::{ModelError, ModelErrorType, ProviderStatus};

/// One correlator fed by an emitter, with the facts its events resolved to.
struct CorrelatedStream {
    correlator: Arc<Mutex<LifecycleCorrelator>>,
    emitter: LifecycleEmitter,
    facts: Arc<Mutex<Vec<String>>>,
}

impl CorrelatedStream {
    fn new() -> Self {
        let correlator = Arc::new(Mutex::new(LifecycleCorrelator::default()));
        let facts = Arc::new(Mutex::new(Vec::new()));
        let emitter = LifecycleEmitter::new({
            let correlator = Arc::clone(&correlator);
            let facts = Arc::clone(&facts);

            move |event: LifecycleEvent| {
                let correlation = correlator
                    .lock()
                    .expect("correlator should lock")
                    .observe(event.kind());
                facts
                    .lock()
                    .expect("facts should lock")
                    .extend(correlation.map(describe));
            }
        });

        Self {
            correlator,
            emitter,
            facts,
        }
    }

    fn facts(&self) -> Vec<String> {
        self.facts.lock().expect("facts should lock").clone()
    }

    fn assert_empty(&self) {
        let correlator = self.correlator.lock().expect("correlator should lock");

        assert!(correlator.turns.is_empty());
        assert!(correlator.tools.is_empty());
    }
}

fn describe(correlation: Correlation) -> String {
    match correlation {
        Correlation::ToolEnded(tool) => format!(
            "tool ended: {} {} started={}",
            tool.name, tool.provider_call_id, tool.started
        ),
        Correlation::ToolStarted(tool) => format!(
            "tool started: {} {} turn={}",
            tool.name,
            tool.provider_call_id,
            tool.turn_id.get()
        ),
        Correlation::TurnEnded(calls) => format!(
            "turn ended: inference_calls={} tool_calls={}",
            calls.inference_calls, calls.tool_calls
        ),
    }
}

#[test]
fn resolves_tool_starts_and_ends_and_counts_a_turns_calls() {
    // Arrange
    let stream = CorrelatedStream::new();

    // Act
    let turn = stream.emitter.start_turn().expect("turn should start");
    let turn_id = turn.id();
    stream
        .emitter
        .start_model_request(None, 0, None, Some(turn_id))
        .expect("model request should start")
        .completed(None, ModelResponseType::ToolCall);
    stream
        .emitter
        .start_model_request(None, 0, None, None)
        .expect("standalone model request should start")
        .completed(None, ModelResponseType::Output);
    let mut read = stream
        .emitter
        .request_tool("call-1".to_string(), "read".to_string(), Some(turn_id))
        .expect("tool should be requested");
    read.started();
    read.started();
    read.completed(None);
    stream
        .emitter
        .request_tool("call-2".to_string(), "write".to_string(), Some(turn_id))
        .expect("tool should be requested")
        .denied(ToolUnavailableReason::Denied);
    turn.completed();

    // Assert
    assert_eq!(
        stream.facts(),
        [
            format!("tool started: read call-1 turn={}", turn_id.get()),
            "tool ended: read call-1 started=true".to_string(),
            "tool ended: write call-2 started=false".to_string(),
            "turn ended: inference_calls=1 tool_calls=2".to_string(),
        ]
    );
    stream.assert_empty();
}

#[test]
fn is_empty_after_a_failed_lifecycle() {
    // Arrange
    let stream = CorrelatedStream::new();

    // Act
    let turn = stream.emitter.start_turn().expect("turn should start");
    let turn_id = turn.id();
    stream
        .emitter
        .start_model_request(None, 0, None, Some(turn_id))
        .expect("model request should start")
        .failed(&ModelError::classified_request(
            ModelErrorType::Transport,
            ProviderStatus::default(),
            std::io::Error::other("offline").into(),
        ));
    let mut tool = stream
        .emitter
        .request_tool("call-1".to_string(), "read".to_string(), Some(turn_id))
        .expect("tool should be requested");
    tool.started();
    tool.failed(ToolErrorType::Execution);
    stream
        .emitter
        .request_tool("call-2".to_string(), "read".to_string(), Some(turn_id))
        .expect("tool should be requested")
        .failed(ToolErrorType::Execution);
    turn.failed(TurnErrorType::Tool, ErrorKind::ToolFailed);

    // Assert
    assert_eq!(
        stream.facts(),
        [
            format!("tool started: read call-1 turn={}", turn_id.get()),
            "tool ended: read call-1 started=true".to_string(),
            "tool ended: read call-2 started=false".to_string(),
            "turn ended: inference_calls=1 tool_calls=2".to_string(),
        ]
    );
    stream.assert_empty();
}

#[test]
fn is_empty_after_a_cancelled_lifecycle() {
    // Arrange
    let stream = CorrelatedStream::new();

    // Act
    let turn = stream.emitter.start_turn().expect("turn should start");
    let turn_id = turn.id();
    let model_request = stream
        .emitter
        .start_model_request(None, 0, None, Some(turn_id))
        .expect("model request should start");
    let mut tool = stream
        .emitter
        .request_tool("call-1".to_string(), "bash".to_string(), Some(turn_id))
        .expect("tool should be requested");
    tool.started();
    drop(model_request);
    drop(tool);
    drop(turn);

    // Assert
    assert_eq!(
        stream.facts(),
        [
            format!("tool started: bash call-1 turn={}", turn_id.get()),
            "tool ended: bash call-1 started=true".to_string(),
            "turn ended: inference_calls=1 tool_calls=1".to_string(),
        ]
    );
    stream.assert_empty();
}

#[test]
fn a_turn_that_ends_first_takes_its_open_tool_calls_with_it() {
    // Arrange
    let stream = CorrelatedStream::new();

    // Act
    let turn = stream.emitter.start_turn().expect("turn should start");
    let turn_id = turn.id();
    let other_turn = stream.emitter.start_turn().expect("turn should start");
    let mut started_tool = stream
        .emitter
        .request_tool("call-1".to_string(), "bash".to_string(), Some(turn_id))
        .expect("tool should be requested");
    started_tool.started();
    let requested_tool = stream
        .emitter
        .request_tool("call-2".to_string(), "read".to_string(), Some(turn_id))
        .expect("tool should be requested");
    let other_tool = stream
        .emitter
        .request_tool(
            "call-3".to_string(),
            "read".to_string(),
            Some(other_turn.id()),
        )
        .expect("tool should be requested");
    drop(turn);
    let open_tools = stream
        .correlator
        .lock()
        .expect("correlator should lock")
        .tools
        .len();
    drop(started_tool);
    drop(requested_tool);
    drop(other_tool);
    drop(other_turn);

    // Assert
    assert_eq!(open_tools, 1);
    assert_eq!(
        stream.facts(),
        [
            format!("tool started: bash call-1 turn={}", turn_id.get()),
            "turn ended: inference_calls=0 tool_calls=2".to_string(),
            "tool ended: read call-3 started=false".to_string(),
            "turn ended: inference_calls=0 tool_calls=1".to_string(),
        ]
    );
    stream.assert_empty();
}

#[test]
fn ignores_calls_of_a_turn_that_already_ended() {
    // Arrange
    let stream = CorrelatedStream::new();
    let ended_turn = stream.emitter.start_turn().expect("turn should start");
    let ended_id = ended_turn.id();
    ended_turn.completed();

    // Act
    stream
        .emitter
        .start_model_request(None, 0, None, Some(ended_id))
        .expect("late model request should start")
        .completed(None, ModelResponseType::Output);
    let mut late_tool = stream
        .emitter
        .request_tool("late-call".to_string(), "read".to_string(), Some(ended_id))
        .expect("late tool should be requested");
    late_tool.started();
    late_tool.completed(None);

    // Assert
    assert_eq!(
        stream.facts(),
        ["turn ended: inference_calls=0 tool_calls=0".to_string()]
    );
    stream.assert_empty();
}
