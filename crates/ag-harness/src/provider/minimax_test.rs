//! Unit tests for the `MiniMax` provider: catalog limits, request encoding
//! over the Anthropic-compatible Messages API, usage decoding, and signed
//! thinking replayed with tool calls.

use serde_json::{Value, json};
use wiremock::matchers::{bearer_token, method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

use super::{MINIMAX_M3_1_FLASH, MiniMaxConfig, max_output_tokens, profile};
use crate::model::{
    self, HeuristicContextEstimator, Model, ModelClient, ModelRequest, ReasoningEffort,
};
use crate::provider::ProviderSpecError;
use crate::request_option::StructuredOutputMode;
use crate::schema_contract::OutputSchema;
use crate::store_fixture::image_input;
use crate::tool;

fn name_schema() -> OutputSchema {
    OutputSchema::new(json!({
        "type": "object",
        "properties": {"name": {"type": "string"}},
        "required": ["name"],
        "additionalProperties": false
    }))
    .expect("schema should be valid")
}

fn request(prompt: &str) -> ModelRequest {
    ModelRequest::new(prompt, name_schema())
}

/// Returns a client for `model` served from `base_url`.
fn client(model: &str, base_url: &str) -> ModelClient {
    ModelClient::minimax(MiniMaxConfig {
        api_key: "test-key".to_string(),
        base_url: base_url.to_string(),
        model: model.to_string(),
    })
    .expect("fixture configuration should be valid")
}

/// Returns a Messages response with `content` that stopped for `stop`.
fn message(content: &Value, stop: &str) -> Value {
    json!({
        "id": "msg_minimax",
        "type": "message",
        "role": "assistant",
        "model": MINIMAX_M3_1_FLASH,
        "content": content,
        "stop_reason": stop,
        "usage": {
            "input_tokens": 40,
            "output_tokens": 20,
            "cache_creation_input_tokens": 0,
            "cache_read_input_tokens": 60
        }
    })
}

/// Returns the JSON bodies of the requests `server` received, in order.
async fn received_bodies(server: &MockServer) -> Vec<Value> {
    server
        .received_requests()
        .await
        .expect("recording")
        .iter()
        .map(|request| request.body_json().expect("JSON request body"))
        .collect()
}

#[test]
fn declares_documented_window_and_output_limit_with_default_estimator() {
    // Arrange / Act
    let flash = profile(MINIMAX_M3_1_FLASH).expect("MiniMax-M3.1-Flash profile");

    // Assert
    assert_eq!(flash.context_window_tokens(), 1_000_000);
    assert!(flash.reserved_tokens() > 524_288);
    // No estimator is fitted to MiniMax yet.
    assert_eq!(
        flash.estimator(),
        HeuristicContextEstimator::DEFAULT.with_output_schema_in_prompt()
    );
    assert_eq!(max_output_tokens(MINIMAX_M3_1_FLASH), Some(524_288));
    assert_eq!(profile("MiniMax-M3"), None);
    assert_eq!(max_output_tokens("MiniMax-M3"), None);
}

#[test]
fn client_declares_the_cataloged_profile_and_rejects_a_blank_model() {
    // Arrange
    let image = image_input("look", b"payload", "closely");

    // Act
    let flash = client(MINIMAX_M3_1_FLASH, "https://api.minimax.io/anthropic/v1");
    let unlisted = client("MiniMax-M3", "https://api.minimax.io/anthropic/v1");
    let resume_only = ModelClient::minimax(MiniMaxConfig {
        api_key: String::new(),
        base_url: "http://127.0.0.1".to_string(),
        model: MINIMAX_M3_1_FLASH.to_string(),
    });
    let blank_model = ModelClient::minimax(MiniMaxConfig {
        api_key: "test-key".to_string(),
        base_url: "https://api.minimax.io/anthropic/v1".to_string(),
        model: " ".to_string(),
    })
    .err();

    // Assert
    assert_eq!(flash.metadata().provider(), "minimax");
    assert_eq!(flash.metadata().model(), MINIMAX_M3_1_FLASH);
    assert_eq!(Model::profile(&flash), profile(MINIMAX_M3_1_FLASH));
    assert_eq!(Model::profile(&unlisted), None);
    assert!(Model::replays_turn_instructions(&flash));
    assert!(!Model::replays_reasoning_text(&flash));
    assert!(Model::validate_input(&flash, &image).is_ok());
    assert!(Model::validate_input(&unlisted, &image).is_err());
    assert!(resume_only.is_ok(), "a blank key builds a client");
    assert_eq!(blank_model, Some(model::ModelMetadataError::EmptyModel));
}

#[tokio::test]
async fn sends_bearer_messages_with_native_effort_and_decodes_cached_usage() {
    // Arrange
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v1/messages"))
        .and(bearer_token("test-key"))
        .respond_with(ResponseTemplate::new(200).set_body_json(message(
            &json!([
                {"type": "thinking", "thinking": "The name is Ada.", "signature": "sig-1"},
                {"type": "text", "text": "{\"name\":\"Ada\"}"}
            ]),
            "end_turn",
        )))
        .expect(1)
        .mount(&server)
        .await;
    let model = client(MINIMAX_M3_1_FLASH, &format!("{}/v1", server.uri()));

    // Act
    let completion = model
        .complete(request("extract the name").with_model_reasoning_effort(ReasoningEffort::XHigh))
        .await
        .expect("MiniMax completion should decode");

    // Assert
    assert_eq!(
        completion.response().output(),
        Some(&json!({ "name": "Ada" }))
    );
    let usage = completion
        .metadata()
        .and_then(|metadata| metadata.usage())
        .expect("MiniMax usage should be retained");
    assert_eq!(usage.input_tokens(), Some(100));
    assert_eq!(usage.cache_hit_tokens(), Some(60));
    assert_eq!(usage.output_tokens(), Some(20));
    let body = &received_bodies(&server).await[0];
    assert_eq!(body["model"], MINIMAX_M3_1_FLASH);
    assert_eq!(body["output_config"], json!({"effort": "xhigh"}));
    // `MiniMax` documents no thinking `display`, so none is sent.
    assert_eq!(body["thinking"], json!({"type": "adaptive"}));
    assert!(
        body["system"][0]["text"]
            .as_str()
            .is_some_and(|text| text.ends_with(&name_schema().value().to_string()))
    );
    assert!(!body.to_string().contains("cache_control"));
}

#[tokio::test]
async fn structured_output_stays_in_the_prompt_without_a_native_fallback() {
    // Arrange
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(ResponseTemplate::new(500))
        .expect(0)
        .mount(&server)
        .await;
    let model = client(MINIMAX_M3_1_FLASH, &format!("{}/v1", server.uri()));
    let mut native = request("extract the name");
    native.set_structured_output(StructuredOutputMode::JsonSchema);

    // Act
    let fallback = model.structured_output_fallback();
    let requested = model.complete(native).await;
    let configured = client(MINIMAX_M3_1_FLASH, &format!("{}/v1", server.uri()))
        .with_structured_output(StructuredOutputMode::JsonSchema);

    // Assert
    assert_eq!(
        model.structured_output(),
        Some(StructuredOutputMode::Prompt)
    );
    assert_eq!(fallback, None);
    assert!(matches!(
        requested.expect_err("native output should be refused"),
        crate::ModelError::UnsupportedGeneration { .. }
    ));
    assert!(matches!(
        configured.err(),
        Some(ProviderSpecError::Invalid { reason })
            if reason.contains("JSON Schema structured output without native structured output")
    ));
}

#[tokio::test]
async fn unbounded_requests_send_the_capped_cataloged_output_limit() {
    // Arrange
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v1/messages"))
        .respond_with(ResponseTemplate::new(200).set_body_json(message(
            &json!([{"type": "text", "text": "{\"name\":\"Ada\"}"}]),
            "end_turn",
        )))
        .mount(&server)
        .await;
    let base_url = format!("{}/v1", server.uri());

    // Act
    for model in [MINIMAX_M3_1_FLASH, "MiniMax-M3"] {
        client(model, &base_url)
            .complete(request("Find the name"))
            .await
            .expect("the request should succeed");
    }

    // Assert
    let sent: Vec<Value> = received_bodies(&server)
        .await
        .iter()
        .map(|body| body["max_tokens"].clone())
        .collect();
    assert_eq!(sent, [json!(157_286), json!(16_000)]);
}

#[tokio::test]
async fn replays_signed_thinking_with_its_tool_call_unchanged() {
    // Arrange
    let server = MockServer::start().await;
    let thinking = json!({
        "type": "thinking",
        "thinking": "I should read the manifest first.",
        "signature": "sig-minimax-1"
    });
    let tool_use = json!({
        "type": "tool_use",
        "id": "call_minimax_read",
        "name": "read",
        "input": {"path": "Cargo.toml"}
    });
    let result = r#"{"content":"[workspace]","path":"Cargo.toml"}"#;
    Mock::given(method("POST"))
        .and(path("/v1/messages"))
        .respond_with(ResponseTemplate::new(200).set_body_json(message(
            &json!([thinking.clone(), tool_use.clone()]),
            "tool_use",
        )))
        .up_to_n_times(1)
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/v1/messages"))
        .respond_with(ResponseTemplate::new(200).set_body_json(message(
            &json!([{"type": "text", "text": "{\"name\":\"Cargo\"}"}]),
            "end_turn",
        )))
        .expect(1)
        .mount(&server)
        .await;
    let model = client(MINIMAX_M3_1_FLASH, &format!("{}/v1", server.uri()));
    let read_request = || request("inspect the manifest").with_tool(tool::ToolDefinition::read());

    // Act
    let first = model
        .complete(read_request())
        .await
        .expect("MiniMax tool request should succeed");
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
        .expect("continued MiniMax request should succeed");

    // Assert
    assert_eq!(response.output(), Some(&json!({ "name": "Cargo" })));
    let bodies = received_bodies(&server).await;
    assert_eq!(
        bodies[1]["messages"],
        json!([
            {"role": "user", "content": [{"type": "text", "text": "inspect the manifest"}]},
            {"role": "assistant", "content": [thinking, tool_use]},
            {"role": "user", "content": [
                {"type": "tool_result", "tool_use_id": "call_minimax_read", "content": result}
            ]}
        ])
    );
}
