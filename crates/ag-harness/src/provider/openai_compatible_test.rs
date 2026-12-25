//! OpenAI-compatible provider tests: declared and running context profiles,
//! local server configuration, and client capabilities.

use std::env;

use ag_router::RunningModel;
use serde_json::{Value, json};
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

use super::{
    DEFAULT_CONTEXT_WINDOW_TOKENS, DEFAULT_MAX_OUTPUT_TOKENS, MAX_REPORTED_CONTEXT_WINDOW_TOKENS,
    OPENAI_COMPATIBLE_BASE_URL_ENV, OPENAI_COMPATIBLE_CONTEXT_WINDOW_ENV,
    OPENAI_COMPATIBLE_MAX_OUTPUT_TOKENS_ENV, OPENAI_COMPATIBLE_REPORTED_COST_ENV,
    OpenAiCompatibleConfig, local_server, profile_from_environment, reported_cost, running_profile,
};
use crate::model::{HeuristicContextEstimator, Model, ModelClient, ModelProfile, ModelRequest};
use crate::provider::catalog::{ModelConfiguration, ModelConfigurationError, ModelProvider};
use crate::schema_contract::OutputSchema;
use crate::store_fixture::image_input;
use crate::tool;

fn environment(
    context_window: Option<&'static str>,
    max_output_tokens: Option<&'static str>,
) -> impl FnMut(&str) -> Result<String, env::VarError> {
    move |name| {
        let value = match name {
            OPENAI_COMPATIBLE_CONTEXT_WINDOW_ENV => context_window,
            OPENAI_COMPATIBLE_MAX_OUTPUT_TOKENS_ENV => max_output_tokens,
            _ => None,
        };

        value.map(str::to_string).ok_or(env::VarError::NotPresent)
    }
}

/// Returns the profile of a `context_window`-token window reserving
/// `max_output_tokens` for the response.
fn sized_profile(context_window: u64, max_output_tokens: u64) -> ModelProfile {
    ModelProfile::new(context_window)
        .with_estimate_margin(max_output_tokens, 50)
        .with_estimator(HeuristicContextEstimator::DEFAULT.with_output_schema_in_prompt())
}

fn person_schema_value() -> Value {
    json!({
        "type": "object",
        "properties": {"name": {"type": "string"}},
        "required": ["name"],
        "additionalProperties": false
    })
}

fn client(server: &MockServer) -> ModelClient {
    ModelClient::openai_compatible(OpenAiCompatibleConfig {
        api_key: None,
        base_url: format!("{}/v1", server.uri()),
        model: "qwen3:latest".to_string(),
    })
    .expect("fixture configuration should be valid")
}

#[test]
fn profile_defaults_to_a_conservative_ollama_window() {
    // Arrange and Act
    let profile = profile_from_environment(environment(None, Some(" ")))
        .expect("defaults should form a valid profile");

    // Assert
    assert_eq!(
        profile,
        ModelProfile::new(DEFAULT_CONTEXT_WINDOW_TOKENS)
            .with_estimate_margin(DEFAULT_MAX_OUTPUT_TOKENS, 50)
            .with_estimator(HeuristicContextEstimator::DEFAULT.with_output_schema_in_prompt())
    );
    assert!(profile.context_budget().is_ok());
}

#[test]
fn profile_uses_the_declared_window_and_output_reservation() {
    // Arrange and Act
    let profile = profile_from_environment(environment(Some(" 40960 "), Some("4096")))
        .expect("declared counts should form a valid profile");

    // Assert
    assert_eq!(profile.context_window_tokens(), 40_960);
    assert_eq!(
        profile,
        ModelProfile::new(40_960)
            .with_estimate_margin(4_096, 50)
            .with_estimator(HeuristicContextEstimator::DEFAULT.with_output_schema_in_prompt())
    );
}

#[test]
fn running_profile_fits_the_window_the_server_runs() {
    // Arrange and Act
    let undeclared = running_profile(environment(None, None), RunningModel::loaded(4096))
        .expect("a running window should form a valid profile");
    let larger_declared = running_profile(
        environment(Some("32768"), None),
        RunningModel::loaded(16_384),
    )
    .expect("a capped declared window should form a valid profile");
    let smaller_declared = running_profile(
        environment(Some("8192"), Some("2048")),
        RunningModel::loaded(40_960),
    )
    .expect("a smaller declared window should form a valid profile");

    // Assert
    assert_eq!(undeclared, sized_profile(4096, 1024));
    assert_eq!(larger_declared.context_window_tokens(), 16_384);
    assert_eq!(smaller_declared.context_window_tokens(), 8192);
}

#[test]
fn running_profile_takes_a_listed_window_only_without_a_declared_one() {
    // Arrange
    let listed = RunningModel::listed(1_048_576, None);

    // Act
    let undeclared = running_profile(environment(None, None), listed)
        .expect("a listed window should form a valid profile");
    let smaller_declared = running_profile(environment(Some("40960"), None), listed)
        .expect("a declared window should form a valid profile");
    let larger_declared = running_profile(
        environment(Some("65536"), None),
        RunningModel::listed(16_384, None),
    )
    .expect("a declared window should form a valid profile");
    let malformed = running_profile(
        environment(None, None),
        RunningModel::listed(u64::MAX, None),
    )
    .expect("a clamped window should form a valid profile");

    // Assert: the declared window is never lowered, and a reported one is
    // bounded.
    assert_eq!(undeclared, sized_profile(1_048_576, 8192));
    assert_eq!(smaller_declared.context_window_tokens(), 40_960);
    assert_eq!(larger_declared.context_window_tokens(), 65_536);
    assert_eq!(
        malformed.context_window_tokens(),
        MAX_REPORTED_CONTEXT_WINDOW_TOKENS
    );
}

#[test]
fn running_profile_reserves_at_most_the_response_the_server_writes() {
    // Arrange
    let reserved = |max_output_tokens: Option<u64>, declared: Option<&'static str>| {
        running_profile(
            environment(None, declared),
            RunningModel::listed(131_072, max_output_tokens),
        )
        .expect("a listed model should form a valid profile")
    };

    // Act
    let smaller_limit = reserved(Some(4096), None);
    let larger_limit = reserved(Some(943_718), None);
    let zero_limit = reserved(Some(0), None);
    let unreported_limit = reserved(None, None);
    let declared_reservation = reserved(Some(4096), Some("16384"));
    let small_window = running_profile(
        environment(None, None),
        RunningModel::listed(16_384, Some(65_536)),
    )
    .expect("a listed model should form a valid profile");

    // Assert
    assert_eq!(smaller_limit, sized_profile(131_072, 4096));
    assert_eq!(larger_limit, sized_profile(131_072, 8192));
    assert_eq!(zero_limit, sized_profile(131_072, 8192));
    assert_eq!(unreported_limit, sized_profile(131_072, 8192));
    assert_eq!(declared_reservation, sized_profile(131_072, 16_384));
    assert_eq!(small_window, sized_profile(16_384, 4096));
}

#[test]
fn local_server_reads_the_endpoint_and_rejects_a_non_unicode_base_url() {
    // Arrange and Act
    let configured = local_server(|name| match name {
        OPENAI_COMPATIBLE_BASE_URL_ENV => Ok(" http://127.0.0.1:1234/v1 ".to_string()),
        _ => Err(env::VarError::NotPresent),
    });
    let invalid = local_server(|_| Err(env::VarError::NotUnicode("invalid".into())));

    // Assert
    assert!(configured.is_ok());
    let error = invalid.err().expect("a non-Unicode base URL is rejected");
    assert!(matches!(
        error,
        ModelConfigurationError::Environment {
            name: OPENAI_COMPATIBLE_BASE_URL_ENV,
            ..
        }
    ));
    assert_eq!(
        error.to_string(),
        "OPENAI_COMPATIBLE_BASE_URL is unavailable: environment variable was not valid unicode: \
         \"<not shown>\""
    );
}

#[test]
fn profile_rejects_invalid_or_oversized_token_counts() {
    // Arrange
    let cases = [
        (
            Some("lots"),
            None,
            OPENAI_COMPATIBLE_CONTEXT_WINDOW_ENV,
            "lots",
        ),
        (
            None,
            Some("0"),
            OPENAI_COMPATIBLE_MAX_OUTPUT_TOKENS_ENV,
            "0",
        ),
    ];

    for (context_window, max_output_tokens, expected_name, expected_value) in cases {
        // Act
        let error = profile_from_environment(environment(context_window, max_output_tokens))
            .expect_err("invalid count should fail");

        // Assert
        assert!(
            matches!(&error, ModelConfigurationError::InvalidTokenCount { name, value }
                if *name == expected_name && value == expected_value),
            "{error}"
        );
    }
    let oversized = profile_from_environment(environment(Some("8192"), Some("8192")))
        .expect_err("a reservation filling the window should fail");
    assert_eq!(
        oversized.to_string(),
        "the 8192-token output reservation must be smaller than the 8192-token context window"
    );
}

#[test]
fn profile_rejects_a_non_unicode_count() {
    // Arrange and Act
    let error = profile_from_environment(|_| Err(env::VarError::NotUnicode("invalid".into())))
        .expect_err("non-Unicode count should fail");

    // Assert
    assert!(matches!(
        error,
        ModelConfigurationError::Environment {
            name: OPENAI_COMPATIBLE_CONTEXT_WINDOW_ENV,
            source: env::VarError::NotUnicode(_)
        }
    ));
}

/// Returns an environment that sets only the reported-cost switch.
fn switched(
    reported_cost: Option<&'static str>,
) -> impl FnMut(&str) -> Result<String, env::VarError> {
    move |name| {
        reported_cost
            .filter(|_| name == OPENAI_COMPATIBLE_REPORTED_COST_ENV)
            .map(str::to_string)
            .ok_or(env::VarError::NotPresent)
    }
}

#[test]
fn reported_cost_is_read_unless_switched_off() {
    // Arrange
    let cases = [
        (None, true),
        (Some(" "), true),
        (Some("1"), true),
        (Some(" true "), true),
        (Some("0"), false),
        (Some("false"), false),
    ];

    for (value, expected) in cases {
        // Act
        let read = reported_cost(switched(value)).expect("a valid switch");

        // Assert
        assert_eq!(read, expected, "{value:?}");
    }
}

#[test]
fn reported_cost_rejects_an_unknown_or_non_unicode_switch() {
    // Arrange and Act
    let unknown = reported_cost(switched(Some("off"))).expect_err("an unknown value should fail");
    let non_unicode = reported_cost(|_| Err(env::VarError::NotUnicode("invalid".into())))
        .expect_err("a non-Unicode value should fail");

    // Assert
    assert!(
        matches!(&unknown, ModelConfigurationError::InvalidSwitch { name, value }
            if *name == OPENAI_COMPATIBLE_REPORTED_COST_ENV && value == "off"),
        "{unknown}"
    );
    assert_eq!(
        unknown.to_string(),
        "OPENAI_COMPATIBLE_REPORTED_COST must be `1`, `true`, `0`, or `false`, not `off`"
    );
    assert!(matches!(
        non_unicode,
        ModelConfigurationError::Environment {
            name: OPENAI_COMPATIBLE_REPORTED_COST_ENV,
            source: env::VarError::NotUnicode(_)
        }
    ));
}

#[tokio::test]
async fn configured_client_reads_the_cost_its_endpoint_reports_unless_switched_off() {
    // Arrange
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v1/chat/completions"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "choices": [{
                "finish_reason": "stop",
                "message": {"content": r#"{"name":"Ada"}"#}
            }],
            "usage": {"prompt_tokens": 30, "completion_tokens": 7, "total_tokens": 37,
                      "cost": 0.000_859_836}
        })))
        .mount(&server)
        .await;
    let configuration = || {
        ModelConfiguration::new(ModelProvider::OpenAiCompatible, "qwen3:latest")
            .base_url(format!("{}/v1", server.uri()))
    };
    let mut usages = Vec::new();

    // Act
    for value in [None, Some("0")] {
        let schema = OutputSchema::new(person_schema_value()).expect("schema should be valid");
        let completion = configuration()
            .client_from_environment(switched(value))
            .expect("a valid switch should configure a client")
            .complete(ModelRequest::new("name someone", schema))
            .await
            .expect("the request should complete");
        let usage = completion
            .metadata()
            .and_then(|metadata| metadata.usage())
            .copied();
        usages.push(usage.map(|usage| (usage.input_tokens(), usage.cost_micro_usd())));
    }
    let invalid = configuration()
        .client_from_environment(switched(Some("yes")))
        .err()
        .expect("an unknown switch should be rejected");

    // Assert
    assert_eq!(
        usages,
        [Some((Some(30), Some(860))), Some((Some(30), None))],
        "switched off, the request keeps its tokens without a cost"
    );
    assert!(
        matches!(&invalid, ModelConfigurationError::InvalidSwitch { name, value }
            if *name == OPENAI_COMPATIBLE_REPORTED_COST_ENV && value == "yes"),
        "{invalid}"
    );
}

#[test]
fn client_states_the_schema_in_the_prompt_and_rejects_images() {
    // Arrange
    let schema = OutputSchema::new(person_schema_value()).expect("schema should be valid");
    let model = ModelClient::openai_compatible(OpenAiCompatibleConfig {
        api_key: None,
        base_url: "http://127.0.0.1:11434/v1".to_string(),
        model: "qwen3:latest".to_string(),
    })
    .expect("fixture configuration should be valid");

    // Act
    let image = Model::validate_input(&model, &image_input("look", b"payload", "closely"));

    // Assert
    assert_eq!(model.metadata().provider(), "openai_compatible");
    assert_eq!(model.metadata().model(), "qwen3:latest");
    assert!(Model::keeps_prefix_across_schemas(&model));
    assert!(Model::validate_schema(&model, &schema).is_ok());
    assert!(image.is_err());
}

#[tokio::test]
async fn unauthenticated_read_request_decodes_the_tool_call() {
    // Arrange
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v1/chat/completions"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "choices": [{
                "finish_reason": "tool_calls",
                "message": {
                    "content": "",
                    "reasoning": "I should read the manifest.",
                    "tool_calls": [{
                        "id": "call_local_read",
                        "index": 0,
                        "type": "function",
                        "function": {"name": "read", "arguments": r#"{"path":"Cargo.toml"}"#}
                    }]
                }
            }],
            "usage": {"prompt_tokens": 900, "completion_tokens": 40, "total_tokens": 940}
        })))
        .expect(1)
        .mount(&server)
        .await;
    let schema = OutputSchema::new(person_schema_value()).expect("schema should be valid");
    let request = ModelRequest::new("inspect the manifest", schema)
        .with_tool(tool::ToolDefinition::read())
        .with_model_reasoning_effort(crate::model::ReasoningEffort::High);

    // Act
    let response = client(&server)
        .complete(request)
        .await
        .expect("local read request should decode");
    let requests = server
        .received_requests()
        .await
        .expect("request recording should be enabled");
    let body: Value = serde_json::from_slice(&requests[0].body).expect("body should be JSON");

    // Assert
    let call = response
        .call()
        .expect("response should contain a tool call");
    assert_eq!(call.id(), "call_local_read");
    assert_eq!(
        call.read_arguments()
            .map(|arguments| arguments.path().to_string()),
        Some("Cargo.toml".to_string())
    );
    assert!(!requests[0].headers.contains_key("authorization"));
    assert_eq!(body["model"], "qwen3:latest");
    assert_eq!(body["tools"][0]["function"]["name"], "read");
    assert!(body.get("reasoning_effort").is_none());
    assert!(body.get("response_format").is_none());
    assert_eq!(
        body["messages"][0]["content"],
        format!(
            "Before you answer, call any offered tool the task needs: never guess what a tool \
             would return. Only after the tool results give you what you need, reply with your \
             final answer as one JSON object that validates against this JSON Schema, with no \
             Markdown fences or other text.\n\nJSON Schema:\n{}",
            person_schema_value()
        )
    );
    assert_eq!(
        response
            .metadata()
            .and_then(|metadata| metadata.usage())
            .and_then(|usage| usage.input_tokens()),
        Some(900)
    );
}
