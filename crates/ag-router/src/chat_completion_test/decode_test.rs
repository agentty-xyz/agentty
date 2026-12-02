//! Chat Completions response decoding tests.

use serde_json::json;

use crate::chat_completion::{ChatCompletionBackend, ChatCompletionUsage};
use crate::model::ModelError;
use crate::schema::RESPONSE_CONTENT_LIMIT_BYTES;

#[test]
fn oversized_content_is_reported_before_a_missing_tool_call() {
    // Arrange
    let oversized = "x".repeat(RESPONSE_CONTENT_LIMIT_BYTES + 1);

    // Act
    let oversized_error =
        ChatCompletionBackend::decode_tool_call_parts(Some(&oversized), None, vec![]);
    let missing_error = ChatCompletionBackend::decode_tool_call_parts(Some("notes"), None, vec![]);

    // Assert
    assert!(matches!(
        oversized_error,
        Err(ModelError::ResponseContentTooLarge)
    ));
    assert!(matches!(missing_error, Err(ModelError::MissingToolCall)));
}

#[test]
fn converts_a_reported_cost_into_rounded_micro_usd() {
    // Arrange
    let costs = [
        (json!(0.000_859_836), Some(860)),
        (json!(0.95), Some(950_000)),
        (json!(2), Some(2_000_000)),
        (json!(0), Some(0)),
        // Half a micro-USD rounds up, and less rounds to nothing.
        (json!(0.000_000_5), Some(1)),
        (json!(8.5e-7), Some(1)),
        (json!(0.000_000_49), Some(0)),
        (json!(1e-300), Some(0)),
        (json!(1e25), Some(u64::MAX)),
        (json!(1e300), Some(u64::MAX)),
        (json!(-0.5), None),
        (json!("0.5"), None),
        (json!(null), None),
    ];

    // Act
    let converted = costs.clone().map(|(cost, _)| {
        serde_json::from_value::<ChatCompletionUsage>(json!({"cost": cost}))
            .expect("usage should parse")
            .cost_micro_usd()
    });
    let absent = serde_json::from_value::<ChatCompletionUsage>(json!({}))
        .expect("usage should parse")
        .cost_micro_usd();

    // Assert
    assert_eq!(converted, costs.map(|(_, micro_usd)| micro_usd));
    assert_eq!(absent, None);
}
