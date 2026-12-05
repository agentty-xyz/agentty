//! Harness tool loop unit tests for repeated and superseded reads, result
//! shares, malformed calls, repetition limits, and overflow recovery.

use std::collections::{HashMap, HashSet};
use std::io::Cursor;
use std::num::NonZeroU64;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use serde_json::{Value, json};

use super::support::{model, object_schema, response_without_metadata, write_call};
use crate::calibration::UNCALIBRATED_CAPACITY_PERCENT;
use crate::context::{
    ContextBudget, ContextEstimator, HeuristicContextEstimator, RESULT_CAP_PERCENT,
};
use crate::context_budget_fixture::unbounded_context_budget;
use crate::file_system::MockFileSystem;
use crate::harness::Harness;
use crate::lifecycle::{LifecycleEvent, LifecycleEventKind, ToolUnavailableReason, TurnErrorType};
use crate::model::{ModelError, ModelMessage, ModelRequest, ModelResponse};
use crate::model_profile::ModelProfile;
use crate::model_registry::{ModelCapabilities, ModelRegistry};
use crate::recovery::ExecutionIdentity;
use crate::repetition::{REFETCH_CREDIT_CAP, REPETITION_STOP_AT};
use crate::repository::Repository;
use crate::session::SessionError;
use crate::store::MemoryStore;
use crate::tool::{ArgumentRepair, ReadAction, ToolCall, ToolSet};
use crate::turn::{ContextActivity, RepairedToolCall, ToolActivity, TurnError, TurnOutcome};

/// Scripts the model's responses in order and records every request it
/// received.
fn scripted(
    responses: Vec<Result<ModelResponse, ModelError>>,
) -> (crate::model::MockModel, Arc<Mutex<Vec<ModelRequest>>>) {
    let requests = Arc::new(Mutex::new(Vec::new()));
    let recorded = Arc::clone(&requests);
    let responses = Mutex::new(responses.into_iter());
    let mut model = model();
    model.expect_complete().returning(move |request| {
        recorded.lock().expect("requests lock").push(request);
        responses
            .lock()
            .expect("responses lock")
            .next()
            .expect("scripted response")
            .map(response_without_metadata)
    });

    (model, requests)
}

/// Serves `content` for every file and counts how often one was opened.
fn counting_file_system(content: Vec<u8>, opened: &Arc<AtomicUsize>) -> MockFileSystem {
    let opened = Arc::clone(opened);
    let mut file_system = MockFileSystem::new();
    file_system
        .expect_canonicalize()
        .returning(|path| Ok(path.to_path_buf()));
    file_system.expect_open_beneath().returning(move |_, _| {
        opened.fetch_add(1, Ordering::SeqCst);

        Ok(Box::new(Cursor::new(content.clone())))
    });

    file_system
}

fn file_content() -> Vec<u8> {
    (0..80)
        .flat_map(|line| format!("line {line} of the notes\n").into_bytes())
        .collect()
}

fn read_of(id: &str, arguments: &Value) -> ToolCall {
    ToolCall::from_json(id.to_string(), "read", &arguments.to_string(), None).expect("read call")
}

fn output() -> ModelResponse {
    ModelResponse::Output(json!({"summary": "done"}))
}

/// A `read` call whose arguments are cut off mid-object.
const MALFORMED_READ: &str = r#"{"path src/": "notes.txt""#;

fn malformed(id: &str, name: &str, raw: &str) -> ToolCall {
    ToolCall::from_json(id.to_string(), name, raw, None).expect("malformed call")
}

fn malformed_read(id: &str) -> ModelResponse {
    ModelResponse::ToolCall(malformed(id, "read", MALFORMED_READ))
}

/// Returns the JSON content of the tool result answering `call_id`.
fn result_for(request: &ModelRequest, call_id: &str) -> Value {
    request
        .messages()
        .iter()
        .find_map(|message| match message {
            ModelMessage::ToolResult {
                call_id: id,
                content,
                ..
            } if id == call_id => Some(serde_json::from_str(content).expect("JSON result")),
            _ => None,
        })
        .expect("tool result")
}

#[tokio::test]
async fn identical_reads_are_answered_by_pointing_to_the_earlier_result() {
    // Arrange
    let (model, requests) = scripted(vec![
        Ok(ModelResponse::ToolCall(read_of(
            "read_0",
            &json!({"path": "notes.txt"}),
        ))),
        Ok(ModelResponse::ToolCall(read_of(
            "read_1",
            &json!({"path": "notes.txt"}),
        ))),
        Ok(ModelResponse::ToolCalls(vec![
            read_of("read_2", &json!({"path": "notes.txt"})),
            read_of("read_3", &json!({"path": "other.txt"})),
        ])),
        Ok(output()),
    ]);
    let opened = Arc::new(AtomicUsize::new(0));
    let harness = Harness::new(model, unbounded_context_budget())
        .repository(Repository::fixture("repo"))
        .tools(ToolSet::empty().with_read())
        .file_system(counting_file_system(
            b"line one of a longer manifest\n".repeat(20),
            &opened,
        ));

    // Act
    let outcome = harness
        .run_once("read the notes", object_schema())
        .await
        .expect("turn succeeds");

    // Assert
    assert_eq!(opened.load(Ordering::SeqCst), 2);
    let activities = outcome.report().tool_calls();
    assert!(matches!(activities[0], ToolActivity::Read { .. }));
    assert!(matches!(
        &activities[1],
        ToolActivity::ReadRepeated { action: ReadAction::File, summary, .. }
            if summary == "notes.txt"
    ));
    assert!(matches!(activities[2], ToolActivity::ReadRepeated { .. }));
    assert!(matches!(activities[3], ToolActivity::Read { .. }));
    let requests = requests.lock().expect("requests lock");
    let ModelMessage::ToolResult { content, .. } = requests[2].messages().last().expect("result")
    else {
        std::panic::resume_unwind(Box::new("tool result expected"));
    };
    let repeated: Value = serde_json::from_str(content).expect("JSON result");
    assert_eq!(repeated["unchanged"], json!(true));
    assert_eq!(repeated["same_as_call"], json!("read_0"));
}

#[tokio::test]
async fn a_write_between_identical_reads_runs_the_read_again() {
    // Arrange
    let (model, _requests) = scripted(vec![
        Ok(ModelResponse::ToolCall(read_of(
            "read_0",
            &json!({"path": "src/lib.rs"}),
        ))),
        Ok(ModelResponse::ToolCall(write_call(
            "write_1",
            "not a unified diff",
        ))),
        Ok(ModelResponse::ToolCall(read_of(
            "read_2",
            &json!({"path": "src/lib.rs"}),
        ))),
        Ok(output()),
    ]);
    let opened = Arc::new(AtomicUsize::new(0));
    let harness = Harness::new(model, unbounded_context_budget())
        .repository(Repository::fixture("repo"))
        .tools(ToolSet::empty().with_read().with_write())
        .file_system(counting_file_system(
            b"line one of a longer manifest\n".repeat(20),
            &opened,
        ));

    // Act
    let outcome = harness
        .run_once("read, edit, and read again", object_schema())
        .await
        .expect("turn succeeds");

    // Assert
    let activities = outcome.report().tool_calls();
    assert!(matches!(activities[1], ToolActivity::WriteRejected { .. }));
    assert!(matches!(activities[2], ToolActivity::Read { .. }));
    assert_eq!(opened.load(Ordering::SeqCst), 3);
}

#[tokio::test]
async fn superseded_reads_are_cleared_first_and_reported() {
    // Arrange
    let (model, requests) = scripted(vec![
        Ok(ModelResponse::ToolCall(read_of(
            "first_lines",
            &json!({"path": "notes.txt", "limit": 70}),
        ))),
        Ok(ModelResponse::ToolCall(read_of(
            "other",
            &json!({"path": "other.txt"}),
        ))),
        Ok(ModelResponse::ToolCall(read_of(
            "all_lines",
            &json!({"path": "notes.txt"}),
        ))),
        Ok(ModelResponse::ToolCall(read_of(
            "latest",
            &json!({"path": "latest.txt"}),
        ))),
        Ok(output()),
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
    let opened = Arc::new(AtomicUsize::new(0));
    let harness = Harness::from_registry(&registry, "budgeted")
        .expect("harness")
        .repository(Repository::fixture("repo"))
        .tools(ToolSet::empty().with_read())
        .file_system(counting_file_system(file_content(), &opened));

    // Act
    let outcome = harness
        .run_once("read the notes", object_schema())
        .await
        .expect("turn fits by clearing the superseded read");

    // Assert
    let last = outcome
        .report()
        .model_requests()
        .last()
        .expect("final request")
        .context();
    assert_eq!(last.superseded_results(), 1);
    let requests = requests.lock().expect("requests lock");
    let ModelMessage::ToolResult { content, .. } = &requests[4].messages()[2] else {
        std::panic::resume_unwind(Box::new("first read result expected"));
    };
    let notice: Value = serde_json::from_str(content).expect("notice");
    assert_eq!(notice["superseded_by"], json!("all_lines"));
}

/// Returns a harness for `model` that offers only `tools`, whose registered
/// profile declares a window of `budget` tokens, serving every file from
/// `file_system`.
fn budgeted_harness(
    model: crate::model::MockModel,
    budget: u64,
    tools: ToolSet,
    file_system: MockFileSystem,
) -> Harness {
    let mut registry = ModelRegistry::new();
    registry
        .register(
            ExecutionIdentity::new("budgeted", "1").expect("identity"),
            model,
            ModelCapabilities {
                image_input: false,
                profile: ModelProfile::new(budget),
                tool_calls: true,
            },
        )
        .expect("register");

    Harness::from_registry(&registry, "budgeted")
        .expect("harness")
        .repository(Repository::fixture("repo"))
        .tools(tools)
        .file_system(file_system)
}

#[tokio::test]
async fn read_results_enter_the_request_as_whole_line_pages_within_one_result_share() {
    // Arrange
    let (model, requests) = scripted(vec![
        Ok(ModelResponse::ToolCall(read_of(
            "read_0",
            &json!({"path": "notes.txt"}),
        ))),
        Ok(ModelResponse::ToolCall(read_of(
            "read_1",
            &json!({"path": "notes.txt", "offset": 2}),
        ))),
        Ok(output()),
    ]);
    let content: Vec<u8> = (1..=400)
        .flat_map(|line| format!("line {line} of the notes\n").into_bytes())
        .collect();
    let budget = 6_000;
    let opened = Arc::new(AtomicUsize::new(0));
    let harness = budgeted_harness(
        model,
        budget,
        ToolSet::empty().with_read(),
        counting_file_system(content, &opened),
    );

    // Act
    let outcome = harness
        .run_once("read the notes", object_schema())
        .await
        .expect("turn succeeds");

    // Assert
    let requests = requests.lock().expect("requests lock");
    let page = result_for(&requests[1], "read_0");
    let end_line = page["end_line"].as_u64().expect("end line");
    assert!(end_line < 400);
    assert_eq!(page["total_lines"], 400);
    assert_eq!(
        page["continuation"],
        format!(
            "Showing lines 1-{end_line} of 400. Use offset={} limit={end_line} to continue.",
            end_line + 1
        )
    );
    let result_cap = budget * UNCALIBRATED_CAPACITY_PERCENT / 100 * RESULT_CAP_PERCENT / 100;
    assert!(
        HeuristicContextEstimator::DEFAULT
            .message_weight(requests[1].messages().last().expect("result"))
            <= result_cap
    );
    // The page entered the request already bounded, so no request cut it.
    assert!(
        outcome
            .report()
            .model_requests()
            .iter()
            .all(|request| request.context().truncated_results() == 0)
    );
    // A different window of the same file runs again.
    assert_eq!(opened.load(Ordering::SeqCst), 2);
    assert!(matches!(
        outcome.report().tool_calls()[0],
        ToolActivity::Read { end_line: Some(end), truncated: true, .. } if end == end_line
    ));
}

#[tokio::test]
async fn an_oversized_batch_keeps_its_first_whole_results_and_defers_the_rest() {
    // Arrange
    let paths = ["a.txt", "b.txt", "c.txt", "d.txt"];
    let (model, requests) = scripted(vec![
        Ok(ModelResponse::ToolCalls(
            paths
                .iter()
                .enumerate()
                .map(|(index, path)| read_of(&format!("read_{index}"), &json!({"path": path})))
                .collect(),
        )),
        Ok(ModelResponse::ToolCall(read_of(
            "again",
            &json!({"path": "c.txt"}),
        ))),
        Ok(output()),
    ]);
    let opened = Arc::new(AtomicUsize::new(0));
    let harness = budgeted_harness(
        model,
        2_200,
        ToolSet::empty().with_read(),
        counting_file_system(file_content(), &opened),
    );

    // Act
    let outcome = harness
        .run_once("read four files at once", object_schema())
        .await
        .expect("turn succeeds");

    // Assert
    let activities = outcome.report().tool_calls();
    let kept = activities
        .iter()
        .take_while(|activity| {
            matches!(
                activity,
                ToolActivity::Read {
                    truncated: false,
                    ..
                }
            )
        })
        .count();
    assert_eq!(kept, 2, "{activities:?}");
    assert!(
        activities[kept..paths.len()]
            .iter()
            .all(|activity| matches!(
                activity,
                ToolActivity::ReadDeferred {
                    action: ReadAction::File,
                    ..
                }
            ))
    );
    // The read past the share ran to measure it; the later ones did not.
    assert_eq!(opened.load(Ordering::SeqCst), kept + 1 + 1);
    let requests = requests.lock().expect("requests lock");
    for (index, path) in paths.iter().enumerate().skip(kept) {
        let stub = result_for(&requests[1], &format!("read_{index}"));
        assert_eq!(stub["call"], json!({"path": path}));
        assert!(stub["deferred"].is_string());
    }
    // A deferred read asked for again runs instead of pointing to its stub.
    assert!(matches!(
        &activities[paths.len()],
        ToolActivity::Read { path, .. } if path == "c.txt"
    ));
    assert!(
        result_for(&requests[2], "again")["content"]
            .as_str()
            .is_some_and(|content| content.starts_with("line 0 of the notes"))
    );
}

#[tokio::test]
async fn malformed_calls_get_error_results_while_their_siblings_run() {
    // Arrange
    let (model, requests) = scripted(vec![
        Ok(ModelResponse::ToolCalls(vec![
            malformed("bad_read", "read", MALFORMED_READ),
            read_of("good_read", &json!({"path": "notes.txt"})),
        ])),
        Ok(output()),
    ]);
    let opened = Arc::new(AtomicUsize::new(0));
    let harness = Harness::new(model, unbounded_context_budget())
        .repository(Repository::fixture("repo"))
        .tools(ToolSet::empty().with_read())
        .file_system(counting_file_system(b"notes\n".to_vec(), &opened));

    // Act
    let outcome = harness
        .run_once("read the notes", object_schema())
        .await
        .expect("the turn continues past the malformed call");

    // Assert
    assert_eq!(outcome.report().malformed_tool_calls(), 1);
    assert_eq!(outcome.report().truncated_tool_call_responses(), 0);
    assert_eq!(opened.load(Ordering::SeqCst), 1);
    let activities = outcome.report().tool_calls();
    assert!(matches!(
        &activities[0],
        ToolActivity::MalformedArguments { reason, .. }
            if reason.contains("unknown field `path src/`")
    ));
    assert_eq!((activities[0].name(), activities[0].path()), ("read", ""));
    assert!(
        activities[0]
            .to_string()
            .starts_with("read (malformed arguments: ")
    );
    assert!(matches!(activities[1], ToolActivity::Read { .. }));
    let requests = requests.lock().expect("requests lock");
    let ModelMessage::AssistantToolCalls(calls) = &requests[1].messages()[1] else {
        std::panic::resume_unwind(Box::new("batched calls expected"));
    };
    let bad = calls[0].malformed_arguments().expect("kept malformed");
    assert_eq!((bad.raw(), calls[0].name()), (MALFORMED_READ, "read"));
    assert_eq!(calls[0].arguments_json().expect("raw"), MALFORMED_READ);
    let result = result_for(&requests[1], "bad_read");
    assert_eq!(result["status"], json!("rejected"));
    assert_eq!(result["received"], json!(MALFORMED_READ));
    assert!(
        result["error"]
            .as_str()
            .is_some_and(|error| error.starts_with("failed to parse function arguments: "))
    );
    assert!(result["hint"].as_str().is_some_and(|hint| hint.contains(
        "Call `read` again with valid JSON arguments using only its documented fields: `action` \
         (required), `ignore_case`, `limit`, `offset`, `path`, `query`, `side`."
    )));
}

#[tokio::test]
async fn repaired_built_in_calls_are_listed_beside_how_each_was_answered() {
    // Arrange
    let (model, _requests) = scripted(vec![
        Ok(ModelResponse::ToolCalls(vec![
            read_of("plain_read", &json!({"path": "notes.txt"})),
            read_of("repaired_read", &json!({"path": "notes.txt", "limit": "5"})),
            malformed(
                "bad_read",
                "read",
                r#"{"path":"notes.txt","offset":null,"nope":1}"#,
            ),
        ])),
        Ok(output()),
    ]);
    let opened = Arc::new(AtomicUsize::new(0));
    let harness = Harness::new(model, unbounded_context_budget())
        .repository(Repository::fixture("repo"))
        .tools(ToolSet::empty().with_read())
        .file_system(counting_file_system(b"notes\n".to_vec(), &opened));

    // Act
    let outcome = harness
        .run_once("read the notes", object_schema())
        .await
        .expect("the turn continues past the malformed call");

    // Assert
    let report = outcome.report();
    assert!(matches!(
        report.tool_calls(),
        [
            ToolActivity::Read { .. },
            ToolActivity::Read { .. },
            ToolActivity::MalformedArguments { .. }
        ]
    ));
    assert_eq!(report.malformed_tool_calls(), 1);
    assert_eq!(
        report.repaired_tool_calls(),
        [
            RepairedToolCall::new(1, "read", vec![ArgumentRepair::ConvertedScalar]),
            RepairedToolCall::new(2, "read", vec![ArgumentRepair::DroppedPlaceholder]),
        ]
    );
}

#[tokio::test]
async fn only_consecutive_all_malformed_responses_count_toward_the_limit() {
    // Arrange
    let (model, requests) = scripted(vec![
        Ok(malformed_read("bad_0")),
        Ok(malformed_read("bad_1")),
        Ok(ModelResponse::ToolCall(read_of(
            "read_0",
            &json!({"path": "notes.txt"}),
        ))),
        Ok(malformed_read("bad_2")),
        Ok(malformed_read("bad_3")),
        Ok(output()),
    ]);
    let opened = Arc::new(AtomicUsize::new(0));
    let harness = Harness::new(model, unbounded_context_budget())
        .repository(Repository::fixture("repo"))
        .tools(ToolSet::empty().with_read())
        .file_system(counting_file_system(b"notes\n".to_vec(), &opened));

    // Act
    let outcome = harness
        .run_once("read the notes", object_schema())
        .await
        .expect("a decodable call resets the consecutive count");

    // Assert
    assert_eq!(outcome.report().malformed_tool_calls(), 4);
    assert_eq!(outcome.report().tool_calls().len(), 5);
    assert_eq!(requests.lock().expect("requests lock").len(), 6);
}

#[tokio::test]
async fn consecutive_all_malformed_responses_fail_the_turn_at_the_limit() {
    // Arrange
    let (model, requests) = scripted(vec![
        Ok(malformed_read("bad_0")),
        Ok(malformed_read("bad_1")),
        Ok(malformed_read("bad_2")),
    ]);
    let harness = Harness::new(model, unbounded_context_budget())
        .repository(Repository::fixture("repo"))
        .tools(ToolSet::empty().with_read())
        .file_system(MockFileSystem::new());

    // Act
    let error = harness
        .run_once("read the notes", object_schema())
        .await
        .expect_err("the third malformed-only response fails the turn");

    // Assert
    assert!(matches!(
        error,
        crate::TurnError::Model(ModelError::InvalidToolArguments { ref reason })
            if reason.starts_with("`read`: unknown field `path src/`")
    ));
    let requests = requests.lock().expect("requests lock");
    assert_eq!(requests.len(), 3);
    assert_eq!(
        result_for(&requests[2], "bad_1")["status"],
        json!("rejected")
    );
}

#[tokio::test]
async fn malformed_call_results_mark_required_fields() {
    // Arrange
    let (model, requests) = scripted(vec![
        Ok(ModelResponse::ToolCall(malformed(
            "bad_write",
            "write",
            r#"{"path": "notes.txt"}"#,
        ))),
        Ok(output()),
    ]);
    let harness = Harness::new(model, unbounded_context_budget())
        .repository(Repository::fixture("repo"))
        .tools(ToolSet::empty().with_write())
        .file_system(MockFileSystem::new());

    // Act
    harness
        .run_once("edit", object_schema())
        .await
        .expect("turn succeeds after the error result");

    // Assert
    let requests = requests.lock().expect("requests lock");
    let result = result_for(&requests[1], "bad_write");
    assert!(
        result["hint"]
            .as_str()
            .is_some_and(|hint| hint.contains("`patch` (required), `path` (required)"))
    );
}

#[tokio::test]
async fn denied_unknown_and_malformed_denied_calls_get_unavailable_results() {
    // Arrange: the set offers only `read`, so `bash` is a built-in it
    // leaves out, while the `read` call beside it runs.
    let (model, requests) = scripted(vec![
        Ok(ModelResponse::ToolCalls(vec![
            malformed("denied_bash", "bash", r#"{"command":"ls"}"#),
            malformed("bad_bash", "bash", "{"),
            malformed("invented", "read_file", r#"{"file":"notes.txt"}"#),
            malformed("dotted", "container.exec", r#"{"cmd":["ls"]}"#),
            read_of("allowed_read", &json!({"path": "notes.txt"})),
        ])),
        Ok(output()),
    ]);
    let events = Arc::new(Mutex::new(Vec::new()));
    let recorded = Arc::clone(&events);
    let opened = Arc::new(AtomicUsize::new(0));
    let harness = Harness::new(model, unbounded_context_budget())
        .repository(Repository::fixture("repo"))
        .tools(ToolSet::empty().with_read())
        .file_system(counting_file_system(b"notes\n".to_vec(), &opened))
        .with_lifecycle_observer(move |event: LifecycleEvent| {
            recorded.lock().expect("events lock").push(event);
        });

    // Act
    let outcome = harness
        .run_once("run something", object_schema())
        .await
        .expect("the turn continues after unavailable calls");

    // Assert
    let requests = requests.lock().expect("requests lock");
    for (call_id, tool) in [
        ("denied_bash", "bash"),
        ("bad_bash", "bash"),
        ("invented", "read_file"),
        ("dotted", "container_exec"),
    ] {
        let result = result_for(&requests[1], call_id);
        assert_eq!(result["status"], "unavailable");
        assert_eq!(
            result["error"],
            format!("tool `{tool}` is not available in this turn")
        );
        assert!(
            result["hint"]
                .as_str()
                .is_some_and(|hint| hint.contains("available tools (`read`)"))
        );
    }
    let reasons = [
        ToolUnavailableReason::Denied,
        ToolUnavailableReason::Denied,
        ToolUnavailableReason::Unknown,
        ToolUnavailableReason::Unknown,
    ];
    let activity = outcome.report().tool_calls();
    assert_eq!(
        activity.iter().map(ToolActivity::name).collect::<Vec<_>>(),
        ["bash", "bash", "read_file", "container_exec", "read"]
    );
    assert_eq!(
        activity
            .iter()
            .map(|activity| match activity {
                ToolActivity::Unavailable { reason, .. } => Some(*reason),
                _ => None,
            })
            .collect::<Vec<_>>(),
        [reasons.map(Some).as_slice(), &[None]].concat()
    );
    assert!(matches!(activity[4], ToolActivity::Read { .. }));
    assert_eq!(opened.load(Ordering::SeqCst), 1, "the offered `read` runs");
    assert!(
        result_for(&requests[1], "allowed_read")
            .to_string()
            .contains("notes")
    );
    let denied = events
        .lock()
        .expect("events lock")
        .iter()
        .filter_map(|event| match event.kind() {
            LifecycleEventKind::ToolDenied { reason, .. } => Some(*reason),
            _ => None,
        })
        .collect::<Vec<_>>();
    assert_eq!(denied, reasons);
}

#[tokio::test]
async fn an_unavailable_call_without_any_enabled_tool_asks_for_the_final_response() {
    // Arrange
    let (model, requests) = scripted(vec![
        Ok(ModelResponse::ToolCall(malformed(
            "invented",
            "search",
            r#"{"query":"x"}"#,
        ))),
        Ok(output()),
    ]);
    let harness = Harness::new(model, unbounded_context_budget());

    // Act
    harness
        .run_once("answer", object_schema())
        .await
        .expect("the turn continues after an unavailable call");

    // Assert
    let requests = requests.lock().expect("requests lock");
    let result = result_for(&requests[1], "invented");
    assert_eq!(
        result["hint"],
        "This call did not run. No tools are available in this turn; give your final response."
    );
}

#[tokio::test]
async fn unavailable_calls_under_rotating_names_are_nudged_then_stop_the_turn() {
    // Arrange
    let names = ["read_file", "open_file", "cat", "view_file", "search"];
    let (model, requests) = scripted(
        names
            .iter()
            .enumerate()
            .map(|(index, name)| {
                Ok(ModelResponse::ToolCall(malformed(
                    &format!("invented_{index}"),
                    name,
                    &json!({"file": format!("file-{index}.txt")}).to_string(),
                )))
            })
            .collect(),
    );
    let events = Arc::new(Mutex::new(Vec::new()));
    let harness = repetition_harness(model, &events);

    // Act
    let error = harness
        .run_once("read the notes", object_schema())
        .await
        .expect_err("the fifth unavailable call fails the turn");

    // Assert
    assert!(matches!(
        &error,
        crate::TurnError::RepeatedToolCalls { repeats: 5, tool } if tool == "search"
    ));
    let requests = requests.lock().expect("requests lock");
    let nudges = harness_feedback(&requests[3]);
    assert_eq!(nudges.len(), 1);
    assert!(nudges[0].contains("3 of your recent tool calls, most recently `cat`"));
    assert!(nudges[0].contains("not available in this turn"));
    assert_eq!(
        repetition_events(&events),
        [
            (3, false, "cat".to_string()),
            (5, true, "search".to_string())
        ]
    );
}

#[tokio::test]
async fn malformed_calls_to_a_denied_tool_stop_by_repetition_not_as_invalid_arguments() {
    // Arrange
    let (model, _requests) = scripted(
        (0..REPETITION_STOP_AT)
            .map(|index| {
                Ok(ModelResponse::ToolCall(malformed(
                    &format!("bad_{index}"),
                    "bash",
                    "{",
                )))
            })
            .collect(),
    );
    let events = Arc::new(Mutex::new(Vec::new()));
    let harness = repetition_harness(model, &events);

    // Act
    let error = harness
        .run_once("run something", object_schema())
        .await
        .expect_err("repeated unavailable calls fail the turn");

    // Assert
    assert!(matches!(
        &error,
        crate::TurnError::RepeatedToolCalls { repeats, tool }
            if *repeats == REPETITION_STOP_AT && tool == "bash"
    ));
}

#[tokio::test]
async fn an_unavailable_call_between_identical_reads_keeps_the_repeat() {
    // Arrange
    let (model, _requests) = scripted(vec![
        Ok(ModelResponse::ToolCall(read_of(
            "read_0",
            &json!({"path": "notes.txt"}),
        ))),
        Ok(ModelResponse::ToolCalls(vec![
            malformed("denied_bash", "bash", r#"{"command":"touch notes.txt"}"#),
            malformed("invented", "read_file", r#"{"file":"notes.txt"}"#),
        ])),
        Ok(ModelResponse::ToolCall(read_of(
            "read_1",
            &json!({"path": "notes.txt"}),
        ))),
        Ok(output()),
    ]);
    let opened = Arc::new(AtomicUsize::new(0));
    let harness = Harness::new(model, unbounded_context_budget())
        .repository(Repository::fixture("repo"))
        .tools(ToolSet::empty().with_read())
        .file_system(counting_file_system(
            b"line one of a longer manifest\n".repeat(20),
            &opened,
        ));

    // Act
    let outcome = harness
        .run_once("read the notes twice", object_schema())
        .await
        .expect("turn succeeds");

    // Assert
    let activities = outcome.report().tool_calls();
    assert!(matches!(activities[1], ToolActivity::Unavailable { .. }));
    assert!(matches!(activities[2], ToolActivity::Unavailable { .. }));
    assert!(matches!(activities[3], ToolActivity::ReadRepeated { .. }));
    assert_eq!(opened.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn a_denied_read_past_the_round_share_is_answered_as_unavailable_not_deferred() {
    // Arrange
    let long_path = vec!["d".repeat(200); 18].join("/");
    let long_write = ToolCall::from_json(
        "long_write".to_string(),
        "write",
        &json!({"path": long_path, "patch": "not a unified diff"}).to_string(),
        None,
    )
    .expect("write call");
    let (model, requests) = scripted(vec![
        Ok(ModelResponse::ToolCalls(vec![
            long_write,
            read_of("denied_read", &json!({"path": "notes.txt"})),
        ])),
        Ok(output()),
    ]);
    let opened = Arc::new(AtomicUsize::new(0));
    let harness = budgeted_harness(
        model,
        2_200,
        ToolSet::empty().with_write(),
        counting_file_system(file_content(), &opened),
    );

    // Act
    let outcome = harness
        .run_once("write, then read", object_schema())
        .await
        .expect("turn succeeds");

    // Assert
    let activities = outcome.report().tool_calls();
    assert!(matches!(activities[0], ToolActivity::WriteRejected { .. }));
    assert!(matches!(
        activities[1],
        ToolActivity::Unavailable {
            reason: ToolUnavailableReason::Denied,
            ..
        }
    ));
    let requests = requests.lock().expect("requests lock");
    assert_eq!(
        result_for(&requests[1], "denied_read")["status"],
        "unavailable"
    );
}

/// Responds with the same `read` call `times` times, each with its own call
/// identifier, then with the final output.
fn repeated_reads(times: usize) -> Vec<Result<ModelResponse, ModelError>> {
    (0..times)
        .map(|index| {
            Ok(ModelResponse::ToolCall(read_of(
                &format!("read_{index}"),
                &json!({"path": "notes.txt"}),
            )))
        })
        .chain([Ok(output())])
        .collect()
}

/// Returns the `[harness]` user messages a request carries after its input.
fn harness_feedback(request: &ModelRequest) -> Vec<String> {
    request
        .messages()
        .iter()
        .skip(request.input_index() + 1)
        .filter_map(|message| match message {
            ModelMessage::User(text) if text.starts_with("[harness]") => Some(text.clone()),
            _ => None,
        })
        .collect()
}

/// Returns the repetition events among `events` as `(repeats, stopped,
/// tool)`.
fn repetition_events(events: &Mutex<Vec<LifecycleEvent>>) -> Vec<(usize, bool, String)> {
    events
        .lock()
        .expect("events lock")
        .iter()
        .filter_map(|event| match event.kind() {
            LifecycleEventKind::ToolCallsRepeated {
                repeats,
                stopped,
                tool_name,
                ..
            } => Some((*repeats, *stopped, tool_name.clone())),
            _ => None,
        })
        .collect()
}

fn repetition_harness(
    model: crate::model::MockModel,
    events: &Arc<Mutex<Vec<LifecycleEvent>>>,
) -> Harness {
    let recorded = Arc::clone(events);
    let opened = Arc::new(AtomicUsize::new(0));

    Harness::new(model, unbounded_context_budget())
        .repository(Repository::fixture("repo"))
        .tools(ToolSet::empty().with_read().with_write())
        .file_system(counting_file_system(
            b"line one of a longer manifest\n".repeat(20),
            &opened,
        ))
        .with_lifecycle_observer(move |event: LifecycleEvent| {
            recorded.lock().expect("events lock").push(event);
        })
}

#[tokio::test]
async fn a_third_identical_call_nudges_the_model_once() {
    // Arrange
    let (model, requests) = scripted(repeated_reads(4));
    let events = Arc::new(Mutex::new(Vec::new()));
    let harness = repetition_harness(model, &events);

    // Act
    let outcome = harness
        .run_once("read the notes", object_schema())
        .await
        .expect("turn succeeds");

    // Assert
    assert_eq!(outcome.report().repetition_nudges(), 1);
    let requests = requests.lock().expect("requests lock");
    assert_eq!(harness_feedback(&requests[2]), Vec::<String>::new());
    let nudges = harness_feedback(&requests[3]);
    assert_eq!(nudges.len(), 1);
    assert!(nudges[0].starts_with("[harness] You have called `read` 3 times"));
    assert_eq!(harness_feedback(&requests[4]), nudges);
    assert_eq!(repetition_events(&events), [(3, false, "read".to_string())]);
}

#[tokio::test]
async fn a_fifth_identical_call_fails_the_turn() {
    // Arrange
    let (model, requests) = scripted(repeated_reads(5));
    let events = Arc::new(Mutex::new(Vec::new()));
    let harness = repetition_harness(model, &events);

    // Act
    let error = harness
        .run_once("read the notes", object_schema())
        .await
        .expect_err("the fifth identical call fails the turn");

    // Assert
    assert!(matches!(
        &error,
        crate::TurnError::RepeatedToolCalls { repeats: 5, tool } if tool == "read"
    ));
    assert_eq!(error.error_type(), TurnErrorType::RepeatedToolCalls);
    assert_eq!(error.error_type().as_str(), "repeated_tool_calls");
    assert_eq!(requests.lock().expect("requests lock").len(), 5);
    assert_eq!(
        repetition_events(&events),
        [
            (3, false, "read".to_string()),
            (5, true, "read".to_string())
        ]
    );
}

#[tokio::test]
async fn a_differing_write_restarts_the_repetition_count() {
    // Arrange
    let read = || read_of("read", &json!({"path": "notes.txt"}));
    let (model, requests) = scripted(vec![
        Ok(ModelResponse::ToolCalls(vec![
            read_of("read_0", &json!({"path": "notes.txt"})),
            read_of("read_1", &json!({"path": "notes.txt"})),
        ])),
        Ok(ModelResponse::ToolCall(write_call("write_2", "not a diff"))),
        Ok(ModelResponse::ToolCall(
            ToolCall::from_json(
                "read_3".to_string(),
                "read",
                &json!({"path": "notes.txt"}).to_string(),
                None,
            )
            .expect("read call"),
        )),
        Ok(ModelResponse::ToolCall(write_call(
            "write_4",
            "still not a diff",
        ))),
        Ok(ModelResponse::ToolCall(read())),
        Ok(output()),
    ]);
    let events = Arc::new(Mutex::new(Vec::new()));
    let harness = repetition_harness(model, &events);

    // Act
    let outcome = harness
        .run_once("read and edit the notes", object_schema())
        .await
        .expect("turn succeeds");

    // Assert
    assert_eq!(outcome.report().repetition_nudges(), 0);
    assert_eq!(repetition_events(&events), []);
    let requests = requests.lock().expect("requests lock");
    assert!(
        requests
            .iter()
            .all(|request| harness_feedback(request).is_empty())
    );
}

/// A provider rejection of a request whose input exceeds the context window.
fn overflow() -> ModelError {
    ModelError::context_overflow(std::io::Error::other("exceeded model token limit"))
}

/// Returns the heuristic weight of `request` without reserved output, as
/// the engine estimates a sent request.
fn sent_weight(request: &ModelRequest) -> u64 {
    let estimator = HeuristicContextEstimator::DEFAULT;
    let messages: u64 = request
        .messages()
        .iter()
        .map(|message| estimator.message_weight(message))
        .sum();
    let tools: u64 = request
        .tools()
        .iter()
        .map(|tool| estimator.tool_definition_weight(tool))
        .sum();

    messages + tools
}

/// Reads `notes.txt` with distinct windows so no read repeats another.
fn reads(count: usize) -> Vec<Result<ModelResponse, ModelError>> {
    (0..count)
        .map(|index| {
            Ok(ModelResponse::ToolCall(read_of(
                &format!("read_{index}"),
                &json!({"path": "notes.txt", "offset": index + 1, "limit": 70}),
            )))
        })
        .collect()
}

fn overflow_harness(model: crate::model::MockModel, budget: u64) -> Harness {
    Harness::new(
        model,
        ContextBudget::new(NonZeroU64::new(budget).expect("budget")),
    )
    .repository(Repository::fixture("repo"))
    .tools(ToolSet::empty().with_read())
    .file_system(counting_file_system(
        file_content(),
        &Arc::new(AtomicUsize::new(0)),
    ))
}

/// Runs seventy-two distinct small reads and a final output against a
/// provider whose real tokens are `density_percent` of the estimate and which
/// rejects any request above `window_tokens - max_output_tokens`, under a
/// profile whose margin tolerates a 16% under-count. Returns the outcome, the
/// simulated tokens of every accepted request, and the provider's limit.
async fn run_against_dense_provider(
    density_percent: u64,
) -> (Result<TurnOutcome, TurnError>, Vec<u64>, u64) {
    let window_tokens = 6_000;
    let max_output_tokens = 1_000;
    let input_limit = window_tokens - max_output_tokens;
    let mut responses = (0..72)
        .map(|index| {
            Ok(ModelResponse::ToolCall(read_of(
                &format!("read_{index}"),
                &json!({"path": "notes.txt", "offset": index + 1, "limit": 8}),
            )))
        })
        .collect::<Vec<_>>();
    responses.push(Ok(output()));
    let responses = Mutex::new(responses.into_iter());
    let accepted = Arc::new(Mutex::new(Vec::new()));
    let recorded = Arc::clone(&accepted);
    let mut model = model();
    model.expect_complete().returning(move |request| {
        let tokens = sent_weight(&request) * density_percent / 100;
        if tokens > input_limit {
            return Err(overflow());
        }
        recorded.lock().expect("accepted lock").push(tokens);
        responses
            .lock()
            .expect("responses lock")
            .next()
            .expect("scripted response")
            .map(response_without_metadata)
    });
    let mut registry = ModelRegistry::new();
    registry
        .register(
            ExecutionIdentity::new("dense", "1").expect("identity"),
            model,
            ModelCapabilities {
                image_input: false,
                profile: ModelProfile::new(window_tokens)
                    .with_estimate_margin(max_output_tokens, 16),
                tool_calls: true,
            },
        )
        .expect("register");
    let harness = Harness::from_registry(&registry, "dense")
        .expect("harness")
        .repository(Repository::fixture("repo"))
        .tools(ToolSet::empty().with_read())
        .file_system(counting_file_system(
            file_content(),
            &Arc::new(AtomicUsize::new(0)),
        ));

    let outcome = harness.run_once("read the notes", object_schema()).await;
    let accepted = accepted.lock().expect("accepted lock").clone();

    (outcome, accepted, input_limit)
}

#[tokio::test]
async fn content_within_the_declared_under_count_fits_the_window_without_recovery() {
    // Arrange
    let density_percent = 116;

    // Act
    let (outcome, accepted, input_limit) = run_against_dense_provider(density_percent).await;

    // Assert
    let outcome = outcome.expect("the margin keeps every request within the window");
    assert_eq!(outcome.report().context_overflow_recoveries(), 0);
    assert_eq!(accepted.len(), 73);
    assert!(accepted.iter().any(|tokens| *tokens > input_limit * 9 / 10));
}

#[tokio::test]
async fn content_denser_than_the_declared_under_count_fits_after_one_recovery() {
    // Arrange
    let density_percent = 146;

    // Act
    let (outcome, accepted, input_limit) = run_against_dense_provider(density_percent).await;

    // Assert
    let outcome = outcome.expect("one recovery fits content 46% over the estimate");
    assert_eq!(outcome.report().context_overflow_recoveries(), 1);
    assert_eq!(accepted.len(), 73);
    assert!(accepted.iter().all(|tokens| *tokens <= input_limit));
}

#[tokio::test]
async fn an_overflowed_request_is_resent_reduced_and_the_turn_finishes() {
    // Arrange
    let mut responses = reads(3);
    responses.extend([Err(overflow()), Ok(output())]);
    let (model, requests) = scripted(responses);
    let events = Arc::new(Mutex::new(Vec::new()));
    let observed = Arc::clone(&events);
    let harness =
        overflow_harness(model, 20_000).with_lifecycle_observer(move |event: LifecycleEvent| {
            observed.lock().expect("events lock").push(event);
        });

    // Act
    let outcome = harness
        .run_once("read the notes", object_schema())
        .await
        .expect("the reduced request fits the provider window");

    // Assert
    assert_eq!(outcome.report().context_overflow_recoveries(), 1);
    assert_eq!(outcome.report().model_requests().len(), 4);
    let requests = requests.lock().expect("requests lock");
    let rejected = sent_weight(&requests[3]);
    let retried = sent_weight(&requests[4]);
    assert!(retried <= rejected * 3 / 4, "{retried} of {rejected}");
    let overflow_retries = events
        .lock()
        .expect("events lock")
        .iter()
        .filter_map(|event| match event.kind() {
            LifecycleEventKind::ContextOverflowRetried {
                attempt,
                rejected_weight,
                retry_weight,
                ..
            } => Some((*attempt, *rejected_weight, *retry_weight)),
            _ => None,
        })
        .collect::<Vec<_>>();
    assert_eq!(overflow_retries, [(1, rejected, retried)]);
}

#[tokio::test]
async fn overflow_recoveries_are_bounded_per_turn() {
    // Arrange
    let mut responses = reads(6);
    responses.extend([Err(overflow()), Err(overflow()), Err(overflow())]);
    let (model, requests) = scripted(responses);
    let harness = overflow_harness(model, 40_000);

    // Act
    let error = harness
        .run_once("read the notes", object_schema())
        .await
        .expect_err("the third rejection exceeds the recoveries");

    // Assert
    assert!(matches!(error, TurnError::Model(ref error) if error.is_context_overflow()));
    let requests = requests.lock().expect("requests lock");
    assert_eq!(requests.len(), 9);
    assert!(sent_weight(&requests[8]) < sent_weight(&requests[7]));
    assert!(sent_weight(&requests[7]) < sent_weight(&requests[6]));
}

#[tokio::test]
async fn an_overflow_the_refit_cannot_shrink_fails_with_the_provider_rejection() {
    // Arrange
    let (model, requests) = scripted(vec![Err(overflow())]);
    let harness = overflow_harness(model, 20_000);

    // Act
    let error = harness
        .run_once("read the notes", object_schema())
        .await
        .expect_err("mandatory content cannot shrink below the ceiling");

    // Assert
    assert!(matches!(error, TurnError::Model(ref error) if error.is_context_overflow()));
    assert_eq!(requests.lock().expect("requests lock").len(), 1);
}

#[tokio::test]
async fn an_overflow_on_the_first_request_of_a_turn_drops_history_and_lowers_later_turns() {
    // Arrange
    let mut responses = reads(4);
    responses.extend([Ok(output()), Err(overflow()), Ok(output()), Ok(output())]);
    let (model, requests) = scripted(responses);
    let harness = overflow_harness(model, 20_000).store(Arc::new(MemoryStore::new()));
    let mut session = harness
        .session("overflowing", object_schema())
        .create()
        .await
        .expect("session");
    session.send("read the notes").await.expect("first turn");

    // Act
    let recovered = session
        .send("summarize them")
        .await
        .expect("history is reduced below the ceiling");
    let later = session.send("anything else?").await.expect("third turn");
    let oversized = session
        .send("x".repeat(40_000).as_str())
        .await
        .expect_err("mandatory content above the ceiling fails typed");

    // Assert
    assert_eq!(recovered.report().context_overflow_recoveries(), 1);
    let requests = requests.lock().expect("requests lock");
    let rejected = sent_weight(&requests[5]);
    assert!(sent_weight(&requests[6]) <= rejected * 3 / 4);
    assert!(later.report().model_requests()[0].estimated_weight() <= rejected * 3 / 4);
    assert!(matches!(
        oversized,
        SessionError::Turn(TurnError::ContextBudgetExceeded { budget, required })
            if budget == 20_000 && required > budget
    ));
}

#[tokio::test]
async fn a_failed_turn_reports_the_requests_and_tool_calls_before_its_failure() {
    // Arrange
    let (model, _requests) = scripted(vec![
        Ok(ModelResponse::ToolCall(read_of(
            "read_0",
            &json!({"path": "notes.txt"}),
        ))),
        Err(ModelError::ResponseBodyTooLarge),
    ]);
    let events = Arc::new(Mutex::new(Vec::new()));
    let harness = repetition_harness(model, &events);

    // Act
    let error = harness
        .run_once("read the notes", object_schema())
        .await
        .expect_err("the second request fails");

    // Assert
    assert!(matches!(
        error,
        TurnError::Model(ModelError::ResponseBodyTooLarge)
    ));
    let events = events.lock().expect("events lock");
    let report = events
        .iter()
        .find_map(|event| match event.kind() {
            LifecycleEventKind::TurnFailed { report, .. } => report.clone(),
            _ => None,
        })
        .expect("the failure carries a report");
    assert_eq!(report.model_requests().len(), 1);
    assert_eq!(report.tool_calls().len(), 1);
}

#[tokio::test]
async fn requests_share_one_cache_key_per_session_and_per_stateless_turn() {
    // Arrange
    let mut responses = reads(4);
    responses.extend([
        Ok(output()),
        Err(overflow()),
        Ok(output()),
        Ok(output()),
        Ok(output()),
        Ok(output()),
        Ok(output()),
    ]);
    let (model, requests) = scripted(responses);
    let harness = overflow_harness(model, 20_000).store(Arc::new(MemoryStore::new()));
    let mut session = harness
        .session("keyed-session", object_schema())
        .create()
        .await
        .expect("session");
    let mut other = harness
        .session("other-session", object_schema())
        .create()
        .await
        .expect("other session");

    // Act
    session
        .send("read the notes")
        .await
        .expect("tool loop turn");
    let recovered = session
        .send("summarize them")
        .await
        .expect("fitted retry turn");
    let mut resumed = harness.resume("keyed-session").await.expect("resume");
    resumed.send("anything else?").await.expect("resumed turn");
    other.send("hello").await.expect("other session turn");
    harness
        .run_once("first one-shot", object_schema())
        .await
        .expect("first one-shot turn");
    harness
        .run_once("second one-shot", object_schema())
        .await
        .expect("second one-shot turn");

    // Assert
    assert_eq!(recovered.report().context_overflow_recoveries(), 1);
    let requests = requests.lock().expect("requests lock");
    let keys: Vec<&str> = requests
        .iter()
        .map(|request| request.cache_key().expect("every turn request is keyed"))
        .collect();
    assert_eq!(keys.len(), 11);
    let session_key = keys[0];
    assert!(session_key.starts_with("ag-session-"));
    assert!(!session_key.contains("keyed"));
    assert!(keys[..8].iter().all(|key| *key == session_key));
    assert_ne!(keys[8], session_key);
    assert!(keys[8].starts_with("ag-session-"));
    assert!(keys[9].starts_with("ag-turn-"));
    assert_ne!(keys[9], keys[10]);
}

/// Whether `current` carries a reduction that `previous` did not.
fn reduces_further(previous: ContextActivity, current: ContextActivity) -> bool {
    let counts = |context: ContextActivity| {
        [
            context.cleared_reasoning(),
            context.dropped_history_turns(),
            context.dropped_tool_calls(),
            context.elided_results(),
            context.shrunk_latest_write_calls(),
            context.shrunk_write_calls(),
            context.summarized_tool_calls(),
            context.truncated_results(),
        ]
    };

    counts(previous)
        .iter()
        .zip(counts(current))
        .any(|(previous, current)| current > *previous)
}

#[tokio::test]
async fn requests_only_append_between_rare_context_reductions() {
    // Arrange
    // Each response reads one new file with reasoning beside its call, as
    // Qwen does, so the turn outgrows its budget again and again.
    let reasoning =
        "This file defines the names I listed; next I read the following one. ".repeat(5);
    let mut responses: Vec<Result<ModelResponse, ModelError>> = (0..24)
        .map(|round| {
            Ok(ModelResponse::ToolCall(
                ToolCall::from_json(
                    format!("read_{round}"),
                    "read",
                    &json!({"path": format!("notes_{round}.txt")}).to_string(),
                    Some(reasoning.clone()),
                )
                .expect("read call"),
            ))
        })
        .collect();
    responses.push(Ok(output()));
    let (model, requests) = scripted(responses);
    let content = (0..200)
        .flat_map(|line| format!("line {line} of the notes\n").into_bytes())
        .collect();
    let opened = Arc::new(AtomicUsize::new(0));
    let harness = budgeted_harness(
        model,
        12_000,
        ToolSet::empty().with_read(),
        counting_file_system(content, &opened),
    );

    // Act
    let outcome = harness
        .run_once("list the names every notes file defines", object_schema())
        .await
        .expect("turn succeeds");

    // Assert
    let requests = requests.lock().expect("requests lock");
    let reports = outcome.report().model_requests();
    assert_eq!(requests.len(), reports.len());
    let mut reductions = 0;
    for index in 1..requests.len() {
        let previous = requests[index - 1].messages();
        if reduces_further(reports[index - 1].context(), reports[index].context()) {
            reductions += 1;
        } else {
            assert_eq!(
                requests[index].messages()[..previous.len()],
                *previous,
                "request {index} rewrote earlier messages without a new reduction"
            );
        }
    }
    // Each reduction clears deeply enough to leave room for several rounds.
    assert!(reductions >= 2, "only {reductions} reductions");
    assert!(
        reductions * 6 <= requests.len(),
        "{reductions} reductions in {} requests",
        requests.len()
    );
    // No message is rewritten twice: each result is sent whole, then at most
    // in one reduced form.
    let mut forms: HashMap<&str, Vec<&str>> = HashMap::new();
    for request in requests.iter() {
        for message in request.messages() {
            if let ModelMessage::ToolResult {
                call_id, content, ..
            } = message
            {
                let seen = forms.entry(call_id.as_str()).or_default();
                if !seen.contains(&content.as_str()) {
                    seen.push(content.as_str());
                }
            }
        }
    }
    assert!(forms.values().all(|seen| seen.len() <= 2));
}

/// Returns the reasoning each request sent beside each call, by call
/// identifier.
fn sent_reasoning(request: &ModelRequest) -> HashMap<&str, Option<&str>> {
    request
        .messages()
        .iter()
        .flat_map(|message| match message {
            ModelMessage::AssistantToolCall(call) => std::slice::from_ref(call),
            ModelMessage::AssistantToolCalls(calls) => calls.as_slice(),
            _ => &[],
        })
        .map(|call| (call.id(), call.reasoning_content()))
        .collect()
}

#[tokio::test]
async fn notes_in_reasoning_outlive_the_results_they_describe() {
    // Arrange
    // As Qwen does, each response notes in its reasoning what the previous
    // file defined and reads the next one, so the turn's only record of an
    // earlier file is the reasoning of the round after it.
    let mut responses: Vec<Result<ModelResponse, ModelError>> = (0..24)
        .map(|round| {
            let notes = format!(
                "notes_{}.txt defines name_a, name_b, and name_c; next I read notes_{round}.txt. ",
                round.max(1) - 1
            )
            .repeat(2);
            Ok(ModelResponse::ToolCall(
                ToolCall::from_json(
                    format!("read_{round}"),
                    "read",
                    &json!({"path": format!("notes_{round}.txt")}).to_string(),
                    Some(notes),
                )
                .expect("read call"),
            ))
        })
        .collect();
    responses.push(Ok(output()));
    let (model, requests) = scripted(responses);
    let content = (0..200)
        .flat_map(|line| format!("line {line} of the notes\n").into_bytes())
        .collect();
    let opened = Arc::new(AtomicUsize::new(0));
    let harness = budgeted_harness(
        model,
        12_000,
        ToolSet::empty().with_read(),
        counting_file_system(content, &opened),
    );

    // Act
    let outcome = harness
        .run_once("list the names every notes file defines", object_schema())
        .await
        .expect("turn succeeds");

    // Assert
    let requests = requests.lock().expect("requests lock");
    let reports = outcome.report().model_requests();
    // The first request that clears a result still sends whole the notes
    // the next round made on it.
    let mut cleared = HashSet::new();
    for (index, request) in requests.iter().enumerate() {
        let reasoning = sent_reasoning(request);
        for message in request.messages() {
            let ModelMessage::ToolResult {
                call_id, content, ..
            } = message
            else {
                continue;
            };
            if !content.starts_with(r#"{"context_cleared":"#) || !cleared.insert(call_id.clone()) {
                continue;
            }
            let round: usize = call_id["read_".len()..].parse().expect("round");
            let notes = reasoning
                .get(format!("read_{}", round + 1).as_str())
                .copied()
                .flatten();
            assert!(
                notes.is_some_and(|notes| notes.contains(&format!("notes_{round}.txt defines"))),
                "request {index} cleared the result of {call_id} and the notes on it"
            );
        }
    }
    assert!(
        cleared.len() >= 10,
        "only {} results cleared",
        cleared.len()
    );
    // Requests still only append between reductions.
    for index in 1..requests.len() {
        let previous = requests[index - 1].messages();
        if !reduces_further(reports[index - 1].context(), reports[index].context()) {
            assert_eq!(requests[index].messages()[..previous.len()], *previous);
        }
    }
}

/// Files the rereading model keeps returning to: more than its window
/// holds, and enough that no three reads of one share the window of recent
/// identical calls.
const ANCHORS: usize = 8;

/// A model that reads the same [`ANCHORS`] files in turn, again and again,
/// as a model does whose task needs more than its context window holds,
/// with `new_per_cycle` files it never read before after each pass, after
/// first reading `lead_in` files it never returns to. It answers in place
/// of its `answer_at`th read, or never; it records every request it
/// received.
fn rereading_model(
    (lead_in, new_per_cycle): (usize, usize),
    answer_at: Option<usize>,
) -> (crate::model::MockModel, Arc<Mutex<Vec<ModelRequest>>>) {
    let requests = Arc::new(Mutex::new(Vec::new()));
    let recorded = Arc::clone(&requests);
    let mut model = model();
    model.expect_complete().returning(move |request| {
        let mut requests = recorded.lock().expect("requests lock");
        let read = requests.len();
        requests.push(request);
        if Some(read) == answer_at {
            return Ok(response_without_metadata(output()));
        }
        let position = read.saturating_sub(lead_in) % (ANCHORS + new_per_cycle);
        let path = if read >= lead_in && position < ANCHORS {
            format!("anchor_{position}.txt")
        } else {
            format!("new_{read}.txt")
        };
        let call = read_of(&format!("read_{read}"), &json!({"path": path}));

        Ok(response_without_metadata(ModelResponse::ToolCall(call)))
    });

    (model, requests)
}

/// Returns a harness whose 12,000-token window holds only a few of the
/// 200-line files its `read` tool serves, recording lifecycle `events`.
fn small_window_harness(
    model: crate::model::MockModel,
    events: &Arc<Mutex<Vec<LifecycleEvent>>>,
) -> Harness {
    let recorded = Arc::clone(events);
    let content = (0..200)
        .flat_map(|line| format!("line {line} of the notes\n").into_bytes())
        .collect();
    let opened = Arc::new(AtomicUsize::new(0));

    budgeted_harness(
        model,
        12_000,
        ToolSet::empty().with_read(),
        counting_file_system(content, &opened),
    )
    .with_lifecycle_observer(move |event: LifecycleEvent| {
        recorded.lock().expect("events lock").push(event);
    })
}

#[tokio::test]
async fn a_turn_that_keeps_fetching_a_removed_result_is_corrected_once_then_stops() {
    // Arrange
    let (model, requests) = rereading_model((0, 0), None);
    let events = Arc::new(Mutex::new(Vec::new()));
    let harness = small_window_harness(model, &events);

    // Act
    let error = harness
        .run_once("review the anchors against each other", object_schema())
        .await
        .expect_err("the fifth fetch of the removed result fails the turn");

    // Assert
    assert!(matches!(
        &error,
        TurnError::RemovedResultsRefetched { fetches: 5, tool } if tool == "read"
    ));
    assert_eq!(error.kind(), crate::ErrorKind::Repetition);
    assert_eq!(error.error_type(), TurnErrorType::RemovedResultsRefetched);
    assert_eq!(error.error_type().as_str(), "removed_results_refetched");
    assert_eq!(
        error.to_string(),
        "the task does not fit the model's context window: `read` returned the same result 5 \
         times, because each earlier copy had to be removed to fit; use a model with a larger \
         context window, or raise the context window configured for the model's server"
    );
    assert_eq!(
        repetition_events(&events),
        [
            (3, false, "read".to_string()),
            (5, true, "read".to_string())
        ]
    );
    let requests = requests.lock().expect("requests lock");
    // The turn ends within eight passes over the anchors instead of
    // looping: a pass may find a file's last result still whole, which is
    // no refetch.
    assert!(requests.len() <= 8 * ANCHORS, "{} requests", requests.len());
    let corrections: HashSet<String> = requests
        .iter()
        .flat_map(harness_feedback)
        .filter(|feedback| feedback.contains("with the same arguments"))
        .collect();
    assert_eq!(corrections.len(), 1);
    assert!(corrections.iter().all(|correction| {
        correction.starts_with("[harness] You have called `read` with the same arguments 3 times")
    }));
}

#[tokio::test]
async fn a_turn_that_fetches_a_removed_result_once_more_and_answers_completes() {
    // Arrange
    let (model, requests) = rereading_model((0, 0), Some(2 * ANCHORS));
    let events = Arc::new(Mutex::new(Vec::new()));
    let harness = small_window_harness(model, &events);

    // Act
    let outcome = harness
        .run_once("review the anchors against each other", object_schema())
        .await
        .expect("turn succeeds");

    // Assert
    assert_eq!(outcome.report().repetition_nudges(), 0);
    assert_eq!(repetition_events(&events), []);
    let requests = requests.lock().expect("requests lock");
    assert!(requests.iter().all(|request| {
        harness_feedback(request)
            .iter()
            .all(|feedback| !feedback.contains("with the same arguments"))
    }));
}

#[tokio::test]
async fn a_turn_that_revisits_files_among_mostly_new_ones_is_never_stopped() {
    // Arrange
    // Ten passes return to the same files, each after three times as many
    // files the turn never read.
    let passes = 10;
    let (model, _requests) = rereading_model((0, 3 * ANCHORS), Some(passes * 4 * ANCHORS));
    let events = Arc::new(Mutex::new(Vec::new()));
    let harness = small_window_harness(model, &events);

    // Act
    let outcome = harness
        .run_once("review the anchors against the new files", object_schema())
        .await
        .expect("turn succeeds");

    // Assert
    assert_eq!(outcome.report().repetition_nudges(), 0);
    assert_eq!(repetition_events(&events), []);
    assert_eq!(outcome.report().tool_calls().len(), passes * 4 * ANCHORS);
}

#[tokio::test]
async fn a_turn_that_starts_refetching_after_long_progress_is_still_stopped_soon() {
    // Arrange
    let lead_in = 100;
    let (model, requests) = rereading_model((lead_in, 0), None);
    let events = Arc::new(Mutex::new(Vec::new()));
    let harness = small_window_harness(model, &events);

    // Act
    let error = harness
        .run_once("read every file, then review the anchors", object_schema())
        .await
        .expect_err("the loop fails the turn");

    // Assert
    assert!(matches!(
        &error,
        TurnError::RemovedResultsRefetched { tool, .. } if tool == "read"
    ));
    let stops = repetition_events(&events);
    assert_eq!(stops.len(), 2);
    assert!(!stops[0].1);
    assert!(stops[1].1);
    // The hundred new results bank no more than the credit cap: the loop
    // ends within the passes a turn that looped from its start takes, plus
    // the refetches that spend the cap.
    let requests = requests.lock().expect("requests lock");
    assert!(
        requests.len() <= lead_in + 8 * ANCHORS + REFETCH_CREDIT_CAP,
        "{} requests",
        requests.len()
    );
}

#[tokio::test]
async fn a_long_turn_reduced_many_times_without_refetching_is_never_stopped() {
    // Arrange
    let mut responses: Vec<Result<ModelResponse, ModelError>> = (0..120)
        .map(|round| {
            Ok(ModelResponse::ToolCall(read_of(
                &format!("read_{round}"),
                &json!({"path": format!("notes_{round}.txt")}),
            )))
        })
        .collect();
    responses.push(Ok(output()));
    let (model, requests) = scripted(responses);
    let events = Arc::new(Mutex::new(Vec::new()));
    let harness = small_window_harness(model, &events);

    // Act
    let outcome = harness
        .run_once("list the names every notes file defines", object_schema())
        .await
        .expect("turn succeeds");

    // Assert
    assert_eq!(requests.lock().expect("requests lock").len(), 121);
    assert_eq!(outcome.report().repetition_nudges(), 0);
    assert_eq!(repetition_events(&events), []);
    let reports = outcome.report().model_requests();
    let reductions = (1..reports.len())
        .filter(|index| reduces_further(reports[index - 1].context(), reports[*index].context()))
        .count();
    assert!(reductions >= 10, "only {reductions} reductions");
}
