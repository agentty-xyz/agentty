//! Responses cut short at their output-token limit: a cut-off answer
//! continued and joined, also across a tool round, cut-off tool calls
//! answered with errors instead of running, a response still cut short
//! after two continuations ending the turn with its partial answer marked
//! incomplete, an answer cut short before a failure kept out of the final
//! output, a joined answer cut to the content bound, and a finished
//! response resetting the continuation count.

use std::collections::VecDeque;
use std::error::Error;
use std::future::poll_fn;
use std::pin::Pin;
use std::sync::{Arc, Mutex, PoisonError};

use ag_harness::event::Item;
use ag_harness::model::{
    ModelCompletion, ModelMessage, ModelRequest, ModelResponse, TruncatedResponse,
};
use ag_harness::recovery::ExecutionIdentity;
use ag_harness::store::MemoryStore;
use ag_harness::tool::ToolCall;
use ag_harness::transcript::TurnStatus;
use ag_harness::{
    EventStream, Harness, Model, ModelError, OutputMode, OutputSchema, Run, RunEvent, RunEventKind,
    RunOutcome, RunOutput, RunRequest, Session, TurnRange,
};
use ag_router::RESPONSE_CONTENT_LIMIT_BYTES;
use async_trait::async_trait;
use futures_core::Stream;
use serde_json::{Value, json};

use crate::context_budget_fixture::unbounded_context_budget;

/// Answers each request with the next scripted response, recording every
/// request it receives.
#[derive(Clone, Default)]
struct ScriptedModel {
    requests: Arc<Mutex<Vec<ModelRequest>>>,
    responses: Arc<Mutex<VecDeque<ModelResponse>>>,
}

impl ScriptedModel {
    /// Returns a model answering with `responses`, in order.
    fn new(responses: impl IntoIterator<Item = ModelResponse>) -> Self {
        Self {
            requests: Arc::default(),
            responses: Arc::new(Mutex::new(responses.into_iter().collect())),
        }
    }

    /// Queues `responses` after the remaining ones.
    fn push(&self, responses: impl IntoIterator<Item = ModelResponse>) {
        self.responses
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .extend(responses);
    }

    fn requests(&self) -> Vec<ModelRequest> {
        self.requests
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }
}

#[async_trait]
impl Model for ScriptedModel {
    fn supports_text_output(&self) -> bool {
        true
    }

    async fn complete(&self, request: ModelRequest) -> Result<ModelCompletion, ModelError> {
        self.requests
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(request);
        let response = self
            .responses
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .pop_front()
            .ok_or(ModelError::InvalidResponse)?;

        Ok(ModelCompletion::from_response(response))
    }
}

/// Returns a response cut short at its output-token limit after `text`.
fn cut_off(text: &str) -> ModelResponse {
    ModelResponse::Truncated(TruncatedResponse::new("max_tokens", text))
}

async fn session(model: &ScriptedModel) -> Result<Session, Box<dyn Error>> {
    let schema = OutputSchema::new(json!({
        "type": "object",
        "properties": {"answer": {"type": "string"}},
        "required": ["answer"]
    }))?;
    let harness = Harness::new(model.clone(), unbounded_context_budget())
        .execution_identity(ExecutionIdentity::new("scripted", "1")?)
        .store(Arc::new(MemoryStore::new()));

    Ok(harness.session("continued", schema).create().await?)
}

/// Runs `run` to its outcome while reading every event of its stream.
async fn streamed(run: Run) -> (Vec<RunEvent>, RunOutcome) {
    let (mut stream, handle) = run.into_parts();
    let events = async move {
        let mut events = Vec::new();
        while let Some(event) =
            poll_fn(|context| Pin::new(&mut stream as &mut EventStream).poll_next(context)).await
        {
            events.push(event);
        }

        events
    };

    tokio::join!(events, handle.outcome())
}

/// Returns the harness feedback of `request`.
fn feedback(request: &ModelRequest) -> Vec<&str> {
    request
        .messages()
        .iter()
        .filter_map(|message| match message {
            ModelMessage::User(text) if text.starts_with("[harness]") => Some(text.as_str()),
            _ => None,
        })
        .collect()
}

#[tokio::test]
async fn a_text_answer_cut_short_is_continued_and_joined() -> Result<(), Box<dyn Error>> {
    // Arrange
    let model = ScriptedModel::new([cut_off("Hello, "), ModelResponse::Text("world".to_string())]);
    let session = session(&model).await?;

    // Act
    let outcome = session
        .run(RunRequest::new("greet").output(OutputMode::Text))
        .await;
    model.push([ModelResponse::Text("again".to_string())]);
    let next = session
        .run(RunRequest::new("repeat").output(OutputMode::Text))
        .await;

    // Assert
    assert_eq!(
        outcome.result.ok(),
        Some(RunOutput::Text("Hello, world".to_string()))
    );
    assert_eq!(outcome.report.output_continuations(), 1);
    assert!(!outcome.report.output_incomplete());
    assert_eq!(outcome.report.truncated_tool_call_responses(), 0);
    assert!(next.result.is_ok());
    let requests = model.requests();
    let continued = requests[1].messages();
    assert_eq!(
        continued[continued.len() - 2],
        ModelMessage::Assistant("Hello, ".to_string())
    );
    let [note] = feedback(&requests[1])[..] else {
        return Err("the continuation must carry one note".into());
    };
    assert!(note.contains("Do not recap or start over"), "{note}");
    // The cut-off answer is journaled with the turn; the note is not.
    let replayed = requests[2].messages();
    assert!(replayed.contains(&ModelMessage::Assistant("Hello, ".to_string())));
    assert!(replayed.contains(&ModelMessage::Assistant("world".to_string())));
    assert_eq!(feedback(&requests[2]), Vec::<&str>::new());

    Ok(())
}

#[tokio::test]
async fn tool_calls_cut_short_are_answered_with_errors_and_never_run() -> Result<(), Box<dyn Error>>
{
    // Arrange
    let write = ToolCall::from_json("call-1".to_string(), "write", "{}", None)?
        .with_assistant_text(Some("Writing".to_string()))?;
    let read = ToolCall::from_json("call-2".to_string(), "read", "{}", None)?;
    let model = ScriptedModel::new([
        ModelResponse::Truncated(
            TruncatedResponse::new("max_tokens", "Writing").with_calls(vec![write, read]),
        ),
        ModelResponse::Output(json!({"answer": "done"})),
    ]);
    let session = session(&model).await?;

    // Act
    let (events, outcome) = streamed(session.run(RunRequest::new("write"))).await;

    // Assert
    assert_eq!(
        outcome.result.ok(),
        Some(RunOutput::Json(json!({"answer": "done"})))
    );
    assert_eq!(outcome.report.output_continuations(), 1);
    assert_eq!(outcome.report.truncated_tool_call_responses(), 1);
    assert_eq!(outcome.report.malformed_tool_calls(), 0);
    assert_eq!(outcome.report.tool_calls(), []);
    // Only a write is told to split; every call is told to come without
    // the others.
    let expected = [
        (
            "call-1",
            json!({
                "error": "Not run: your response used its whole output limit before this tool call \
                          was complete. Send it again with no other tool call in the same \
                          response; if its diff is large, split it into smaller writes, one per \
                          response.",
                "status": "rejected",
            }),
        ),
        (
            "call-2",
            json!({
                "error": "Not run: your response used its whole output limit before this tool call \
                          was complete. Send it again with no other tool call in the same \
                          response.",
                "status": "rejected",
            }),
        ),
    ];
    let requests = model.requests();
    let results = requests[1]
        .messages()
        .iter()
        .filter_map(|message| match message {
            ModelMessage::ToolResult {
                call_id, content, ..
            } => {
                Some(serde_json::from_str(content).map(|result: Value| (call_id.as_str(), result)))
            }
            _ => None,
        })
        .collect::<Result<Vec<_>, _>>()?;
    assert_eq!(results, expected);
    assert_eq!(feedback(&requests[1]), Vec::<&str>::new());
    let answered = events
        .iter()
        .filter_map(|event| match &event.kind {
            RunEventKind::ItemCompleted {
                item: Item::ToolCall(call),
                ..
            } => Some(serde_json::from_str(&call.output)),
            _ => None,
        })
        .collect::<Result<Vec<Value>, _>>()?;
    assert_eq!(
        answered,
        expected.map(|(_, result)| result),
        "each cut-off call's item shows the result the model reads"
    );

    Ok(())
}

#[tokio::test]
async fn an_answer_still_cut_short_after_two_continuations_ends_incomplete()
-> Result<(), Box<dyn Error>> {
    // Arrange
    let model = ScriptedModel::new([
        cut_off(r#"{"answer": "a"#),
        cut_off(r#"{"answer": "b"#),
        cut_off(" "),
    ]);
    let session = session(&model).await?;

    // Act
    let (events, outcome) = streamed(session.run(RunRequest::new("long"))).await;

    // Assert
    let partial = RunOutput::Incomplete(r#"{"answer": "b"#.to_string());
    assert_eq!(outcome.result.as_ref().ok(), Some(&partial));
    assert_eq!(outcome.report.output_continuations(), 2);
    assert!(outcome.report.output_incomplete());
    let requests = model.requests();
    assert_eq!(requests.len(), 3);
    assert!(
        feedback(&requests[1])
            .iter()
            .all(|note| note.contains("one complete, shorter JSON value"))
    );
    assert!(events.iter().any(|event| matches!(
        &event.kind,
        RunEventKind::ItemCompleted { item: Item::Output { output }, .. } if *output == partial
    )));

    Ok(())
}

#[tokio::test]
async fn every_response_cut_off_inside_a_tool_call_is_counted_apart_from_malformed_calls()
-> Result<(), Box<dyn Error>> {
    // Arrange
    let cut_off_call = |id: &str| -> Result<ModelResponse, Box<dyn Error>> {
        let call = ToolCall::from_json(id.to_string(), "write", "{}", None)?;

        Ok(ModelResponse::Truncated(
            TruncatedResponse::new("max_tokens", "").with_calls(vec![call]),
        ))
    };
    let model = ScriptedModel::new([
        cut_off_call("call-1")?,
        cut_off_call("call-2")?,
        cut_off_call("call-3")?,
    ]);
    let session = session(&model).await?;

    // Act
    let outcome = session.run(RunRequest::new("write")).await;

    // Assert
    assert!(matches!(outcome.result, Ok(RunOutput::Incomplete(_))));
    assert!(outcome.report.output_incomplete());
    assert_eq!(outcome.report.output_continuations(), 2);
    assert_eq!(outcome.report.truncated_tool_call_responses(), 3);
    assert_eq!(outcome.report.malformed_tool_calls(), 0);
    assert_eq!(model.requests().len(), 3);

    Ok(())
}

#[tokio::test]
async fn text_beside_calls_cut_short_is_no_part_of_the_incomplete_answer()
-> Result<(), Box<dyn Error>> {
    // Arrange
    let call = ToolCall::from_json("call-1".to_string(), "write", "{}", None)?
        .with_assistant_text(Some("Writing:".to_string()))?;
    let model = ScriptedModel::new([
        cut_off(r#"{"answer": "a"#),
        cut_off(r#"{"answer": "ab"#),
        ModelResponse::Truncated(
            TruncatedResponse::new("max_tokens", "Writing:").with_calls(vec![call]),
        ),
    ]);
    let session = session(&model).await?;

    // Act
    let outcome = session.run(RunRequest::new("long")).await;
    let transcript = session.transcript(TurnRange::All).await?;

    // Assert
    let partial = r#"{"answer": "ab"#.to_string();
    assert_eq!(
        outcome.result.ok(),
        Some(RunOutput::Incomplete(partial.clone()))
    );
    assert!(outcome.report.output_incomplete());
    // Only the last response was cut off inside a tool call.
    assert_eq!(outcome.report.truncated_tool_call_responses(), 1);
    assert_eq!(outcome.report.tool_calls(), []);
    let [turn] = &transcript[..] else {
        return Err("the session must hold one turn".into());
    };
    assert_eq!(
        turn.items.last(),
        Some(&Item::Output {
            output: RunOutput::Text(partial)
        })
    );

    Ok(())
}

#[tokio::test]
async fn an_answer_cut_short_before_a_tool_round_is_joined_with_the_final_answer()
-> Result<(), Box<dyn Error>> {
    // Arrange
    let read = ToolCall::from_json("call-1".to_string(), "read", r#"{"path":"a"}"#, None)?;
    let model = ScriptedModel::new([
        cut_off("Hello, "),
        ModelResponse::ToolCall(read),
        ModelResponse::Text("world".to_string()),
    ]);
    let session = session(&model).await?;

    // Act
    let outcome = session
        .run(RunRequest::new("greet").output(OutputMode::Text))
        .await;
    let transcript = session.transcript(TurnRange::All).await?;

    // Assert
    let answer = RunOutput::Text("Hello, world".to_string());
    assert_eq!(outcome.result.ok(), Some(answer.clone()));
    assert_eq!(outcome.report.output_continuations(), 1);
    assert!(!outcome.report.output_incomplete());
    // The transcript replays the cut-off answer as a message, as the live
    // run streamed it, and the joined answer as the final output.
    let [turn] = &transcript[..] else {
        return Err("the session must hold one turn".into());
    };
    let answers: Vec<_> = turn
        .items
        .iter()
        .filter(|item| matches!(item, Item::Message { .. } | Item::Output { .. }))
        .collect();
    assert_eq!(
        answers,
        [
            &Item::Message {
                text: "Hello, ".to_string()
            },
            &Item::Output { output: answer }
        ]
    );

    Ok(())
}

#[tokio::test]
async fn an_answer_cut_short_before_a_failure_is_no_final_output() -> Result<(), Box<dyn Error>> {
    // Arrange
    let model = ScriptedModel::new([cut_off("Hello, ")]);
    let session = session(&model).await?;

    // Act
    let outcome = session
        .run(RunRequest::new("greet").output(OutputMode::Text))
        .await;
    let transcript = session.transcript(TurnRange::All).await?;

    // Assert
    assert!(outcome.result.is_err());
    let [turn] = &transcript[..] else {
        return Err("the session must hold one turn".into());
    };
    assert_eq!(turn.status, TurnStatus::Failed);
    let answers: Vec<_> = turn
        .items
        .iter()
        .filter(|item| matches!(item, Item::Message { .. } | Item::Output { .. }))
        .collect();
    assert_eq!(
        answers,
        [&Item::Message {
            text: "Hello, ".to_string()
        }]
    );

    Ok(())
}

#[tokio::test]
async fn an_answer_joined_past_the_content_bound_is_cut_to_it_and_incomplete()
-> Result<(), Box<dyn Error>> {
    // Arrange
    let piece = "a".repeat(RESPONSE_CONTENT_LIMIT_BYTES / 2 + 1);
    let model = ScriptedModel::new([cut_off(&piece), ModelResponse::Text(piece.clone())]);
    let session = session(&model).await?;

    // Act
    let outcome = session
        .run(RunRequest::new("long").output(OutputMode::Text))
        .await;
    let transcript = session.transcript(TurnRange::All).await?;

    // Assert
    let bounded = "a".repeat(RESPONSE_CONTENT_LIMIT_BYTES);
    assert_eq!(
        outcome.result.ok(),
        Some(RunOutput::Incomplete(bounded.clone()))
    );
    assert!(outcome.report.output_incomplete());
    let [turn] = &transcript[..] else {
        return Err("the session must hold one turn".into());
    };
    assert_eq!(
        turn.items.last(),
        Some(&Item::Output {
            output: RunOutput::Text(bounded)
        })
    );

    Ok(())
}

#[tokio::test]
async fn a_finished_response_resets_the_continuation_count() -> Result<(), Box<dyn Error>> {
    // Arrange
    let read = ToolCall::from_json("call-1".to_string(), "read", r#"{"path":"a"}"#, None)?;
    let model = ScriptedModel::new([
        cut_off("a"),
        ModelResponse::ToolCall(read),
        cut_off("b"),
        cut_off("c"),
        ModelResponse::Output(json!({"answer": "done"})),
    ]);
    let session = session(&model).await?;

    // Act
    let outcome = session.run(RunRequest::new("work")).await;

    // Assert
    assert_eq!(
        outcome.result.ok(),
        Some(RunOutput::Json(json!({"answer": "done"})))
    );
    assert_eq!(outcome.report.output_continuations(), 3);
    assert!(!outcome.report.output_incomplete());

    Ok(())
}
