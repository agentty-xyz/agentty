//! Durable session unit tests for history retention and replay, system
//! prompts, database initialization, and persistence failures.

use std::num::NonZeroUsize;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use mockall::Sequence;
use serde_json::json;
use tempfile::tempdir;

use super::support::{
    model, object_schema, read_call, read_harness, readable_file_system, response_without_metadata,
    send_with_resumed_session, turn_started_id, wait_for_stored_turn_state,
};
use crate::context::{self, HistoryProjection, HistoryTurn};
use crate::context_budget_fixture::unbounded_context_budget;
use crate::error::ErrorKind;
use crate::harness::{Harness, SessionHistory};
use crate::lifecycle::{LifecycleEventKind, TurnErrorType};
use crate::model::{ModelError, ModelErrorType, ModelMessage, ModelResponse};
use crate::session::SessionError;
use crate::sqlite_store::Database;
use crate::turn::TurnError;

#[tokio::test]
async fn session_retains_successful_conversation_history() {
    // Arrange
    let mut model = model();
    let call_count = Arc::new(AtomicUsize::new(0));
    model.expect_complete().times(2).returning(move |request| {
        let call_index = call_count.fetch_add(1, Ordering::SeqCst);
        if call_index == 0 {
            assert_eq!(
                request.messages(),
                &[ModelMessage::User("first question".to_string())]
            );

            return Ok(response_without_metadata(ModelResponse::Output(json!({
                "summary": "first answer"
            }))));
        }
        assert_eq!(
            request.messages(),
            &[
                ModelMessage::User("first question".to_string()),
                ModelMessage::Assistant(r#"{"summary":"first answer"}"#.to_string()),
                ModelMessage::User("second question".to_string()),
            ]
        );

        Ok(response_without_metadata(ModelResponse::Output(json!({
            "summary": "second answer"
        }))))
    });
    let directory = tempdir().expect("temporary directory should be created");
    let harness = Harness::new(model, unbounded_context_budget())
        .database(directory.path().join("harness.db"));
    let mut session = harness
        .session("session-a", object_schema())
        .create()
        .await
        .expect("session should be created");

    // Act
    let first = session
        .send("first question")
        .await
        .expect("first chat turn should succeed");
    let second = session
        .send("second question")
        .await
        .expect("second chat turn should succeed");

    // Assert
    assert_eq!(first.output(), &json!({"summary": "first answer"}));
    assert_eq!(second.output(), &json!({"summary": "second answer"}));
    assert_eq!(second.report().model_requests().len(), 1);
    assert!(second.report().duration() >= second.report().model_requests()[0].duration());
}

#[tokio::test]
async fn stale_session_handles_acquire_current_canonical_state() {
    // Arrange
    let mut model = model();
    let call_count = Arc::new(AtomicUsize::new(0));
    model.expect_complete().times(2).returning(move |request| {
        if call_count.fetch_add(1, Ordering::SeqCst) == 0 {
            assert_eq!(
                request.messages(),
                &[ModelMessage::User("first question".to_string())]
            );

            return Ok(response_without_metadata(ModelResponse::Output(json!({
                "summary": "first answer"
            }))));
        }
        assert_eq!(
            request.messages(),
            &[
                ModelMessage::User("first question".to_string()),
                ModelMessage::Assistant(r#"{"summary":"first answer"}"#.to_string()),
                ModelMessage::User("second question".to_string()),
            ]
        );

        Ok(response_without_metadata(ModelResponse::Output(json!({
            "summary": "second answer"
        }))))
    });
    let directory = tempdir().expect("temporary directory should be created");
    let harness = Harness::new(model, unbounded_context_budget())
        .database(directory.path().join("harness.db"));
    let mut first = harness
        .session("session-a", object_schema())
        .create()
        .await
        .expect("session should be created");
    let mut stale = harness
        .resume("session-a")
        .await
        .expect("second handle should resume before the first turn");

    // Act
    first
        .send("first question")
        .await
        .expect("first handle should complete its turn");
    let outcome = stale
        .send("second question")
        .await
        .expect("stale handle should refresh before its turn");

    // Assert
    assert_eq!(outcome.output(), &json!({ "summary": "second answer" }));
}

#[tokio::test]
async fn session_sends_the_system_prompt_on_every_turn() {
    // Arrange
    let mut model = model();
    let call_count = Arc::new(AtomicUsize::new(0));
    model.expect_complete().times(2).returning(move |request| {
        let expected = if call_count.fetch_add(1, Ordering::SeqCst) == 0 {
            vec![
                ModelMessage::System("read-only instructions".to_string()),
                ModelMessage::User("first".to_string()),
            ]
        } else {
            vec![
                ModelMessage::System("read-only instructions".to_string()),
                ModelMessage::User("first".to_string()),
                ModelMessage::Assistant(r#"{"summary":"one"}"#.to_string()),
                ModelMessage::User("second".to_string()),
            ]
        };
        assert_eq!(request.messages(), expected);

        Ok(response_without_metadata(ModelResponse::Output(json!({
            "summary": if expected.len() == 2 { "one" } else { "two" }
        }))))
    });
    let directory = tempdir().expect("temporary directory should be created");
    let harness = Harness::new(model, unbounded_context_budget())
        .database(directory.path().join("harness.db"));
    let mut session = harness
        .session("session-a", object_schema())
        .system_prompt("read-only instructions")
        .create()
        .await
        .expect("session should be created");

    // Act
    session
        .send("first")
        .await
        .expect("first chat turn should succeed");
    let second = session
        .send("second")
        .await
        .expect("second chat turn should succeed");

    // Assert
    assert_eq!(second.output(), &json!({"summary": "two"}));
}

#[test]
fn chat_history_evicts_complete_tool_turns() {
    // Arrange
    let tool_turn = vec![
        ModelMessage::User("inspect".to_string()),
        ModelMessage::AssistantToolCall(read_call("call_read")),
        ModelMessage::ToolResult {
            call_id: "call_read".to_string(),
            content: "file contents".to_string(),
            name: "read".to_string(),
        },
        ModelMessage::Assistant(r#"{"summary":"old"}"#.to_string()),
    ];
    let latest_turn = vec![
        ModelMessage::User("latest".to_string()),
        ModelMessage::Assistant(r#"{"summary":"new"}"#.to_string()),
    ];
    // The older turn does not fit beside the latest one even in brief form.
    let max_bytes = context::retained_bytes(&latest_turn);
    let mut history = SessionHistory::new(max_bytes);

    // Act
    history.replace(
        &[
            (0, HistoryTurn::from(tool_turn)),
            (1, HistoryTurn::from(latest_turn.clone())),
        ],
        HistoryProjection::default(),
    );

    // Assert
    assert_eq!(
        history.turns().to_vec(),
        vec![(1, HistoryTurn::from(latest_turn))]
    );
}

#[test]
fn history_keeps_an_oversized_turn_briefly_and_clears_when_none_fits() {
    // Arrange
    let older = vec![ModelMessage::User("older".to_string())];
    let oversized = vec![
        ModelMessage::User("work".to_string()),
        ModelMessage::AssistantToolCall(read_call("call")),
        ModelMessage::ToolResult {
            call_id: "call".to_string(),
            content: "x".repeat(400),
            name: "read".to_string(),
        },
        ModelMessage::Assistant("{}".to_string()),
    ];
    let mut history = SessionHistory::new(20);

    // Act
    history.replace(
        &[
            (0, HistoryTurn::from(older.clone())),
            (1, HistoryTurn::from(oversized.clone())),
        ],
        HistoryProjection::default(),
    );
    let reduced = history.turns().to_vec();
    history.replace(
        &[
            (0, HistoryTurn::from(older)),
            (1, HistoryTurn::from(oversized)),
            (
                2,
                HistoryTurn::from(vec![ModelMessage::User("y".repeat(21))]),
            ),
        ],
        HistoryProjection::default(),
    );

    // Assert
    // The outgrown history is re-projected to half the limit, which the
    // brief newest turn fills before the older one.
    assert_eq!(
        reduced,
        vec![(
            1,
            HistoryTurn::from(vec![
                ModelMessage::User("work".to_string()),
                ModelMessage::Assistant("{}".to_string()),
            ])
        )]
    );
    assert_eq!(history.turns(), []);
}

#[tokio::test]
async fn session_applies_the_configured_history_budget() {
    // Arrange
    let mut model = model();
    let call_count = Arc::new(AtomicUsize::new(0));
    model.expect_complete().times(3).returning(move |request| {
        match call_count.fetch_add(1, Ordering::SeqCst) {
            0 => {
                assert_eq!(
                    request.messages(),
                    &[ModelMessage::User("first".to_string())]
                );

                Ok(response_without_metadata(ModelResponse::Output(json!({
                    "summary": "xxxxxxxxxxxxxxxxxxxx"
                }))))
            }
            1 => {
                assert_eq!(request.messages().len(), 3);

                Ok(response_without_metadata(ModelResponse::Output(json!({
                    "summary": "two"
                }))))
            }
            _ => {
                assert_eq!(
                    request.messages(),
                    &[
                        ModelMessage::User("second".to_string()),
                        ModelMessage::Assistant(r#"{"summary":"two"}"#.to_string()),
                        ModelMessage::User("third".to_string()),
                    ]
                );

                Ok(response_without_metadata(ModelResponse::Output(json!({
                    "summary": "three"
                }))))
            }
        }
    });
    let directory = tempdir().expect("temporary directory should be created");
    let harness = Harness::new(model, unbounded_context_budget())
        .database(directory.path().join("harness.db"))
        .max_history_bytes(NonZeroUsize::new(50).expect("history budget should be nonzero"));
    let mut session = harness
        .session("session-a", object_schema())
        .create()
        .await
        .expect("session should be created");

    // Act
    session
        .send("first")
        .await
        .expect("first chat turn should succeed");
    session
        .send("second")
        .await
        .expect("second chat turn should succeed");
    let third = session
        .send("third")
        .await
        .expect("third chat turn should succeed");

    // Assert
    assert_eq!(third.output(), &json!({"summary": "three"}));
}

#[tokio::test]
async fn sequential_resumed_handles_reload_completed_canonical_history() {
    // Arrange
    let mut model = model();
    let call_count = Arc::new(AtomicUsize::new(0));
    model.expect_complete().times(2).returning(move |request| {
        let call_index = call_count.fetch_add(1, Ordering::SeqCst);
        let expected = if call_index == 0 {
            vec![ModelMessage::User("first".to_string())]
        } else {
            vec![
                ModelMessage::User("first".to_string()),
                ModelMessage::Assistant(r#"{"summary":"one"}"#.to_string()),
                ModelMessage::User("second".to_string()),
            ]
        };
        assert_eq!(request.messages(), expected);

        Ok(response_without_metadata(ModelResponse::Output(json!({
            "summary": if call_index == 0 { "one" } else { "two" }
        }))))
    });
    let directory = tempdir().expect("temporary directory should be created");
    let harness = Harness::new(model, unbounded_context_budget())
        .database(directory.path().join("harness.db"));
    let mut first_handle = harness
        .session("session-a", object_schema())
        .create()
        .await
        .expect("session should be created");
    let mut stale_handle = harness
        .resume("session-a")
        .await
        .expect("second handle should resume before the first turn");

    // Act
    let first = first_handle
        .send("first")
        .await
        .expect("first handle should complete its turn");
    let second = stale_handle
        .send("second")
        .await
        .expect("stale handle should reload the completed turn");

    // Assert
    assert_eq!(first.output(), &json!({"summary": "one"}));
    assert_eq!(second.output(), &json!({"summary": "two"}));
}

#[tokio::test]
async fn assistant_text_beside_tool_calls_replays_after_reopen() {
    // Arrange
    let notes = "The manifest declares a workspace; next I answer.";
    let mut model = model();
    let mut sequence = Sequence::new();
    model
        .expect_complete()
        .times(1)
        .in_sequence(&mut sequence)
        .returning(move |_| {
            let call = read_call("call_read")
                .with_assistant_text(Some(notes.to_string()))
                .expect("bounded text");

            Ok(response_without_metadata(ModelResponse::ToolCall(call)))
        });
    model
        .expect_complete()
        .times(1)
        .in_sequence(&mut sequence)
        .returning(|_| {
            Ok(response_without_metadata(ModelResponse::Output(
                json!({"summary": "workspace"}),
            )))
        });
    model
        .expect_complete()
        .times(1)
        .in_sequence(&mut sequence)
        .withf(move |request| {
            matches!(
                &request.messages()[1],
                ModelMessage::AssistantToolCall(call)
                    if call.id() == "call_read" && call.assistant_text() == Some(notes)
            )
        })
        .returning(|_| {
            Ok(response_without_metadata(ModelResponse::Output(
                json!({"summary": "recalled"}),
            )))
        });
    let directory = tempdir().expect("temporary directory should be created");
    let harness =
        read_harness(model, readable_file_system()).database(directory.path().join("harness.db"));
    let mut session = harness
        .session("session-a", object_schema())
        .create()
        .await
        .expect("session should be created");
    session
        .send("inspect the manifest")
        .await
        .expect("first turn should succeed");
    drop(session);

    // Act
    let mut resumed = harness
        .resume("session-a")
        .await
        .expect("session should reopen");
    let recalled = resumed
        .send("what did you find?")
        .await
        .expect("replayed turn should succeed");

    // Assert
    assert_eq!(recalled.output(), &json!({"summary": "recalled"}));
}

#[tokio::test]
async fn thought_signatures_of_tool_calls_replay_after_reopen() {
    // Arrange
    let signature =
        ag_router::ThoughtSignature::new("gemini", "gemini-3-flash", "0a1b2c", "sig-read");
    let mut model = model();
    let mut sequence = Sequence::new();
    let returned = signature.clone();
    model
        .expect_complete()
        .times(1)
        .in_sequence(&mut sequence)
        .returning(move |_| {
            let call = read_call("call_read")
                .with_thought_signature(Some(returned.clone()))
                .expect("bounded signature");

            Ok(response_without_metadata(ModelResponse::ToolCall(call)))
        });
    model
        .expect_complete()
        .times(1)
        .in_sequence(&mut sequence)
        .returning(|_| {
            Ok(response_without_metadata(ModelResponse::Output(
                json!({"summary": "workspace"}),
            )))
        });
    let replayed = signature.clone();
    model
        .expect_complete()
        .times(1)
        .in_sequence(&mut sequence)
        .withf(move |request| {
            matches!(
                &request.messages()[1],
                ModelMessage::AssistantToolCall(call)
                    if call.id() == "call_read" && call.thought_signature() == Some(&replayed)
            )
        })
        .returning(|_| {
            Ok(response_without_metadata(ModelResponse::Output(
                json!({"summary": "recalled"}),
            )))
        });
    let directory = tempdir().expect("temporary directory should be created");
    let harness =
        read_harness(model, readable_file_system()).database(directory.path().join("harness.db"));
    let mut session = harness
        .session("session-a", object_schema())
        .create()
        .await
        .expect("session should be created");
    session
        .send("inspect the manifest")
        .await
        .expect("first turn should succeed");
    drop(session);

    // Act
    let mut resumed = harness
        .resume("session-a")
        .await
        .expect("session should reopen");
    let recalled = resumed
        .send("what did you find?")
        .await
        .expect("replayed turn should succeed");

    // Assert
    assert_eq!(recalled.output(), &json!({"summary": "recalled"}));
}

#[tokio::test]
async fn reasoning_details_of_a_tool_step_replay_after_reopen() {
    // Arrange
    let details = ag_router::ReasoningDetails::new(
        "openrouter",
        "google/gemini-3-flash",
        "0a1b2c",
        json!([
            {"type": "reasoning.text", "text": "Read it.", "signature": null, "index": 0},
            {"type": "reasoning.encrypted", "data": "enc-read", "id": "call_read", "index": 1}
        ]),
    );
    let mut model = model();
    let mut sequence = Sequence::new();
    let returned = details.clone();
    model
        .expect_complete()
        .times(1)
        .in_sequence(&mut sequence)
        .returning(move |_| {
            let call = read_call("call_read")
                .with_reasoning_details(Some(returned.clone()))
                .expect("bounded reasoning state");

            Ok(response_without_metadata(ModelResponse::ToolCall(call)))
        });
    model
        .expect_complete()
        .times(1)
        .in_sequence(&mut sequence)
        .returning(|_| {
            Ok(response_without_metadata(ModelResponse::Output(
                json!({"summary": "workspace"}),
            )))
        });
    let replayed = details.clone();
    model
        .expect_complete()
        .times(1)
        .in_sequence(&mut sequence)
        .withf(move |request| {
            matches!(
                &request.messages()[1],
                ModelMessage::AssistantToolCall(call)
                    if call.id() == "call_read" && call.reasoning_details() == Some(&replayed)
            )
        })
        .returning(|_| {
            Ok(response_without_metadata(ModelResponse::Output(
                json!({"summary": "recalled"}),
            )))
        });
    let directory = tempdir().expect("temporary directory should be created");
    let harness =
        read_harness(model, readable_file_system()).database(directory.path().join("harness.db"));
    let mut session = harness
        .session("session-a", object_schema())
        .create()
        .await
        .expect("session should be created");
    session
        .send("inspect the manifest")
        .await
        .expect("first turn should succeed");
    drop(session);

    // Act
    let mut resumed = harness
        .resume("session-a")
        .await
        .expect("session should reopen");
    let recalled = resumed
        .send("what did you find?")
        .await
        .expect("replayed turn should succeed");

    // Assert
    assert_eq!(recalled.output(), &json!({"summary": "recalled"}));
}

#[tokio::test]
async fn session_replays_a_failed_turn_with_its_stop_note() {
    // Arrange
    let mut model = model();
    let mut sequence = Sequence::new();
    model
        .expect_complete()
        .times(1)
        .in_sequence(&mut sequence)
        .returning(|_| Err(ModelError::ResponseBodyTooLarge));
    model
        .expect_complete()
        .times(1)
        .in_sequence(&mut sequence)
        .returning(|request| {
            assert_eq!(
                request.messages(),
                &[
                    ModelMessage::User("failed question".to_string()),
                    ModelMessage::User(
                        "[harness] The turn above failed (invalid_output) before completing and \
                         shows only what it recorded."
                            .to_string()
                    ),
                    ModelMessage::User("retry".to_string()),
                ]
            );

            Ok(response_without_metadata(ModelResponse::Output(json!({
                "summary": "recovered"
            }))))
        });
    let directory = tempdir().expect("temporary directory should be created");
    let harness = Harness::new(model, unbounded_context_budget())
        .database(directory.path().join("harness.db"));
    let mut session = harness
        .session("session-a", object_schema())
        .create()
        .await
        .expect("session should be created");

    // Act
    let error = session
        .send("failed question")
        .await
        .expect_err("the first turn should fail");
    let recovered = session
        .send("retry")
        .await
        .expect("the next turn should see the failed turn");

    // Assert
    assert!(matches!(
        error,
        SessionError::Turn(TurnError::Model(ModelError::ResponseBodyTooLarge))
    ));
    assert_eq!(recovered.output(), &json!({"summary": "recovered"}));
}

#[tokio::test]
async fn session_replays_a_failed_turn_after_completed_turns() {
    // Arrange
    let mut model = model();
    let mut sequence = Sequence::new();
    model
        .expect_complete()
        .times(1)
        .in_sequence(&mut sequence)
        .returning(|_| {
            Ok(response_without_metadata(ModelResponse::Output(json!({
                "summary": "first"
            }))))
        });
    // The invalid output is re-requested twice before the turn fails, and
    // neither attempt nor feedback replays later.
    model
        .expect_complete()
        .times(3)
        .in_sequence(&mut sequence)
        .returning(|_| {
            Err(ModelError::SchemaViolation {
                path: "/summary".to_string(),
                reason: "required property is missing".to_string(),
            })
        });
    model
        .expect_complete()
        .times(1)
        .in_sequence(&mut sequence)
        .withf(|request| {
            request.messages()
                == [
                    ModelMessage::User("first".to_string()),
                    ModelMessage::Assistant(r#"{"summary":"first"}"#.to_string()),
                    ModelMessage::User("failed".to_string()),
                    ModelMessage::User(
                        "[harness] The turn above failed (invalid_output) before completing and \
                         shows only what it recorded."
                            .to_string(),
                    ),
                    ModelMessage::User("retry".to_string()),
                ]
        })
        .returning(|_| {
            Ok(response_without_metadata(ModelResponse::Output(json!({
                "summary": "recovered"
            }))))
        });
    let directory = tempdir().expect("temporary directory should be created");
    let harness = Harness::new(model, unbounded_context_budget())
        .database(directory.path().join("harness.db"));
    let mut session = harness
        .session("session-a", object_schema())
        .create()
        .await
        .expect("session should be created");
    session
        .send("first")
        .await
        .expect("first turn should succeed");

    // Act
    let error = session
        .send("failed")
        .await
        .expect_err("second turn should fail");
    drop(session);
    let mut resumed = harness
        .resume("session-a")
        .await
        .expect("session should reopen");
    let recovered = resumed
        .send("retry")
        .await
        .expect("replayed turn should succeed");

    // Assert
    assert!(matches!(
        &error,
        SessionError::Turn(TurnError::Model(ModelError::SchemaViolation { path, reason }))
            if path == "/summary" && reason == "required property is missing"
    ));
    assert_eq!(recovered.output(), &json!({"summary": "recovered"}));
}

#[tokio::test]
async fn building_handles_and_running_once_leave_storage_uninitialized() {
    // Arrange
    let mut model = model();
    model.expect_complete().times(2).returning(|_| {
        Ok(response_without_metadata(ModelResponse::Output(
            json!({"summary": "done"}),
        )))
    });
    let directory = tempdir().expect("temporary directory");
    let parent = directory.path().join("blocked");
    tokio::fs::write(&parent, "not a directory")
        .await
        .expect("blocking file");
    let harness =
        Harness::new(model, unbounded_context_budget()).database(parent.join("harness.db"));

    // Act
    let builder = harness.session("pending", object_schema());
    let once = harness
        .run_once("ephemeral", object_schema())
        .await
        .expect("one-shot turn");
    let explicit = harness
        .turn(
            "explicit ephemeral",
            harness.default_options(object_schema().into()),
        )
        .await
        .expect("explicit one-shot turn");

    // Assert
    assert_eq!(once.output(), &json!({"summary": "done"}));
    assert_eq!(explicit.output(), once.output());
    assert!(harness.inner.database.get().is_none());
    assert!(builder.harness.inner.database.get().is_none());
    assert_eq!(
        tokio::fs::read_to_string(parent)
            .await
            .expect("blocking file"),
        "not a directory"
    );
}

#[tokio::test]
async fn concurrent_session_creation_and_resume_share_one_database_pool() {
    // Arrange
    let directory = tempdir().expect("temporary directory should be created");
    let harness = Harness::new(model(), unbounded_context_budget())
        .database(directory.path().join("harness.db"));
    let first = harness.session("first", object_schema());
    let second = harness.session("second", object_schema());
    let database = Arc::clone(&harness.inner.database);
    assert!(harness.inner.database.get().is_none());

    // Act
    let (first, second) = tokio::join!(tokio::spawn(first.create()), tokio::spawn(second.create()));
    let first = first
        .expect("first task")
        .expect("first session should be created");
    let second = second
        .expect("second task")
        .expect("second session should be created");
    let resumed = harness
        .resume("first")
        .await
        .expect("session should resume");
    drop(harness);
    first
        .harness
        .inner
        .database
        .get()
        .expect("initialized pool")
        .pool()
        .close()
        .await;

    // Assert
    assert!(second.writes().await.is_err());
    assert!(resumed.writes().await.is_err());
    assert!(
        database
            .get()
            .expect("database should be initialized")
            .pool()
            .is_closed()
    );
}

#[tokio::test]
async fn database_initialization_retries_after_failure_and_resets_on_reconfiguration() {
    // Arrange
    let directory = tempdir().expect("temporary directory should be created");
    let parent = directory.path().join("blocked");
    tokio::fs::write(&parent, "not a directory")
        .await
        .expect("blocking file should exist");
    let harness =
        Harness::new(model(), unbounded_context_budget()).database(parent.join("harness.db"));
    let first = harness.session("first", object_schema());
    let retry = harness.session("first", object_schema());
    let pending = harness.session("pending", object_schema());

    // Act
    let error = tokio::spawn(first.create())
        .await
        .expect("first task")
        .err();
    assert!(harness.inner.database.get().is_none());
    tokio::fs::remove_file(&parent)
        .await
        .expect("blocking file should be removed");
    let session = tokio::spawn(retry.create())
        .await
        .expect("retry task")
        .expect("initialization should retry");
    let original = session
        .harness
        .inner
        .database
        .get()
        .expect("initialized pool")
        .clone();
    let harness = harness.database(directory.path().join("other.db"));
    let missing = harness.resume("first").await.err();
    let new_session = harness
        .session("first", object_schema())
        .create()
        .await
        .expect("new database should allow the same id");
    drop(harness);
    let pending = tokio::spawn(pending.create())
        .await
        .expect("pending task")
        .expect("old builder should retain its database");
    original.pool().close().await;

    // Assert
    assert!(matches!(error, Some(SessionError::Io(_))));
    assert!(matches!(missing, Some(SessionError::NotFound { .. })));
    assert!(session.writes().await.is_err());
    assert!(pending.writes().await.is_err());
    assert!(new_session.writes().await.is_ok());
}

#[tokio::test]
async fn completion_persistence_failure_interrupts_the_session_turn() {
    // Arrange
    let directory = tempdir().expect("temporary directory should be created");
    let database_path = directory.path().join("harness.db");
    let mut model = model();
    model.expect_complete().times(1).returning(|_| {
        Ok(response_without_metadata(ModelResponse::Output(json!({
            "summary": "done"
        }))))
    });
    let events = Arc::new(Mutex::new(Vec::new()));
    let observed_events = Arc::clone(&events);
    let harness = Arc::new(
        Harness::new(model, unbounded_context_budget())
            .database(&database_path)
            .with_lifecycle_observer(move |event| {
                observed_events
                    .lock()
                    .expect("events should lock")
                    .push(event);
            }),
    );
    let session = harness
        .session("session-a", object_schema())
        .create()
        .await
        .expect("session should be created");
    drop(session);
    let database = harness
        .inner
        .database
        .get()
        .expect("database should be initialized");
    sqlx::query(
        r"
CREATE TRIGGER reject_turn_completion
BEFORE UPDATE OF status ON session_turn
WHEN NEW.status = 'completed'
BEGIN
    SELECT RAISE(ABORT, 'injected completion persistence failure');
END
",
    )
    .execute(database.pool())
    .await
    .expect("completion failure trigger should be created");

    // Act
    let error = send_with_resumed_session(Arc::clone(&harness), "complete").await;
    let database = Database::open(&database_path)
        .await
        .expect("database should reopen");
    let expected_state = ("interrupted".to_string(), Some("interrupted".to_string()));
    let state = wait_for_stored_turn_state(&database, &expected_state).await;

    // Assert
    assert!(
        error
            .expect_err("completion persistence should fail")
            .to_string()
            .contains("injected completion persistence failure")
    );
    assert_eq!(state, expected_state);
    let events = events.lock().expect("events should lock");
    assert_eq!(events.len(), 4);
    let turn_id = turn_started_id(&events[0]).expect("turn should start");
    assert!(matches!(
        events[3].kind(),
        LifecycleEventKind::TurnFailed {
            error_type: TurnErrorType::Session,
            kind: ErrorKind::Store,
            turn_id: event_turn_id,
            ..
        } if *event_turn_id == turn_id
    ));
    assert!(
        !events
            .iter()
            .any(|event| matches!(event.kind(), LifecycleEventKind::TurnCompleted { .. }))
    );
}

#[tokio::test]
async fn session_error_preserves_model_and_failure_persistence_errors() {
    // Arrange
    let directory = tempdir().expect("temporary directory should be created");
    let database_path = directory.path().join("harness.db");
    let mut model = model();
    model
        .expect_complete()
        .times(1)
        .returning(|_| Err(ModelError::ResponseBodyTooLarge));
    let events = Arc::new(Mutex::new(Vec::new()));
    let observed_events = Arc::clone(&events);
    let harness = Harness::new(model, unbounded_context_budget())
        .database(&database_path)
        .with_lifecycle_observer(move |event| {
            observed_events
                .lock()
                .expect("events should lock")
                .push(event);
        });
    let mut session = harness
        .session("session-a", object_schema())
        .create()
        .await
        .expect("session should be created");
    sqlx::query(
        r"
CREATE TRIGGER reject_turn_failure
BEFORE UPDATE OF status ON session_turn
WHEN NEW.status = 'failed'
BEGIN
    SELECT RAISE(ABORT, 'injected persistence failure');
END
",
    )
    .execute(
        session
            .harness
            .inner
            .database
            .get()
            .expect("initialized pool")
            .pool(),
    )
    .await
    .expect("failure trigger should be created");

    // Act
    let error = session
        .send("fail twice")
        .await
        .expect_err("model and persistence failures should be returned");

    // Assert
    assert!(matches!(&error, SessionError::TurnPersistence { .. }));
    let events = events.lock().expect("events should lock");
    assert_eq!(events.len(), 4);
    assert!(matches!(
        events[3].kind(),
        LifecycleEventKind::TurnFailed {
            error_type: TurnErrorType::Model(ModelErrorType::ResponseTooLarge),
            kind: ErrorKind::Store,
            report: Some(report),
            ..
        } if report.model_requests().is_empty()
    ));
    if let SessionError::TurnPersistence { turn, persistence } = error {
        assert!(matches!(
            turn,
            TurnError::Model(ModelError::ResponseBodyTooLarge)
        ));
        assert!(
            persistence
                .to_string()
                .contains("injected persistence failure")
        );
    }
}

#[tokio::test]
async fn corrected_final_outputs_replay_without_the_rejected_attempt() {
    // Arrange
    let mut model = model();
    let call_count = Arc::new(AtomicUsize::new(0));
    model.expect_complete().times(3).returning(move |request| {
        match call_count.fetch_add(1, Ordering::SeqCst) {
            0 => Err(ModelError::InvalidJson {
                reason: "content starts with 'I'".to_string(),
            }),
            1 => {
                assert!(matches!(
                    request.messages().last(),
                    Some(ModelMessage::User(feedback)) if feedback.starts_with("[harness]")
                ));

                Ok(response_without_metadata(ModelResponse::Output(json!({
                    "summary": "first answer"
                }))))
            }
            _ => {
                assert_eq!(
                    request.messages(),
                    &[
                        ModelMessage::User("first question".to_string()),
                        ModelMessage::Assistant(r#"{"summary":"first answer"}"#.to_string()),
                        ModelMessage::User("second question".to_string()),
                    ]
                );

                Ok(response_without_metadata(ModelResponse::Output(json!({
                    "summary": "second answer"
                }))))
            }
        }
    });
    let directory = tempdir().expect("temporary directory should be created");
    let harness = Harness::new(model, unbounded_context_budget())
        .database(directory.path().join("harness.db"));
    let mut session = harness
        .session("session-a", object_schema())
        .create()
        .await
        .expect("session should be created");

    // Act
    let first = session
        .send("first question")
        .await
        .expect("the corrected turn should succeed");
    let second = session
        .send("second question")
        .await
        .expect("second chat turn should succeed");

    // Assert
    assert_eq!(first.report().output_corrections(), 1);
    assert_eq!(second.report().output_corrections(), 0);
    assert_eq!(second.output(), &json!({"summary": "second answer"}));
}
