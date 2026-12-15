//! Model boundary unit tests for completions, client observation, requests
//! and responses, and model error classification.

use std::io;
#[cfg(all(feature = "providers-compat", feature = "providers-openai"))]
use std::num::NonZeroU32;
#[cfg(all(feature = "providers-compat", feature = "providers-openai"))]
use std::path::PathBuf;
#[cfg(all(feature = "providers-compat", feature = "providers-openai"))]
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use serde_json::json;
#[cfg(all(feature = "providers-compat", feature = "providers-openai"))]
use wiremock::matchers::{method, path};
#[cfg(all(feature = "providers-compat", feature = "providers-openai"))]
use wiremock::{Mock, MockServer, ResponseTemplate};

#[cfg(all(feature = "providers-compat", feature = "providers-openai"))]
use super::DeltaEvents;
#[cfg(all(feature = "providers-compat", feature = "providers-openai"))]
use super::ModelClient;
#[cfg(any(feature = "providers-compat", feature = "providers-openai"))]
use super::RetryEvents;
use super::{
    CompletionMetadata, CompletionUsage, Model, ModelCompletion, ModelError, ModelErrorType,
    ModelMessage, ModelMetadata, ModelMetadataError, ModelRequest, ModelResponse, ProviderStatus,
    ReasoningEffort, TruncatedResponse,
};
use crate::error::ErrorKind;
#[cfg(all(target_os = "linux", feature = "providers-compat"))]
use crate::error::HarnessError;
#[cfg(all(feature = "providers-compat", feature = "providers-openai"))]
use crate::event::{EventSink, RunId};
#[cfg(all(
    feature = "providers-compat",
    feature = "providers-openai",
    feature = "sqlite"
))]
use crate::input::StoredTurnInput;
#[cfg(all(feature = "providers-compat", feature = "providers-openai"))]
use crate::lifecycle::LifecycleEventKind;
#[cfg(all(feature = "providers-compat", feature = "providers-openai"))]
use crate::provider::{
    self, CHATGPT_GPT_6_SOL, ChatGptConfig, GPT_6_LUNA, KIMI_K3, KimiConfig, MuseConfig,
    OpenAiConfig, QWEN3_8_FLASH, QwenConfig,
};
#[cfg(all(
    feature = "providers-anthropic",
    feature = "providers-compat",
    feature = "providers-openai"
))]
use crate::provider::{AnthropicConfig, CLAUDE_OPUS_5_5, OpenAiCompatibleConfig};
#[cfg(all(target_os = "linux", feature = "providers-compat"))]
use crate::provider::{DeepSeekConfig, ModelConfigurationError, ModelProvider};
#[cfg(all(feature = "providers-compat", feature = "providers-openai"))]
use crate::request_option::{GenerationParams, OutputMode};
use crate::schema_contract::{OutputSchema, OutputValidationError};
#[cfg(all(feature = "providers-compat", feature = "providers-openai"))]
use crate::store_fixture::image_input;
use crate::tool;
use crate::tool::{ReadArguments, ToolCall};
#[cfg(all(feature = "providers-compat", feature = "providers-openai"))]
use crate::{ImageContent, ImageMediaType, InputBlock, TurnInput};

struct ResponseOnlyModel;

#[async_trait]
impl Model for ResponseOnlyModel {
    async fn complete(&self, _request: ModelRequest) -> Result<ModelCompletion, ModelError> {
        Ok(ModelCompletion::from_response(ModelResponse::Output(
            json!({ "name": "Ada" }),
        )))
    }
}

struct MetadataModel;

#[async_trait]
impl Model for MetadataModel {
    async fn complete(&self, _request: ModelRequest) -> Result<ModelCompletion, ModelError> {
        Ok(ModelCompletion::new(
            CompletionMetadata::new("stop").with_response_id(Some("response-id".to_string())),
            ModelResponse::Output(json!({ "name": "Ada" })),
        ))
    }
}

fn test_request() -> ModelRequest {
    let schema =
        OutputSchema::new(json!({ "type": "object" })).expect("fixture schema should be valid");

    ModelRequest::new("prompt", schema)
}

#[tokio::test]
async fn response_only_model_returns_completion_without_metadata() {
    // Arrange
    let model = ResponseOnlyModel;

    // Act
    let model_metadata = Model::metadata(&model);
    let completion = model
        .complete(test_request())
        .await
        .expect("response-only model should complete");

    // Assert
    assert!(model_metadata.is_none());
    assert_eq!(Model::structured_output(&model), None);
    assert_eq!(Model::structured_output_fallback(&model), None);
    assert_eq!(test_request().structured_output(), None);
    assert_eq!(
        completion.response().output(),
        Some(&json!({ "name": "Ada" }))
    );
    assert!(completion.metadata().is_none());
}

#[tokio::test]
async fn model_completion_exposes_optional_metadata() {
    // Arrange
    let model = MetadataModel;

    // Act
    let model_metadata = Model::metadata(&model);
    let completion = Model::complete(&model, test_request())
        .await
        .expect("metadata model should complete through Model");

    // Assert
    assert!(model_metadata.is_none());
    assert_eq!(
        completion.response().output(),
        Some(&json!({ "name": "Ada" }))
    );
    assert_eq!(
        completion
            .metadata()
            .and_then(CompletionMetadata::response_id),
        Some("response-id")
    );
}

#[cfg(all(feature = "providers-compat", feature = "providers-openai"))]
#[test]
fn client_exposes_provider_and_model() {
    // Arrange
    let client = ModelClient::qwen(QwenConfig {
        api_key: "test-key".to_string(),
        base_url: "https://example.com".to_string(),
        model: "qwen-plus".to_string(),
    })
    .expect("fixture configuration should be valid");

    // Act
    let metadata = client.metadata();
    let trait_metadata = Model::metadata(&client)
        .expect("model client should expose configured metadata through the trait");

    // Assert
    assert_eq!(metadata.provider(), "alibaba_cloud");
    assert_eq!(metadata.model(), "qwen-plus");
    assert_eq!(
        metadata,
        &ModelMetadata::new("alibaba_cloud", "qwen-plus").expect("metadata should be valid")
    );
    assert_eq!(&trait_metadata, metadata);
    assert_eq!(
        Model::endpoint(&client).as_deref(),
        Some("https://example.com")
    );
    let reporting = ModelClient::openai_compatible_reporting(
        OpenAiCompatibleConfig {
            api_key: None,
            base_url: "https://gateway.example.com/v1".to_string(),
            model: "served".to_string(),
        },
        true,
    )
    .expect("fixture configuration should be valid");
    assert!(!Model::reports_cost(&client));
    assert!(Model::reports_cost(&reporting));
}

#[cfg(all(feature = "providers-compat", feature = "providers-openai"))]
#[tokio::test]
async fn client_observes_success_unless_request_is_already_observed() {
    // Arrange
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/chat/completions"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "choices": [{
                "finish_reason": "stop",
                "message": {"content": r#"{"name":"Ada"}"#}
            }]
        })))
        .expect(2)
        .mount(&server)
        .await;
    let events = Arc::new(Mutex::new(Vec::new()));
    let observed_events = Arc::clone(&events);
    let client = ModelClient::qwen(QwenConfig {
        api_key: "test-key".to_string(),
        base_url: server.uri(),
        model: "qwen-plus".to_string(),
    })
    .expect("fixture configuration should be valid")
    .with_lifecycle_observer(move |event| {
        observed_events
            .lock()
            .expect("event recorder should not be poisoned")
            .push(event);
    });
    let schema = OutputSchema::new(json!({
        "type": "object",
        "properties": {"name": {"type": "string"}},
        "required": ["name"]
    }))
    .expect("fixture schema should be valid");
    let mut observed_request = ModelRequest::new("prompt", schema.clone());
    observed_request.mark_lifecycle_observed();

    // Act
    client
        .complete(ModelRequest::new("prompt", schema))
        .await
        .expect("request should succeed");
    client
        .complete(observed_request)
        .await
        .expect("externally observed request should succeed");

    // Assert
    let events = events
        .lock()
        .expect("event recorder should not be poisoned");
    assert_eq!(events.len(), 2);
    assert!(matches!(
        events[0].kind(),
        LifecycleEventKind::ModelRequestStarted { .. }
    ));
    assert!(matches!(
        events[1].kind(),
        LifecycleEventKind::ModelRequestCompleted { .. }
    ));
}

#[cfg(all(feature = "providers-compat", feature = "providers-openai"))]
#[test]
fn text_requests_route_without_a_format_with_instructions_and_bound() {
    // Arrange
    let client = ModelClient::muse(MuseConfig {
        api_key: "test-key".to_string(),
        base_url: "https://example.com/v1".to_string(),
        model: "muse-spark-1.3".to_string(),
    })
    .expect("valid model identity");
    let tokens = NonZeroU32::new(64).expect("nonzero tokens");
    let request = ModelRequest::new("Who wrote it?", OutputMode::Text)
        .with_instructions(Some("Answer in one sentence."))
        .with_generation(GenerationParams::default().with_max_output_tokens(tokens));

    // Act
    let routed = client
        .to_router_request(&request)
        .expect("text request routes");
    let completion = ModelClient::from_router_completion(ag_router::Completion::Text {
        text: "Ada wrote it.".to_string(),
        metadata: CompletionMetadata::new("stop"),
        reasoning_content: None,
    })
    .expect("text completion maps");

    // Assert
    assert!(Model::supports_text_output(&client));
    assert!(!Model::supports_text_output(&ResponseOnlyModel));
    assert!(routed.response_format.is_none());
    assert_eq!(routed.options.max_output_tokens, Some(tokens));
    assert_eq!(
        routed.messages()[1],
        ag_router::ModelMessage::Instructions("Answer in one sentence.".to_string())
    );
    assert_eq!(completion.response().text(), Some("Ada wrote it."));
    assert_eq!(completion.response().output(), None);
    assert_eq!(ModelResponse::Output(json!({})).text(), None);
    assert_eq!(completion.response().calls(), []);
    assert!(completion.response().call().is_none());
}

#[cfg(all(feature = "providers-compat", feature = "providers-openai"))]
#[test]
fn instructions_mark_where_the_turns_tool_rounds_start() {
    // Arrange
    let plain = ModelRequest::new("Who wrote it?", OutputMode::Text);

    // Act
    let instructed = plain
        .clone()
        .with_instructions(Some("Answer in one sentence."));

    // Assert
    assert_eq!(plain.rounds_start(), 1);
    assert_eq!(plain.instructions_message(), None);
    assert_eq!(instructed.rounds_start(), 2);
    assert_eq!(
        instructed.instructions_message(),
        Some(&ModelMessage::Instructions(
            "Answer in one sentence.".to_string()
        ))
    );
}

#[cfg(all(feature = "providers-compat", feature = "providers-openai"))]
#[test]
fn clients_reject_output_bounds_their_provider_rejects() {
    // Arrange
    let chatgpt = ModelClient::chatgpt(ChatGptConfig {
        auth_file: PathBuf::from("auth.json"),
        base_url: "https://chatgpt.test/v1".to_string(),
        model: CHATGPT_GPT_6_SOL.to_string(),
    })
    .expect("valid model identity");
    let bounded = GenerationParams::default()
        .with_max_output_tokens(NonZeroU32::new(512).expect("nonzero tokens"));

    // Act
    let rejected = Model::validate_generation(&chatgpt, &bounded);
    let accepted = Model::validate_generation(&ResponseOnlyModel, &bounded);

    // Assert
    let error = rejected.expect_err("the ChatGPT plan takes no output bound");
    assert!(matches!(error, ModelError::UnsupportedGeneration { .. }));
    assert_eq!(error.error_type(), ModelErrorType::UnsupportedOutput);
    assert!(accepted.is_ok());
}

#[cfg(all(
    feature = "providers-anthropic",
    feature = "providers-compat",
    feature = "providers-openai"
))]
#[test]
fn clients_send_the_sized_bound_to_every_provider_that_accepts_one() {
    // Arrange
    let base_url = "https://provider.test/v1".to_string();
    let anthropic = ModelClient::anthropic(AnthropicConfig {
        api_key: "key".to_string(),
        base_url: base_url.clone(),
        model: CLAUDE_OPUS_5_5.to_string(),
    });
    let kimi = ModelClient::kimi(KimiConfig {
        api_key: "key".to_string(),
        base_url: base_url.clone(),
        model: KIMI_K3.to_string(),
    });
    let muse = ModelClient::muse(MuseConfig {
        api_key: "key".to_string(),
        base_url: base_url.clone(),
        model: "muse-spark-1.3".to_string(),
    });
    let qwen = ModelClient::qwen(QwenConfig {
        api_key: "key".to_string(),
        base_url: base_url.clone(),
        model: QWEN3_8_FLASH.to_string(),
    });
    let openai = ModelClient::openai(OpenAiConfig {
        api_key: "key".to_string(),
        base_url: base_url.clone(),
        model: GPT_6_LUNA.to_string(),
    });
    let ollama = ModelClient::openai_compatible(OpenAiCompatibleConfig {
        api_key: None,
        base_url: base_url.clone(),
        model: "qwen3:8b".to_string(),
    });
    let chatgpt = ModelClient::chatgpt(ChatGptConfig {
        auth_file: PathBuf::from("auth.json"),
        base_url,
        model: CHATGPT_GPT_6_SOL.to_string(),
    });
    let sized = NonZeroU32::new(20_000).expect("nonzero tokens");
    let bounded = NonZeroU32::new(512).expect("nonzero tokens");
    let request =
        ModelRequest::new("Who wrote it?", OutputMode::Text).with_sized_output_tokens(sized);
    let host_bounded = request
        .clone()
        .with_generation(GenerationParams::default().with_max_output_tokens(bounded));
    let cases = [
        ("anthropic", anthropic, Some(sized)),
        ("kimi", kimi, Some(sized)),
        ("muse", muse, Some(sized)),
        ("qwen", qwen, Some(sized)),
        ("openai", openai, Some(sized)),
        ("openai-compatible", ollama, Some(sized)),
        ("chatgpt", chatgpt, None),
    ];

    for (provider, client, expected) in cases {
        let client = client.expect("valid model identity");

        // Act
        let routed = client.to_router_request(&request).expect("request routes");
        let unsized_request = client
            .to_router_request(&ModelRequest::new("Who wrote it?", OutputMode::Text))
            .expect("request routes");
        let host_routed = client
            .to_router_request(&host_bounded)
            .expect("request routes");

        let applies = Model::applies_output_bound(&client, sized);

        // Assert
        assert_eq!(routed.options.max_output_tokens, expected, "{provider}");
        assert_eq!(applies, expected.is_some(), "{provider}");
        assert_eq!(
            unsized_request.options.max_output_tokens, None,
            "{provider}"
        );
        assert_eq!(
            host_routed.options.max_output_tokens,
            Some(bounded),
            "{provider}: a generation bound wins"
        );
    }
}

#[cfg(all(feature = "providers-compat", feature = "providers-openai"))]
#[tokio::test]
async fn client_sends_slash_qualified_model_unchanged() {
    // Arrange
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/chat/completions"))
        .and(wiremock::matchers::body_partial_json(json!({
            "model": "team/custom-model"
        })))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "choices": [{
                "finish_reason": "stop",
                "message": {"content": r#"{"name":"Ada"}"#}
            }]
        })))
        .expect(1)
        .mount(&server)
        .await;
    let client = ModelClient::muse(MuseConfig {
        api_key: "test-key".to_string(),
        base_url: server.uri(),
        model: "team/custom-model".to_string(),
    })
    .expect("slash-qualified model should construct");

    // Act
    let completion = client
        .complete(test_request())
        .await
        .expect("slash-qualified model should complete");

    // Assert
    assert_eq!(client.metadata().model(), "team/custom-model");
    assert_eq!(completion.response().output(), Some(&json!({"name":"Ada"})));
}

#[cfg(all(
    feature = "providers-anthropic",
    feature = "providers-compat",
    feature = "providers-openai"
))]
#[tokio::test]
async fn openai_compatible_clients_fall_back_to_the_checked_final_output_tool() {
    // Arrange
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/chat/completions"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "choices": [{
                "finish_reason": "tool_calls",
                "message": {
                    "content": null,
                    "tool_calls": [{
                        "id": "call_answer",
                        "type": "function",
                        "function": {"name": "final_output", "arguments": r#"{"name":"Ada"}"#}
                    }]
                }
            }]
        })))
        .expect(1)
        .mount(&server)
        .await;
    let client = ModelClient::openai_compatible(OpenAiCompatibleConfig {
        api_key: None,
        base_url: server.uri(),
        model: "deepseek-r1:32b".to_string(),
    })
    .expect("fixture configuration should be valid");
    let schema = OutputSchema::new(json!({
        "type": "object",
        "properties": {"name": {"type": "string"}},
        "required": ["name"]
    }))
    .expect("fixture schema should be valid");
    let mut request =
        ModelRequest::new("Find the name", schema).with_tool(tool::ToolDefinition::read());
    let fallback = client
        .structured_output_fallback()
        .expect("prompted output should fall back");
    request.set_structured_output(fallback);

    // Act
    let completion = client
        .complete(request)
        .await
        .expect("the final_output arguments should be the answer");

    // Assert
    assert_eq!(fallback, crate::StructuredOutputMode::ForcedTool);
    assert_eq!(
        completion.response().output(),
        Some(&json!({"name": "Ada"}))
    );
    let requests = server.received_requests().await.expect("recording");
    let body: serde_json::Value =
        serde_json::from_slice(&requests[0].body).expect("JSON request body");
    let tools: Vec<_> = body["tools"]
        .as_array()
        .expect("tools")
        .iter()
        .map(|tool| tool["function"]["name"].clone())
        .collect();
    assert_eq!(tools, [json!("read"), json!("final_output")]);
}

#[cfg(all(feature = "providers-compat", feature = "providers-openai"))]
#[tokio::test]
async fn client_returns_multiple_tool_calls() {
    // Arrange
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/chat/completions"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "choices": [{
                "finish_reason": "tool_calls",
                "message": {
                    "content": "",
                    "tool_calls": [
                        {
                            "id": "call_manifest",
                            "type": "function",
                            "function": {
                                "name": "read",
                                "arguments": r#"{"path":"Cargo.toml"}"#
                            }
                        },
                        {
                            "id": "call_readme",
                            "type": "function",
                            "function": {
                                "name": "read",
                                "arguments": r#"{"path":"README.md"}"#
                            }
                        }
                    ]
                }
            }]
        })))
        .expect(1)
        .mount(&server)
        .await;
    let client = ModelClient::qwen(QwenConfig {
        api_key: "test-key".to_string(),
        base_url: server.uri(),
        model: "qwen-plus".to_string(),
    })
    .expect("fixture configuration should be valid");
    let request = test_request().with_tool(tool::ToolDefinition::read());

    // Act
    let completion = client
        .complete(request)
        .await
        .expect("batched tool response should complete");

    // Assert
    assert_eq!(
        completion
            .metadata()
            .expect("provider completion should include metadata")
            .finish_reason(),
        "tool_calls"
    );
    assert_eq!(
        completion
            .response()
            .calls()
            .iter()
            .map(tool::ToolCall::id)
            .collect::<Vec<_>>(),
        ["call_manifest", "call_readme"]
    );
}

#[cfg(all(
    feature = "providers-anthropic",
    feature = "providers-compat",
    feature = "providers-openai"
))]
#[tokio::test]
async fn every_wire_replays_a_call_with_the_keys_and_order_the_model_sent() {
    // Arrange
    // The keys are not in alphabetical order, and `action` is sent although
    // it names the default.
    let sent = r#"{"action":"file","path":"Cargo.toml","offset":1,"limit":12}"#;
    let chat = MockServer::start().await;
    let responses = MockServer::start().await;
    let messages = MockServer::start().await;
    let completed = json!({"type": "response.completed", "response": {
        "id": "response", "model": GPT_6_LUNA, "status": "completed",
        "output": [{"type": "message", "role": "assistant", "content": [
            {"type": "output_text", "text": "{\"name\":\"Ada\"}"}
        ]}]
    }});
    let answers = [
        (
            &chat,
            ResponseTemplate::new(200).set_body_json(json!({
                "choices": [{
                    "finish_reason": "stop",
                    "message": {"content": "{\"name\":\"Ada\"}"}
                }]
            })),
        ),
        (
            &responses,
            ResponseTemplate::new(200)
                .set_body_raw(format!("data: {completed}\n\n"), "text/event-stream"),
        ),
        (
            &messages,
            ResponseTemplate::new(200).set_body_json(json!({
                "id": "response", "model": CLAUDE_OPUS_5_5, "stop_reason": "end_turn",
                "content": [{"type": "text", "text": "{\"name\":\"Ada\"}"}],
                "usage": {"input_tokens": 1, "output_tokens": 1}
            })),
        ),
    ];
    for (server, answer) in answers {
        Mock::given(method("POST"))
            .respond_with(answer)
            .expect(1)
            .mount(server)
            .await;
    }
    let clients = [
        ModelClient::qwen(QwenConfig {
            api_key: "key".to_string(),
            base_url: chat.uri(),
            model: "qwen-plus".to_string(),
        }),
        ModelClient::openai(OpenAiConfig {
            api_key: "key".to_string(),
            base_url: responses.uri(),
            model: GPT_6_LUNA.to_string(),
        }),
        ModelClient::anthropic(AnthropicConfig {
            api_key: "key".to_string(),
            base_url: messages.uri(),
            model: CLAUDE_OPUS_5_5.to_string(),
        }),
    ]
    .map(|client| client.expect("fixture configuration should be valid"));
    let call = ToolCall::from_json("call_read".to_string(), "read", sent, None).expect("read call");
    let mut request = test_request().with_tool(tool::ToolDefinition::read());
    request.record_tool_call(call.clone());
    request.record_tool_result(&call, "{}".to_string());

    // Act
    for client in &clients {
        client
            .complete(request.clone())
            .await
            .expect("the continued request should complete");
    }

    // Assert
    let mut bodies = Vec::new();
    for server in [&chat, &responses, &messages] {
        let requests = server.received_requests().await.expect("recording");
        let body: serde_json::Value =
            serde_json::from_slice(&requests[0].body).expect("JSON request body");
        bodies.push(body);
    }
    let chat_call = bodies[0]["messages"]
        .as_array()
        .expect("chat messages")
        .iter()
        .find_map(|message| message["tool_calls"][0]["function"]["arguments"].as_str());
    let responses_call = bodies[1]["input"]
        .as_array()
        .expect("responses input")
        .iter()
        .find(|item| item["type"] == "function_call")
        .and_then(|item| item["arguments"].as_str());
    let messages_call = bodies[2]["messages"]
        .as_array()
        .expect("messages")
        .iter()
        .filter_map(|message| message["content"].as_array())
        .flatten()
        .find(|block| block["type"] == "tool_use")
        .map(|block| block["input"].to_string());
    assert_eq!(chat_call, Some(sent));
    assert_eq!(responses_call, Some(sent));
    assert_eq!(messages_call.as_deref(), Some(sent));
}

#[cfg(all(feature = "providers-compat", feature = "providers-openai"))]
#[tokio::test]
async fn client_classifies_provider_context_overflow() {
    // Arrange
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/chat/completions"))
        .respond_with(ResponseTemplate::new(400).set_body_json(json!({
            "error": {
                "code": "invalid_parameter_error",
                "message": "Range of input length should be [1, 1000000]",
                "type": "invalid_request_error"
            }
        })))
        .mount(&server)
        .await;
    let events = Arc::new(Mutex::new(Vec::new()));
    let observed_events = Arc::clone(&events);
    let client = ModelClient::qwen(QwenConfig {
        api_key: "test-key".to_string(),
        base_url: server.uri(),
        model: "qwen-plus".to_string(),
    })
    .expect("fixture configuration should be valid")
    .with_lifecycle_observer(move |event| {
        observed_events
            .lock()
            .expect("event recorder should not be poisoned")
            .push(event);
    });
    let schema =
        OutputSchema::new(json!({ "type": "object" })).expect("fixture schema should be valid");

    // Act
    let error = client
        .complete(ModelRequest::new("prompt", schema))
        .await
        .expect_err("an overflowing request should fail");

    // Assert
    assert_eq!(error.error_type(), ModelErrorType::ContextOverflow);
    assert!(error.is_context_overflow());
    assert_eq!(error.http_status(), Some(400));
    let events = events
        .lock()
        .expect("event recorder should not be poisoned");
    assert!(matches!(
        events[1].kind(),
        LifecycleEventKind::ModelRequestFailed {
            error_type: ModelErrorType::ContextOverflow,
            http_status: Some(400),
            ..
        }
    ));
}

#[test]
fn custom_models_report_classified_failures() {
    // Arrange
    let overflow = ModelError::context_overflow(io::Error::other("input exceeds the window"));
    let rate_limited = ModelError::provider(
        429,
        Some(Duration::from_secs(2)),
        io::Error::other("slow down"),
    );
    let quota = ModelError::quota_exceeded(io::Error::other("no credit"));
    let other = ModelError::request(io::Error::other("offline"));

    // Act
    let classifications = [&overflow, &rate_limited, &quota, &other].map(|error| {
        (
            error.error_type(),
            error.is_context_overflow(),
            error.http_status(),
            error.retry_after(),
            error.is_quota_exceeded(),
        )
    });

    // Assert
    assert_eq!(
        classifications,
        [
            (ModelErrorType::ContextOverflow, true, None, None, false),
            (
                ModelErrorType::Provider,
                false,
                Some(429),
                Some(Duration::from_secs(2)),
                false
            ),
            (ModelErrorType::Provider, false, None, None, true),
            (ModelErrorType::Request, false, None, None, false),
        ]
    );
    assert_eq!(
        overflow.to_string(),
        "model request failed: input exceeds the window"
    );
}

#[test]
fn failures_keep_the_metadata_of_the_response_they_failed_with() {
    // Arrange
    let usage = CompletionUsage::default()
        .with_input_tokens(Some(1_000))
        .with_output_tokens(Some(4_096));
    let error = ModelError::provider(529, None, io::Error::other("overloaded"))
        .with_metadata(CompletionMetadata::new("stale"))
        .with_metadata(CompletionMetadata::new("max_tokens").with_usage(Some(usage)));

    // Act
    let classification = (error.error_type(), error.kind(), error.http_status());
    let message = error.to_string();
    let root_message = error.root_cause().to_string();
    let reported = error.metadata().cloned();
    let (root, metadata) = error.into_parts();

    // Assert
    assert_eq!(
        classification,
        (ModelErrorType::Provider, ErrorKind::Overloaded, Some(529))
    );
    assert_eq!(message, root_message);
    assert_eq!(reported, metadata);
    assert_eq!(
        metadata.as_ref().map(CompletionMetadata::finish_reason),
        Some("max_tokens")
    );
    assert_eq!(
        metadata.as_ref().and_then(CompletionMetadata::usage),
        Some(&usage)
    );
    assert!(root.metadata().is_none());
    assert!(matches!(root, ModelError::Request(_)));
}

#[cfg(all(feature = "providers-compat", feature = "providers-openai"))]
#[tokio::test]
async fn client_observes_classified_failure() {
    // Arrange
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/chat/completions"))
        .respond_with(
            ResponseTemplate::new(503)
                .insert_header("Retry-After", "7")
                .set_body_string("offline"),
        )
        .expect(1)
        .mount(&server)
        .await;
    let events = Arc::new(Mutex::new(Vec::new()));
    let observed_events = Arc::clone(&events);
    // Without retries, so the transient status is the final one.
    let spec = provider::ProviderSpec::qwen(QwenConfig {
        api_key: "test-key".to_string(),
        base_url: server.uri(),
        model: "qwen-plus".to_string(),
    })
    .with_retry(provider::RetryPolicy::none());
    let client = ModelClient::from_spec(spec)
        .expect("fixture configuration should be valid")
        .with_lifecycle_observer(move |event| {
            observed_events
                .lock()
                .expect("event recorder should not be poisoned")
                .push(event);
        });
    let schema =
        OutputSchema::new(json!({ "type": "object" })).expect("fixture schema should be valid");

    // Act
    let error = client
        .complete(ModelRequest::new("prompt", schema))
        .await
        .expect_err("provider failure should be returned");

    // Assert
    assert_eq!(error.error_type(), ModelErrorType::Provider);
    assert_eq!(error.retry_after(), Some(Duration::from_secs(7)));
    assert!(!error.is_quota_exceeded());
    assert_eq!(error.attempts(), Some(1));
    assert_eq!(error.retry_wait(), Some(Duration::ZERO));
    let events = events
        .lock()
        .expect("event recorder should not be poisoned");
    assert_eq!(events.len(), 2);
    assert!(matches!(
        events[1].kind(),
        LifecycleEventKind::ModelRequestFailed {
            attempts: Some(1),
            error_type: ModelErrorType::Provider,
            http_status: Some(503),
            retry_wait: Some(Duration::ZERO),
            ..
        }
    ));
}

#[test]
fn a_failure_reports_the_attempts_of_its_request_or_of_its_response() {
    // Arrange
    let exhausted = ModelError::classified_request(
        ModelErrorType::Transport,
        ProviderStatus {
            attempts: Some(3),
            retry_wait: Some(Duration::from_millis(2_250)),
            ..ProviderStatus::default()
        },
        io::Error::other("connection reset").into(),
    );
    let answered = ModelError::InvalidResponse.with_metadata(
        CompletionMetadata::new("stop").with_delivery(2, Duration::from_millis(750), None),
    );
    let custom = ModelError::request(io::Error::other("offline"));

    // Act
    let delivery = |error: &ModelError| (error.attempts(), error.retry_wait());

    // Assert
    assert_eq!(
        delivery(&exhausted),
        (Some(3), Some(Duration::from_millis(2_250)))
    );
    assert_eq!(
        delivery(&answered),
        (Some(2), Some(Duration::from_millis(750)))
    );
    assert_eq!(delivery(&custom), (None, None));
}

#[cfg(all(feature = "providers-compat", feature = "providers-openai"))]
#[tokio::test]
async fn client_reports_a_spent_quota() {
    // Arrange
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/chat/completions"))
        .respond_with(ResponseTemplate::new(402).set_body_string("no credit"))
        .expect(1)
        .mount(&server)
        .await;
    let client = ModelClient::qwen(QwenConfig {
        api_key: "test-key".to_string(),
        base_url: server.uri(),
        model: "qwen-plus".to_string(),
    })
    .expect("fixture configuration should be valid");
    let schema =
        OutputSchema::new(json!({ "type": "object" })).expect("fixture schema should be valid");

    // Act
    let error = client
        .complete(ModelRequest::new("prompt", schema))
        .await
        .expect_err("provider failure should be returned");

    // Assert
    assert_eq!(error.error_type(), ModelErrorType::Provider);
    assert!(error.is_quota_exceeded());
    assert_eq!(error.retry_after(), None);
    assert_eq!(error.http_status(), Some(402));
}

#[cfg(all(feature = "providers-compat", feature = "providers-openai"))]
#[tokio::test]
async fn client_supports_dynamic_model_dispatch() {
    // Arrange
    let model: Box<dyn Model> = Box::new(
        ModelClient::qwen(QwenConfig {
            api_key: "test-key".to_string(),
            base_url: "https://example.com".to_string(),
            model: "qwen-plus".to_string(),
        })
        .expect("fixture configuration should be valid"),
    );
    let schema = OutputSchema::new(json!({ "type": "array" })).expect("schema should be valid");

    // Act
    let error = model
        .complete(ModelRequest::new("return a list", schema))
        .await
        .expect_err("Qwen should reject a non-object schema");

    // Assert
    assert!(matches!(error, ModelError::UnsupportedOutputSchema { .. }));
}

#[cfg(all(feature = "providers-compat", feature = "providers-openai"))]
#[test]
fn models_accept_text_and_reject_images_unless_they_opt_in() {
    // Arrange
    let text_only = ModelClient::qwen(QwenConfig {
        api_key: "test-key".to_string(),
        base_url: "https://example.com".to_string(),
        model: "qwen3-max".to_string(),
    })
    .expect("fixture configuration should be valid");
    let vision = ModelClient::qwen(QwenConfig {
        api_key: "test-key".to_string(),
        base_url: "https://example.com".to_string(),
        model: "qwen-vl-max".to_string(),
    })
    .expect("fixture configuration should be valid");
    let images = image_input("look", b"payload", "closely");

    // Act
    let default_text = ResponseOnlyModel.validate_input(&"text".into());
    let default_images = ResponseOnlyModel.validate_input(&images);
    let client_images = Model::validate_input(&text_only, &images);
    let vision_images = Model::validate_input(&vision, &images);

    // Assert
    assert!(default_text.is_ok());
    assert!(matches!(
        default_images,
        Err(ModelError::UnsupportedImageInput { .. })
    ));
    assert!(matches!(
        client_images,
        Err(ModelError::UnsupportedImageInput { .. })
    ));
    assert!(vision_images.is_ok());
}

#[test]
fn metadata_rejects_empty_provider() {
    // Arrange and Act
    let error =
        ModelMetadata::new("  ", "stub-large").expect_err("empty provider should be rejected");

    // Assert
    assert_eq!(error, ModelMetadataError::EmptyProvider);
    assert_eq!(error.to_string(), "model provider must not be empty");
}

#[test]
fn metadata_rejects_empty_model() {
    // Arrange and Act
    let error =
        ModelMetadata::new("stub_provider", "  ").expect_err("empty model should be rejected");

    // Assert
    assert_eq!(error, ModelMetadataError::EmptyModel);
    assert_eq!(error.to_string(), "model identifier must not be empty");
}

#[test]
fn request_contains_prompt_and_schema() {
    // Arrange
    let schema = OutputSchema::new(json!({ "type": "object" })).expect("schema should be valid");

    // Act
    let request = ModelRequest::new("hello", schema.clone());

    // Assert
    assert_eq!(request.prompt(), "hello");
    assert_eq!(request.schema(), Some(&schema));
    assert_eq!(request.tools(), []);
}

#[test]
fn request_uses_provider_neutral_reasoning_effort_names() {
    // Arrange
    let schema = OutputSchema::new(json!({ "type": "object" })).expect("schema should be valid");
    let names = ["low", "medium", "high", "xhigh", "max"];

    // Act
    let request =
        ModelRequest::new("hello", schema).with_model_reasoning_effort(ReasoningEffort::High);
    let serialized = ReasoningEffort::ALL
        .iter()
        .map(|effort| serde_json::to_value(effort).expect("effort should serialize"))
        .collect::<Vec<_>>();

    // Assert
    assert_eq!(
        request.model_reasoning_effort(),
        Some(ReasoningEffort::High)
    );
    assert_eq!(
        serialized,
        names.map(|name| serde_json::Value::String(name.to_string()))
    );
    assert_eq!(ReasoningEffort::default(), ReasoningEffort::High);
    assert_eq!(ReasoningEffort::ALL.map(ReasoningEffort::as_str), names);
}

#[test]
fn request_explicitly_advertises_read() {
    // Arrange
    let schema = OutputSchema::new(json!({ "type": "object" })).expect("schema should be valid");

    // Act
    let request = ModelRequest::new("hello", schema).with_tool(tool::ToolDefinition::read());

    // Assert
    assert_eq!(request.tools(), &[tool::ToolDefinition::read()]);
    assert!(request.advertises_tool("read"));
    assert!(!request.advertises_tool("write"));
}

#[test]
fn request_deduplicates_native_tools() {
    // Arrange
    let schema = OutputSchema::new(json!({ "type": "object" })).expect("schema should be valid");

    // Act
    let request = ModelRequest::new("hello", schema)
        .with_tool(tool::ToolDefinition::read())
        .with_tool(tool::ToolDefinition::read());

    // Assert
    assert_eq!(request.tools(), &[tool::ToolDefinition::read()]);
}

#[test]
fn response_exposes_a_text_answer_only_for_text() {
    // Arrange
    let text = ModelResponse::Text("Ada".into());
    let output = ModelResponse::Output(json!({ "name": "Ada" }));
    let call = ModelResponse::ToolCall(
        ToolCall::from_json("call".into(), "read", r#"{"path":"a.txt"}"#, None).expect("call"),
    );

    // Act
    let answers = [text.text(), output.text(), call.text()];

    // Assert
    assert_eq!(answers, [Some("Ada"), None, None]);
    assert_eq!(call.call().map(ToolCall::id), Some("call"));
    assert!(text.call().is_none());
}

#[test]
fn a_truncated_response_exposes_only_what_it_got_to_and_no_runnable_call() {
    // Arrange
    let call = ToolCall::from_json("call".into(), "write", "{}", None).expect("call");
    let truncated = TruncatedResponse::new("max_tokens", "Writ").with_calls(vec![call]);
    let response = ModelResponse::Truncated(truncated.clone());
    let output = ModelResponse::Output(json!({}));

    // Act
    let accessors = (
        response.output(),
        response.text(),
        response.call(),
        response.calls(),
    );

    // Assert
    assert_eq!(accessors, (None, None, None, &[][..]));
    assert_eq!(response.truncated(), Some(&truncated));
    assert_eq!(output.truncated(), None);
    assert_eq!(truncated.reason(), "max_tokens");
    assert_eq!(truncated.text(), "Writ");
    assert_eq!(truncated.calls()[0].id(), "call");
}

#[test]
fn final_output_records_its_reasoning_beside_the_answer() {
    // Arrange
    let mut request = test_request();

    // Act
    request.record_output_with_reasoning("{}".into(), Some("thought".into()));
    request.record_output_with_reasoning("{}".into(), None);

    // Assert
    assert!(matches!(
        &request.messages()[request.messages().len() - 2..],
        [
            ModelMessage::AssistantReasoning {
                content,
                reasoning_content,
            },
            ModelMessage::Assistant(plain),
        ] if content == "{}" && reasoning_content == "thought" && plain == "{}"
    ));
}

#[test]
fn response_exposes_terminal_output() {
    // Arrange
    let value = json!({ "name": "Ada" });

    // Act
    let response = ModelResponse::Output(value.clone());

    // Assert
    assert_eq!(response.output(), Some(&value));
    assert!(response.call().is_none());
    assert_eq!(response.calls(), []);
}

#[test]
fn response_exposes_multiple_tool_calls() {
    // Arrange
    let calls = vec![
        tool::ToolCall::read(
            "call_one".to_string(),
            serde_json::from_value(json!({"path": "Cargo.toml"}))
                .expect("read arguments should be valid"),
            None,
        ),
        tool::ToolCall::read(
            "call_two".to_string(),
            serde_json::from_value(json!({"path": "README.md"}))
                .expect("read arguments should be valid"),
            None,
        ),
    ];

    // Act
    let response = ModelResponse::ToolCalls(calls);

    // Assert
    assert!(response.output().is_none());
    assert!(response.call().is_none());
    assert_eq!(
        response
            .calls()
            .iter()
            .map(tool::ToolCall::id)
            .collect::<Vec<_>>(),
        ["call_one", "call_two"]
    );
}

#[test]
fn batched_tool_message_retained_bytes_sums_each_call() {
    // Arrange
    let calls = vec![
        tool::ToolCall::read(
            "call_manifest".to_string(),
            serde_json::from_value(json!({"path": "Cargo.toml"}))
                .expect("read arguments should be valid"),
            Some("reasoning".to_string()),
        )
        .with_assistant_text(Some("notes".to_string()))
        .and_then(|call| {
            call.with_thought_signature(Some(ag_router::ThoughtSignature::new(
                "gemini",
                "gemini-3-flash",
                "0a1b2c",
                "signature",
            )))
        })
        .and_then(|call| {
            call.with_reasoning_details(Some(ag_router::ReasoningDetails::new(
                "openrouter",
                "google/gemini-3-flash",
                "0a1b2c",
                json!([{"data": "enc"}]),
            )))
        })
        .expect("bounded text, signature, and reasoning state"),
        tool::ToolCall::read(
            "call_readme".to_string(),
            serde_json::from_value(json!({"path": "README.md"}))
                .expect("read arguments should be valid"),
            None,
        ),
    ];
    let single = ModelMessage::AssistantToolCall(calls[0].clone());
    let message = ModelMessage::AssistantToolCalls(calls);
    let first = "call_manifest".len()
        + "read".len()
        + r#"{"path":"Cargo.toml"}"#.len()
        + "reasoning".len()
        + "notes".len()
        + "signature".len()
        + r#"[{"data":"enc"}]"#.len();
    let expected = first + "call_readme".len() + "read".len() + r#"{"path":"README.md"}"#.len();

    // Act
    let retained_bytes = message.retained_bytes();

    // Assert
    assert_eq!(retained_bytes, expected);
    assert_eq!(single.retained_bytes(), first);
}

#[test]
fn completion_exposes_normalized_metadata_and_response() {
    // Arrange
    let usage = CompletionUsage::default()
        .with_cache_hit_tokens(Some(5))
        .with_cache_miss_tokens(Some(8))
        .with_input_tokens(Some(13))
        .with_output_tokens(Some(21))
        .with_reasoning_tokens(Some(3))
        .with_total_tokens(Some(34));
    let metadata = CompletionMetadata::new("stop")
        .with_response_id(Some("response-1".to_string()))
        .with_response_model(Some("provider-model".to_string()))
        .with_system_fingerprint(Some("fingerprint-1".to_string()))
        .with_usage(Some(usage));
    let response = ModelResponse::Output(json!({ "name": "Ada" }));
    let completion = ModelCompletion::new(metadata, response.clone());

    // Act
    let completion_metadata = completion
        .metadata()
        .expect("completion should include metadata");
    let completion_response = completion.response();

    // Assert
    assert_eq!(completion_metadata.finish_reason(), "stop");
    assert_eq!(completion_metadata.response_id(), Some("response-1"));
    assert_eq!(completion_metadata.response_model(), Some("provider-model"));
    assert_eq!(
        completion_metadata.system_fingerprint(),
        Some("fingerprint-1")
    );
    assert_eq!(completion_metadata.usage(), Some(&usage));
    assert_eq!(usage.cache_hit_tokens(), Some(5));
    assert_eq!(usage.cache_miss_tokens(), Some(8));
    assert_eq!(usage.input_tokens(), Some(13));
    assert_eq!(usage.output_tokens(), Some(21));
    assert_eq!(usage.reasoning_tokens(), Some(3));
    assert_eq!(usage.total_tokens(), Some(34));
    assert_eq!(completion_response, &response);
    assert_eq!(completion.into_response(), response);
}

#[test]
fn completion_metadata_preserves_absent_provider_fields() {
    // Arrange
    let metadata = CompletionMetadata::new("stop");

    // Act and Assert
    assert_eq!(metadata.response_id(), None);
    assert_eq!(metadata.response_model(), None);
    assert_eq!(metadata.system_fingerprint(), None);
    assert_eq!(metadata.usage(), None);
}

#[test]
fn response_debug_redacts_provider_reasoning() {
    // Arrange
    let secret_reasoning = "private reasoning from repository context";
    let arguments = serde_json::from_value::<ReadArguments>(json!({
        "path": "Cargo.toml"
    }))
    .expect("read arguments should be valid");
    let response = ModelResponse::ToolCall(ToolCall::read(
        "call_read".to_string(),
        arguments,
        Some(secret_reasoning.to_string()),
    ));

    // Act
    let debug_output = format!("{response:?}");

    // Assert
    assert_eq!(response.calls()[0].id(), "call_read");
    assert!(debug_output.contains("call_read"));
    assert!(debug_output.contains("[REDACTED]"));
    assert!(!debug_output.contains(secret_reasoning));
}

#[test]
fn invalid_response_error_has_user_facing_message() {
    // Arrange and Act
    let message = ModelError::InvalidResponse.to_string();

    // Assert
    assert_eq!(message, "model returned no response content");
}

#[test]
fn incomplete_response_error_includes_reason_and_tail() {
    // Arrange and Act
    let message = ModelError::IncompleteResponse {
        reason: "length".to_string(),
        tail: None,
    }
    .to_string();
    let with_tail = ModelError::IncompleteResponse {
        reason: "max_tokens".to_string(),
        tail: Some("...loop loop".to_string()),
    }
    .to_string();

    // Assert
    assert_eq!(message, "model response is incomplete: length");
    assert_eq!(
        with_tail,
        "model response is incomplete: max_tokens; it ended with \"...loop loop\""
    );
}

#[test]
fn request_error_includes_source_message() {
    // Arrange
    let source = io::Error::other("connection refused");

    // Act
    let message = ModelError::request(source).to_string();

    // Assert
    assert_eq!(message, "model request failed: connection refused");
}

#[test]
fn classifies_unsupported_image_input_with_stable_telemetry_value() {
    // Arrange
    let error = ModelError::UnsupportedImageInput {
        reason: "text-only configuration".to_string(),
    };

    // Act / Assert
    assert_eq!(error.error_type(), ModelErrorType::UnsupportedInput);
    assert!(error.http_status().is_none());
    assert_eq!(
        ModelErrorType::UnsupportedInput.as_str(),
        "unsupported_input"
    );
}

#[test]
fn classifies_model_errors_with_stable_telemetry_values() {
    // Arrange
    let errors = [
        (
            ModelError::request(io::Error::other("request")),
            ModelErrorType::Request,
        ),
        (ModelError::InvalidResponse, ModelErrorType::InvalidResponse),
        (
            ModelError::IncompleteResponse {
                reason: "length".to_string(),
                tail: None,
            },
            ModelErrorType::InvalidResponse,
        ),
        (
            ModelError::ResponseBodyTooLarge,
            ModelErrorType::ResponseTooLarge,
        ),
        (
            ModelError::ResponseContentTooLarge,
            ModelErrorType::ResponseTooLarge,
        ),
        (ModelError::RepetitiveOutput, ModelErrorType::InvalidOutput),
        (
            ModelError::UnsupportedOutputSchema {
                reason: "object required".to_string(),
            },
            ModelErrorType::UnsupportedOutput,
        ),
        (
            ModelError::InvalidJson {
                reason: "invalid".to_string(),
            },
            ModelErrorType::InvalidOutput,
        ),
        (
            ModelError::SchemaViolation {
                path: "$".to_string(),
                reason: "invalid".to_string(),
            },
            ModelErrorType::InvalidOutput,
        ),
        (ModelError::MissingToolCall, ModelErrorType::InvalidToolCall),
        (
            ModelError::MultipleToolCalls,
            ModelErrorType::InvalidToolCall,
        ),
        (
            ModelError::TerminalResponseWithToolCalls,
            ModelErrorType::InvalidToolCall,
        ),
        (
            ModelError::UnsupportedToolType {
                kind: "custom".to_string(),
            },
            ModelErrorType::InvalidToolCall,
        ),
        (
            ModelError::UnsupportedToolName {
                name: "write".to_string(),
            },
            ModelErrorType::InvalidToolCall,
        ),
        (
            ModelError::InvalidToolArguments {
                reason: "invalid".to_string(),
            },
            ModelErrorType::InvalidToolCall,
        ),
    ];

    // Act
    let classifications =
        errors.map(|(error, expected)| (error.error_type(), expected, error.http_status()));

    // Assert
    assert!(
        classifications
            .into_iter()
            .all(|(actual, expected, status)| actual == expected && status.is_none())
    );
    assert_eq!(ModelErrorType::Request.as_str(), "request_error");
    assert_eq!(ModelErrorType::Transport.as_str(), "transport_error");
    assert_eq!(ModelErrorType::Provider.as_str(), "provider_error");
    assert_eq!(ModelErrorType::ContextOverflow.as_str(), "context_overflow");
    assert_eq!(
        ModelErrorType::InvalidProviderResponse.as_str(),
        "invalid_provider_response"
    );
    assert_eq!(ModelErrorType::InvalidResponse.as_str(), "invalid_response");
    assert_eq!(
        ModelErrorType::UnsupportedOutput.as_str(),
        "unsupported_output"
    );

    assert_eq!(
        ModelErrorType::ResponseTooLarge.as_str(),
        "response_too_large"
    );
    assert_eq!(ModelErrorType::InvalidOutput.as_str(), "invalid_output");
    assert_eq!(
        ModelErrorType::InvalidToolCall.as_str(),
        "invalid_tool_call"
    );
}

#[test]
fn classifies_duplicate_tool_call_id_as_invalid_tool_call() {
    // Arrange
    let error = ModelError::DuplicateToolCallId {
        id: "duplicate_call".to_string(),
    };

    // Act
    let error_type = error.error_type();

    // Assert
    assert_eq!(error_type, ModelErrorType::InvalidToolCall);
    assert_eq!(error.http_status(), None);
}

#[test]
fn classified_request_retains_source_type_and_status() {
    // Arrange
    let error = ModelError::classified_request(
        ModelErrorType::Transport,
        ProviderStatus {
            http_status: Some(503),
            ..ProviderStatus::default()
        },
        io::Error::other("connection reset").into(),
    );

    // Act
    let source = std::error::Error::source(&error)
        .and_then(std::error::Error::source)
        .expect("classified request should retain its original source");

    // Assert
    assert_eq!(error.error_type(), ModelErrorType::Transport);
    assert_eq!(error.http_status(), Some(503));
    assert_eq!(source.to_string(), "connection reset");
}

#[test]
fn unsupported_schema_error_includes_reason() {
    // Arrange and Act
    let message = ModelError::UnsupportedOutputSchema {
        reason: "top-level object required".to_string(),
    }
    .to_string();

    // Assert
    assert_eq!(
        message,
        "provider cannot satisfy this output schema: top-level object required"
    );
}

#[test]
fn oversized_response_body_error_has_user_facing_message() {
    // Arrange and Act
    let message = ModelError::ResponseBodyTooLarge.to_string();

    // Assert
    assert_eq!(message, "model response body exceeds the size limit");
}

#[test]
fn converts_invalid_json_error() {
    // Arrange
    let error = OutputValidationError::InvalidJson("expected value".to_string());

    // Act
    let error = ModelError::from_validation(error);

    // Assert
    assert_eq!(
        error.to_string(),
        "model returned invalid JSON: expected value"
    );
}

#[test]
fn converts_schema_violation_error() {
    // Arrange
    let error = OutputValidationError::SchemaViolation {
        path: "/name".to_string(),
        reason: "wrong type".to_string(),
    };

    // Act
    let error = ModelError::from_validation(error);

    // Assert
    assert_eq!(
        error.to_string(),
        "model output violates the schema at /name: wrong type"
    );
}

#[test]
fn converts_oversized_content_error() {
    // Arrange and Act
    let error = ModelError::from_validation(OutputValidationError::TooLarge);

    // Assert
    assert_eq!(
        error.to_string(),
        "model response content exceeds the size limit"
    );
}

#[cfg(all(feature = "providers-compat", feature = "providers-openai"))]
#[test]
fn routed_request_preserves_image_batch_cache_key_and_all_reasoning_efforts() {
    // Arrange
    let client = ModelClient::kimi(KimiConfig {
        api_key: "test-key".to_string(),
        base_url: "https://example.com/v1".to_string(),
        model: "kimi-k3".to_string(),
    })
    .expect("valid model identity");
    let schema = OutputSchema::new(json!({"type":"object"})).expect("valid schema");
    let image =
        ImageContent::new(ImageMediaType::Jpeg, vec![0xFF, 0xD8, 0xFF, 0xE0]).expect("valid JPEG");
    let original_image_bytes = image.bytes().as_ptr();
    let input = TurnInput::from_blocks(vec![
        InputBlock::Text("describe".to_string()),
        InputBlock::Image(image),
    ])
    .expect("valid input");
    let call = ToolCall::read(
        "call-1".to_string(),
        serde_json::from_value(json!({"path":"Cargo.toml"})).expect("valid read arguments"),
        Some("provider thought".to_string()),
    );
    let history = vec![
        ModelMessage::UserInput(input),
        ModelMessage::AssistantToolCalls(vec![call]),
        ModelMessage::ToolResult {
            call_id: "call-1".to_string(),
            content: "done".to_string(),
            name: "read".to_string(),
        },
    ];
    let efforts = [
        (ReasoningEffort::Low, ag_router::ReasoningEffort::Low),
        (ReasoningEffort::Medium, ag_router::ReasoningEffort::Medium),
        (ReasoningEffort::High, ag_router::ReasoningEffort::High),
        (ReasoningEffort::XHigh, ag_router::ReasoningEffort::XHigh),
        (ReasoningEffort::Max, ag_router::ReasoningEffort::Max),
    ];

    // Act / Assert
    for (effort, expected) in efforts {
        let request = ModelRequest::with_history(history.clone(), "follow up", schema.clone())
            .with_model_reasoning_effort(effort)
            .with_tool(tool::ToolDefinition::read())
            .with_cache_key("session-key".to_string());
        let routed = client
            .to_router_request(&request)
            .expect("valid history must route");
        assert_eq!(routed.options.reasoning_effort, Some(expected));
        assert_eq!(
            routed.options.prompt_cache_key.as_deref(),
            Some("session-key")
        );
        assert!(matches!(
            routed.messages()[0],
            ag_router::ModelMessage::UserInput(_)
        ));
        assert!(matches!(
            &routed.messages()[0],
            ag_router::ModelMessage::UserInput(input)
                if matches!(&input.blocks()[1], ag_router::InputBlock::Image(image)
                    if std::ptr::eq(image.bytes().as_ptr(), original_image_bytes))
        ));
        assert!(matches!(
            routed.messages()[1],
            ag_router::ModelMessage::AssistantToolCalls(_)
        ));
        assert!(matches!(
            routed.messages()[2],
            ag_router::ModelMessage::ToolResult { .. }
        ));
        assert_eq!(routed.tools()[0].name(), "read");
    }
}

#[cfg(all(feature = "providers-compat", feature = "providers-openai"))]
#[test]
fn continued_requests_route_the_schema_their_conversation_used() {
    // Arrange
    let qwen = ModelClient::qwen(QwenConfig {
        api_key: "test-key".to_string(),
        base_url: "https://example.com/v1".to_string(),
        model: "qwen3.8-max".to_string(),
    })
    .expect("valid model identity");
    let muse = ModelClient::muse(MuseConfig {
        api_key: "test-key".to_string(),
        base_url: "https://example.com/v1".to_string(),
        model: "muse-spark-1.3".to_string(),
    })
    .expect("valid model identity");
    let turn_schema = OutputSchema::new(json!({"type":"object"})).expect("valid schema");
    let summary_schema =
        OutputSchema::new(json!({"type":"object","required":["context"]})).expect("valid schema");
    let turn = ModelRequest::new("list the files", turn_schema.clone());

    // Act
    let continued = turn.continued_with(
        ModelMessage::User("summarize".to_string()),
        summary_schema.clone(),
    );
    let again = continued.continued_with(
        ModelMessage::User("summarize again".to_string()),
        summary_schema.clone(),
    );
    let routed = qwen
        .to_router_request(&continued)
        .expect("continued request routes");
    let plain = qwen.to_router_request(&turn).expect("turn request routes");

    // Assert
    assert!(Model::keeps_prefix_across_schemas(&qwen));
    assert!(!Model::keeps_prefix_across_schemas(&muse));
    assert_eq!(continued.prefix_schema(), Some(&turn_schema));
    assert_eq!(again.prefix_schema(), Some(&turn_schema));
    assert_eq!(again.messages().len(), 3);
    assert_eq!(routed.options.prefix_schema, Some(turn_schema));
    assert_eq!(routed.schema(), Some(&summary_schema));
    assert_eq!(plain.options.prefix_schema, None);
}

#[cfg(all(feature = "providers-compat", feature = "providers-openai"))]
#[test]
fn routed_request_preserves_system_and_assistant_history() {
    // Arrange
    let client = ModelClient::qwen(QwenConfig {
        api_key: "test-key".to_string(),
        base_url: "https://example.com/v1".to_string(),
        model: "qwen-plus".to_string(),
    })
    .expect("valid model identity");
    let request = test_request().with_fitted_messages(vec![
        ModelMessage::System("instructions".to_string()),
        ModelMessage::User("question".to_string()),
        ModelMessage::Assistant("answer".to_string()),
    ]);

    // Act
    let routed = client
        .to_router_request(&request)
        .expect("history request routes");

    // Assert
    assert_eq!(
        routed.messages(),
        [
            ag_router::ModelMessage::System("instructions".to_string()),
            ag_router::ModelMessage::User("question".to_string()),
            ag_router::ModelMessage::Assistant("answer".to_string()),
        ]
    );
}

#[cfg(all(feature = "providers-compat", feature = "providers-openai"))]
#[tokio::test]
async fn routed_request_rejects_invalid_replayed_tool_call_before_network() {
    // Arrange
    let client = ModelClient::kimi(KimiConfig {
        api_key: "test-key".to_string(),
        base_url: "https://example.com/v1".to_string(),
        model: "kimi-k3".to_string(),
    })
    .expect("valid model identity");
    let schema = OutputSchema::new(json!({"type":"object"})).expect("valid schema");
    let call = ToolCall::read(
        " ".to_string(),
        serde_json::from_value(json!({"path":"Cargo.toml"})).expect("valid read arguments"),
        None,
    );
    let request = ModelRequest::with_history(
        vec![ModelMessage::AssistantToolCall(call)],
        "follow up",
        schema,
    );

    // Act
    let error = client
        .complete(request)
        .await
        .expect_err("invalid call ID must fail");

    // Assert
    assert!(matches!(error, ModelError::InvalidToolCallId));
}

#[cfg(all(
    feature = "providers-compat",
    feature = "providers-openai",
    feature = "sqlite"
))]
#[tokio::test]
async fn routed_request_rejects_persisted_input_above_current_image_limit() {
    // Arrange
    let client = ModelClient::muse(MuseConfig {
        api_key: "test-key".to_string(),
        base_url: "https://example.com/v1".to_string(),
        model: "muse-spark-1.3".to_string(),
    })
    .expect("valid model identity");
    let blocks = vec![
        json!({
            "kind":"image", "media_type":"image/png", "bytes":"iVBORw0KGgo="
        });
        TurnInput::MAX_IMAGES + 1
    ];
    let stored: StoredTurnInput = serde_json::from_value(json!({
        "version":1, "blocks":blocks
    }))
    .expect("valid stored input");
    let input = stored
        .into_input()
        .expect("valid historical image signatures");
    let schema = OutputSchema::new(json!({"type":"object"})).expect("valid schema");
    let request =
        ModelRequest::with_history(vec![ModelMessage::UserInput(input)], "follow up", schema);

    // Act
    let error = client
        .complete(request)
        .await
        .expect_err("replayed image count must fail");

    // Assert
    assert_eq!(error.error_type(), ModelErrorType::Request);
}

#[cfg(all(feature = "providers-compat", feature = "providers-openai"))]
#[tokio::test]
async fn routed_request_rejects_persisted_image_above_current_per_image_limit() {
    // Arrange
    let client = ModelClient::muse(MuseConfig {
        api_key: "test-key".to_string(),
        base_url: "https://example.com/v1".to_string(),
        model: "muse-spark-1.3".to_string(),
    })
    .expect("valid model identity");
    let mut bytes = vec![0; ImageContent::MAX_BYTES + 1];
    bytes[..8].copy_from_slice(&[0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A]);
    let image = ImageContent::from_persisted(ImageMediaType::Png, bytes)
        .expect("persisted image signature should be valid");
    let input = TurnInput::from_blocks(vec![InputBlock::Image(image)])
        .expect("historical input should fit aggregate bounds");
    let schema = OutputSchema::new(json!({"type":"object"})).expect("valid schema");
    let request =
        ModelRequest::with_history(vec![ModelMessage::UserInput(input)], "follow up", schema);

    // Act
    let error = client
        .complete(request)
        .await
        .expect_err("oversized replayed image must fail");

    // Assert
    assert_eq!(error.error_type(), ModelErrorType::Request);
}

#[cfg(all(feature = "providers-compat", feature = "providers-openai"))]
#[test]
fn maps_router_request_and_duplicate_call_errors() {
    // Arrange / Act
    let request = ModelClient::from_router_error(ag_router::ModelError::InvalidModelId);
    let duplicate = ModelClient::from_router_error(ag_router::ModelError::DuplicateToolCallId {
        id: "call-1".to_string(),
    });
    let repetitive = ModelClient::from_router_error(ag_router::ModelError::RepetitiveOutput);

    // Assert
    assert!(matches!(repetitive, ModelError::RepetitiveOutput));
    assert_eq!(request.error_type(), ModelErrorType::Request);
    assert!(matches!(duplicate, ModelError::DuplicateToolCallId { id } if id == "call-1"));
}

#[cfg(all(feature = "providers-compat", feature = "providers-openai"))]
#[tokio::test]
async fn classifies_router_transport_failure() {
    // Arrange
    let client = ModelClient::muse(MuseConfig {
        api_key: "test-key".to_string(),
        // Nothing listens on the discard port, so the connection is refused.
        base_url: "http://127.0.0.1:9/v1".to_string(),
        model: "muse-spark-1.3".to_string(),
    })
    .expect("valid model identity");
    let schema = OutputSchema::new(json!({"type":"object"})).expect("valid schema");

    // Act
    let error = client
        .complete(ModelRequest::new("hello", schema))
        .await
        .expect_err("a refused connection must fail transport");

    // Assert
    assert_eq!(error.error_type(), ModelErrorType::Transport);
}

#[cfg(all(feature = "providers-compat", feature = "providers-openai"))]
#[test]
fn clients_declare_the_cataloged_profile_of_their_model() {
    // Arrange
    let openai = ModelClient::openai(OpenAiConfig {
        api_key: "test-key".to_string(),
        base_url: "https://api.openai.test/v1".to_string(),
        model: GPT_6_LUNA.to_string(),
    })
    .expect("valid model identity");
    let chatgpt = ModelClient::chatgpt(ChatGptConfig {
        auth_file: PathBuf::from("auth.json"),
        base_url: "https://chatgpt.test/v1".to_string(),
        model: CHATGPT_GPT_6_SOL.to_string(),
    })
    .expect("valid model identity");
    let qwen = ModelClient::qwen(QwenConfig {
        api_key: "test-key".to_string(),
        base_url: "https://dashscope.test/v1".to_string(),
        model: QWEN3_8_FLASH.to_string(),
    })
    .expect("valid model identity");
    let kimi = ModelClient::kimi(KimiConfig {
        api_key: "test-key".to_string(),
        base_url: "https://kimi.test/v1".to_string(),
        model: KIMI_K3.to_string(),
    })
    .expect("valid model identity");

    // Act
    let profiles = [&openai, &chatgpt, &qwen, &kimi].map(Model::profile);

    // Assert
    assert_eq!(
        profiles,
        [
            provider::openai_profile(GPT_6_LUNA),
            provider::chatgpt_profile(CHATGPT_GPT_6_SOL),
            provider::qwen_profile(QWEN3_8_FLASH),
            provider::kimi_profile(KIMI_K3),
        ]
    );
    assert!(profiles.iter().all(Option::is_some));
}

#[cfg(any(feature = "providers-compat", feature = "providers-openai"))]
#[test]
fn reasoning_messages_route_with_their_answer_and_reasoning() {
    // Arrange
    let message = ModelMessage::AssistantReasoning {
        content: "answer".to_string(),
        reasoning_content: "reasoning".to_string(),
    };

    // Act
    let routed = super::ModelClient::to_router_message(&message).expect("routed message");

    // Assert
    assert_eq!(
        routed,
        ag_router::ModelMessage::AssistantReasoning {
            content: "answer".to_string(),
            reasoning_content: "reasoning".to_string(),
        }
    );
}

#[cfg(any(feature = "providers-compat", feature = "providers-openai"))]
#[test]
fn tool_calls_carry_their_thought_signature_and_reasoning_details_to_and_from_the_router() {
    // Arrange
    let signature = ag_router::ThoughtSignature::new("gemini", "gemini-3-flash", "0a1b2c", "sig-a");
    let details = ag_router::ReasoningDetails::new(
        "gemini",
        "gemini-3-flash",
        "0a1b2c",
        json!([{"type": "reasoning.encrypted", "data": "enc-a"}]),
    );
    let routed_call = ag_router::ToolCall::from_json(
        "call_read".to_string(),
        "read",
        r#"{"path":"Cargo.toml"}"#,
        None,
    )
    .and_then(|call| call.with_thought_signature(Some(signature.clone())))
    .and_then(|call| call.with_reasoning_details(Some(details.clone())))
    .expect("signed router call");

    // Act
    let completion = super::ModelClient::from_router_completion(ag_router::Completion::ToolCalls {
        calls: vec![routed_call.clone()],
        metadata: CompletionMetadata::new("tool_calls"),
    })
    .expect("tool calls map");
    let call = completion.response().call().expect("one call").clone();
    let routed = super::ModelClient::to_router_message(&ModelMessage::AssistantToolCall(call))
        .expect("routed message");

    // Assert
    assert_eq!(
        completion
            .response()
            .call()
            .and_then(tool::ToolCall::thought_signature),
        Some(&signature)
    );
    assert_eq!(
        completion
            .response()
            .call()
            .and_then(tool::ToolCall::reasoning_details),
        Some(&details)
    );
    assert_eq!(
        routed,
        ag_router::ModelMessage::AssistantToolCall(routed_call)
    );
}

#[cfg(any(feature = "providers-compat", feature = "providers-openai"))]
#[test]
fn retry_kinds_report_the_failure_kind_their_final_error_would() {
    // Arrange
    let cases = [
        (
            ag_router::RetryKind::RateLimited,
            crate::ErrorKind::RateLimited,
        ),
        (
            ag_router::RetryKind::ServerError,
            crate::ErrorKind::Overloaded,
        ),
        (
            ag_router::RetryKind::Overloaded,
            crate::ErrorKind::Overloaded,
        ),
        (
            ag_router::RetryKind::Connection,
            crate::ErrorKind::Transport,
        ),
    ];

    for (kind, expected) in cases {
        // Act
        let reported = RetryEvents::error_kind(kind);

        // Assert
        assert_eq!(reported, expected, "{kind:?}");
    }
}

#[cfg(all(feature = "providers-compat", feature = "providers-openai"))]
#[tokio::test]
async fn deltas_of_a_request_without_streamed_items_are_dropped() {
    // Arrange
    let (sink, mut stream) = EventSink::channel(RunId::generate());
    let deltas = DeltaEvents {
        sink: Arc::clone(&sink),
        streamed: None,
    };

    // Act
    ag_router::DeltaObserver::delta(&deltas, ag_router::ResponseDelta::Text("a".to_string())).await;
    drop((deltas, sink));

    // Assert
    let next = std::future::poll_fn(|context| {
        futures_core::Stream::poll_next(std::pin::Pin::new(&mut stream), context)
    })
    .await;
    assert_eq!(next, None);
}

/// Marks the re-run of a test in a process with no CA certificates.
#[cfg(all(target_os = "linux", feature = "providers-compat"))]
const WITHOUT_CA_ROOTS: &str = "AG_HARNESS_TEST_WITHOUT_CA_ROOTS";

/// Builds a client where the system provides no CA certificate, as in a
/// container image built `FROM scratch`: construction fails with a
/// configuration error rather than panicking. The system's roots load
/// before any client exists, so the check runs in a child process whose
/// certificate locations hold none.
#[cfg(all(target_os = "linux", feature = "providers-compat"))]
#[test]
fn a_client_without_ca_roots_fails_construction_with_a_configuration_error() {
    let test =
        "model::tests::a_client_without_ca_roots_fails_construction_with_a_configuration_error";
    if std::env::var_os(WITHOUT_CA_ROOTS).is_some() {
        // Arrange / Act
        let error = super::ModelClient::deepseek(DeepSeekConfig {
            api_key: "test-key".to_string(),
            base_url: "https://example.com".to_string(),
            model: "deepseek-chat".to_string(),
        })
        .err()
        .expect("a client without CA roots fails construction");

        // Assert
        assert!(
            matches!(&error, ModelMetadataError::HttpClient { reason }
                if reason.contains("No CA certificates were loaded")),
            "{error}"
        );
        assert_eq!(HarnessError::from(error).kind(), ErrorKind::Config);
        let local = ModelProvider::OpenAiCompatible
            .local_server(|_| Err(std::env::VarError::NotPresent))
            .err()
            .expect("a local server without CA roots fails construction");
        assert!(
            matches!(local, ModelConfigurationError::Metadata(_)),
            "{local}"
        );

        return;
    }
    let empty = tempfile::tempdir().expect("empty certificate directory");

    // Act
    let output = std::process::Command::new(std::env::current_exe().expect("test binary"))
        .args([test, "--exact", "--nocapture", "--test-threads=1"])
        .env(WITHOUT_CA_ROOTS, "1")
        .env("SSL_CERT_FILE", "/dev/null")
        .env("SSL_CERT_DIR", empty.path())
        .output()
        .expect("test binary runs");

    // Assert
    let report = String::from_utf8_lossy(&output.stdout);
    assert!(
        output.status.success() && report.contains("1 passed"),
        "{report}{}",
        String::from_utf8_lossy(&output.stderr)
    );
}
