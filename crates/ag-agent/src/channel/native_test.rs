//! Native channel unit tests for replayed-history input aging, bootstrap
//! marker encoding, and the report of a turn that returns no response.

use ag_contracts::TurnEvent;
use ag_harness::{RunOutput, TurnRecord, TurnReport};
use ag_protocol::ProtocolRequestProfile;
use serde_json::{Value, json};
use tokio::sync::mpsc;

use super::{
    BootstrapMarker, HOST_ID_MAX_BYTES, LoadedHistory, attempt_host_id, finished_response,
    input_digest,
};
use crate::agent::instruction_bootstrap_key;

#[test]
fn each_attempt_of_a_named_turn_gets_its_own_harness_host_id() {
    // Arrange
    let longest = "x".repeat(HOST_ID_MAX_BYTES);
    let too_long = "x".repeat(HOST_ID_MAX_BYTES + 1);

    // Act
    let ids = [
        attempt_host_id(Some("operation:0"), 0),
        attempt_host_id(Some("operation:0"), 1),
        attempt_host_id(Some("operation:0"), 12),
        attempt_host_id(Some(&longest), 0),
    ];
    let unnamed = [
        attempt_host_id(None, 0),
        attempt_host_id(None, 3),
        attempt_host_id(Some(" "), 0),
        attempt_host_id(Some(&too_long), 0),
        // A later attempt's number no longer fits.
        attempt_host_id(Some(&longest), 1),
    ];

    // Assert
    assert_eq!(
        ids,
        [
            Some("operation:0".to_string()),
            Some("operation:0~1".to_string()),
            Some("operation:0~12".to_string()),
            Some(longest),
        ]
    );
    assert_eq!(unnamed, [None, None, None, None, None]);
}

#[test]
fn only_a_turn_whose_output_is_no_response_sends_its_report_as_an_event() {
    // Arrange
    let report: TurnReport = serde_json::from_value(json!({
        "duration": {"secs": 0, "nanos": 0},
        "model_requests": [],
        "tool_calls": []
    }))
    .expect("turn report");
    let (answered_tx, mut answered_rx) = mpsc::unbounded_channel();
    let (unparsed_tx, mut unparsed_rx) = mpsc::unbounded_channel();

    // Act
    let answered = finished_response(
        &answered_tx,
        &report,
        Ok(RunOutput::Json(json!({"answer": "Done.", "questions": []}))),
        ProtocolRequestProfile::SessionTurn,
    );
    let unparsed = finished_response(
        &unparsed_tx,
        &report,
        Ok(RunOutput::Json(json!(["not a response"]))),
        ProtocolRequestProfile::SessionTurn,
    );

    // Assert: the completed turn's result carries its report instead.
    assert!(answered.is_ok());
    assert!(answered_rx.try_recv().is_err());
    assert!(unparsed.is_err());
    let sent = serde_json::to_string(&report).expect("report serializes");
    assert_eq!(unparsed_rx.try_recv(), Ok(TurnEvent::HarnessReport(sent)));
    assert!(unparsed_rx.try_recv().is_err());
}

/// Builds a completed transcript turn at `turn` with `input` blocks.
fn transcript_turn(turn: u64, input: &Value) -> TurnRecord {
    serde_json::from_value(json!({
        "cost": null,
        "error": null,
        "finished_at": 0,
        "input": input,
        "instructions": null,
        "items": [],
        "started_at": 0,
        "status": "completed",
        "turn": turn,
        "usage": null,
    }))
    .expect("transcript turn")
}

/// Returns one text input block of `text`.
fn text(text: &str) -> Value {
    json!([{"type": "text", "text": text}])
}

#[test]
fn loaded_history_ages_the_newest_turn_with_a_single_text_input() {
    // Arrange
    let turns = [
        transcript_turn(0, &text("bootstrap")),
        transcript_turn(1, &json!([])),
        transcript_turn(
            2,
            &json!([{"type": "text", "text": "two"}, {"type": "text", "text": "blocks"}]),
        ),
        transcript_turn(3, &text("follow-up")),
    ];

    // Act
    let history = LoadedHistory::new(true, &turns);

    // Assert
    assert!(history.has_finished_turn);
    assert_eq!(history.age_of(input_digest("bootstrap")), Some(4));
    assert_eq!(history.age_of(input_digest("follow-up")), Some(1));
    assert_eq!(history.age_of(input_digest("two")), None);
    assert_eq!(history.age_of(input_digest("")), None);
}

#[test]
fn bootstrap_marker_round_trips_and_ignores_ids_without_a_digest() {
    // Arrange
    let encoded = BootstrapMarker::encode("session-a", 0xabc).expect("encoded marker");

    // Act
    let parsed = BootstrapMarker::parse(Some(&encoded)).expect("parsed marker");

    // Assert
    assert_eq!(
        Some(parsed.key),
        instruction_bootstrap_key(Some("session-a"))
    );
    assert_eq!(parsed.input_digest, 0xabc);
    assert!(BootstrapMarker::parse(None).is_none());
    assert!(BootstrapMarker::parse(Some("session-a")).is_none());
    assert!(BootstrapMarker::parse(Some("key#not-hex")).is_none());
}
