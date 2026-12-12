//! Chat Completions response decoding tests.

use std::sync::Arc;
use std::time::Duration;

use reqwest::header::HeaderMap;
use serde_json::json;

use crate::chat_completion::{ChatCompletionBackend, ChatCompletionResponse, ChatCompletionUsage};
use crate::http::HttpTransport;
use crate::model::ModelError;
use crate::provider_spec::{ProviderSpec, WireProtocol};
use crate::schema::RESPONSE_CONTENT_LIMIT_BYTES;

#[test]
fn oversized_content_is_reported_before_a_missing_tool_call() {
    // Arrange
    let oversized = "x".repeat(RESPONSE_CONTENT_LIMIT_BYTES + 1);
    let spec = ProviderSpec::new("custom", WireProtocol::ChatCompletions, "http://unused/v1");
    let transport = HttpTransport::with_builder(reqwest::Client::builder(), Duration::from_secs(1))
        .expect("client builds");
    let backend = ChatCompletionBackend::new(
        &spec,
        "model".to_string(),
        HeaderMap::new(),
        Arc::new(transport),
        None,
        None,
    );

    // Act
    let oversized_error = backend.decode_tool_call_parts(Some(&oversized), None, None, vec![]);
    let missing_error = backend.decode_tool_call_parts(Some("notes"), None, None, vec![]);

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

#[test]
fn reports_no_cost_for_a_request_billed_to_the_users_own_key() {
    // Arrange
    // The gateway's `cost` leaves out what the provider bills directly.
    let usages = [
        (json!({"cost": 0.000_043, "is_byok": true}), None),
        (json!({"cost": 0.000_860, "is_byok": false}), Some(860)),
        (json!({"cost": 0.000_860}), Some(860)),
        (json!({"cost": 0.000_860, "is_byok": null}), Some(860)),
        (json!({"cost": 0.000_860, "is_byok": "true"}), Some(860)),
    ];

    // Act
    let costs = usages.clone().map(|(usage, _)| {
        serde_json::from_value::<ChatCompletionUsage>(usage)
            .expect("usage should parse")
            .into_usage(true)
            .cost_micro_usd()
    });

    // Assert
    assert_eq!(costs, usages.map(|(_, micro_usd)| micro_usd));
}

#[test]
fn converts_the_raw_text_of_a_cost_however_long_it_is() {
    // Arrange
    // Texts as a server may write them, which no `f64` literal keeps.
    let below_half = format!("0.0000004{}", "9".repeat(35));
    let half = format!("0.0000005{}", "0".repeat(35));
    let forty_digits = format!("1{}", "0".repeat(39));
    let costs = [
        ("1E+2", Some(100_000_000)),
        ("0.50", Some(500_000)),
        ("0.0000004", Some(0)),
        ("0.00000009", Some(0)),
        (below_half.as_str(), Some(0)),
        (half.as_str(), Some(1)),
        ("18446744073709.551615", Some(u64::MAX)),
        ("18446744073709.5516144", Some(u64::MAX - 1)),
        ("18446744073709.5516145", Some(u64::MAX)),
        ("99999999999999.999999", Some(u64::MAX)),
        (forty_digits.as_str(), Some(u64::MAX)),
        ("1e99999999999999999999", Some(u64::MAX)),
        ("1e-99999999999999999999", Some(0)),
        ("0e99999999999999999999", Some(0)),
        ("-1", None),
    ];

    // Act
    let converted = costs.map(|(text, _)| ChatCompletionUsage::micro_usd(text));

    // Assert
    assert_eq!(converted, costs.map(|(_, micro_usd)| micro_usd));
}

/// Returns the reasoning an unstreamed response decodes to when its message
/// carries `fields` beside its content.
fn unstreamed_reasoning(fields: &serde_json::Value) -> Option<String> {
    let mut message = json!({"role": "assistant", "content": "Done."});
    for (name, value) in fields.as_object().into_iter().flatten() {
        message[name] = value.clone();
    }
    let body = json!({"choices": [{"index": 0, "finish_reason": "stop", "message": message}]});
    let response: ChatCompletionResponse =
        serde_json::from_value(body).expect("the response should decode");

    response
        .into_completion(false, &[])
        .expect("a response that reports no error should not fail")
        .ok()
        .and_then(|completion| completion.reasoning_content)
}

#[test]
fn reads_unstreamed_reasoning_from_either_field_once() {
    // Arrange
    let cases = [
        (json!({"reasoning_content": "plan"}), Some("plan")),
        (json!({"reasoning": "plan"}), Some("plan")),
        (
            json!({"reasoning": "plan", "reasoning_content": "plan"}),
            Some("plan"),
        ),
        (
            json!({"reasoning": "gateway", "reasoning_content": "provider"}),
            Some("provider"),
        ),
        (
            json!({"reasoning": "plan", "reasoning_content": ""}),
            Some("plan"),
        ),
        (
            json!({"reasoning": "plan", "reasoning_content": null}),
            Some("plan"),
        ),
        (json!({"reasoning": "", "reasoning_content": ""}), Some("")),
        (json!({}), None),
    ];

    // Act
    let reasoning = cases
        .each_ref()
        .map(|(fields, _)| unstreamed_reasoning(fields));

    // Assert
    assert_eq!(
        reasoning,
        cases.map(|(_, expected)| expected.map(str::to_string))
    );
}

#[test]
fn reads_an_unstreamed_response_whose_reasoning_is_not_text() {
    // Arrange
    let cases = [
        (json!({"reasoning": {"text": "plan"}}), None),
        (json!({"reasoning": null}), None),
        (json!({"reasoning": ["plan"]}), None),
        (
            json!({"reasoning": {"text": "plan"}, "reasoning_content": "plan"}),
            Some("plan"),
        ),
    ];

    // Act
    let reasoning = cases
        .each_ref()
        .map(|(fields, _)| unstreamed_reasoning(fields));

    // Assert
    assert_eq!(
        reasoning,
        cases.map(|(_, expected)| expected.map(str::to_string))
    );
}
