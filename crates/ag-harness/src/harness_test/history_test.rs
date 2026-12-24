//! Cross-turn history projection: each turn's first request continues the
//! history the previous turn last sent, and older turns are re-projected
//! only once that history outgrows its limit.

use std::collections::HashMap;
use std::io::Cursor;
use std::num::NonZeroU64;
#[cfg(feature = "sqlite")]
use std::num::NonZeroUsize;
use std::sync::{Arc, Mutex};

use serde_json::json;

use super::support::{model, object_schema, response_without_metadata};
use crate::context::ContextBudget;
#[cfg(feature = "sqlite")]
use crate::context_budget_fixture::unbounded_context_budget;
use crate::file_system::MockFileSystem;
use crate::harness::Harness;
use crate::model::{MockModel, ModelMessage, ModelRequest, ModelResponse};
use crate::repository::Repository;
#[cfg(feature = "sqlite")]
use crate::sqlite_store::Database;
use crate::store::MemoryStore;
use crate::tool::{ToolCall, ToolSet};

/// Scripts `turns` turns that each read one of `files` files in turn and
/// then answer, and records every request.
fn scripted_turns(turns: usize, files: usize) -> (MockModel, Arc<Mutex<Vec<ModelRequest>>>) {
    let requests = Arc::new(Mutex::new(Vec::new()));
    let recorded = Arc::clone(&requests);
    let responses = Mutex::new((0..turns).flat_map(move |turn| {
        let read = ToolCall::from_json(
            format!("read_{turn}"),
            "read",
            &json!({ "path": format!("notes_{}.txt", turn % files) }).to_string(),
            Some(format!("Turn {turn} needs the notes; I read them next.")),
        )
        .expect("read call");

        [
            ModelResponse::ToolCall(read),
            ModelResponse::Output(json!({ "summary": format!("notes {turn} read") })),
        ]
    }));
    let mut model = model();
    model.expect_complete().returning(move |request| {
        recorded.lock().expect("requests lock").push(request);
        let response = responses
            .lock()
            .expect("responses lock")
            .next()
            .expect("scripted response");

        Ok(response_without_metadata(response))
    });

    (model, requests)
}

/// Serves about one kilobyte of notes for every file.
fn notes_file_system() -> MockFileSystem {
    let content: Vec<u8> = (0..40)
        .flat_map(|line| format!("line {line} of these notes\n").into_bytes())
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

/// Runs `turns` scripted turns in one session, resuming it before every turn
/// as a host process would.
async fn run_turns(harness: Harness, turns: usize) {
    harness
        .session("session-a", object_schema())
        .create()
        .await
        .expect("session is created");
    for turn in 0..turns {
        let mut session = harness.resume("session-a").await.expect("session resumes");
        session
            .send(format!("read notes_{turn}.txt"))
            .await
            .expect("turn succeeds");
    }
}

/// Returns the indexes of the requests that did not keep every message the
/// request before them sent.
fn rewriting_requests(requests: &[ModelRequest]) -> Vec<usize> {
    (1..requests.len())
        .filter(|&index| {
            let previous = requests[index - 1].messages();

            requests[index].messages().get(..previous.len()) != Some(previous)
        })
        .collect()
}

/// Asserts that every tool result was sent whole and then in at most one
/// other form, so no message was rewritten twice.
fn assert_results_rewritten_at_most_once(requests: &[ModelRequest]) {
    let mut forms: HashMap<&str, Vec<&str>> = HashMap::new();
    for message in requests.iter().flat_map(ModelRequest::messages) {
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
    // Every turn sends two requests and reads once.
    assert_eq!(forms.len(), requests.len() / 2);
    assert!(forms.values().all(|seen| seen.len() <= 2), "{forms:?}");
}

/// Asserts that each turn's first request replays the previous turn's
/// result whole.
fn assert_previous_turn_replayed_whole(requests: &[ModelRequest]) {
    for turn in 1..requests.len() / 2 {
        let previous_result = requests[2 * turn - 1]
            .messages()
            .last()
            .expect("previous result");
        assert!(
            requests[2 * turn].messages().contains(previous_result),
            "turn {turn} shortened the previous turn"
        );
    }
}

#[cfg(feature = "sqlite")]
#[tokio::test]
async fn turns_append_to_the_history_earlier_turns_sent_within_the_byte_budget() {
    // Arrange
    // Enough turns for history to outgrow its limit twice.
    const TURNS: usize = 24;
    let (model, requests) = scripted_turns(TURNS, TURNS);
    // What the store replays does not depend on a file, and a file's synced
    // commits stall for seconds on a busy disk.
    let database = Database::open_in_memory().await.expect("database");
    let harness = Harness::new(model, unbounded_context_budget())
        .repository(Repository::fixture("repo"))
        .tools(ToolSet::empty().with_read())
        .file_system(notes_file_system())
        .store(Arc::new(database))
        .max_history_bytes(NonZeroUsize::new(16 * 1024).expect("nonzero"));

    // Act
    run_turns(harness, TURNS).await;

    // Assert
    let requests = requests.lock().expect("requests lock");
    assert_eq!(requests.len(), 2 * TURNS);
    let rewriting = rewriting_requests(&requests);
    // Only a turn's first request re-projects history, and only rarely.
    assert!(
        rewriting.iter().all(|index| index % 2 == 0),
        "{rewriting:?}"
    );
    assert!(rewriting.len() >= 2, "history never outgrew its budget");
    assert!(rewriting.len() * 6 <= TURNS, "{rewriting:?}");
    assert_results_rewritten_at_most_once(&requests);
    assert_previous_turn_replayed_whole(&requests);
}

#[tokio::test]
async fn turns_append_to_the_history_earlier_turns_sent_within_the_context_budget() {
    // Arrange
    // Enough turns for history to outgrow its limit several times.
    const TURNS: usize = 30;
    // Later turns read the same three files again, so the current turn's
    // read supersedes a result in replayed history.
    let (model, requests) = scripted_turns(TURNS, 3);
    let harness = Harness::new(
        model,
        ContextBudget::new(NonZeroU64::new(6_000).expect("nonzero")),
    )
    .repository(Repository::fixture("repo"))
    .tools(ToolSet::empty().with_read())
    .file_system(notes_file_system())
    .store(Arc::new(MemoryStore::new()));

    // Act
    run_turns(harness, TURNS).await;

    // Assert
    let requests = requests.lock().expect("requests lock");
    assert_eq!(requests.len(), 2 * TURNS);
    let rewriting = rewriting_requests(&requests);
    assert!(rewriting.len() >= 2, "history never outgrew its budget");
    assert!(rewriting.len() * 6 <= 2 * TURNS, "{rewriting:?}");
    // A turn's own reduction clears replayed history, and the next turn
    // starts from exactly what that reduction last sent.
    let in_turn = rewriting
        .iter()
        .filter(|index| *index % 2 == 1)
        .collect::<Vec<_>>();
    assert!(!in_turn.is_empty(), "{rewriting:?}");
    assert!(
        in_turn
            .iter()
            .all(|index| !rewriting.contains(&(*index + 1))),
        "{rewriting:?}"
    );
    assert_results_rewritten_at_most_once(&requests);
    assert_previous_turn_replayed_whole(&requests);
}
