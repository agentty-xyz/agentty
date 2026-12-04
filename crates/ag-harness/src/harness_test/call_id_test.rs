//! Tool-call identifiers a model reuses: a session gives each later call an
//! identifier of its own, so results, repeat pointers, cleared-result
//! notices, and summary sources pair with one call.

use std::collections::VecDeque;
use std::io::Cursor;
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use serde_json::{Value, json};

use super::support::{LifecycleRecorder, object_schema, response_without_metadata};
use crate::context_budget_fixture::unbounded_context_budget;
use crate::fault_store_test::{Fault, FaultStore};
use crate::file_system::MockFileSystem;
use crate::harness::Harness;
use crate::lifecycle::LifecycleEventKind;
use crate::model::{
    Model, ModelCompletion, ModelError, ModelMessage, ModelRequest, ModelResponse,
    TruncatedResponse,
};
use crate::model_profile::ModelProfile;
use crate::model_registry::{ModelCapabilities, ModelRegistry};
use crate::recovery::ExecutionIdentity;
use crate::repository::Repository;
use crate::session::SessionError;
use crate::store::MemoryStore;
use crate::tool::{ToolCall, ToolSet};
use crate::turn::TurnError;

/// The identifier the scripted model gives every call, as a provider that
/// numbers the calls of each response from zero does.
const REUSED: &str = "read:0";

/// Answers with its scripted responses in order and records every request.
struct ReusingModel {
    requests: Arc<Mutex<Vec<ModelRequest>>>,
    responses: Mutex<VecDeque<ModelResponse>>,
}

impl ReusingModel {
    fn new(responses: Vec<ModelResponse>) -> (Self, Arc<Mutex<Vec<ModelRequest>>>) {
        let requests = Arc::new(Mutex::new(Vec::new()));
        let model = Self {
            requests: Arc::clone(&requests),
            responses: Mutex::new(responses.into()),
        };

        (model, requests)
    }
}

#[async_trait]
impl Model for ReusingModel {
    async fn complete(&self, request: ModelRequest) -> Result<ModelCompletion, ModelError> {
        self.requests.lock().expect("requests lock").push(request);
        let response = self
            .responses
            .lock()
            .expect("responses lock")
            .pop_front()
            .expect("scripted response");

        Ok(response_without_metadata(response))
    }
}

/// A `read` of `arguments` under the reused identifier.
fn reused_read(arguments: &Value) -> ToolCall {
    ToolCall::from_json(REUSED.to_string(), "read", &arguments.to_string(), None)
        .expect("read call")
}

fn read_response(path: &str) -> ModelResponse {
    ModelResponse::ToolCall(reused_read(&json!({ "path": path })))
}

fn output() -> ModelResponse {
    ModelResponse::Output(json!({"summary": "done"}))
}

fn summary() -> ModelResponse {
    ModelResponse::Output(json!({
        "context": "The notes were read.",
        "decisions": [],
        "state": "Nothing is open."
    }))
}

/// Serves the same lines of notes for every file.
fn notes_file_system(lines: usize) -> MockFileSystem {
    let content: Vec<u8> = (0..lines)
        .flat_map(|line| format!("line {line} of the notes\n").into_bytes())
        .collect();
    let mut file_system = MockFileSystem::new();
    file_system
        .expect_canonicalize()
        .returning(|path| Ok(path.to_path_buf()));
    file_system
        .expect_open_beneath()
        .returning(move |_, _| Ok(Box::new(Cursor::new(content.clone()))));

    file_system
}

fn read_harness(model: ReusingModel) -> Harness {
    Harness::new(model, unbounded_context_budget())
        .repository(Repository::fixture("repo"))
        .tools(ToolSet::empty().with_read())
        .file_system(notes_file_system(20))
}

/// Returns the identifiers of the calls `request` carries, in order.
fn call_ids(request: &ModelRequest) -> Vec<String> {
    request
        .messages()
        .iter()
        .flat_map(|message| match message {
            ModelMessage::AssistantToolCall(call) => vec![call.id().to_string()],
            ModelMessage::AssistantToolCalls(calls) => {
                calls.iter().map(|call| call.id().to_string()).collect()
            }
            _ => Vec::new(),
        })
        .collect()
}

/// Returns the identifier and JSON content of each tool result `request`
/// carries, in order.
fn results(request: &ModelRequest) -> Vec<(String, Value)> {
    request
        .messages()
        .iter()
        .filter_map(|message| match message {
            ModelMessage::ToolResult {
                call_id, content, ..
            } => Some((
                call_id.clone(),
                serde_json::from_str(content).expect("JSON result"),
            )),
            _ => None,
        })
        .collect()
}

fn last_request(requests: &Mutex<Vec<ModelRequest>>) -> ModelRequest {
    requests
        .lock()
        .expect("requests lock")
        .last()
        .expect("request")
        .clone()
}

#[tokio::test]
async fn a_repeat_pointer_names_one_result_when_the_model_reuses_an_identifier() {
    // Arrange
    let (model, requests) = ReusingModel::new(vec![
        read_response("notes.txt"),
        read_response("other.txt"),
        read_response("notes.txt"),
        output(),
    ]);
    let lifecycle = LifecycleRecorder::default();
    let harness = read_harness(model).with_lifecycle_observer(lifecycle.clone());

    // Act
    harness
        .run_once("read the notes twice", object_schema())
        .await
        .expect("turn succeeds");

    // Assert
    let request = last_request(&requests);
    let issued = ["read:0", "read:0-2", "read:0-3"];
    assert_eq!(call_ids(&request), issued);
    let results = results(&request);
    assert_eq!(
        results
            .iter()
            .map(|(id, _)| id.as_str())
            .collect::<Vec<_>>(),
        issued
    );
    // The repeated read points to the one result that shows `notes.txt`.
    assert_eq!(results[2].1["same_as_call"], json!("read:0"));
    assert!(results[0].1.get("same_as_call").is_none());
    let requested: Vec<String> = lifecycle
        .events
        .lock()
        .expect("events lock")
        .iter()
        .filter_map(|event| match event.kind() {
            LifecycleEventKind::ToolRequested {
                provider_call_id, ..
            } => Some(provider_call_id.clone()),
            _ => None,
        })
        .collect();
    assert_eq!(requested, issued);
}

#[tokio::test]
async fn a_cleared_result_names_its_own_read_when_the_model_reuses_an_identifier() {
    // Arrange
    let (model, requests) = ReusingModel::new(vec![
        ModelResponse::ToolCall(reused_read(&json!({"path": "notes.txt", "limit": 70}))),
        read_response("other.txt"),
        read_response("notes.txt"),
        read_response("latest.txt"),
        output(),
    ]);
    let mut registry = ModelRegistry::new();
    registry
        .register(
            ExecutionIdentity::new("budgeted", "1").expect("identity"),
            model,
            ModelCapabilities {
                image_input: false,
                profile: ModelProfile::new(2_200),
                tool_calls: true,
            },
        )
        .expect("register");
    let harness = Harness::from_registry(&registry, "budgeted")
        .expect("harness")
        .repository(Repository::fixture("repo"))
        .tools(ToolSet::empty().with_read())
        .file_system(notes_file_system(80));

    // Act
    harness
        .run_once("read the notes", object_schema())
        .await
        .expect("turn fits by clearing the superseded read");

    // Assert
    let request = last_request(&requests);
    let (cleared_id, notice) = &results(&request)[0];
    assert_eq!(cleared_id, "read:0");
    assert_eq!(notice["read"], json!("file notes.txt limit=70"));
    assert_eq!(notice["superseded_by"], json!("read:0-3"));
}

/// Returns the numbers a compaction source gives the calls of its first
/// turn, then the call numbers its tool results name.
fn source_call_numbers(source: &str) -> (Vec<Value>, Vec<Value>) {
    let turn = source.lines().nth(1).expect("turn line");
    let turn: Value = serde_json::from_str(turn).expect("turn JSON");
    let messages = turn["messages"].as_array().expect("messages");
    let calls = messages
        .iter()
        .filter_map(|message| message.get("tool_calls"))
        .flat_map(|calls| calls.as_array().expect("calls"))
        .map(|call| call["call"].clone())
        .collect();
    let results = messages
        .iter()
        .filter(|message| message["role"] == "tool")
        .map(|message| message["call"].clone())
        .collect();

    (calls, results)
}

#[tokio::test]
async fn a_summary_source_numbers_every_call_once_when_the_model_reuses_an_identifier() {
    // Arrange
    let (model, requests) = ReusingModel::new(vec![
        read_response("first.txt"),
        read_response("second.txt"),
        read_response("third.txt"),
        output(),
        summary(),
    ]);
    let harness = read_harness(model).store(Arc::new(MemoryStore::new()));
    let mut session = harness
        .session("session", object_schema())
        .create()
        .await
        .expect("session is created");
    session
        .send("read three files")
        .await
        .expect("turn succeeds");

    // Act
    session
        .compact()
        .await
        .expect("compaction succeeds")
        .expect("checkpoint");

    // Assert
    let source = last_request(&requests).prompt().to_string();
    let (calls, results) = source_call_numbers(&source);
    assert_eq!(calls, [json!(1), json!(2), json!(3)]);
    assert_eq!(results, calls);
}

#[tokio::test]
async fn a_later_turn_never_reuses_an_identifier_of_a_turn_no_longer_replayed() {
    // Arrange
    let (model, requests) = ReusingModel::new(vec![
        read_response("first.txt"),
        output(),
        read_response("second.txt"),
        output(),
        summary(),
        read_response("third.txt"),
        output(),
    ]);
    let harness = read_harness(model).store(Arc::new(MemoryStore::new()));
    harness
        .session("session", object_schema())
        .create()
        .await
        .expect("session is created");

    // Act
    // Each turn resumes the session, so it knows only what the store holds.
    for input in ["read the first", "read the second"] {
        let mut session = harness.resume("session").await.expect("session resumes");
        session.send(input).await.expect("turn succeeds");
    }
    let replayed = call_ids(&last_request(&requests));
    let mut session = harness.resume("session").await.expect("session resumes");
    session
        .compact()
        .await
        .expect("compaction succeeds")
        .expect("checkpoint");
    session.send("read the third").await.expect("turn succeeds");

    // Assert
    assert_eq!(replayed, ["read:0", "read:0-2"]);
    // The checkpoint stands in for both earlier turns, whose calls the
    // store still holds.
    assert_eq!(call_ids(&last_request(&requests)), ["read:0-3"]);
}

#[tokio::test]
async fn calls_of_a_response_cut_short_get_identifiers_of_their_own() {
    // Arrange
    let cut_short = TruncatedResponse::new("length", "")
        .with_calls(vec![reused_read(&json!({"path": "other.txt"}))]);
    let (model, requests) = ReusingModel::new(vec![
        read_response("notes.txt"),
        ModelResponse::Truncated(cut_short),
        output(),
    ]);
    let harness = read_harness(model);

    // Act
    harness
        .run_once("read the notes", object_schema())
        .await
        .expect("turn succeeds");

    // Assert
    let request = last_request(&requests);
    let issued = ["read:0", "read:0-2"];
    assert_eq!(call_ids(&request), issued);
    assert_eq!(
        results(&request)
            .iter()
            .map(|(id, _)| id.as_str())
            .collect::<Vec<_>>(),
        issued
    );
}

#[tokio::test]
async fn a_store_that_cannot_list_its_identifiers_fails_the_turn_before_any_call_runs() {
    // Arrange
    let (model, requests) = ReusingModel::new(vec![read_response("notes.txt")]);
    let store = Arc::new(FaultStore::new());
    let harness = read_harness(model).store(store.clone());
    let mut session = harness
        .session("session", object_schema())
        .create()
        .await
        .expect("session is created");
    store.inject(Fault::LoadCallIds);

    // Act
    let result = session.send("read the notes").await;

    // Assert
    assert!(matches!(
        result,
        Err(SessionError::Turn(TurnError::MessageJournal { .. }))
    ));
    assert_eq!(requests.lock().expect("requests lock").len(), 1);
}
