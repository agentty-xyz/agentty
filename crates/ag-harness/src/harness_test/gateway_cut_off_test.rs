//! Turns whose provider, behind a gateway, ends a response inside a tool
//! call at its output limit while reporting it finished for its calls.

use serde_json::{Value, json};
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

use super::support::{object_schema, read_harness};
use crate::file_system::MockFileSystem;
use crate::model::ModelClient;
use crate::provider::OpenAiCompatibleConfig;

/// Returns a gateway's response that ran to its output limit inside the
/// arguments of a `read` call.
fn cut_off_read() -> Value {
    json!({
        "choices": [{
            "finish_reason": "tool_calls",
            "native_finish_reason": "length",
            "message": {"content": null, "tool_calls": [{
                "id": "call-1",
                "type": "function",
                "function": {"name": "read", "arguments": r#"{"action":"file""#}
            }]}
        }],
        "usage": {"prompt_tokens": 30, "completion_tokens": 21_000, "total_tokens": 21_030}
    })
}

/// Returns the content of each tool result the `index`th request `server`
/// received carries.
async fn tool_results(server: &MockServer, index: usize) -> Vec<String> {
    let requests = server.received_requests().await.unwrap_or_default();
    let body: Value = requests[index].body_json().expect("a JSON request body");

    body["messages"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|message| message["role"] == "tool")
        .filter_map(|message| message["content"].as_str())
        .map(str::to_string)
        .collect()
}

#[tokio::test]
async fn calls_a_gateway_cut_off_at_the_output_limit_continue_the_turn_instead_of_failing_it() {
    // Arrange
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v1/chat/completions"))
        .respond_with(ResponseTemplate::new(200).set_body_json(cut_off_read()))
        .expect(3)
        .mount(&server)
        .await;
    let model = ModelClient::openai_compatible(OpenAiCompatibleConfig {
        api_key: None,
        base_url: format!("{}/v1", server.uri()),
        model: "qwen3:latest".to_string(),
    })
    .expect("fixture configuration should be valid");
    let harness = read_harness(model, MockFileSystem::new());

    // Act
    let outcome = harness
        .run_once("read the notes", object_schema())
        .await
        .expect("a third cut-off response ends the turn incomplete, not failed");

    // Assert
    let report = outcome.report();
    assert_eq!(report.output_continuations(), 2);
    assert!(report.output_incomplete());
    assert_eq!(report.truncated_tool_call_responses(), 3);
    assert_eq!(report.malformed_tool_calls(), 0);
    assert_eq!(report.tool_calls(), []);
    let answered = tool_results(&server, 2).await;
    assert_eq!(answered.len(), 2);
    // A cut-off read gets no advice to split a write.
    assert!(
        answered.iter().all(|result| {
            result.contains("used its whole output limit")
                && result.contains("Send it again with no other tool call in the same response.")
                && !result.contains("split")
        }),
        "{answered:?}"
    );
}
