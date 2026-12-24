//! Unit tests for the Gemini provider: catalog limits, gateway model ids,
//! reasoning-effort mapping, streamed usage, and thought signatures replayed
//! across the steps of a tool turn.

use std::sync::Arc;

use serde_json::{Value, json};
use wiremock::matchers::{bearer_token, body_json, method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

use super::{GEMINI_4_CARBON, GEMINI_4_NEON, GeminiConfig, max_output_tokens, profile};
use crate::catalog::{ModelCatalog, Role};
use crate::harness::Harness;
use crate::model::{self, HeuristicContextEstimator, ReasoningEffort};
use crate::provider::ModelProvider;
use crate::run::RunRequest;
use crate::schema_contract::OutputSchema;
use crate::tool;

/// Schema instruction of a provider that states the schema in the prompt
/// and invites tool calls first.
const TOOL_AWARE_STRUCTURED_OUTPUT_INSTRUCTION: &str = concat!(
    "Before you answer, call any offered tool the task needs: never guess what a tool would ",
    "return. Only after the tool results give you what you need, reply with your final answer ",
    "as one JSON object that validates against this JSON Schema, with no Markdown fences or ",
    "other text.\n\nJSON Schema:\n",
);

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
        "content": format!("{TOOL_AWARE_STRUCTURED_OUTPUT_INSTRUCTION}{}", person_schema_value()),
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

fn gemini(server: &MockServer, model: &str) -> model::ModelClient {
    model::ModelClient::gemini(GeminiConfig {
        api_key: "test-key".to_string(),
        base_url: server.uri(),
        model: model.to_string(),
    })
    .expect("fixture configuration should be valid")
}

/// Returns a streamed Chat Completions body of `chunks`, each one event,
/// closed by `[DONE]`.
fn stream(chunks: &[Value]) -> ResponseTemplate {
    let mut body = String::new();
    for chunk in chunks {
        body.push_str("data: ");
        body.push_str(&chunk.to_string());
        body.push_str("\n\n");
    }
    body.push_str("data: [DONE]\n\n");

    ResponseTemplate::new(200).set_body_raw(body, "text/event-stream")
}

/// Returns a streamed step that calls `read` on each of `paths`, signing
/// only the first call with `signature`, as Gemini signs a step.
fn signed_read_step(step: &str, paths: &[&str], signature: &str) -> ResponseTemplate {
    let mut chunks = paths
        .iter()
        .enumerate()
        .map(|(index, read_path)| {
            let mut call = json!({
                "index": index,
                "id": format!("call_{step}_{index}"),
                "type": "function",
                "function": {
                    "name": "read",
                    "arguments": json!({"path": read_path}).to_string()
                }
            });
            if index == 0 {
                call["extra_content"] = json!({"google": {"thought_signature": signature}});
            }

            json!({"choices": [{"index": 0, "delta": {"tool_calls": [call]}, "finish_reason": null}]})
        })
        .collect::<Vec<_>>();
    chunks.push(json!({"choices": [{"index": 0, "delta": {}, "finish_reason": "tool_calls"}]}));

    stream(&chunks)
}

/// Returns the wire form of the replayed call `call_{step}_{index}` reading
/// `read_path`, carrying `signature` when given.
fn replayed_call(step: &str, index: usize, read_path: &str, signature: Option<&str>) -> Value {
    let mut call = json!({
        "function": {
            "arguments": json!({"path": read_path}).to_string(),
            "name": "read"
        },
        "id": format!("call_{step}_{index}"),
        "type": "function"
    });
    if let Some(signature) = signature {
        call["extra_content"] = json!({"google": {"thought_signature": signature}});
    }

    call
}

/// Returns the tool result message answering `call_{step}_{index}`.
fn tool_result(step: &str, index: usize) -> Value {
    json!({
        "content": format!("result {step} {index}"),
        "role": "tool",
        "tool_call_id": format!("call_{step}_{index}")
    })
}

/// Returns the Gemini 4 Neon request body for a tool turn with `history`
/// after the prompt, at the `max` effort, which Neon takes as `xhigh`.
fn neon_tool_request(prompt: &str, history: &[Value]) -> Value {
    let mut messages = vec![system_message(), json!({"content": prompt, "role": "user"})];
    messages.extend_from_slice(history);

    json!({
        "stream": true,
        "stream_options": {"include_usage": true},
        "messages": messages,
        "model": "gemini-4-neon",
        "reasoning_effort": "xhigh",
        "tools": [read_tool_wire()]
    })
}

#[test]
fn declares_documented_window_and_output_limit_with_default_estimator() {
    // Arrange / Act
    let neon = profile(GEMINI_4_NEON).expect("Gemini 4 Neon profile");
    let carbon = profile(GEMINI_4_CARBON).expect("Gemini 4 Carbon profile");

    // Assert
    for declared in [neon, carbon] {
        assert_eq!(declared.context_window_tokens(), 1_048_576);
        assert!(declared.reserved_tokens() > 65_536);
        // No estimator is fitted to Gemini yet.
        assert_eq!(
            declared.estimator(),
            HeuristicContextEstimator::DEFAULT.with_output_schema_in_prompt()
        );
    }
    assert_eq!(max_output_tokens(GEMINI_4_NEON), Some(65_536));
    assert_eq!(max_output_tokens(GEMINI_4_CARBON), Some(65_536));
    assert_eq!(profile("gemini-3-flash"), None);
    assert_eq!(max_output_tokens("gemini-3-flash"), None);
    // A gateway such as OpenRouter names the same models with `google/`.
    for native in [GEMINI_4_NEON, GEMINI_4_CARBON] {
        let gateway = format!("google/{native}");
        assert_eq!(profile(&gateway), profile(native));
        assert_eq!(max_output_tokens(&gateway), Some(65_536));
    }
    assert_eq!(profile("google/gemini-3-flash"), None);
    assert_eq!(profile("vertex/gemini-4-neon"), None);
}

#[tokio::test]
async fn sends_a_cataloged_gateway_model_id_its_native_ids_turn_request() {
    // Arrange
    // OpenRouter names Gemini 4 Neon `google/gemini-4-neon`. Its catalog
    // entry drives the turn, so its request differs from the native id's
    // in the model name alone.
    let gateway_id = "google/gemini-4-neon";
    let prompt = "extract the name";
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/chat/completions"))
        .respond_with(stream(&[json!({"choices": [{
            "index": 0,
            "delta": {"content": r#"{"name":"Ada"}"#},
            "finish_reason": "stop"
        }]})]))
        .mount(&server)
        .await;

    for model_id in [gateway_id, GEMINI_4_NEON] {
        let spec = ModelProvider::Gemini
            .model_spec(model_id)
            .expect("the catalog lists the model");
        let id = spec.id().clone();
        let catalog = ModelCatalog::builder()
            .model(spec, Arc::new(gemini(&server, model_id)))
            .assign(Role::SMART, [id])
            .build()
            .expect("catalog should build");
        let harness = Harness::builder()
            .catalog(Arc::new(catalog))
            .model_reasoning_effort(ReasoningEffort::Max)
            .build()
            .expect("harness should build");
        let schema = OutputSchema::new(person_schema_value()).expect("schema should be valid");

        // Act
        let outcome = harness.run(RunRequest::new(prompt).output(schema)).await;
        outcome.result.expect("Gemini turn should succeed");
    }
    let bodies = server
        .received_requests()
        .await
        .expect("request recording should be enabled")
        .iter()
        .map(|received| serde_json::from_slice::<Value>(&received.body).expect("JSON body"))
        .collect::<Vec<_>>();

    // Assert
    let expected = |model_id: &str| {
        json!({
            "stream": true,
            "stream_options": {"include_usage": true},
            "max_tokens": 32_000,
            "messages": [system_message(), {"content": prompt, "role": "user"}],
            "model": model_id,
            "reasoning_effort": "xhigh",
            "response_format": {
                "type": "json_schema",
                "json_schema": {
                    "name": "ag_harness_output",
                    "schema": person_schema_value()
                }
            }
        })
    };
    assert_eq!(bodies, [expected(gateway_id), expected(GEMINI_4_NEON)]);
}

#[test]
fn rejects_empty_model_during_construction() {
    // Arrange
    let config = GeminiConfig {
        api_key: "test-key".to_string(),
        base_url: "https://example.com".to_string(),
        model: " ".to_string(),
    };

    // Act
    let error = model::ModelClient::gemini(config)
        .err()
        .expect("empty model configuration should be rejected");

    // Assert
    assert_eq!(error, model::ModelMetadataError::EmptyModel);
}

#[tokio::test]
async fn maps_each_effort_to_the_models_thinking_levels() {
    // Arrange
    // Gemini 4 Neon thinks up to `xhigh`, Gemini 4 Carbon up to `high`.
    let cases = [
        (GEMINI_4_NEON, ReasoningEffort::Low, "low"),
        (GEMINI_4_NEON, ReasoningEffort::Medium, "medium"),
        (GEMINI_4_NEON, ReasoningEffort::High, "high"),
        (GEMINI_4_NEON, ReasoningEffort::XHigh, "xhigh"),
        (GEMINI_4_NEON, ReasoningEffort::Max, "xhigh"),
        (GEMINI_4_CARBON, ReasoningEffort::Low, "low"),
        (GEMINI_4_CARBON, ReasoningEffort::Medium, "medium"),
        (GEMINI_4_CARBON, ReasoningEffort::High, "high"),
        (GEMINI_4_CARBON, ReasoningEffort::XHigh, "high"),
        (GEMINI_4_CARBON, ReasoningEffort::Max, "high"),
    ];
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/chat/completions"))
        .respond_with(stream(&[json!({"choices": [{
            "index": 0,
            "delta": {"content": r#"{"name":"Ada"}"#},
            "finish_reason": "stop"
        }]})]))
        .mount(&server)
        .await;

    for (model_id, effort, _) in cases {
        // Act
        gemini(&server, model_id)
            .complete(request("extract the name").with_model_reasoning_effort(effort))
            .await
            .expect("Gemini completion should decode");
    }
    let sent = server
        .received_requests()
        .await
        .expect("request recording should be enabled")
        .iter()
        .map(|received| {
            let body: Value = serde_json::from_slice(&received.body).expect("JSON body");

            (body["model"].clone(), body["reasoning_effort"].clone())
        })
        .collect::<Vec<_>>();

    // Assert
    let expected = cases
        .iter()
        .map(|(model_id, _, name)| (json!(model_id), json!(name)))
        .collect::<Vec<_>>();
    assert_eq!(sent, expected);
}

#[tokio::test]
async fn reads_streamed_usage_with_reasoning_and_cached_tokens() {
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
            "model": "gemini-4-carbon",
            "reasoning_effort": "medium",
            "response_format": {
                "type": "json_schema",
                "json_schema": {
                    "name": "ag_harness_output",
                    "schema": person_schema_value()
                }
            }
        })))
        .respond_with(stream(&[
            json!({"choices": [{"index": 0, "delta": {"role": "assistant", "content": "{\"name\":"}, "finish_reason": null}]}),
            json!({"choices": [{"index": 0, "delta": {"content": "\"Ada\"}"}, "finish_reason": "stop"}]}),
            // Usage arrives alone in the last chunk.
            json!({"choices": [], "model": "gemini-4-carbon", "usage": {
                "completion_tokens": 30,
                "completion_tokens_details": {"reasoning_tokens": 12},
                "prompt_tokens": 100,
                "prompt_tokens_details": {"cached_tokens": 64},
                "total_tokens": 130
            }}),
        ]))
        .expect(1)
        .mount(&server)
        .await;
    let model: Box<dyn model::Model> = Box::new(gemini(&server, GEMINI_4_CARBON));

    // Act
    let completion = model
        .complete(request(prompt).with_model_reasoning_effort(ReasoningEffort::Medium))
        .await
        .expect("Gemini completion should decode");
    let metadata = completion
        .metadata()
        .expect("Gemini completion should include metadata");
    let usage = metadata.usage().expect("Gemini usage should be retained");

    // Assert
    assert_eq!(
        completion.response().output(),
        Some(&json!({ "name": "Ada" }))
    );
    assert_eq!(usage.input_tokens(), Some(100));
    assert_eq!(usage.output_tokens(), Some(30));
    assert_eq!(usage.reasoning_tokens(), Some(12));
    assert_eq!(usage.cache_hit_tokens(), Some(64));
    assert_eq!(usage.total_tokens(), Some(130));
    assert!(!model.replays_reasoning_text());
    assert!(model.keeps_prefix_across_schemas());
}

#[tokio::test]
async fn replays_each_steps_thought_signature_through_a_multi_step_tool_turn() {
    // Arrange
    // The first step reads one file, the second two in parallel, signed only
    // on their first call; every later request replays both signatures on
    // the calls that carried them.
    let server = MockServer::start().await;
    let prompt = "inspect the manifests";
    let first_step = json!({
        "content": null,
        "role": "assistant",
        "tool_calls": [replayed_call("a", 0, "Cargo.toml", Some("sig-a"))]
    });
    let second_step = json!({
        "content": null,
        "role": "assistant",
        "tool_calls": [
            replayed_call("b", 0, "crates/one/Cargo.toml", Some("sig-b")),
            replayed_call("b", 1, "crates/two/Cargo.toml", None)
        ]
    });
    Mock::given(method("POST"))
        .and(path("/chat/completions"))
        .and(body_json(neon_tool_request(prompt, &[])))
        .respond_with(signed_read_step("a", &["Cargo.toml"], "sig-a"))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/chat/completions"))
        .and(body_json(neon_tool_request(
            prompt,
            &[first_step.clone(), tool_result("a", 0)],
        )))
        .respond_with(signed_read_step(
            "b",
            &["crates/one/Cargo.toml", "crates/two/Cargo.toml"],
            "sig-b",
        ))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/chat/completions"))
        .and(body_json(neon_tool_request(
            prompt,
            &[
                first_step,
                tool_result("a", 0),
                second_step,
                tool_result("b", 0),
                tool_result("b", 1),
            ],
        )))
        .respond_with(stream(&[json!({"choices": [{
            "index": 0,
            "delta": {"content": r#"{"name":"workspace"}"#},
            "finish_reason": "stop"
        }]})]))
        .expect(1)
        .mount(&server)
        .await;
    let model = gemini(&server, GEMINI_4_NEON);
    let read_request = || {
        request(prompt)
            .with_tool(tool::ToolDefinition::read())
            .with_model_reasoning_effort(ReasoningEffort::Max)
    };

    // Act
    let mut continuation = read_request();
    let mut signatures = Vec::new();
    for step in ["a", "b"] {
        let completion = model
            .complete(continuation.clone())
            .await
            .expect("Gemini tool step should succeed");
        let calls = completion.calls().to_vec();
        signatures.extend(calls.iter().map(|call| {
            call.thought_signature()
                .map(|signature| signature.value().to_string())
        }));
        continuation.record_tool_calls(calls.clone());
        for (index, call) in calls.iter().enumerate() {
            continuation.record_tool_result(call, format!("result {step} {index}"));
        }
    }
    let answer = model
        .complete(continuation)
        .await
        .expect("Gemini answer should follow the tool steps");

    // Assert
    assert_eq!(
        signatures,
        [Some("sig-a".to_string()), Some("sig-b".to_string()), None]
    );
    assert_eq!(answer.output(), Some(&json!({ "name": "workspace" })));
}
