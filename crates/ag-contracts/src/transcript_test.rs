//! Unit tests for [`crate::transcript`].

use std::time::{Duration, UNIX_EPOCH};

use super::{TranscriptTurn, TranscriptTurnStatus, TranscriptUsage};

#[test]
fn new_usage_holds_its_input_and_output_with_an_unknown_reasoning_count() {
    // Arrange, Act
    let usage = TranscriptUsage::new(30, 7);

    // Assert
    assert_eq!(usage.input, 30);
    assert_eq!(usage.output, 7);
    assert_eq!(usage.cache_read, 0);
    assert_eq!(usage.reasoning, None);
    assert_eq!(usage.unreported_requests, 0);
}

#[test]
fn usage_is_unreported_only_when_no_request_reported_tokens() {
    // Arrange
    let usage = |input: u64, output: u64, unreported_requests: u32| {
        let mut usage = TranscriptUsage::new(input, output);
        usage.unreported_requests = unreported_requests;

        usage
    };
    let cases = [
        ("every request reported", usage(30, 7, 0), false),
        ("reported zero tokens", usage(0, 0, 0), false),
        ("partly reported", usage(30, 0, 1), false),
        ("nothing reported", usage(0, 0, 2), true),
    ];

    for (name, usage, expected) in cases {
        // Act
        let is_unreported = usage.is_unreported();

        // Assert
        assert_eq!(is_unreported, expected, "{name}");
    }
}

#[test]
fn new_turn_holds_its_position_status_and_times_and_nothing_else() {
    // Arrange
    let started_at = UNIX_EPOCH + Duration::from_secs(10);
    let finished_at = UNIX_EPOCH + Duration::from_secs(20);

    // Act
    let turn = TranscriptTurn::new(3, TranscriptTurnStatus::Failed, started_at, finished_at);

    // Assert
    assert_eq!(turn.index, 3);
    assert_eq!(turn.status, TranscriptTurnStatus::Failed);
    assert_eq!(turn.started_at, started_at);
    assert_eq!(turn.finished_at, finished_at);
    assert_eq!(turn.attempts, None);
    assert_eq!(turn.failure, None);
    assert_eq!(turn.input, Vec::<String>::new());
    assert_eq!(turn.instructions, None);
    assert_eq!(turn.items, Vec::new());
    assert_eq!(turn.retry_wait, None);
    assert_eq!(turn.usage, None);
}
