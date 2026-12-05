//! Unit tests for the Z.ai provider: catalog limits, request encoding,
//! usage decoding, and reasoning replay with tool calls.

use serde_json::{Value, json};
use wiremock::matchers::{bearer_token, body_json, method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

use super::{GLM_5_3, GLM_5_3_FLASH, ZaiConfig, max_output_tokens, profile};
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

fn preserved_thinking() -> Value {
    json!({"clear_thinking": false, "type": "enabled"})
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

fn zai(server: &MockServer, model: &str) -> model::ModelClient {
    model::ModelClient::zai(ZaiConfig {
        api_key: "test-key".to_string(),
        base_url: server.uri(),
        model: model.to_string(),
    })
    .expect("fixture configuration should be valid")
}

#[test]
fn declares_documented_window_and_output_limit_with_default_estimator() {
    // Arrange / Act
    let flash = profile(GLM_5_3_FLASH).expect("Flash profile");
    let full = profile(GLM_5_3).expect("GLM-5.3 profile");

    // Assert
    assert_eq!(flash, full);
    assert_eq!(flash.context_window_tokens(), 1_000_000);
    assert!(flash.reserved_tokens() > 131_072);
    // No estimator is fitted to GLM yet.
    assert_eq!(
        flash.estimator(),
        HeuristicContextEstimator::DEFAULT.with_output_schema_in_prompt()
    );
    assert_eq!(max_output_tokens(GLM_5_3_FLASH), Some(131_072));
    assert_eq!(max_output_tokens(GLM_5_3), Some(131_072));
    assert_eq!(profile("glm-4.5"), None);
    assert_eq!(max_output_tokens("glm-4.5"), None);
}

#[test]
fn rejects_empty_model_during_construction() {
    // Arrange
    let config = ZaiConfig {
        api_key: "test-key".to_string(),
        base_url: "https://example.com".to_string(),
        model: " ".to_string(),
    };

    // Act
    let error = model::ModelClient::zai(config)
        .err()
        .expect("empty model configuration should be rejected");

    // Assert
    assert_eq!(error, model::ModelMetadataError::EmptyModel);
}

#[tokio::test]
async fn sends_json_object_with_mapped_effort_and_preserved_thinking_and_decodes_cached_usage() {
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
            "model": "glm-5.3",
            "reasoning_effort": "max",
            "response_format": {"type": "json_object"},
            "thinking": preserved_thinking()
        })))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "choices": [{
                "finish_reason": "stop",
                "message": {
                    "content": r#"{"name":"Ada"}"#,
                    "reasoning_content": "The name is Ada."
                }
            }],
            "model": "glm-5.3",
            "usage": {
                "completion_tokens": 30,
                "prompt_tokens": 100,
                "prompt_tokens_details": {"cached_tokens": 64},
                "total_tokens": 130
            }
        })))
        .expect(1)
        .mount(&server)
        .await;
    let model: Box<dyn model::Model> = Box::new(zai(&server, GLM_5_3));

    // Act
    let completion = model
        .complete(request(prompt).with_model_reasoning_effort(ReasoningEffort::XHigh))
        .await
        .expect("Z.ai completion should decode");
    let metadata = completion
        .metadata()
        .expect("Z.ai completion should include metadata");
    let usage = metadata.usage().expect("Z.ai usage should be retained");

    // Assert
    assert_eq!(
        completion.response().output(),
        Some(&json!({ "name": "Ada" }))
    );
    assert_eq!(usage.input_tokens(), Some(100));
    assert_eq!(usage.output_tokens(), Some(30));
    assert_eq!(usage.total_tokens(), Some(130));
    assert_eq!(usage.cache_hit_tokens(), Some(64));
    assert!(model.replays_reasoning_text());
    assert!(model.keeps_prefix_across_schemas());
}

#[tokio::test]
async fn replays_reasoning_content_with_tool_call_in_continuation() {
    // Arrange
    let reasoning_content = "I should read the manifest first.";

    // Act & Assert
    replay_tool_call_turn(Some(reasoning_content)).await;
}

#[tokio::test]
async fn replays_no_reasoning_for_tool_call_returned_without_reasoning() {
    // Act & Assert
    replay_tool_call_turn(None).await;
}

/// Answers a `read` request with a call carrying `returned` reasoning, then
/// checks that the continuation replays the call with that reasoning
/// unmodified, or with no `reasoning_content` when it had none.
async fn replay_tool_call_turn(returned: Option<&str>) {
    // Arrange
    let server = MockServer::start().await;
    let prompt = "inspect the manifest";
    let result = r#"{"content":"[workspace]","path":"Cargo.toml"}"#;
    let arguments = r#"{"path":"Cargo.toml"}"#;
    let tool_call = json!({
        "function": {"arguments": arguments, "name": "read"},
        "id": "call_zai_read",
        "type": "function"
    });
    let mut replayed_call = json!({
        "content": null,
        "role": "assistant",
        "tool_calls": [tool_call.clone()]
    });
    if let Some(reasoning) = returned {
        replayed_call["reasoning_content"] = json!(reasoning);
    }
    Mock::given(method("POST"))
        .and(path("/chat/completions"))
        .and(body_json(json!({
            "stream": true,
            "stream_options": {"include_usage": true},
            "messages": [system_message(), {"content": prompt, "role": "user"}],
            "model": "glm-5.3-flash",
            "thinking": preserved_thinking(),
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
                replayed_call,
                {
                    "content": result,
                    "role": "tool",
                    "tool_call_id": "call_zai_read"
                }
            ],
            "model": "glm-5.3-flash",
            "thinking": preserved_thinking(),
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
    let model = zai(&server, GLM_5_3_FLASH);
    let read_request = || request(prompt).with_tool(tool::ToolDefinition::read());

    // Act
    let first = model
        .complete(read_request())
        .await
        .expect("Z.ai tool request should succeed");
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
        .expect("continued Z.ai request should succeed");

    // Assert
    assert_eq!(response.output(), Some(&json!({ "name": "Cargo" })));
}
