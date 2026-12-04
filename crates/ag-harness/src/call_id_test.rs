//! Unit tests for the identifiers given to tool calls whose provider reuses
//! one.

use std::collections::HashSet;

use serde_json::json;

use crate::call_id::CallIds;
use crate::model::ModelMessage;
use crate::tool::{MAX_TOOL_CALL_ID_BYTES, ToolCall};

fn call(id: &str) -> ToolCall {
    ToolCall::from_json(
        id.to_string(),
        "read",
        &json!({"path": "notes.txt"}).to_string(),
        None,
    )
    .expect("read call")
}

/// Returns `CallIds` for a session whose store holds `stored`.
fn holding(stored: &[&str]) -> CallIds {
    CallIds::new(stored.iter().map(ToString::to_string).collect(), &[])
}

/// Issues one response's calls under `ids` and returns their identifiers.
fn issue(call_ids: &mut CallIds, ids: &[&str]) -> Vec<String> {
    call_ids
        .issue(ids.iter().map(|id| call(id)).collect())
        .iter()
        .map(|call| call.id().to_string())
        .collect()
}

#[test]
fn calls_with_free_identifiers_are_returned_unchanged() {
    // Arrange
    let mut call_ids = holding(&["toolu_01"]);
    let calls = vec![call("toolu_02"), call("call:with spaces/é")];

    // Act
    let issued = call_ids.issue(calls.clone());

    // Assert
    assert_eq!(issued, calls);
}

#[test]
fn a_reused_identifier_gets_the_next_free_number_and_keeps_its_call() {
    // Arrange
    let mut call_ids = holding(&[]);

    // Act
    let first = issue(&mut call_ids, &["read:0"]);
    let second = call_ids.issue(vec![call("read:0")]);
    let third = issue(&mut call_ids, &["read:0", "read:1"]);

    // Assert
    assert_eq!(first, ["read:0"]);
    assert_eq!(second, [call("read:0").with_id("read:0-2".to_string())]);
    assert_eq!(second[0].name(), "read");
    assert_eq!(
        second[0].arguments_json().expect("arguments"),
        call("read:0").arguments_json().expect("arguments")
    );
    assert_eq!(third, ["read:0-3", "read:1"]);
}

#[test]
fn identifiers_of_the_store_and_of_the_request_are_both_held() {
    // Arrange
    let messages = [
        ModelMessage::User("read the notes".to_string()),
        ModelMessage::AssistantToolCall(call("single")),
        ModelMessage::ToolResult {
            call_id: "result-only".to_string(),
            content: "{}".to_string(),
            name: "read".to_string(),
        },
        ModelMessage::AssistantToolCalls(vec![call("batch:0"), call("batch:1")]),
    ];
    let stored = HashSet::from(["stored".to_string()]);

    // Act
    let held: Vec<&str> = CallIds::of(&messages).collect();
    let mut call_ids = CallIds::new(stored, &messages);
    let issued = issue(
        &mut call_ids,
        &["stored", "single", "batch:1", "result-only"],
    );

    // Assert
    assert_eq!(held, ["single", "batch:0", "batch:1"]);
    assert_eq!(issued, ["stored-2", "single-2", "batch:1-2", "result-only"]);
}

#[test]
fn a_numbered_identifier_that_is_held_is_skipped() {
    // Arrange
    let mut call_ids = holding(&["read:0", "read:0-2", "read:0-3"]);

    // Act
    let issued = issue(&mut call_ids, &["read:0"]);

    // Assert
    assert_eq!(issued, ["read:0-4"]);
}

#[test]
fn a_numbered_identifier_another_call_of_the_response_uses_is_skipped() {
    // Arrange
    let mut before = holding(&["read:0"]);
    let mut after = holding(&["read:0"]);

    // Act
    let named_before = issue(&mut before, &["read:0-2", "read:0"]);
    let named_after = issue(&mut after, &["read:0", "read:0-2"]);

    // Assert
    assert_eq!(named_before, ["read:0-2", "read:0-3"]);
    assert_eq!(named_after, ["read:0-3", "read:0-2"]);
}

#[test]
fn calls_of_one_response_that_share_an_identifier_are_told_apart() {
    // Arrange
    let mut call_ids = holding(&[]);

    // Act
    let issued = issue(&mut call_ids, &["read:0", "read:0", "read:0"]);

    // Assert
    assert_eq!(issued, ["read:0", "read:0-2", "read:0-3"]);
}

#[test]
fn a_numbered_identifier_stays_within_the_identifier_limit() {
    // Arrange
    // The cut falls inside a two-byte character, which is dropped whole.
    let longest = format!("a{}b", "é".repeat(511));
    let mut call_ids = holding(&[&longest]);

    // Act
    let issued = issue(&mut call_ids, &[&longest, &longest]);

    // Assert
    assert_eq!(longest.len(), MAX_TOOL_CALL_ID_BYTES);
    assert_eq!(issued[0], format!("a{}-2", "é".repeat(510)));
    assert_eq!(issued[1], format!("a{}-3", "é".repeat(510)));
    assert!(issued[0].len() <= MAX_TOOL_CALL_ID_BYTES);
}
