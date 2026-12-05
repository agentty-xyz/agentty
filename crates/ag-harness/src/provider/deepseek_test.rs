//! Unit tests for the `DeepSeek` provider: catalog limits, request encoding,
//! usage decoding, and reasoning replay with tool calls.

use serde_json::{Value, json};
use wiremock::matchers::{bearer_token, body_json, method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

use super::{DEEPSEEK_FLASH, DEEPSEEK_V4_PRO, DeepSeekConfig, max_output_tokens, profile};
use crate::model::{self, HeuristicContextEstimator, ReasoningEffort};
use crate::provider::test_support::STRUCTURED_OUTPUT_INSTRUCTION;
use crate::schema_contract::OutputSchema;
use crate::tool;

fn person_schema_value() -> Value {
    json!({
        "type": "object",
        "properties": {
            "name": { "type": "string" }
        },
        "required": ["name"],
        "additionalProperties": false
    })
}

fn request(prompt: &str) -> model::ModelRequest {
    let schema = OutputSchema::new(person_schema_value()).expect("schema should be valid");

    model::ModelRequest::new(prompt, schema)
}

fn system_message() -> Value {
    json!({
        "content": format!("{STRUCTURED_OUTPUT_INSTRUCTION}{}", person_schema_value()),
        "role": "system"
    })
}

fn read_tool_wire() -> Value {
    let definition = tool::ToolDefinition::read();

    json!({
        "type": "function",
        "function": {
            "description": definition.description(),
            "name": definition.name(),
            "parameters": definition.parameters()
        }
    })
}

fn deepseek(server: &MockServer, model: &str) -> model::ModelClient {
    model::ModelClient::deepseek(DeepSeekConfig {
        api_key: "test-key".to_string(),
        base_url: server.uri(),
        model: model.to_string(),
    })
    .expect("fixture configuration should be valid")
}

#[test]
fn declares_documented_window_and_output_limit_with_default_estimator() {
    // Arrange / Act
    let flash = profile(DEEPSEEK_FLASH).expect("Flash profile");
    let pro = profile(DEEPSEEK_V4_PRO).expect("Pro profile");

    // Assert
    assert_eq!(flash, pro);
    assert_eq!(flash.context_window_tokens(), 1_048_576);
    assert!(flash.reserved_tokens() > 393_216);
    assert_eq!(
        flash.estimator(),
        HeuristicContextEstimator::DEFAULT.with_output_schema_in_prompt()
    );
    assert_eq!(max_output_tokens(DEEPSEEK_FLASH), Some(393_216));
    assert_eq!(max_output_tokens(DEEPSEEK_V4_PRO), Some(393_216));
    assert_eq!(profile("deepseek-v4-flash"), None);
    assert_eq!(max_output_tokens("deepseek-v4-flash"), None);
}

#[test]
fn rejects_empty_model_during_construction() {
    // Arrange
    let config = DeepSeekConfig {
        api_key: "test-key".to_string(),
        base_url: "https://example.com".to_string(),
        model: " ".to_string(),
    };

    // Act
    let error = model::ModelClient::deepseek(config)
        .err()
        .expect("empty model configuration should be rejected");

    // Assert
    assert_eq!(error, model::ModelMetadataError::EmptyModel);
}

#[tokio::test]
async fn sends_json_object_with_mapped_effort_and_decodes_cached_and_reasoning_usage() {
    // Arrange
    let server = MockServer::start().await;
    let prompt = "extract the name";
    Mock::given(method("POST"))
        .and(path("/chat/completions"))
        .and(bearer_token("test-key"))
        .and(body_json(json!({
            "stream": true,
            "stream_options": {"include_usage": true},
            "messages": [system_message(), {"content": prompt, "role": "user"}],
            "model": "deepseek-v4-pro",
            "reasoning_effort": "high",
            "response_format": {"type": "json_object"}
        })))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "choices": [{
                "finish_reason": "stop",
                "message": {
                    "content": r#"{"name":"Ada"}"#,
                    "reasoning_content": "The name is Ada."
                }
            }],
            "model": "deepseek-v4-pro",
            "usage": {
                "completion_tokens": 30,
                "completion_tokens_details": {"reasoning_tokens": 20},
                "prompt_cache_hit_tokens": 64,
                "prompt_cache_miss_tokens": 36,
                "prompt_tokens": 100,
                "prompt_tokens_details": {"cached_tokens": 64},
                "total_tokens": 130
            }
        })))
        .expect(1)
        .mount(&server)
        .await;
    let model: Box<dyn model::Model> = Box::new(deepseek(&server, DEEPSEEK_V4_PRO));

    // Act
    let completion = model
        .complete(request(prompt).with_model_reasoning_effort(ReasoningEffort::Medium))
        .await
        .expect("DeepSeek completion should decode");
    let metadata = completion
        .metadata()
        .expect("DeepSeek completion should include metadata");
    let usage = metadata.usage().expect("DeepSeek usage should be retained");

    // Assert
    assert_eq!(
        completion.response().output(),
        Some(&json!({ "name": "Ada" }))
    );
    assert_eq!(usage.input_tokens(), Some(100));
    assert_eq!(usage.output_tokens(), Some(30));
    assert_eq!(usage.total_tokens(), Some(130));
    assert_eq!(usage.cache_hit_tokens(), Some(64));
    assert_eq!(usage.cache_miss_tokens(), Some(36));
    assert_eq!(usage.reasoning_tokens(), Some(20));
    assert!(model.replays_reasoning_text());
}

#[tokio::test]
async fn replays_reasoning_content_with_tool_call_in_continuation() {
    // Arrange
    let reasoning_content = "I should read the manifest first.";

    // Act & Assert
    replay_tool_call_turn(Some(reasoning_content), reasoning_content).await;
}

#[tokio::test]
async fn replays_placeholder_reasoning_for_tool_call_returned_without_reasoning() {
    // Act & Assert
    replay_tool_call_turn(None, "No reasoning was recorded for this message.").await;
}

/// Answers a `read` request with a call carrying `returned` reasoning, then
/// checks that the continuation replays the call with `replayed` reasoning.
async fn replay_tool_call_turn(returned: Option<&str>, replayed: &str) {
    // Arrange
    let server = MockServer::start().await;
    let prompt = "inspect the manifest";
    let result = r#"{"content":"[workspace]","path":"Cargo.toml"}"#;
    let arguments = r#"{"path":"Cargo.toml"}"#;
    let tool_call = json!({
        "function": {"arguments": arguments, "name": "read"},
        "id": "call_deepseek_read",
        "type": "function"
    });
    Mock::given(method("POST"))
        .and(path("/chat/completions"))
        .and(body_json(json!({
            "stream": true,
            "stream_options": {"include_usage": true},
            "messages": [system_message(), {"content": prompt, "role": "user"}],
            "model": "deepseek-flash",
            "tools": [read_tool_wire()]
        })))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "choices": [{
                "finish_reason": "tool_calls",
                "message": {
                    "content": null,
                    "reasoning_content": returned,
                    "tool_calls": [tool_call.clone()]
                }
            }]
        })))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/chat/completions"))
        .and(body_json(json!({
            "stream": true,
            "stream_options": {"include_usage": true},
            "messages": [
                system_message(),
                {"content": prompt, "role": "user"},
                {
                    "content": null,
                    "reasoning_content": replayed,
                    "role": "assistant",
                    "tool_calls": [tool_call]
                },
                {
                    "content": result,
                    "role": "tool",
                    "tool_call_id": "call_deepseek_read"
                }
            ],
            "model": "deepseek-flash",
            "tools": [read_tool_wire()]
        })))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "choices": [{
                "finish_reason": "stop",
                "message": {"content": r#"{"name":"Cargo"}"#}
            }]
        })))
        .expect(1)
        .mount(&server)
        .await;
    let model = deepseek(&server, DEEPSEEK_FLASH);
    let read_request = || request(prompt).with_tool(tool::ToolDefinition::read());

    // Act
    let first = model
        .complete(read_request())
        .await
        .expect("DeepSeek tool request should succeed");
    let call = first
        .call()
        .expect("first response should contain a tool call")
        .clone();
    let mut continuation = read_request();
    continuation.record_tool_call(call.clone());
    continuation.record_tool_result(&call, result.to_string());
    let response = model
        .complete(continuation)
        .await
        .expect("continued DeepSeek request should succeed");

    // Assert
    assert_eq!(response.output(), Some(&json!({ "name": "Cargo" })));
}
