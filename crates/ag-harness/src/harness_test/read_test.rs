//! Harness read tool unit tests for round trips, repository inspection,
//! rejections, lifecycle events, and budget-bounded read loops.

use std::io;
use std::io::Cursor;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use mockall::Sequence;
use serde_json::{Value, json};

use super::support::{
    assert_read_tool_lifecycle, inspection_call, model, object_schema, read_call,
    read_call_with_path, read_harness, readable_file_system, readable_file_system_with,
    response_with_metadata, response_without_metadata,
};
use crate::context::{ContextEstimator, HeuristicContextEstimator};
use crate::context_budget_fixture::unbounded_context_budget;
use crate::file_system::MockFileSystem;
use crate::harness::Harness;
use crate::lifecycle::{LifecycleEvent, LifecycleEventKind, ModelResponseType, ToolErrorType};
use crate::model::{ModelMessage, ModelResponse, ReasoningEffort};
use crate::model_profile::ModelProfile;
use crate::model_registry::{ModelCapabilities, ModelRegistry};
use crate::read::ReadError;
use crate::recovery::ExecutionIdentity;
use crate::repository::Repository;
use crate::schema_contract::OutputSchema;
use crate::tool::{ReadAction, ToolCall, ToolDefinition, ToolSet};
use crate::turn::{ToolActivity, TurnError};

#[tokio::test]
async fn applies_reasoning_effort_to_every_model_call() {
    // Arrange
    let mut model = model();
    model
        .expect_complete()
        .times(1)
        .withf(|request| request.model_reasoning_effort() == Some(ReasoningEffort::Low))
        .returning(|_| {
            Ok(response_without_metadata(ModelResponse::Output(json!({
                "summary": "quick"
            }))))
        });
    let harness = Harness::new(model, unbounded_context_budget())
        .model_reasoning_effort(ReasoningEffort::Low);

    // Act
    let output = harness
        .run_once("reply quickly", object_schema())
        .await
        .expect("configured reasoning request should succeed");

    // Assert
    assert_eq!(output.output(), &json!({ "summary": "quick" }));
}

#[tokio::test]
async fn completes_read_tool_round_trip() {
    // Arrange
    let mut model = model();
    let call_count = Arc::new(AtomicUsize::new(0));
    model.expect_complete().times(2).returning(move |request| {
        let call_index = call_count.fetch_add(1, Ordering::SeqCst);
        if call_index == 0 {
            assert_eq!(
                request.tools(),
                &[ToolDefinition::read_with_comparison_base(None)]
            );

            return Ok(response_without_metadata(ModelResponse::ToolCall(
                read_call("call_read"),
            )));
        }
        assert_eq!(request.messages().len(), 3);
        assert!(matches!(
            &request.messages()[0],
            ModelMessage::User(prompt) if prompt == "inspect the manifest"
        ));
        assert!(matches!(
            &request.messages()[1],
            ModelMessage::AssistantToolCall(call) if call.id() == "call_read"
        ));
        assert!(matches!(
            &request.messages()[2],
            ModelMessage::ToolResult {
                call_id,
                content,
                name,
            }
                if call_id == "call_read"
                    && name == "read"
                    && serde_json::from_str::<Value>(content)
                        .is_ok_and(|value| value["content"] == "[workspace]")
        ));

        Ok(response_without_metadata(ModelResponse::Output(
            json!({ "summary": "workspace" }),
        )))
    });
    let harness = read_harness(model, readable_file_system());

    // Act
    let output = harness
        .run_once("inspect the manifest", object_schema())
        .await
        .expect("tool round trip should succeed");

    // Assert
    assert_eq!(output.output(), &json!({ "summary": "workspace" }));
}

#[tokio::test]
async fn completes_repository_inspection_round_trip() {
    // Arrange
    let mut model = model();
    let call_count = Arc::new(AtomicUsize::new(0));
    model.expect_complete().times(2).returning(move |request| {
        if call_count.fetch_add(1, Ordering::SeqCst) == 0 {
            return Ok(response_without_metadata(ModelResponse::ToolCall(
                inspection_call(
                    "call_list",
                    json!({ "action": "list", "path": "Cargo.toml" }),
                ),
            )));
        }
        assert!(matches!(
            &request.messages()[2],
            ModelMessage::ToolResult { content, .. }
                if serde_json::from_str::<Value>(content)
                    .is_ok_and(|value| value["result"] == json!(["Cargo.toml"]))
        ));

        Ok(response_without_metadata(ModelResponse::Output(json!({
            "summary": "listed"
        }))))
    });
    let harness = Harness::new(model, unbounded_context_budget())
        .repository(Repository::fixture(env!("CARGO_MANIFEST_DIR")))
        .tools(ToolSet::empty().with_read());

    // Act
    let outcome = harness
        .run_once("list the manifest", object_schema())
        .await
        .expect("repository inspection should succeed");

    // Assert
    assert_eq!(outcome.output(), &json!({ "summary": "listed" }));
    assert!(matches!(
        &outcome.report().tool_calls()[0],
        ToolActivity::ReadInspection {
            action: ReadAction::List,
            arguments,
            summary,
            ..
        } if summary == "Cargo.toml" && arguments == r#"{"action":"list","path":"Cargo.toml"}"#
    ));
}

#[tokio::test]
async fn returns_the_first_bytes_of_a_line_too_long_to_encode_to_model() {
    // Arrange
    let mut model = model();
    let call_count = Arc::new(AtomicUsize::new(0));
    model.expect_complete().times(2).returning(move |request| {
        if call_count.fetch_add(1, Ordering::SeqCst) == 0 {
            return Ok(response_without_metadata(ModelResponse::ToolCall(
                read_call("call_read"),
            )));
        }
        assert!(request.messages().iter().any(|message| {
            matches!(
                message,
                ModelMessage::ToolResult { content, .. }
                    if serde_json::from_str::<Value>(content).is_ok_and(|value| {
                        value["line_bytes"] == 16 * 1024
                            && value["continuation"]
                                .as_str()
                                .is_some_and(|note| note.contains("of 16384 bytes of line 1"))
                    })
            )
        }));

        Ok(response_without_metadata(ModelResponse::Output(json!({
            "summary": "partial"
        }))))
    });
    let content = "\u{1}".repeat(16 * 1024).into_bytes();
    let harness = read_harness(model, readable_file_system_with(content));

    // Act
    let outcome = harness
        .run_once("read the manifest", object_schema())
        .await
        .expect("model should receive the line's first bytes");

    // Assert
    assert_eq!(outcome.output(), &json!({ "summary": "partial" }));
    assert!(matches!(
        &outcome.report().tool_calls()[0],
        ToolActivity::Read { path, end_line: Some(1), truncated: true, .. } if path == "Cargo.toml"
    ));
}

#[tokio::test]
async fn returns_schema_valid_read_argument_rejections_to_model() {
    // Arrange
    let mut model = model();
    let call_count = Arc::new(AtomicUsize::new(0));
    model
        .expect_complete()
        .times(2)
        .returning(move |request| {
            if call_count.fetch_add(1, Ordering::SeqCst) == 0 {
                return Ok(response_without_metadata(ModelResponse::ToolCalls(vec![
                    inspection_call("call_file", json!({ "limit": 120 })),
                    inspection_call("call_search", json!({ "action": "search" })),
                    inspection_call("call_show", json!({ "action": "show" })),
                    inspection_call("call_list", json!({ "action": "list", "offset": 2 })),
                ])));
            }
            let hints = request
                .messages()
                .iter()
                .filter_map(|message| match message {
                    ModelMessage::ToolResult { content, .. } => {
                        serde_json::from_str::<Value>(content).ok()
                    }
                    _ => None,
                })
                .map(|value| value["hint"].as_str().unwrap_or_default().to_string())
                .collect::<Vec<_>>();
            let correction = "This call did not run, and repeating it unchanged fails again. \
                              Send a call like `example` instead, with your own values.";
            assert_eq!(
                hints,
                [
                    format!(
                        "Missing required `path`: send it as a non-empty string; `null` counts \
                         as missing. {correction}"
                    ),
                    format!(
                        "Missing required `query`: send it as a non-empty string; `null` counts \
                         as missing. {correction}"
                    ),
                    format!(
                        "Missing required `path` and `side`: send each as a non-empty string; \
                         `null` counts as missing. {correction}"
                    ),
                    correction.to_string(),
                ]
            );
            assert!(request.messages().iter().any(|message| {
                matches!(
                    message,
                    ModelMessage::ToolResult { content, .. }
                        if serde_json::from_str::<Value>(content).is_ok_and(|value| {
                            value["status"] == "rejected"
                                && value["error"] == "file requires a path and accepts only offset and limit"
                        })
                )
            }));
            assert!(request.messages().iter().any(|message| {
                matches!(
                    message,
                    ModelMessage::ToolResult { content, .. }
                        if serde_json::from_str::<Value>(content).is_ok_and(|value| {
                            value["status"] == "rejected"
                                && value["error"] == "search requires a query and accepts only an optional path, limit, and ignore_case"
                        })
                )
            }));

            Ok(response_without_metadata(ModelResponse::Output(json!({
                "summary": "recovered"
            }))))
        });
    let harness = read_harness(model, MockFileSystem::new());

    // Act
    let outcome = harness
        .run_once("read and search the repository", object_schema())
        .await
        .expect("model should recover from schema-portable argument rejection");

    // Assert
    assert_eq!(outcome.output(), &json!({ "summary": "recovered" }));
    assert!(matches!(
        &outcome.report().tool_calls()[0],
        ToolActivity::ReadRejected { path, .. } if path == "read"
    ));
    assert!(matches!(
        &outcome.report().tool_calls()[1],
        ToolActivity::ReadInspectionRejected {
            action: ReadAction::Search,
            summary,
            ..
        } if summary == "read"
    ));
}

#[tokio::test]
async fn a_repeated_rejected_search_gets_the_same_corrected_example_again() {
    // Arrange
    let mut model = model();
    let call_count = Arc::new(AtomicUsize::new(0));
    let results = Arc::new(Mutex::new(Vec::new()));
    let seen = Arc::clone(&results);
    model.expect_complete().times(3).returning(move |request| {
        let call = call_count.fetch_add(1, Ordering::SeqCst);
        if call < 2 {
            return Ok(response_without_metadata(ModelResponse::ToolCall(
                inspection_call(
                    &format!("call_{call}"),
                    json!({ "action": "search", "limit": 40 }),
                ),
            )));
        }
        *seen.lock().expect("results lock") = request
            .messages()
            .iter()
            .filter_map(|message| match message {
                ModelMessage::ToolResult { content, .. } => {
                    Some(serde_json::from_str::<Value>(content).expect("result JSON"))
                }
                _ => None,
            })
            .collect();

        Ok(response_without_metadata(ModelResponse::Output(json!({
            "summary": "recovered"
        }))))
    });
    let harness = read_harness(model, MockFileSystem::new());

    // Act
    let outcome = harness
        .run_once("search the repository", object_schema())
        .await
        .expect("model should recover from a repeated rejection");

    // Assert
    let rejection = json!({
        "error": "search requires a query and accepts only an optional path, limit, and ignore_case",
        "example": { "action": "search", "limit": 40, "query": "text to find" },
        "hint": "Missing required `query`: send it as a non-empty string; `null` counts as \
                 missing. This call did not run, and repeating it unchanged fails again. Send a \
                 call like `example` instead, with your own values.",
        "path": "read",
        "received": { "action": "search", "limit": 40 },
        "status": "rejected",
    });
    assert_eq!(
        *results.lock().expect("results lock"),
        [rejection.clone(), rejection]
    );
    assert!(
        outcome
            .report()
            .tool_calls()
            .iter()
            .all(|activity| matches!(
                activity,
                ToolActivity::ReadInspectionRejected {
                    action: ReadAction::Search,
                    ..
                }
            ))
    );
}

#[tokio::test]
async fn returns_correctable_repository_inspection_rejection_to_model() {
    // Arrange
    let mut model = model();
    let call_count = Arc::new(AtomicUsize::new(0));
    model.expect_complete().times(2).returning(move |request| {
        if call_count.fetch_add(1, Ordering::SeqCst) == 0 {
            return Ok(response_without_metadata(ModelResponse::ToolCall(
                inspection_call(
                    "call_show",
                    json!({
                        "action": "show",
                        "path": "definitely-missing-review-file",
                        "side": "head"
                    }),
                ),
            )));
        }
        assert!(matches!(
            &request.messages()[2],
            ModelMessage::ToolResult { content, .. }
                if serde_json::from_str::<Value>(content)
                    .is_ok_and(|value| value["status"] == "rejected")
        ));

        Ok(response_without_metadata(ModelResponse::Output(json!({
            "summary": "recovered"
        }))))
    });
    let harness = Harness::new(model, unbounded_context_budget())
        .repository(Repository::fixture(env!("CARGO_MANIFEST_DIR")))
        .tools(ToolSet::empty().with_read());

    // Act
    let outcome = harness
        .run_once("show the missing file", object_schema())
        .await
        .expect("model should recover from a rejected inspection");

    // Assert
    assert_eq!(outcome.output(), &json!({ "summary": "recovered" }));
    assert!(matches!(
        &outcome.report().tool_calls()[0],
        ToolActivity::ReadInspectionRejected {
            action: ReadAction::Show,
            summary,
            ..
        } if summary == "definitely-missing-review-file"
    ));
}

#[tokio::test]
async fn returns_repository_inspection_boundary_failure() {
    // Arrange
    let mut model = model();
    model.expect_complete().times(1).returning(|_| {
        Ok(response_without_metadata(ModelResponse::ToolCall(
            inspection_call("call_list", json!({ "action": "list" })),
        )))
    });
    let mut file_system = MockFileSystem::new();
    file_system
        .expect_canonicalize()
        .times(1)
        .returning(|_| Err(io::Error::other("repository unavailable")));
    file_system.expect_open_beneath().times(0);
    let harness = read_harness(model, file_system);

    // Act
    let error = harness
        .run_once("list files", object_schema())
        .await
        .expect_err("repository boundary failure should end the turn");

    // Assert
    assert!(matches!(
        error,
        TurnError::Read(ReadError::RepositoryRoot { .. })
    ));
}

#[tokio::test]
async fn completes_multiple_read_tools_from_one_model_response() {
    // Arrange
    let mut model = model();
    let call_count = Arc::new(AtomicUsize::new(0));
    model.expect_complete().times(2).returning(move |request| {
        if call_count.fetch_add(1, Ordering::SeqCst) == 0 {
            return Ok(response_without_metadata(ModelResponse::ToolCalls(vec![
                read_call("call_one"),
                read_call("call_two"),
            ])));
        }
        assert!(matches!(
            &request.messages()[1],
            ModelMessage::AssistantToolCalls(calls)
                if calls.iter().map(ToolCall::id).collect::<Vec<_>>()
                    == ["call_one", "call_two"]
        ));
        assert!(matches!(
            &request.messages()[2],
            ModelMessage::ToolResult { call_id, .. } if call_id == "call_one"
        ));
        assert!(matches!(
            &request.messages()[3],
            ModelMessage::ToolResult { call_id, .. } if call_id == "call_two"
        ));

        Ok(response_without_metadata(ModelResponse::Output(
            json!({ "summary": "workspace" }),
        )))
    });
    let mut file_system = MockFileSystem::new();
    file_system
        .expect_canonicalize()
        .times(4)
        .returning(|path| {
            if path == std::path::Path::new("repo") {
                Ok(PathBuf::from("/repo"))
            } else {
                Ok(PathBuf::from("/repo/Cargo.toml"))
            }
        });
    file_system
        .expect_open_beneath()
        .times(2)
        .returning(|_, _| {
            Ok(Box::new(Cursor::new(
                b"[workspace]\nmember = true\n".to_vec(),
            )))
        });
    let harness = read_harness(model, file_system);

    // Act
    let outcome = harness
        .run_once("inspect two files", object_schema())
        .await
        .expect("parallel tool round trip should succeed");

    // Assert
    assert_eq!(outcome.output(), &json!({ "summary": "workspace" }));
    assert_eq!(outcome.report().tool_calls().len(), 2);
}

#[tokio::test]
async fn records_absolute_read_paths_inside_the_repository_as_relative_paths() {
    // Arrange
    let root = tempfile::tempdir().expect("temporary directory");
    std::fs::write(root.path().join("notes.txt"), "first\n").expect("file");
    let inside = root.path().join("notes.txt").display().to_string();
    let git_internal = root.path().join(".git/config").display().to_string();
    let calls = [
        ("inside", inside.as_str()),
        ("outside", "/etc/hosts"),
        ("git_internal", git_internal.as_str()),
        ("relative", "notes.txt"),
    ]
    .map(|(id, path)| {
        ToolCall::from_json(
            id.to_string(),
            "read",
            &json!({"action": "file", "path": path, "limit": 5}).to_string(),
            None,
        )
        .expect("read call")
    });
    let replayed = Arc::new(Mutex::new(Vec::new()));
    let recorded = Arc::clone(&replayed);
    let replayed_arguments = Arc::new(Mutex::new(Vec::new()));
    let recorded_arguments = Arc::clone(&replayed_arguments);
    let mut model = model();
    let mut sequence = Sequence::new();
    model
        .expect_complete()
        .times(1)
        .in_sequence(&mut sequence)
        .return_once(move |_| {
            Ok(response_without_metadata(ModelResponse::ToolCalls(
                calls.to_vec(),
            )))
        });
    model
        .expect_complete()
        .times(1)
        .in_sequence(&mut sequence)
        .returning(move |request| {
            for message in request.messages() {
                if let ModelMessage::AssistantToolCalls(calls) = message {
                    recorded.lock().expect("replayed lock").extend(
                        calls
                            .iter()
                            .filter_map(ToolCall::read_arguments)
                            .map(|arguments| arguments.path().to_string()),
                    );
                    recorded_arguments
                        .lock()
                        .expect("replayed arguments lock")
                        .extend(calls.iter().filter_map(|call| call.arguments_json().ok()));
                }
            }

            Ok(response_without_metadata(ModelResponse::Output(
                json!({ "summary": "read" }),
            )))
        });
    let harness = Harness::new(model, unbounded_context_budget())
        .repository(Repository::fixture(root.path()))
        .tools(ToolSet::empty().with_read());

    // Act
    harness
        .run_once("read the notes", object_schema())
        .await
        .expect("turn should finish");

    // Assert
    assert_eq!(
        *replayed.lock().expect("replayed lock"),
        [
            "notes.txt",
            "/etc/hosts",
            git_internal.as_str(),
            "notes.txt"
        ]
    );
    // The resolved path replaces the sent one where the model wrote it.
    assert_eq!(
        replayed_arguments
            .lock()
            .expect("replayed arguments lock")
            .first()
            .map(String::as_str),
        Some(r#"{"action":"file","path":"notes.txt","limit":5}"#)
    );
}

#[tokio::test]
async fn returns_correctable_read_rejection_to_model() {
    // Arrange
    let mut model = model();
    let call_count = Arc::new(AtomicUsize::new(0));
    model.expect_complete().times(2).returning(move |request| {
        if call_count.fetch_add(1, Ordering::SeqCst) == 0 {
            return Ok(response_without_metadata(ModelResponse::ToolCall(
                read_call("call_read"),
            )));
        }
        assert!(matches!(
            &request.messages()[2],
            ModelMessage::ToolResult { content, .. }
                if serde_json::from_str::<Value>(content).is_ok_and(|value| {
                    value["path"] == "Cargo.toml" && value["status"] == "rejected"
                })
        ));

        Ok(response_without_metadata(ModelResponse::Output(json!({
            "summary": "recovered"
        }))))
    });
    let mut file_system = MockFileSystem::new();
    let mut sequence = Sequence::new();
    file_system
        .expect_canonicalize()
        .times(1)
        .in_sequence(&mut sequence)
        .returning(|_| Ok(PathBuf::from("/repo")));
    file_system
        .expect_canonicalize()
        .times(1)
        .in_sequence(&mut sequence)
        .returning(|_| Err(io::Error::new(io::ErrorKind::NotFound, "missing")));
    file_system.expect_open_beneath().times(0);
    let events = Arc::new(Mutex::new(Vec::new()));
    let observed_events = Arc::clone(&events);
    let harness = read_harness(model, file_system).with_lifecycle_observer(move |event| {
        observed_events
            .lock()
            .expect("event recorder should not be poisoned")
            .push(event);
    });

    // Act
    let outcome = harness
        .run_once("inspect", object_schema())
        .await
        .expect("model should recover from a rejected read path");

    // Assert
    assert_eq!(outcome.output(), &json!({ "summary": "recovered" }));
    assert_eq!(outcome.report().tool_calls().len(), 1);
    let activity = &outcome.report().tool_calls()[0];
    assert_eq!(activity.name(), "read");
    assert_eq!(activity.path(), "Cargo.toml");
    let events = events
        .lock()
        .expect("event recorder should not be poisoned");
    assert!(matches!(
        events[5].kind(),
        LifecycleEventKind::ToolFailed {
            error_type: ToolErrorType::Execution,
            ..
        }
    ));
    assert!(matches!(
        events[8].kind(),
        LifecycleEventKind::TurnCompleted { .. }
    ));
}

#[tokio::test]
async fn report_describes_model_requests_and_repository_reads() {
    // Arrange
    let mut model = model();
    let call_count = Arc::new(AtomicUsize::new(0));
    model.expect_complete().times(2).returning(move |_| {
        if call_count.fetch_add(1, Ordering::SeqCst) == 0 {
            return Ok(response_without_metadata(ModelResponse::ToolCall(
                read_call_with_path("call_read", "Cargo\n.toml\u{1b}"),
            )));
        }

        Ok(response_with_metadata(ModelResponse::Output(json!({
            "summary": "workspace"
        }))))
    });
    let harness = read_harness(model, readable_file_system());

    // Act
    let outcome = harness
        .run_once("inspect", object_schema())
        .await
        .expect("reported turn should succeed");

    // Assert
    assert_eq!(outcome.output(), &json!({"summary": "workspace"}));
    assert_eq!(outcome.report().model_requests().len(), 2);
    let final_request = &outcome.report().model_requests()[1];
    assert_eq!(final_request.response_type(), ModelResponseType::Output);
    let metadata = final_request
        .completion()
        .expect("metadata should be present");
    assert_eq!(metadata.finish_reason(), "stop\u{fffd}forged");
    assert_eq!(metadata.response_id(), Some("response\u{fffd}-1"));
    assert_eq!(metadata.response_model(), Some("reported\u{fffd}model"));
    assert_eq!(metadata.system_fingerprint(), Some("finger\u{fffd}print"));
    assert_eq!(
        metadata.usage().and_then(|usage| usage.total_tokens()),
        Some(16)
    );
    assert_eq!(outcome.report().tool_calls().len(), 1);
    let activity = &outcome.report().tool_calls()[0];
    assert_eq!(activity.name(), "read");
    assert_eq!(activity.path(), "Cargo\u{fffd}.toml\u{fffd}");
    assert!(activity.duration() <= outcome.report().duration());
}

#[tokio::test]
async fn emits_correlated_lifecycle_for_read_tool_round_trip() {
    // Arrange
    let mut model = model();
    let call_count = Arc::new(AtomicUsize::new(0));
    model.expect_complete().times(2).returning(move |request| {
        assert!(request.lifecycle_observed());
        if call_count.fetch_add(1, Ordering::SeqCst) == 0 {
            return Ok(response_without_metadata(ModelResponse::ToolCall(
                read_call("provider-call-id"),
            )));
        }

        Ok(response_without_metadata(ModelResponse::Output(
            json!({ "summary": "workspace" }),
        )))
    });
    let events = Arc::new(Mutex::new(Vec::new()));
    let observed_events = Arc::clone(&events);
    let harness =
        read_harness(model, readable_file_system()).with_lifecycle_observer(move |event| {
            observed_events
                .lock()
                .expect("event recorder should not be poisoned")
                .push(event);
        });

    // Act
    let output = harness
        .run_once("sensitive prompt", object_schema())
        .await
        .expect("tool round trip should succeed");

    // Assert
    assert_eq!(output.output(), &json!({ "summary": "workspace" }));
    let events = events
        .lock()
        .expect("event recorder should not be poisoned");
    assert_eq!(events.len(), 9);
    assert_eq!(
        events
            .iter()
            .map(LifecycleEvent::sequence)
            .collect::<Vec<_>>(),
        (0..9).collect::<Vec<_>>()
    );
    assert_read_tool_lifecycle(&events);
    let event_debug = format!("{events:?}");
    assert!(!event_debug.contains("sensitive prompt"));
    assert!(!event_debug.contains("[workspace]"));
}

/// Deterministic flat weights so in-turn budget arithmetic stays readable.
struct FlatEstimator;

impl ContextEstimator for FlatEstimator {
    fn message_weight(&self, _message: &ModelMessage) -> u64 {
        7
    }

    fn tool_definition_weight(&self, _tool: &ToolDefinition) -> u64 {
        2
    }

    fn request_weight(&self, _schema: Option<&OutputSchema>) -> u64 {
        0
    }
}

#[tokio::test]
async fn tool_results_that_outgrow_the_budget_fail_typed_mid_turn() {
    // Arrange
    let mut model = model();
    model.expect_complete().times(1).returning(|_| {
        Ok(response_without_metadata(ModelResponse::ToolCall(
            read_call("call_read"),
        )))
    });
    let mut registry = ModelRegistry::new();
    registry
        .register(
            ExecutionIdentity::new("budgeted", "1").expect("identity"),
            model,
            ModelCapabilities {
                image_input: false,
                profile: ModelProfile::new(15),
                tool_calls: true,
            },
        )
        .expect("register");
    let harness = Harness::from_registry(&registry, "budgeted")
        .expect("harness")
        .repository(Repository::fixture("repo"))
        .tools(ToolSet::empty().with_read())
        .file_system(readable_file_system())
        .context_estimator(FlatEstimator);

    // Act
    let rejected = harness
        .run_once("inspect the manifest", object_schema())
        .await;

    // Assert
    // Admission passes with the 7-weight input message + tool definition 2
    // within the 13 of 15 usable before any usage calibrates the estimate,
    // but the recorded call and result grow the request to three 7-weight
    // messages plus the 2-weight definition, 23, before the second model
    // call, reported in declared units as ceil(23 * 10 / 9) = 26.
    assert!(matches!(
        rejected,
        Err(TurnError::ContextBudgetExceeded {
            budget: 15,
            required: 26,
        })
    ));
}

fn repeatable_file_system(content: Vec<u8>) -> MockFileSystem {
    let mut file_system = MockFileSystem::new();
    file_system
        .expect_canonicalize()
        .returning(|path| Ok(path.to_path_buf()));
    file_system
        .expect_open_beneath()
        .returning(move |_, _| Ok(Box::new(Cursor::new(content.clone()))));

    file_system
}

#[tokio::test]
async fn long_read_loops_send_reduced_copies_within_the_budget() {
    // Arrange
    let content = format!("{}\n", "x".repeat(79)).repeat(100).into_bytes();
    let requests = Arc::new(Mutex::new(Vec::new()));
    let recorded = Arc::clone(&requests);
    let calls = AtomicUsize::new(0);
    let mut model = model();
    model.expect_complete().returning(move |request| {
        recorded.lock().expect("requests lock").push(request);
        let call = calls.fetch_add(1, Ordering::SeqCst);
        let response = if call < 6 {
            let arguments = serde_json::from_value(json!({"path": format!("notes_{call}.txt")}))
                .expect("read arguments should be valid");
            ModelResponse::ToolCall(ToolCall::read(format!("read_{call}"), arguments, None))
        } else {
            ModelResponse::Output(json!({"summary": "read everything"}))
        };

        Ok(response_without_metadata(response))
    });
    let budget = 6_000;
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
    let harness = Harness::from_registry(&registry, "budgeted")
        .expect("harness")
        .repository(Repository::fixture("repo"))
        .tools(ToolSet::empty().with_read())
        .file_system(repeatable_file_system(content));

    // Act
    let outcome = harness
        .run_once("read the notes repeatedly", object_schema())
        .await
        .expect("the loop should fit by eliding older results");

    // Assert
    let requests = requests.lock().expect("requests lock");
    let estimator = HeuristicContextEstimator::DEFAULT;
    let tool_weight: u64 = requests[0]
        .tools()
        .iter()
        .map(|tool| estimator.tool_definition_weight(tool))
        .sum();
    for request in requests.iter() {
        let weight: u64 = request
            .messages()
            .iter()
            .map(|message| estimator.message_weight(message))
            .sum();
        assert!(weight + tool_weight <= budget);
        let latest = request.messages().last().expect("message");
        if let ModelMessage::ToolResult { content, .. } = latest {
            assert!(!content.contains("context_cleared"));
        }
    }
    let elided: Vec<usize> = outcome
        .report()
        .model_requests()
        .iter()
        .map(|request| request.context().elided_results())
        .collect();
    assert_eq!(elided[0], 0);
    assert!(elided.windows(2).all(|pair| pair[0] <= pair[1]));
    assert!(elided[6] > 0);
}

#[tokio::test]
async fn very_long_read_loops_drop_their_oldest_rounds_to_stay_within_the_budget() {
    // Arrange
    let rounds = 200;
    let requests = Arc::new(Mutex::new(Vec::new()));
    let recorded = Arc::clone(&requests);
    let calls = AtomicUsize::new(0);
    let mut model = model();
    model.expect_complete().returning(move |request| {
        recorded.lock().expect("requests lock").push(request);
        let call = calls.fetch_add(1, Ordering::SeqCst);
        let response = if call < rounds {
            let arguments = serde_json::from_value(json!({"path": format!("notes_{call}.txt")}))
                .expect("read arguments should be valid");
            ModelResponse::ToolCall(ToolCall::read(format!("read_{call}"), arguments, None))
        } else {
            ModelResponse::Output(json!({"summary": "read everything"}))
        };

        Ok(response_without_metadata(response))
    });
    let budget = 4_000;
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
    let harness = Harness::from_registry(&registry, "budgeted")
        .expect("harness")
        .repository(Repository::fixture("repo"))
        .tools(ToolSet::empty().with_read())
        .file_system(repeatable_file_system(b"ok\n".to_vec()));

    // Act
    let outcome = harness
        .run_once("read the notes many times", object_schema())
        .await
        .expect("the loop should fit by dropping its oldest rounds");

    // Assert
    let requests = requests.lock().expect("requests lock");
    let estimator = HeuristicContextEstimator::DEFAULT;
    let tool_weight: u64 = requests[0]
        .tools()
        .iter()
        .map(|tool| estimator.tool_definition_weight(tool))
        .sum();
    for request in requests.iter() {
        let weight: u64 = request
            .messages()
            .iter()
            .map(|message| estimator.message_weight(message))
            .sum();
        assert!(weight + tool_weight <= budget);
    }
    let last = requests.last().expect("final request");
    assert!(matches!(
        &last.messages()[1],
        ModelMessage::User(note) if note.contains("earlier tool call(s) of this turn")
    ));
    let dropped = outcome
        .report()
        .model_requests()
        .last()
        .expect("final request activity")
        .context()
        .dropped_tool_calls();
    assert!(dropped > 0);
    assert!(dropped < rounds);
}
