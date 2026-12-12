use std::time::{Duration, UNIX_EPOCH};

use ag_contracts::{
    TranscriptItem, TranscriptToolCall, TranscriptTurn, TranscriptTurnStatus, TranscriptUsage,
};
use ag_harness::TurnRecord;
use serde_json::{Value, json};

use super::turn;

/// Builds a harness turn record from its wire form, since the record
/// cannot be constructed outside the harness.
fn record(fields: &Value) -> TurnRecord {
    serde_json::from_value(fields.clone()).expect("turn record wire form")
}

#[test]
fn completed_turn_keeps_its_input_items_and_usage() {
    // Arrange
    let record = record(&json!({
        "cost": null,
        "error": null,
        "finished_at": 5_000,
        "input": [
            {"type": "text", "text": "Create notes"},
            {"type": "image", "data": "aGk=", "media_type": "image/png"}
        ],
        "instructions": "Work in the repository.",
        "items": [
            {"type": "reasoning", "text": "Plan the write."},
            {"type": "message", "text": "Writing notes."},
            {
                "type": "tool_call",
                "arguments": "{\"path\":\"notes.txt\"}",
                "call_id": "call-1",
                "name": "write",
                "output": "Wrote notes.txt",
                "status": "answered",
                "summary": ""
            },
            {"type": "output", "output": {"type": "json", "value": {"answer": "Done"}}}
        ],
        "started_at": 2_000,
        "status": "completed",
        "turn": 3,
        "usage": {
            "input": 30,
            "output": 7,
            "cache_read": 20,
            "cache_write": null,
            "reasoning": 2,
            "unreported_requests": 0
        }
    }));

    // Act
    let turn = turn(record);

    // Assert
    let mut expected = TranscriptTurn::new(
        3,
        TranscriptTurnStatus::Completed,
        UNIX_EPOCH + Duration::from_secs(2),
        UNIX_EPOCH + Duration::from_secs(5),
    );
    expected.input = vec!["Create notes".to_string(), "[image input]".to_string()];
    expected.instructions = Some("Work in the repository.".to_string());
    expected.items = vec![
        TranscriptItem::Reasoning("Plan the write.".to_string()),
        TranscriptItem::Message("Writing notes.".to_string()),
        TranscriptItem::ToolCall(TranscriptToolCall {
            answered: true,
            arguments: "{\"path\":\"notes.txt\"}".to_string(),
            name: "write".to_string(),
            output: "Wrote notes.txt".to_string(),
        }),
        TranscriptItem::Output("{\n  \"answer\": \"Done\"\n}".to_string()),
    ];
    let mut usage = TranscriptUsage::new(30, 7);
    usage.cache_read = 20;
    usage.reasoning = Some(2);
    expected.usage = Some(usage);
    assert_eq!(turn, expected);
}

#[test]
fn reasoning_count_is_unknown_only_when_a_request_did_not_report_it() {
    // Arrange
    let reasoned = |reasoning: u64, reasoning_unreported_requests: u32| {
        record(&json!({
            "cost": null,
            "error": null,
            "finished_at": 0,
            "input": [],
            "instructions": null,
            "items": [],
            "started_at": 0,
            "status": "completed",
            "turn": 0,
            "usage": {
                "input": 30,
                "output": 7,
                "cache_read": 0,
                "cache_write": null,
                "reasoning": reasoning,
                "unreported_requests": 0,
                "reasoning_unreported_requests": reasoning_unreported_requests
            }
        }))
    };
    let cases = [
        ("reported count", reasoned(4, 0), Some(4)),
        ("reported zero", reasoned(0, 0), Some(0)),
        ("unreported", reasoned(0, 1), None),
        ("partly reported", reasoned(4, 1), None),
    ];

    for (name, record, expected) in cases {
        // Act
        let usage = turn(record).usage.expect("turn usage");

        // Assert
        assert_eq!(usage.reasoning, expected, "{name}");
    }
}

#[test]
fn turn_usage_keeps_its_requests_without_token_counts() {
    // Arrange
    let record = record(&json!({
        "cost": null,
        "error": null,
        "finished_at": 0,
        "input": [],
        "instructions": null,
        "items": [],
        "started_at": 0,
        "status": "completed",
        "turn": 0,
        "usage": {
            "input": 30,
            "output": 0,
            "cache_read": 0,
            "cache_write": null,
            "reasoning": 0,
            "unreported_requests": 2,
            "reasoning_unreported_requests": 2
        }
    }));

    // Act
    let usage = turn(record).usage.expect("turn usage");

    // Assert
    assert_eq!((usage.input, usage.unreported_requests), (30, 2));
}

#[test]
fn stopped_turns_keep_their_status_failure_with_its_limit_and_unanswered_calls() {
    // Arrange
    let stopped = |status: &str, error: Value| {
        record(&json!({
            "cost": null,
            "error": error,
            "finished_at": 0,
            "input": [],
            "instructions": null,
            "items": [
                {
                    "type": "tool_call",
                    "arguments": "{}",
                    "call_id": "call-1",
                    "name": "bash",
                    "output": "",
                    "status": "unanswered",
                    "summary": ""
                },
                {"type": "output", "output": {"type": "text", "value": "Partial"}}
            ],
            "started_at": 0,
            "status": status,
            "turn": 0,
            "usage": null
        }))
    };

    // Act
    let failed = turn(stopped(
        "failed",
        json!({"kind": "transport", "attempts": 3, "retry_wait_ms": 1_500}),
    ));
    let interrupted = turn(stopped("interrupted", Value::Null));
    let exhausted = turn(stopped(
        "failed",
        json!({"kind": "budget_exhausted", "limit": "cost"}),
    ));

    // Assert
    assert_eq!(failed.status, TranscriptTurnStatus::Failed);
    assert_eq!(failed.failure.as_deref(), Some("transport"));
    assert_eq!(failed.attempts, Some(3));
    assert_eq!(failed.retry_wait, Some(Duration::from_millis(1_500)));
    assert_eq!(exhausted.failure.as_deref(), Some("budget_exhausted:cost"));
    assert_eq!(failed.usage, None);
    assert_eq!(
        failed.items,
        vec![
            TranscriptItem::ToolCall(TranscriptToolCall {
                answered: false,
                arguments: "{}".to_string(),
                name: "bash".to_string(),
                output: String::new(),
            }),
            TranscriptItem::Output("Partial".to_string()),
        ]
    );
    assert_eq!(interrupted.status, TranscriptTurnStatus::Interrupted);
    assert_eq!(interrupted.failure, None);
    assert_eq!(interrupted.attempts, None);
    assert_eq!(interrupted.retry_wait, None);
}
