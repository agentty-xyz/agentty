//! Muse provider tests: environment configuration, context profile,
//! metadata, structured output, `read` tool calls, and preflight validation.

use std::env;

use serde_json::{Value, json};
use wiremock::matchers::{bearer_token, body_json, method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

use super::{
    MODEL_API_BASE_URL_ENV, MODEL_API_KEY_ENV, MUSE_SPARK_1_3, MUSE_SPARK_1_3_CONTRIBUTOR,
    MUSE_SPARK_1_3_ESTIMATOR, MuseConfig, max_output_tokens, profile,
};
use crate::model::{CompletionMetadata, Model, ModelClient};
use crate::provider::catalog::{ModelConfiguration, ModelConfigurationError, ModelProvider};
use crate::schema_contract::OutputSchema;
use crate::store_fixture::image_input;
use crate::{model, tool};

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

fn person_schema() -> OutputSchema {
    OutputSchema::new(person_schema_value()).expect("schema should be valid")
}

fn request(prompt: &str) -> model::ModelRequest {
    model::ModelRequest::new(prompt, person_schema())
}

fn read_request(prompt: &str) -> model::ModelRequest {
    request(prompt).with_tool(tool::ToolDefinition::read())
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

fn default_environment(name: &str) -> Result<String, env::VarError> {
    if name == MODEL_API_KEY_ENV {
        Ok("test-key".to_string())
    } else {
        Err(env::VarError::NotPresent)
    }
}

/// Builds a Muse client from `environment` through the provider catalog.
fn from_environment(
    model: &str,
    environment: impl FnMut(&str) -> Result<String, env::VarError>,
) -> Result<ModelClient, ModelConfigurationError> {
    ModelConfiguration::new(ModelProvider::Muse, model).client_from_environment(environment)
}

fn muse(server: &MockServer) -> ModelClient {
    from_environment(MUSE_SPARK_1_3, |name| {
        if name == MODEL_API_KEY_ENV {
            Ok("test-key".to_string())
        } else {
            Ok(format!("{}/", server.uri()))
        }
    })
    .expect("fixture environment should be valid")
}

fn response_format() -> Value {
    json!({
        "type": "json_schema",
        "json_schema": {
            "name": "ag_harness_output",
            "schema": person_schema_value()
        }
    })
}

#[test]
fn exposes_standard_and_contributor_model_identifiers() {
    // Arrange and Act
    let models = [MUSE_SPARK_1_3, MUSE_SPARK_1_3_CONTRIBUTOR];

    // Assert
    assert_eq!(models, ["muse-spark-1.3", "muse-spark-1.3-contributor"]);
}

#[test]
fn environment_configuration_uses_official_base_url_default() {
    // Arrange and Act
    let muse = from_environment(MUSE_SPARK_1_3, default_environment)
        .expect("fixture environment should be valid");
    let metadata =
        Model::metadata(&muse).expect("Muse should expose its configured model identity");

    // Assert
    assert_eq!(metadata.provider(), "meta");
    assert_eq!(metadata.model(), MUSE_SPARK_1_3);
}

#[test]
fn declares_the_fitted_profile_for_both_tiers() {
    // Arrange / Act
    let standard = profile(MUSE_SPARK_1_3).expect("standard profile");
    let contributor = profile(MUSE_SPARK_1_3_CONTRIBUTOR).expect("contributor profile");

    // Assert
    assert_eq!(standard, contributor);
    // Window, reserved tokens, and input budget match the proactive
    // compaction budget Agentty declared before the profile moved here.
    assert_eq!(
        (
            standard.context_window_tokens(),
            standard.reserved_tokens(),
            standard.input_token_budget()
        ),
        (1_048_576, 230_107, 818_469)
    );
    assert_eq!(standard.estimator(), MUSE_SPARK_1_3_ESTIMATOR);
    assert_ne!(
        MUSE_SPARK_1_3_ESTIMATOR,
        crate::provider::kimi::profile(crate::provider::KIMI_K3)
            .expect("Kimi K3 profile")
            .estimator()
    );
    assert_eq!(max_output_tokens(MUSE_SPARK_1_3), Some(131_072));
    assert_eq!(profile("muse-unknown"), None);
    assert_eq!(max_output_tokens("muse-unknown"), None);
}

#[test]
fn environment_configuration_requires_api_key() {
    // Arrange and Act
    let error = from_environment(MUSE_SPARK_1_3, |_| Err(env::VarError::NotPresent))
        .err()
        .expect("missing API key should fail");

    // Assert
    assert!(matches!(
        error,
        ModelConfigurationError::ApiKey {
            name: MODEL_API_KEY_ENV
        }
    ));
}

#[test]
fn environment_configuration_rejects_non_unicode_base_url() {
    // Arrange and Act
    let error = from_environment(MUSE_SPARK_1_3, |name| {
        if name == MODEL_API_KEY_ENV {
            Ok("test-key".to_string())
        } else {
            Err(env::VarError::NotUnicode("invalid".into()))
        }
    })
    .err()
    .expect("invalid base URL environment should fail");

    // Assert
    assert!(matches!(
        error,
        ModelConfigurationError::Environment {
            name: MODEL_API_BASE_URL_ENV,
            source: env::VarError::NotUnicode(_)
        }
    ));
}

#[test]
fn environment_configuration_rejects_empty_model() {
    // Arrange and Act
    let error = from_environment("  ", default_environment)
        .err()
        .expect("empty model should fail");

    // Assert
    assert!(matches!(
        error,
        ModelConfigurationError::Metadata(model::ModelMetadataError::EmptyModel)
    ));
}

#[test]
fn metadata_exposes_provider_and_model() {
    // Arrange
    let model = model::ModelClient::muse(MuseConfig {
        api_key: "test-key".to_string(),
        base_url: "https://api.meta.ai/v1".to_string(),
        model: MUSE_SPARK_1_3_CONTRIBUTOR.to_string(),
    })
    .expect("fixture configuration should be valid");

    // Act
    let metadata = model.metadata();

    // Assert
    assert_eq!(metadata.provider(), "meta");
    assert_eq!(metadata.model(), "muse-spark-1.3-contributor");
}

#[test]
fn rejects_empty_model_during_construction() {
    // Arrange
    let config = MuseConfig {
        api_key: "test-key".to_string(),
        base_url: "https://api.meta.ai/v1".to_string(),
        model: "  ".to_string(),
    };

    // Act
    let error = model::ModelClient::muse(config)
        .err()
        .expect("empty model configuration should be rejected");

    // Assert
    assert_eq!(error, model::ModelMetadataError::EmptyModel);
}

#[tokio::test]
async fn completes_native_json_schema_request() {
    // Arrange
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/chat/completions"))
        .and(bearer_token("test-key"))
        .and(body_json(json!({
            "stream": true,
            "stream_options": {"include_usage": true},
            "messages": [
                {"content": "extract the name", "role": "user"}
            ],
            "model": "muse-spark-1.3",
            "response_format": response_format()
        })))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "choices": [{
                "finish_reason": "stop",
                "message": {"content": r#"{"name":"Ada"}"#}
            }]
        })))
        .expect(2)
        .mount(&server)
        .await;
    let model = muse(&server);

    // Act
    let completion = model
        .complete(request("extract the name"))
        .await
        .expect("Muse request should succeed");
    let second_completion = model
        .complete(request("extract the name"))
        .await
        .expect("Muse request with optional metadata should succeed");

    // Assert
    assert_eq!(
        completion.response().output(),
        Some(&json!({ "name": "Ada" }))
    );
    assert_eq!(
        completion
            .metadata()
            .expect("Muse completion should include metadata")
            .finish_reason(),
        "stop"
    );
    assert_eq!(second_completion.output(), Some(&json!({ "name": "Ada" })));
    assert_eq!(
        second_completion
            .metadata()
            .map(CompletionMetadata::finish_reason),
        Some("stop")
    );
}

#[tokio::test]
async fn advertises_and_decodes_read_tool_call() {
    // Arrange
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/chat/completions"))
        .and(bearer_token("test-key"))
        .and(body_json(json!({
            "stream": true,
            "stream_options": {"include_usage": true},
            "messages": [
                {"content": "inspect the manifest", "role": "user"}
            ],
            "model": "muse-spark-1.3",
            "response_format": response_format(),
            "tools": [read_tool_wire()]
        })))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "choices": [{
                "finish_reason": "tool_calls",
                "message": {
                    "content": "I will inspect the manifest before answering.",
                    "tool_calls": [{
                        "id": "call_muse_read",
                        "type": "function",
                        "function": {
                            "name": "read",
                            "arguments": r#"{"path":"Cargo.toml","offset":1,"limit":12}"#
                        }
                    }]
                }
            }]
        })))
        .expect(1)
        .mount(&server)
        .await;
    let model = muse(&server);

    // Act
    let response = model
        .complete(read_request("inspect the manifest"))
        .await
        .expect("Muse read request should decode");

    // Assert
    assert!(response.output().is_none());
    let call = response
        .call()
        .expect("response should contain a tool call");
    assert_eq!(call.id(), "call_muse_read");
    assert_eq!(call.name(), "read");
    assert_eq!(
        call.assistant_text(),
        Some("I will inspect the manifest before answering.")
    );
    let arguments = call
        .read_arguments()
        .expect("provider should decode read arguments");
    assert_eq!(arguments.path(), "Cargo.toml");
    assert_eq!(arguments.offset(), Some(1));
    assert_eq!(arguments.limit(), Some(12));
}

#[tokio::test]
async fn continues_after_read_tool_result_with_assistant_text() {
    // Arrange
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/chat/completions"))
        .and(bearer_token("test-key"))
        .and(body_json(json!({
            "stream": true,
            "stream_options": {"include_usage": true},
            "messages": [
                {"content": "inspect the manifest", "role": "user"}
            ],
            "model": "muse-spark-1.3",
            "response_format": response_format(),
            "tools": [read_tool_wire()]
        })))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "choices": [{
                "finish_reason": "tool_calls",
                "message": {
                    "content": "Notes: reading Cargo.toml.",
                    "tool_calls": [{
                        "id": "call_muse_read",
                        "type": "function",
                        "function": {
                            "name": "read",
                            "arguments": r#"{"path":"Cargo.toml"}"#
                        }
                    }]
                }
            }]
        })))
        .expect(1)
        .mount(&server)
        .await;
    let model = muse(&server);
    let mut request = read_request("inspect the manifest");
    let response = model
        .complete(request.clone())
        .await
        .expect("Muse read request should decode");
    let call = response
        .call()
        .expect("response should contain a tool call")
        .clone();
    request.record_tool_call(call.clone());
    request.record_tool_result(
        &call,
        r#"{"content":"[package]\nname = \"ag-harness\"","next_offset":null}"#.to_string(),
    );
    Mock::given(method("POST"))
        .and(path("/chat/completions"))
        .and(bearer_token("test-key"))
        .and(body_json(json!({
            "stream": true,
            "stream_options": {"include_usage": true},
            "messages": [
                {"content": "inspect the manifest", "role": "user"},
                {
                    "content": "Notes: reading Cargo.toml.",
                    "role": "assistant",
                    "tool_calls": [{
                        "function": {
                            "arguments": r#"{"path":"Cargo.toml"}"#,
                            "name": "read"
                        },
                        "id": "call_muse_read",
                        "type": "function"
                    }]
                },
                {
                    "content": r#"{"content":"[package]\nname = \"ag-harness\"","next_offset":null}"#,
                    "role": "tool",
                    "tool_call_id": "call_muse_read"
                }
            ],
            "model": "muse-spark-1.3",
            "response_format": response_format(),
            "tools": [read_tool_wire()]
        })))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "choices": [{
                "finish_reason": "stop",
                "message": {"content": r#"{"name":"ag-harness"}"#}
            }]
        })))
        .expect(1)
        .mount(&server)
        .await;

    // Act
    let response = model
        .complete(request)
        .await
        .expect("Muse continuation should succeed");

    // Assert
    assert_eq!(response.output(), Some(&json!({ "name": "ag-harness" })));
}

#[tokio::test]
async fn retains_local_schema_validation() {
    // Arrange
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/chat/completions"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "choices": [{
                "finish_reason": "stop",
                "message": {"content": r#"{"name":42}"#}
            }]
        })))
        .mount(&server)
        .await;
    let model = muse(&server);

    // Act
    let error = model
        .complete(request("extract the name"))
        .await
        .expect_err("schema violation should fail");

    // Assert
    assert!(matches!(
        error.root_cause(),
        model::ModelError::SchemaViolation { path, reason }
            if path == "/name" && reason.contains("string")
    ));
}

#[tokio::test]
async fn rejects_schemas_without_explicit_object_root() {
    // Arrange
    let server = MockServer::start().await;
    let model = muse(&server);
    let schema = OutputSchema::new(json!({ "type": "array" })).expect("schema should be valid");

    // Act
    let error = model
        .complete(model::ModelRequest::new("list names", schema))
        .await
        .expect_err("schema without an explicit object root should fail");

    // Assert
    assert!(matches!(
        error,
        model::ModelError::UnsupportedOutputSchema { reason }
            if reason == "Meta Model API structured output requires an explicit object root schema"
    ));
    assert!(
        server
            .received_requests()
            .await
            .expect("request recording should be enabled")
            .is_empty()
    );
}

#[tokio::test]
async fn reports_meta_http_failure_without_exposing_the_key() {
    // Arrange
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/chat/completions"))
        .respond_with(ResponseTemplate::new(401).set_body_json(json!({
            "error": {"message": "invalid API key"}
        })))
        .mount(&server)
        .await;
    let model = muse(&server);

    // Act
    let error = model
        .complete(request("hello"))
        .await
        .expect_err("HTTP failure should fail");
    let message = error.to_string();

    // Assert
    assert!(message.contains("Meta Model API returned HTTP 401 Unauthorized"));
    assert!(message.contains("invalid API key"));
    assert!(!message.contains("test-key"));
}

#[test]
fn client_preserves_adapter_schema_preflight() {
    // Arrange
    let model = from_environment(MUSE_SPARK_1_3, default_environment).expect("model");
    let scalar = OutputSchema::new(json!({"type":"string"})).expect("scalar");

    // Act / Assert
    assert!(model.validate_schema(&person_schema()).is_ok());
    assert!(matches!(
        model.validate_schema(&scalar),
        Err(model::ModelError::UnsupportedOutputSchema { .. })
    ));
    // Muse constrains output natively, so another schema loses the prefix.
    assert!(!model.keeps_prefix_across_schemas());
}

#[test]
fn client_preserves_adapter_input_preflight() {
    // Arrange
    let model = from_environment(MUSE_SPARK_1_3, default_environment).expect("model");

    // Act
    let result = model.validate_input(&image_input("look", b"payload", "closely"));

    // Assert
    assert!(result.is_ok());
}
