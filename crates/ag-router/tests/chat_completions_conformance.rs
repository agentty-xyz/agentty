//! Conformance of [`WireProtocol::ChatCompletions`] provider specifications
//! against an in-process server and recorded fixtures: request shape,
//! byte-identical preset requests, response parsing, structured-output
//! modes, error mapping, and specification validation.

#[path = "support/conformance.rs"]
mod conformance;
#[path = "support/delivery.rs"]
mod delivery;
#[path = "support/mock.rs"]
mod mock;

use std::error::Error;
use std::fmt::Write as _;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use ag_router::ReasoningEffort::{High, Low, Max, Medium};
use ag_router::{
    Auth, Completion, DeltaObserver, ErrorClass, InstructionPlacement, MaxTokensField, ModelError,
    ProviderSpec, ResponseDelta, RetryPolicy, Router, StructuredOutputMode, WireProtocol, preset,
};
use async_trait::async_trait;
use serde_json::{Value, json};
use sha2::{Digest as _, Sha256};
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer};

const COMPLETION: &str = include_str!("fixtures/conformance/chat_completions/completion.json");
const RATE_LIMITED: &str = include_str!("fixtures/conformance/chat_completions/rate-limited.json");

/// Starts a server answering every Chat Completions request with `status`
/// and `body`.
async fn server(status: u16, body: &str) -> MockServer {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v1/chat/completions"))
        .respond_with(mock::reply(status, body, "application/json"))
        .mount(&server)
        .await;

    server
}

/// Returns a custom specification for `server` under the `custom` prefix.
fn custom(server: &MockServer) -> ProviderSpec {
    ProviderSpec::new(
        "custom",
        WireProtocol::ChatCompletions,
        format!("{}/v1", server.uri()),
    )
}

/// Executes the golden request through `spec` and returns what the server
/// received.
async fn execute_golden(
    server: &MockServer,
    spec: ProviderSpec,
    model: &str,
    with_tools: bool,
    options: ag_router::GenerationOptions,
) -> Result<wiremock::Request, Box<dyn Error>> {
    let request = conformance::golden_request(model, with_tools, options)?;
    let _ = Router::new([spec])?.execute(request).await;

    conformance::only_request(server).await
}

/// Returns the preset serving `model`, a `provider/name` id, at `base_url`.
fn golden_preset(model: &str, base_url: String) -> Result<ProviderSpec, Box<dyn Error>> {
    let (prefix, name) = model.split_once('/').ok_or("model id")?;

    Ok(match prefix {
        "deepseek" => preset::deepseek(base_url, "test-key", name),
        "gemini" => preset::gemini(base_url, "test-key", name),
        "kimi" => preset::kimi(base_url, "test-key", name),
        "muse" => preset::muse(base_url, "test-key", name),
        "qwen" => preset::qwen(base_url, "test-key", name),
        "tencent" => preset::tencent(base_url, "test-key", name),
        "zai" => preset::zai(base_url, "test-key", name),
        _ => preset::openai_compatible(base_url, Some("test-key".to_string())),
    })
}

/// One golden preset request: the `provider/name` model, whether the request
/// offers tools, its generation options, and the fixture it must match.
type GoldenCase = (
    &'static str,
    bool,
    ag_router::GenerationOptions,
    &'static str,
);

#[tokio::test]
async fn presets_send_byte_identical_requests() -> Result<(), Box<dyn Error>> {
    // Arrange
    let cases = golden_cases();

    for (model, with_tools, options, fixture) in cases {
        let server = server(400, "{}").await;
        let base_url = format!("{}/v1", server.uri());
        let spec = golden_preset(model, base_url)?;

        // Act
        let received = execute_golden(&server, spec, model, with_tools, options).await?;

        // Assert
        conformance::assert_golden(&received, fixture)?;
    }

    Ok(())
}

/// Returns the golden request of every Chat Completions preset case.
fn golden_cases() -> Vec<GoldenCase> {
    [
        golden_cases_deepseek_to_muse().as_slice(),
        golden_cases_qwen_to_zai().as_slice(),
    ]
    .concat()
}

/// Returns the golden cases of the `DeepSeek` through Muse presets.
fn golden_cases_deepseek_to_muse() -> [GoldenCase; 10] {
    [
        (
            "deepseek/deepseek-flash",
            true,
            conformance::options(Some(Medium), true, Some(512)),
            "deepseek-flash",
        ),
        (
            "deepseek/deepseek-v4-pro",
            false,
            conformance::options(Some(Max), true, None),
            "deepseek-v4-pro",
        ),
        (
            "gemini/gemini-4-neon",
            true,
            conformance::options(Some(Max), true, Some(512)),
            "gemini-4-neon-tools",
        ),
        (
            "gemini/gemini-4-carbon",
            false,
            conformance::options(Some(Max), true, None),
            "gemini-4-carbon",
        ),
        (
            "kimi/kimi-k2.6",
            true,
            conformance::options(Some(High), true, Some(512)),
            "kimi-k2.6",
        ),
        (
            "kimi/kimi-k2.7-code",
            true,
            conformance::options(Some(Low), true, None),
            "kimi-k2.7-code",
        ),
        (
            "kimi/kimi-k3",
            false,
            conformance::options(Some(Medium), true, None),
            "kimi-k3",
        ),
        (
            "kimi/kimi-k3.1-pro",
            false,
            conformance::options(Some(Low), true, None),
            "kimi-k3.1-pro",
        ),
        (
            "kimi/kimi-k3.1-pro",
            true,
            conformance::options(Some(Max), true, Some(512)),
            "kimi-k3.1-pro-tools",
        ),
        (
            "muse/muse-spark-1.3",
            true,
            conformance::options(Some(Max), true, Some(512)),
            "muse-spark-1.3",
        ),
    ]
}

/// Returns the golden cases of the Qwen, OpenAI-compatible, Tencent, and
/// Z.ai presets.
fn golden_cases_qwen_to_zai() -> [GoldenCase; 8] {
    [
        (
            "qwen/qwen3.8-max",
            true,
            conformance::options(Some(High), true, Some(512)),
            "qwen3.8-max",
        ),
        (
            "qwen/qwen-plus",
            false,
            conformance::options(Some(Low), false, None),
            "qwen-plus",
        ),
        (
            "openai-compatible/llama3.3",
            true,
            conformance::options(Some(High), true, Some(512)),
            "openai-compatible-tools",
        ),
        (
            "openai-compatible/llama3.3",
            false,
            conformance::options(None, false, None),
            "openai-compatible-no-tools",
        ),
        (
            "tencent/hy4-flash",
            true,
            conformance::options(Some(Max), true, Some(512)),
            "tencent-hy4-flash-tools",
        ),
        (
            "tencent/hy4-flash",
            false,
            conformance::options(Some(Medium), true, None),
            "tencent-hy4-flash",
        ),
        (
            "zai/glm-5.3-flash",
            true,
            conformance::options(Some(Medium), true, Some(512)),
            "glm-5.3-flash",
        ),
        (
            "zai/glm-5.3",
            false,
            conformance::options(Some(Max), true, None),
            "glm-5.3",
        ),
    ]
}

#[tokio::test]
async fn sends_header_auth_extra_headers_and_query_parameters() -> Result<(), Box<dyn Error>> {
    // Arrange
    let server = server(200, COMPLETION).await;
    let spec = custom(&server)
        .with_auth(Auth::Header {
            name: "api-key".to_string(),
            value: "azure-key".to_string(),
        })
        .with_header("HTTP-Referer", "https://agentty.dev")
        .with_query("api-version", "2026-01-01")
        .with_max_tokens_field(None);

    // Act
    let received = execute_golden(
        &server,
        spec,
        "custom/llama3.3",
        false,
        conformance::options(None, false, None),
    )
    .await?;

    // Assert
    assert_eq!(received.url.query(), Some("api-version=2026-01-01"));
    assert_eq!(
        received.headers.get("api-key").ok_or("api-key")?,
        "azure-key"
    );
    assert_eq!(
        received.headers.get("http-referer").ok_or("referer")?,
        "https://agentty.dev"
    );
    assert!(received.headers.get("authorization").is_none());
    let body: Value = serde_json::from_slice(&received.body)?;
    assert!(body.get("max_tokens").is_none() && body.get("max_completion_tokens").is_none());

    Ok(())
}

#[tokio::test]
async fn parses_a_recorded_completion_with_usage() -> Result<(), Box<dyn Error>> {
    // Arrange
    let server = server(200, COMPLETION).await;
    let router = Router::new([custom(&server).with_auth(Auth::Bearer("key".to_string()))])
        .expect("router builds");
    let request = conformance::golden_request(
        "custom/llama3.3",
        true,
        conformance::options(None, false, None),
    )?;

    // Act
    let completion = router.execute(request).await?;

    // Assert
    let Completion::Output {
        value, metadata, ..
    } = completion
    else {
        return Err("expected structured output".into());
    };
    assert_eq!(value, json!({"name": "Ada"}));
    assert_eq!(metadata.response_id(), Some("chatcmpl-conformance-1"));
    assert_eq!(metadata.system_fingerprint(), Some("fp_conformance"));
    let usage = metadata.usage().ok_or("usage")?;
    assert_eq!(usage.input_tokens(), Some(120));
    assert_eq!(usage.output_tokens(), Some(8));

    Ok(())
}

#[tokio::test]
async fn structured_output_modes_select_the_response_format() -> Result<(), Box<dyn Error>> {
    // Arrange
    let modes = [
        (
            StructuredOutputMode::JsonSchema,
            json!("json_schema"),
            false,
        ),
        (StructuredOutputMode::JsonObject, json!("json_object"), true),
        (
            StructuredOutputMode::SchemaPrompt,
            json!("json_schema"),
            true,
        ),
    ];

    for (mode, format_type, states_schema) in modes {
        let server = server(200, COMPLETION).await;
        let spec = custom(&server).with_structured_output(mode);

        // Act
        let received = execute_golden(
            &server,
            spec,
            "custom/llama3.3",
            false,
            conformance::options(None, false, None),
        )
        .await?;

        // Assert
        let body: Value = serde_json::from_slice(&received.body)?;
        assert_eq!(body["response_format"]["type"], format_type);
        assert_eq!(
            body["messages"][0]["content"]
                .as_str()
                .is_some_and(|content| content.contains("JSON Schema:")),
            states_schema
        );
    }

    Ok(())
}

/// Returns golden options choosing the forced-tool structured output, the
/// fallback of the prompted default.
fn forced_tool() -> ag_router::GenerationOptions {
    ag_router::GenerationOptions {
        structured_output: Some(StructuredOutputMode::ForcedTool),
        ..conformance::options(None, false, None)
    }
}

/// Returns an unstreamed completion finished for `finish_reason` with
/// `tool_calls`, each a `(name, function arguments)` pair.
fn calls_completion(finish_reason: &str, tool_calls: &[(&str, Value)]) -> String {
    let tool_calls: Vec<_> = tool_calls
        .iter()
        .enumerate()
        .map(|(index, (name, arguments))| {
            let mut function = json!({"name": name});
            if !arguments.is_null() {
                function["arguments"] = arguments.clone();
            }
            json!({"id": format!("call_{index}"), "type": "function", "function": function})
        })
        .collect();

    json!({"choices": [{
        "index": 0,
        "finish_reason": finish_reason,
        "message": {"role": "assistant", "content": null, "tool_calls": tool_calls}
    }]})
    .to_string()
}

#[tokio::test]
async fn forced_tool_fallback_reads_the_streamed_final_output_arguments()
-> Result<(), Box<dyn Error>> {
    // Arrange
    let call = |id: Option<&str>, arguments: &str| {
        let mut call = json!({"index": 0, "function": {"arguments": arguments}});
        if let Some(id) = id {
            call["id"] = json!(id);
            call["type"] = json!("function");
            call["function"]["name"] = json!("final_output");
        }
        json!({"choices": [{"index": 0, "delta": {"tool_calls": [call]}, "finish_reason": null}]})
    };
    let server = stream_server(&[
        call(Some("call_1"), "{\"name\":"),
        call(None, "\"Ada\"}"),
        json!({"choices": [{"index": 0, "delta": {}, "finish_reason": "tool_calls"}]}),
    ])
    .await;
    let request = conformance::golden_request("custom/llama3.3", true, forced_tool())?;
    let observer = Arc::new(RecordedDeltas::default());

    // Act
    let completion = Router::new([custom(&server)])
        .expect("router builds")
        .execute_streamed(request, observer.clone(), None)
        .await?;

    // Assert
    let Completion::Output { value, .. } = completion else {
        return Err("expected structured output".into());
    };
    assert_eq!(value, json!({"name": "Ada"}));
    // The answer is reported once the stream shows it is the only call.
    let deltas = observer.0.lock().map_err(|_| "poisoned")?.clone();
    assert_eq!(
        deltas,
        [ResponseDelta::Text("{\"name\":\"Ada\"}".to_string())]
    );
    let received = conformance::only_request(&server).await?;
    let body: Value = serde_json::from_slice(&received.body)?;
    assert!(body.get("response_format").is_none());
    assert!(body.get("tool_choice").is_none());
    assert_eq!(body["tools"][0]["function"]["name"], "read");
    assert_eq!(
        body["tools"][1],
        json!({
            "function": {
                "description": "Give your final answer as this tool's arguments once you need no \
                                other tool.",
                "name": "final_output",
                "parameters": conformance::format()?.schema().value()
            },
            "type": "function"
        })
    );
    let instruction = body["messages"][0]["content"]
        .as_str()
        .ok_or("instruction")?;
    assert!(instruction.contains("call the `final_output` tool"));
    assert!(instruction.contains("JSON Schema:"));

    Ok(())
}

#[tokio::test]
async fn forced_tool_fallback_without_tools_constrains_the_response_format()
-> Result<(), Box<dyn Error>> {
    // Arrange
    let server = server(200, COMPLETION).await;
    let request = conformance::golden_request("custom/llama3.3", false, forced_tool())?;

    // Act
    let completion = Router::new([custom(&server)])
        .expect("router builds")
        .execute(request)
        .await?;

    // Assert
    assert!(matches!(completion, Completion::Output { .. }));
    let received = conformance::only_request(&server).await?;
    let body: Value = serde_json::from_slice(&received.body)?;
    assert_eq!(body["response_format"]["type"], "json_schema");
    assert!(body.get("tools").is_none());
    let instruction = body["messages"][0]["content"]
        .as_str()
        .ok_or("instruction")?;
    assert!(!instruction.contains("final_output"));

    Ok(())
}

#[tokio::test]
async fn forced_tool_fallback_checks_each_final_output_answer() -> Result<(), Box<dyn Error>> {
    // Arrange
    let name = || json!("{\"name\":\"Ada\"}");
    let cases = [
        (
            calls_completion("stop", &[("final_output", name())]),
            "valid",
        ),
        (
            calls_completion("tool_calls", &[("final_output", json!({"name": "Ada"}))]),
            "valid",
        ),
        (
            calls_completion("tool_calls", &[("final_output", json!("{\"name\":1}"))]),
            "violation",
        ),
        (
            calls_completion("tool_calls", &[("final_output", Value::Null)]),
            "violation",
        ),
        (
            calls_completion(
                "tool_calls",
                &[
                    ("read", json!("{\"path\":\"a\"}")),
                    ("final_output", name()),
                ],
            ),
            "beside calls",
        ),
        (
            calls_completion(
                "stop",
                &[("final_output", name()), ("final_output", name())],
            ),
            "two answers",
        ),
        (
            calls_completion("length", &[("final_output", name())]),
            "truncated",
        ),
    ];

    for (body, expected) in cases {
        let server = server(200, &body).await;
        let request = conformance::golden_request("custom/llama3.3", true, forced_tool())?;

        // Act
        let result = Router::new([custom(&server)])
            .expect("router builds")
            .execute(request)
            .await;

        // Assert
        let error = result.as_ref().err().map(ModelError::root_cause);
        let matched = match expected {
            "valid" => matches!(&result, Ok(Completion::Output { value, .. })
                if *value == json!({"name": "Ada"})),
            "violation" => matches!(error, Some(ModelError::SchemaViolation { .. })),
            // The premature answer is dropped so the other call runs first.
            "beside calls" => matches!(&result, Ok(Completion::ToolCalls { calls, .. })
                if calls.len() == 1 && calls[0].name() == "read"),
            "two answers" => matches!(error, Some(ModelError::TerminalResponseWithToolCalls)),
            // A cut-off answer is a truncated call that must not run.
            _ => matches!(&result, Ok(Completion::Truncated { calls, .. })
                if calls.len() == 1 && calls[0].name() == "final_output"),
        };
        assert!(matched, "{expected}: {result:?}");
    }

    Ok(())
}

#[tokio::test]
async fn final_output_is_an_ordinary_call_outside_the_forced_tool_mode()
-> Result<(), Box<dyn Error>> {
    // Arrange
    let server = server(
        200,
        &calls_completion(
            "tool_calls",
            &[("final_output", json!("{\"name\":\"Ada\"}"))],
        ),
    )
    .await;
    let request = conformance::golden_request(
        "custom/llama3.3",
        true,
        conformance::options(None, false, None),
    )?;

    // Act
    let completion = Router::new([custom(&server)])
        .expect("router builds")
        .execute(request)
        .await?;

    // Assert
    let Completion::ToolCalls { calls, .. } = completion else {
        return Err("expected a tool call".into());
    };
    assert_eq!(calls[0].name(), "final_output");

    Ok(())
}

#[tokio::test]
async fn forced_tool_fallback_reserves_the_final_output_name() -> Result<(), Box<dyn Error>> {
    // Arrange
    let server = server(200, COMPLETION).await;
    let mut request = conformance::golden_request("custom/llama3.3", true, forced_tool())?;
    let ag_router::Task::Chat(chat) = &mut request.task else {
        return Err("expected a chat request".into());
    };
    chat.tools.push(ag_router::ToolDefinition::new(
        "final_output",
        "Collides.",
        json!({"type": "object"}),
    ));

    // Act
    let result = Router::new([custom(&server)])
        .expect("router builds")
        .execute(request)
        .await;

    // Assert
    assert!(matches!(
        result,
        Err(ModelError::UnsupportedOutputSchema { reason })
            if reason.contains("reserves the tool name `final_output`")
    ));
    conformance::assert_no_request(&server).await?;

    Ok(())
}

#[tokio::test]
async fn text_answers_drop_their_leading_reasoning() -> Result<(), Box<dyn Error>> {
    // Arrange
    let completion = |content: &str| {
        json!({"choices": [{
            "index": 0,
            "finish_reason": "stop",
            "message": {"role": "assistant", "content": content}
        }]})
        .to_string()
    };
    let reasoned = server(200, &completion("<think>Greet them.</think>\n\nhi")).await;
    let reasoning_only = server(200, &completion("<think>Still thinking")).await;
    let request = || {
        ag_router::ModelRequest::text_chat(
            "custom/deepseek-r1",
            vec![ag_router::ModelMessage::User("reply with hi".to_string())],
            Vec::new(),
        )
    };

    // Act
    let answered = Router::new([custom(&reasoned)])
        .expect("router builds")
        .execute(request())
        .await?;
    let unanswered = Router::new([custom(&reasoning_only)])
        .expect("router builds")
        .execute(request())
        .await;

    // Assert
    let Completion::Text { text, .. } = answered else {
        return Err("expected a text answer".into());
    };
    assert_eq!(text, "hi");
    assert!(matches!(
        unanswered.as_ref().map_err(ModelError::root_cause),
        Err(ModelError::InvalidResponse)
    ));

    Ok(())
}

#[tokio::test]
async fn replayed_assistant_messages_without_reasoning_carry_a_placeholder_or_none()
-> Result<(), Box<dyn Error>> {
    // Arrange
    let note = "No reasoning was recorded for this message.";
    let unreasoned_call = ag_router::ToolCall::from_json("call_a".to_string(), "read", "{}", None)?;
    let blank_call =
        ag_router::ToolCall::from_json("call_b".to_string(), "read", "{}", Some(String::new()))?;
    let reasoned_call = ag_router::ToolCall::from_json(
        "call_c".to_string(),
        "read",
        "{}",
        Some("Read it.".to_string()),
    )?;
    let result = |call_id: &str| ag_router::ModelMessage::ToolResult {
        call_id: call_id.to_string(),
        content: "text".to_string(),
        name: "read".to_string(),
    };
    let history = vec![
        ag_router::ModelMessage::User("Read it.".to_string()),
        ag_router::ModelMessage::AssistantToolCall(unreasoned_call),
        result("call_a"),
        ag_router::ModelMessage::AssistantToolCalls(vec![blank_call]),
        result("call_b"),
        ag_router::ModelMessage::AssistantToolCall(reasoned_call),
        result("call_c"),
        ag_router::ModelMessage::Assistant("Done.".to_string()),
        ag_router::ModelMessage::AssistantReasoning {
            content: "Again.".to_string(),
            reasoning_content: String::new(),
        },
        ag_router::ModelMessage::User("Thanks.".to_string()),
    ];
    let replaying = server(200, COMPLETION).await;
    let omitting = server(200, COMPLETION).await;
    let plain = server(200, COMPLETION).await;
    let deepseek = preset::deepseek(
        format!("{}/v1", replaying.uri()),
        "test-key",
        "deepseek-flash",
    );
    let zai = preset::zai(format!("{}/v1", omitting.uri()), "test-key", "glm-5.3");
    let request =
        |model: &str| ag_router::ModelRequest::text_chat(model, history.clone(), Vec::new());

    // Act
    let _ = Router::new([deepseek])
        .expect("router builds")
        .execute(request("deepseek/deepseek-flash"))
        .await;
    let _ = Router::new([zai])
        .expect("router builds")
        .execute(request("zai/glm-5.3"))
        .await;
    let _ = Router::new([custom(&plain)])
        .expect("router builds")
        .execute(request("custom/llama3.3"))
        .await;

    // Assert
    let replayed: Value =
        serde_json::from_slice(&conformance::only_request(&replaying).await?.body)?;
    let reasoning = |body: &Value| -> Vec<Value> {
        body["messages"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|message| message["role"] == "assistant")
            .map(|message| message["reasoning_content"].clone())
            .collect()
    };
    assert_eq!(
        reasoning(&replayed),
        [
            json!(note),
            json!(note),
            json!("Read it."),
            json!(note),
            json!(note)
        ]
    );
    // Z.ai replays recorded reasoning only, and no field without it.
    let omitted: Value = serde_json::from_slice(&conformance::only_request(&omitting).await?.body)?;
    let fields = omitted["messages"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|message| message["role"] == "assistant")
        .map(|message| message.get("reasoning_content").cloned())
        .collect::<Vec<_>>();
    assert_eq!(fields, [None, None, Some(json!("Read it.")), None, None]);
    let unreplayed: Value = serde_json::from_slice(&conformance::only_request(&plain).await?.body)?;
    assert_eq!(
        reasoning(&unreplayed),
        [
            Value::Null,
            Value::Null,
            Value::Null,
            Value::Null,
            json!("")
        ]
    );

    Ok(())
}

#[tokio::test]
async fn compat_quirks_apply_only_when_opted_in() -> Result<(), Box<dyn Error>> {
    // Arrange
    let instructions = "[application instructions for this turn]\nBe brief.";
    let separate = json!([
        {"content": "Who wrote it?", "role": "user"},
        {"content": instructions, "role": "user"}
    ]);
    let joined = json!([{
        "content": format!("Who wrote it?\n\n{instructions}"),
        "role": "user"
    }]);
    // Each quirk flips alone, so neither opt-in implies the other.
    let cases = [
        (None, None, "max_completion_tokens", &separate),
        (
            Some(InstructionPlacement::JoinPreviousUser),
            None,
            "max_completion_tokens",
            &joined,
        ),
        (
            None,
            Some(MaxTokensField::MaxTokens),
            "max_tokens",
            &separate,
        ),
        (
            Some(InstructionPlacement::JoinPreviousUser),
            Some(MaxTokensField::MaxTokens),
            "max_tokens",
            &joined,
        ),
    ];

    for (placement, field, bound_field, messages) in cases {
        let server = server(200, COMPLETION).await;
        let mut spec = custom(&server);
        if let Some(placement) = placement {
            spec = spec.with_instruction_placement(placement);
        }
        if let Some(field) = field {
            spec = spec.with_max_tokens_field(Some(field));
        }
        let opted_in = (placement, field);
        let mut request = ag_router::ModelRequest::text_chat(
            "custom/llama3.3",
            vec![
                ag_router::ModelMessage::User("Who wrote it?".to_string()),
                ag_router::ModelMessage::Instructions("Be brief.".to_string()),
            ],
            Vec::new(),
        );
        request.options.max_output_tokens = std::num::NonZeroU32::new(64);

        // Act
        let _ = Router::new([spec])
            .expect("router builds")
            .execute(request)
            .await;
        let received = conformance::only_request(&server).await?;

        // Assert
        let body: Value = serde_json::from_slice(&received.body)?;
        assert_eq!(&body["messages"], messages, "opted in: {opted_in:?}");
        assert_eq!(body[bound_field], 64, "opted in: {opted_in:?}");
        assert_eq!(body["stream"], true);
        assert_eq!(body["stream_options"], json!({"include_usage": true}));
        assert_eq!(body.as_object().ok_or("object")?.len(), 5);
    }

    Ok(())
}

#[tokio::test]
async fn maps_provider_errors_with_custom_overflow_markers() -> Result<(), Box<dyn Error>> {
    // Arrange
    let overflow = server(
        400,
        r#"{"error":{"message":"Prompt is TOO LONG for this model"}}"#,
    )
    .await;
    let quota = server(429, RATE_LIMITED).await;
    let unauthorized = server(401, r#"{"error":{"message":"bad key"}}"#).await;
    let spec = |server: &MockServer| {
        custom(server)
            .with_display_name("Custom Gateway")
            .with_overflow_marker("Prompt is too long")
            .with_query("key", "query-secret")
    };
    let request = || {
        conformance::golden_request(
            "custom/llama3.3",
            false,
            conformance::options(None, false, None),
        )
    };

    // Act
    let overflow_error = Router::new([spec(&overflow)])
        .expect("router builds")
        .execute(request()?)
        .await
        .err()
        .ok_or("overflow should fail")?;
    let quota_error = Router::new([spec(&quota)])
        .expect("router builds")
        .execute(request()?)
        .await
        .err()
        .ok_or("quota should fail")?;
    let unauthorized_error = Router::new([spec(&unauthorized)])
        .expect("router builds")
        .execute(request()?)
        .await
        .err()
        .ok_or("unauthorized should fail")?;

    // Assert
    assert_eq!(overflow_error.error_class(), ErrorClass::ContextOverflow);
    assert!(quota_error.is_quota_exceeded());
    assert_eq!(quota_error.http_status(), Some(429));
    assert_eq!(unauthorized_error.error_class(), ErrorClass::Provider);
    assert!(
        unauthorized_error
            .to_string()
            .contains("Custom Gateway returned HTTP 401")
    );
    assert!(!conformance::error_chain(&unauthorized_error).contains("query-secret"));

    Ok(())
}

/// Starts a server answering every Chat Completions request with `chunks`
/// as a server-sent event stream ended by `[DONE]`.
async fn stream_server(chunks: &[Value]) -> MockServer {
    let mut body = events(chunks);
    body.push_str("data: [DONE]\n\n");

    event_stream_server(body).await
}

/// Serializes `chunks` as server-sent events.
fn events(chunks: &[Value]) -> String {
    let mut body = String::new();
    for chunk in chunks {
        let _ = write!(body, "data: {chunk}\n\n");
    }

    body
}

/// Starts a server answering every Chat Completions request with the
/// event stream `body`.
async fn event_stream_server(body: String) -> MockServer {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v1/chat/completions"))
        .respond_with(mock::reply(200, body, "text/event-stream"))
        .mount(&server)
        .await;

    server
}

/// Records every streamed delta in order.
#[derive(Default)]
struct RecordedDeltas(Mutex<Vec<ResponseDelta>>);

#[async_trait]
impl DeltaObserver for RecordedDeltas {
    async fn delta(&self, delta: ResponseDelta) {
        if let Ok(mut deltas) = self.0.lock() {
            deltas.push(delta);
        }
    }
}

#[tokio::test]
async fn streams_deltas_into_the_completion_an_unstreamed_response_returns()
-> Result<(), Box<dyn Error>> {
    // Arrange
    let unstreamed = server(
        200,
        &json!({
            "id": "chatcmpl-7",
            "model": "llama3.3",
            "system_fingerprint": "fp_7",
            "choices": [{
                "index": 0,
                "finish_reason": "tool_calls",
                "message": {
                    "role": "assistant",
                    "content": "Reading both.",
                    "reasoning_content": "Need a and b.",
                    "tool_calls": [
                        {"id": "call_a", "type": "function",
                         "function": {"name": "read", "arguments": "{\"path\":\"a.txt\"}"}},
                        {"id": "call_b", "type": "function",
                         "function": {"name": "read", "arguments": "{\"path\":\"b.txt\"}"}}
                    ]
                }
            }],
            "usage": {"prompt_tokens": 120, "completion_tokens": 30, "total_tokens": 150}
        })
        .to_string(),
    )
    .await;
    let call = |index: u64, id: Option<&str>, name: Option<&str>, arguments: &str| {
        let mut call = json!({"index": index, "function": {"arguments": arguments}});
        if let Some(id) = id {
            call["id"] = json!(id);
            call["type"] = json!("function");
        }
        if let Some(name) = name {
            call["function"]["name"] = json!(name);
        }
        json!({"id": "chatcmpl-7", "model": "llama3.3", "system_fingerprint": "fp_7",
               "choices": [{"index": 0, "delta": {"tool_calls": [call]}, "finish_reason": null}]})
    };
    let delta = |delta: Value| json!({"id": "chatcmpl-7", "choices": [{"index": 0, "delta": delta, "finish_reason": null}]});
    let streamed = stream_server(&[
        delta(json!({"role": "assistant", "content": ""})),
        delta(json!({"reasoning_content": "Need a "})),
        delta(json!({"reasoning_content": "and b."})),
        delta(json!({"content": "Reading "})),
        delta(json!({"content": "both."})),
        call(0, Some("call_a"), Some("read"), ""),
        call(0, None, None, "{\"path\":"),
        call(0, None, None, "\"a.txt\"}"),
        call(1, Some("call_b"), Some("read"), "{\"path\":\"b.txt\"}"),
        json!({"choices": [{"index": 0, "delta": {}, "finish_reason": "tool_calls"}]}),
        json!({"choices": [],
               "usage": {"prompt_tokens": 120, "completion_tokens": 30, "total_tokens": 150}}),
    ])
    .await;
    let spec = |server: &MockServer| custom(server).with_reasoning_text_replay(true);
    let request = || {
        conformance::golden_request(
            "custom/llama3.3",
            true,
            conformance::options(None, false, None),
        )
    };
    let observer = Arc::new(RecordedDeltas::default());

    // Act
    let expected = Router::new([spec(&unstreamed)])
        .expect("router builds")
        .execute(request()?)
        .await?;
    let completion = Router::new([spec(&streamed)])
        .expect("router builds")
        .execute_streamed(request()?, observer.clone(), None)
        .await?;
    let unobserved = Router::new([spec(&streamed)])
        .expect("router builds")
        .execute(request()?)
        .await?;

    // Assert
    let expected = delivery::delivered_whole(expected);
    assert_eq!(delivery::delivered_whole(completion), expected);
    assert_eq!(delivery::delivered_whole(unobserved), expected);
    let deltas = observer.0.lock().map_err(|_| "poisoned")?.clone();
    let arguments = |index: usize, arguments: &str| ResponseDelta::ToolArguments {
        arguments: arguments.to_string(),
        index,
    };
    assert_eq!(
        deltas,
        [
            ResponseDelta::Reasoning("Need a ".to_string()),
            ResponseDelta::Reasoning("and b.".to_string()),
            ResponseDelta::Text("Reading ".to_string()),
            ResponseDelta::Text("both.".to_string()),
            arguments(0, "{\"path\":"),
            arguments(0, "\"a.txt\"}"),
            arguments(1, "{\"path\":\"b.txt\"}"),
        ]
    );
    let received = conformance::only_request(&unstreamed).await?;
    let body: Value = serde_json::from_slice(&received.body)?;
    assert_eq!(body["stream"], true);
    assert_eq!(body["stream_options"], json!({"include_usage": true}));

    Ok(())
}

#[tokio::test]
async fn stream_usage_can_be_turned_off_and_read_from_the_choice() -> Result<(), Box<dyn Error>> {
    // Arrange
    let server = stream_server(&[
        json!({"choices": [{"index": 0, "delta": {"content": "{\"name\":\"Ada\"}"}}]}),
        json!({"choices": [{"index": 0, "delta": {}, "finish_reason": "stop",
                            "usage": {"prompt_tokens": 9, "completion_tokens": 4}}]}),
    ])
    .await;
    let request = conformance::golden_request(
        "custom/llama3.3",
        false,
        conformance::options(None, false, None),
    )?;

    // Act
    let completion = Router::new([custom(&server).with_stream_usage(false)])
        .expect("router builds")
        .execute(request)
        .await?;

    // Assert
    let Completion::Output {
        value, metadata, ..
    } = completion
    else {
        return Err("expected structured output".into());
    };
    assert_eq!(value, json!({"name": "Ada"}));
    assert_eq!(metadata.usage().ok_or("usage")?.input_tokens(), Some(9));
    let body: Value = serde_json::from_slice(&conformance::only_request(&server).await?.body)?;
    assert_eq!(body["stream"], true);
    assert!(body.get("stream_options").is_none());

    Ok(())
}

#[tokio::test]
async fn reads_a_stream_that_closes_without_done_and_keeps_top_level_usage()
-> Result<(), Box<dyn Error>> {
    // Arrange
    let mut body = events(&[json!({
        "choices": [],
        "usage": {"prompt_tokens": 9, "completion_tokens": 4}
    })]);
    // The last chunk closes the stream without its blank line.
    let last = json!({"choices": [{"index": 0, "delta": {"content": "{\"name\":\"Ada\"}"},
                                   "finish_reason": "stop", "usage": {"prompt_tokens": 1}}]});
    let _ = write!(body, "data: {last}");
    let server = event_stream_server(body).await;
    let request = conformance::golden_request(
        "custom/llama3.3",
        false,
        conformance::options(None, false, None),
    )?;
    let observer = Arc::new(RecordedDeltas::default());

    // Act
    let completion = Router::new([custom(&server)])
        .expect("router builds")
        .execute_streamed(request, observer.clone(), None)
        .await?;

    // Assert
    let Completion::Output { metadata, .. } = completion else {
        return Err("expected structured output".into());
    };
    assert_eq!(metadata.usage().ok_or("usage")?.input_tokens(), Some(9));
    let deltas = observer.0.lock().map_err(|_| "poisoned")?.clone();
    assert_eq!(
        deltas,
        [ResponseDelta::Text("{\"name\":\"Ada\"}".to_string())]
    );

    Ok(())
}

#[tokio::test]
async fn classifies_failures_reported_inside_the_stream() -> Result<(), Box<dyn Error>> {
    // Arrange
    let overflow = stream_server(&[
        json!({"choices": [{"index": 0, "delta": {"content": "partial"}}]}),
        json!({"error": {"code": "context_length_exceeded", "message": "too long"}}),
    ])
    .await;
    let unfinished =
        stream_server(&[json!({"choices": [{"index": 0, "delta": {"content": "par"}}]})]).await;
    let request = || {
        conformance::golden_request(
            "custom/llama3.3",
            false,
            conformance::options(None, false, None),
        )
    };

    // Act
    let overflow_error = Router::new([custom(&overflow)])
        .expect("router builds")
        .execute(request()?)
        .await
        .err()
        .ok_or("the error chunk should fail the request")?;
    let unfinished_error = Router::new([custom(&unfinished)])
        .expect("router builds")
        .execute(request()?)
        .await
        .err()
        .ok_or("a stream without a finished choice should fail")?;

    // Assert
    assert_eq!(overflow_error.error_class(), ErrorClass::ContextOverflow);
    assert!(
        conformance::error_chain(&overflow_error)
            .contains("custom response failed with `context_length_exceeded`: too long")
    );
    assert_eq!(unfinished_error.error_class(), ErrorClass::Transport);

    Ok(())
}

#[tokio::test]
async fn rejects_an_invalid_specification_before_any_request() -> Result<(), Box<dyn Error>> {
    // Arrange
    let server = server(200, COMPLETION).await;
    let spec = custom(&server).with_auth(Auth::Bearer(" ".to_string()));
    let request = conformance::golden_request(
        "custom/llama3.3",
        false,
        conformance::options(None, false, None),
    )?;

    // Act
    let error = Router::new([spec])
        .expect("router builds")
        .execute(request)
        .await;

    // Assert
    assert!(matches!(
        error,
        Err(ModelError::InvalidProviderConfig { .. })
    ));
    conformance::assert_no_request(&server).await
}

#[tokio::test]
async fn reads_the_cost_a_gateway_reports_with_its_usage() -> Result<(), Box<dyn Error>> {
    // Arrange
    // The usage chunk of a gateway that reports what it charged, after the
    // one `OpenRouter` sends.
    let reported = json!({
        "prompt_tokens": 10036, "completion_tokens": 740, "total_tokens": 10776,
        "cost": 0.000_859_836, "is_byok": false,
        "prompt_tokens_details": {"cached_tokens": 7412, "cache_write_tokens": 0},
        "cost_details": {"upstream_inference_cost": 0.000_859_836},
        "completion_tokens_details": {"reasoning_tokens": 534}
    });
    let streamed = stream_server(&[
        json!({"choices": [{"index": 0, "delta": {"content": "{\"name\":\"Ada\"}"}}]}),
        json!({"choices": [{"index": 0, "delta": {"content": ""}, "finish_reason": "stop"}],
               "usage": reported}),
    ])
    .await;
    let unstreamed = server(
        200,
        &json!({
            "choices": [{"index": 0, "finish_reason": "stop",
                         "message": {"role": "assistant", "content": "{\"name\":\"Ada\"}"}}],
            "usage": reported
        })
        .to_string(),
    )
    .await;
    let plain = server(200, COMPLETION).await;
    let request = || {
        conformance::golden_request(
            "custom/llama3.3",
            false,
            conformance::options(None, false, None),
        )
    };

    // Act
    let reading = |server: &MockServer| {
        Router::new([custom(server).with_reported_cost(true)]).expect("router builds")
    };
    // A specification reads no cost unless it says so, or once it turns
    // the reading off again.
    let unread_streamed = Router::new([custom(&streamed)])
        .expect("router builds")
        .execute(request()?)
        .await?;
    let turned_off = custom(&unstreamed)
        .with_reported_cost(true)
        .with_reported_cost(false);
    let unread_unstreamed = Router::new([turned_off])
        .expect("router builds")
        .execute(request()?)
        .await?;
    let streamed = reading(&streamed).execute(request()?).await?;
    let unstreamed = reading(&unstreamed).execute(request()?).await?;
    let unpriced = reading(&plain).execute(request()?).await?;

    // Assert
    let usage = |completion: &Completion| {
        let Completion::Output { metadata, .. } = completion else {
            return None;
        };

        metadata.usage().copied()
    };
    let streamed = usage(&streamed).ok_or("streamed usage")?;
    assert_eq!(streamed.cost_micro_usd(), Some(860));
    assert_eq!(streamed.input_tokens(), Some(10036));
    assert_eq!(streamed.cache_hit_tokens(), Some(7412));
    assert_eq!(usage(&unstreamed), Some(streamed));
    assert_eq!(usage(&unpriced).ok_or("usage")?.cost_micro_usd(), None);
    let unread = Some(streamed.with_cost_micro_usd(None));
    assert_eq!(usage(&unread_streamed), unread);
    assert_eq!(usage(&unread_unstreamed), unread);
    // The cost arrives unasked: the request carries no field for it.
    let body: Value = serde_json::from_slice(&conformance::only_request(&plain).await?.body)?;
    assert!(body.get("usage").is_none());

    Ok(())
}

#[tokio::test]
async fn reads_no_cost_from_a_response_billed_to_the_users_own_key() -> Result<(), Box<dyn Error>> {
    // Arrange
    // The gateway charged only its fee; the provider bills the rest itself.
    let own_key = json!({"prompt_tokens": 120, "completion_tokens": 8, "cost": 0.000_043,
                         "is_byok": true});
    let streamed = stream_server(&[
        json!({"choices": [{"index": 0, "delta": {"content": "{\"name\":\"Ada\"}"}}]}),
        json!({"choices": [{"index": 0, "delta": {}, "finish_reason": "stop"}],
               "usage": own_key}),
    ])
    .await;
    let unstreamed = server(
        200,
        &json!({
            "choices": [{"index": 0, "finish_reason": "stop",
                         "message": {"role": "assistant", "content": "{\"name\":\"Ada\"}"}}],
            "usage": own_key
        })
        .to_string(),
    )
    .await;

    for server in [streamed, unstreamed] {
        let request = conformance::golden_request(
            "custom/llama3.3",
            false,
            conformance::options(None, false, None),
        )?;

        // Act
        let completion = Router::new([custom(&server).with_reported_cost(true)])
            .expect("router builds")
            .execute(request)
            .await?;

        // Assert
        let Completion::Output { metadata, .. } = completion else {
            return Err("expected structured output".into());
        };
        let usage = metadata.usage().ok_or("usage")?;
        assert_eq!(usage.input_tokens(), Some(120));
        assert_eq!(usage.cost_micro_usd(), None);
    }

    Ok(())
}

#[tokio::test]
async fn keeps_the_usage_of_a_response_without_choices() -> Result<(), Box<dyn Error>> {
    // Arrange
    let server = server(
        200,
        &json!({
            "id": "chatcmpl-9",
            "choices": [],
            "usage": {"prompt_tokens": 120, "completion_tokens": 0, "cost": 0.000_012}
        })
        .to_string(),
    )
    .await;
    let request = conformance::golden_request(
        "custom/llama3.3",
        false,
        conformance::options(None, false, None),
    )?;

    // Act
    let error = Router::new([custom(&server).with_reported_cost(true)])
        .expect("router builds")
        .execute(request)
        .await
        .err()
        .ok_or("a response without choices should fail")?;

    // Assert
    assert!(matches!(error.root_cause(), ModelError::InvalidResponse));
    let metadata = error.metadata().ok_or("metadata")?;
    assert_eq!(metadata.response_id(), Some("chatcmpl-9"));
    let usage = metadata.usage().ok_or("usage")?;
    assert_eq!(usage.input_tokens(), Some(120));
    assert_eq!(usage.cost_micro_usd(), Some(12));

    Ok(())
}

/// Returns an unstreamed completion whose choice finished for `error` after
/// partial text, reporting `error` on the choice.
fn failed_choice(error: &Value) -> String {
    json!({
        "id": "chatcmpl-9",
        "choices": [{"index": 0, "finish_reason": "error", "error": error,
            "message": {"role": "assistant", "content": "Partial"}}],
        "usage": {"prompt_tokens": 120, "completion_tokens": 3}
    })
    .to_string()
}

#[tokio::test]
async fn never_resends_a_response_whose_choice_reports_an_error_that_is_not_transient()
-> Result<(), Box<dyn Error>> {
    // Arrange
    let server = server(
        200,
        &failed_choice(&json!({"code": 402, "message": "insufficient credits"})),
    )
    .await;
    let policy = RetryPolicy::default().with_base_delay(Duration::from_millis(1));
    let request = conformance::golden_request(
        "custom/llama3.3",
        false,
        conformance::options(None, false, None),
    )?;

    // Act
    let error = Router::new([custom(&server).with_retry(policy)])
        .expect("router builds")
        .execute(request)
        .await
        .err()
        .ok_or("a choice that reports an error should fail the request")?;

    // Assert
    conformance::only_request(&server).await?;
    assert_eq!(error.error_class(), ErrorClass::Provider);
    assert!(
        conformance::error_chain(&error)
            .contains("custom response failed with `402`: insufficient credits"),
        "{error}"
    );
    let metadata = error.metadata().ok_or("metadata")?;
    assert_eq!(
        metadata.usage().and_then(|usage| usage.input_tokens()),
        Some(120)
    );
    assert_eq!(metadata.discarded_usage().len(), 0);

    Ok(())
}

#[tokio::test]
async fn classifies_an_error_reported_on_a_choice_or_beside_the_choices()
-> Result<(), Box<dyn Error>> {
    // Arrange
    let too_long = json!({"code": 400, "message": "too long",
        "metadata": {"error_type": "context_length_exceeded"}});
    let named = json!({"code": "context_length_exceeded", "message": "too long"});
    let unstreamed = server(200, &failed_choice(&named)).await;
    let without_choices = server(200, &json!({"choices": [], "error": named}).to_string()).await;
    let streamed = stream_server(&[
        json!({"choices": [{"index": 0, "delta": {"content": "partial"}}]}),
        json!({"choices": [{"index": 0, "delta": {"content": ""},
            "finish_reason": "error", "error": named}]}),
    ])
    .await;
    let unnamed = server(200, &failed_choice(&too_long)).await;

    for (server, class) in [
        (&unstreamed, ErrorClass::ContextOverflow),
        (&without_choices, ErrorClass::ContextOverflow),
        (&streamed, ErrorClass::ContextOverflow),
        (&unnamed, ErrorClass::Provider),
    ] {
        let request = conformance::golden_request(
            "custom/llama3.3",
            false,
            conformance::options(None, false, None),
        )?;

        // Act
        let error = Router::new([custom(server)])
            .expect("router builds")
            .execute(request)
            .await
            .err()
            .ok_or("a reported error should fail the request")?;

        // Assert
        conformance::only_request(server).await?;
        assert_eq!(error.error_class(), class, "{error}");
        assert!(
            conformance::error_chain(&error).contains("too long"),
            "{error}"
        );
    }

    Ok(())
}

#[tokio::test]
async fn reads_a_finished_response_whose_error_field_reports_nothing() -> Result<(), Box<dyn Error>>
{
    // Arrange
    let nothing = [
        Value::Null,
        json!("none"),
        json!({}),
        json!({"code": null, "type": null, "message": null}),
    ];

    let answer = "{\"name\":\"Ada\"}";

    for error in nothing {
        let message = json!({"role": "assistant", "content": answer});
        let on_choice = json!({"choices": [{"index": 0, "finish_reason": "stop",
            "error": error, "message": message}]});
        let on_body = json!({"error": error, "choices": [{"index": 0,
            "finish_reason": "stop", "message": message}]});
        let finished = json!({"index": 0, "delta": {"content": answer},
            "finish_reason": "stop"});
        let mut failed_choice = finished.clone();
        failed_choice["error"] = error.clone();
        let servers = [
            server(200, &on_choice.to_string()).await,
            server(200, &on_body.to_string()).await,
            stream_server(&[json!({"choices": [failed_choice]})]).await,
            stream_server(&[json!({"error": error, "choices": [finished]})]).await,
        ];

        for server in servers {
            let request = conformance::golden_request(
                "custom/llama3.3",
                false,
                conformance::options(None, false, None),
            )?;

            // Act
            let completion = Router::new([custom(&server)])
                .expect("router builds")
                .execute(request)
                .await;

            // Assert
            assert!(
                matches!(&completion, Ok(Completion::Output { value, .. })
                    if *value == json!({"name": "Ada"})),
                "{error}: {completion:?}"
            );
        }
    }

    Ok(())
}

#[tokio::test]
async fn resends_an_unstreamed_response_that_finishes_for_an_unreported_error()
-> Result<(), Box<dyn Error>> {
    // Arrange
    let server = server(
        200,
        &json!({
            "id": "chatcmpl-9",
            "choices": [{"index": 0, "finish_reason": "error",
                "message": {"role": "assistant", "content": "Partial"}}],
            "usage": {"prompt_tokens": 120, "completion_tokens": 3}
        })
        .to_string(),
    )
    .await;
    let policy = RetryPolicy::default()
        .with_base_delay(Duration::from_millis(1))
        .with_max_attempts(2);
    let request = conformance::golden_request(
        "custom/llama3.3",
        false,
        conformance::options(None, false, None),
    )?;

    // Act
    let error = Router::new([custom(&server).with_retry(policy)])
        .expect("router builds")
        .execute(request)
        .await
        .err()
        .ok_or("a response that keeps ending with an error should fail")?;

    // Assert
    let requests = server.received_requests().await.ok_or("requests")?;
    assert_eq!(requests.len(), 2);
    assert_eq!(error.error_class(), ErrorClass::Provider);
    assert_eq!(error.http_status(), Some(500));
    assert!(
        error
            .to_string()
            .contains("the provider ended the response with an error and gave no detail"),
        "{error}"
    );
    let metadata = error.metadata().ok_or("metadata")?;
    assert_eq!(
        metadata.usage().and_then(|usage| usage.input_tokens()),
        Some(120)
    );
    assert_eq!(metadata.discarded_usage().len(), 1);

    Ok(())
}

/// Returns the `read` tool the thought-signature exchanges offer.
fn read_tool() -> ag_router::ToolDefinition {
    ag_router::ToolDefinition::new(
        "read",
        "Read one file.",
        json!({"type": "object", "properties": {"path": {"type": "string"}}}),
    )
}

/// Starts a server answering its first Chat Completions request with `first`
/// of `content_type`, and every later one with [`COMPLETION`], so both steps
/// of a tool exchange reach the same server.
async fn exchange_server(first: String, content_type: &str) -> MockServer {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v1/chat/completions"))
        .respond_with(mock::reply(200, first, content_type))
        .up_to_n_times(1)
        .with_priority(1)
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/v1/chat/completions"))
        .respond_with(mock::reply(200, COMPLETION, "application/json"))
        .mount(&server)
        .await;

    server
}

/// Returns the origin a thought signature from `base_url` records: the
/// lowercase hex SHA-256 digest of the URL without a trailing `/`.
fn signature_origin(base_url: &str) -> String {
    Sha256::digest(base_url.trim_end_matches('/').as_bytes())
        .iter()
        .fold(String::new(), |mut hex, byte| {
            let _ = write!(hex, "{byte:02x}");
            hex
        })
}

/// Runs the first step of a tool exchange on `server` and returns its calls.
async fn first_step(server: &MockServer) -> Result<Vec<ag_router::ToolCall>, Box<dyn Error>> {
    let request = ag_router::ModelRequest::text_chat(
        "custom/gemini-3-flash",
        vec![ag_router::ModelMessage::User("Read both.".to_string())],
        vec![read_tool()],
    );

    completed_calls(Router::new([custom(server)])?.execute(request).await?)
}

/// Runs the second step of a tool exchange: replays `calls`, answered with
/// their results, to `server` through `spec`, and returns the replayed
/// assistant tool-call message of the last request the server received.
async fn replay_calls(
    server: &MockServer,
    spec: ProviderSpec,
    model: &str,
    calls: Vec<ag_router::ToolCall>,
) -> Result<Value, Box<dyn Error>> {
    let mut history = vec![ag_router::ModelMessage::User("Read both.".to_string())];
    let results = calls
        .iter()
        .map(|call| ag_router::ModelMessage::ToolResult {
            call_id: call.id().to_string(),
            content: "text".to_string(),
            name: call.name().to_string(),
        })
        .collect::<Vec<_>>();
    history.push(ag_router::ModelMessage::AssistantToolCalls(calls));
    history.extend(results);
    let request = ag_router::ModelRequest::text_chat(model, history, vec![read_tool()]);
    let _ = Router::new([spec])?.execute(request).await;
    let requests = server
        .received_requests()
        .await
        .ok_or("request recording disabled")?;
    let body: Value = serde_json::from_slice(&requests.last().ok_or("no request")?.body)?;

    Ok(body["messages"][1].clone())
}

/// Returns the calls of `completion`, failing for any other completion.
fn completed_calls(completion: Completion) -> Result<Vec<ag_router::ToolCall>, Box<dyn Error>> {
    match completion {
        Completion::ToolCalls { calls, .. } => Ok(calls),
        other => Err(format!("expected tool calls, got {other:?}").into()),
    }
}

/// Returns the signatures `calls` carry, as `(provider, value)` pairs.
fn signatures(calls: &[ag_router::ToolCall]) -> Vec<Option<(String, String)>> {
    calls
        .iter()
        .map(|call| {
            call.thought_signature().map(|signature| {
                (
                    signature.provider().to_string(),
                    signature.value().to_string(),
                )
            })
        })
        .collect()
}

#[tokio::test]
async fn replays_the_thought_signature_of_an_unstreamed_call_to_its_provider()
-> Result<(), Box<dyn Error>> {
    // Arrange
    // Gemini signs only the first of parallel calls.
    let server = exchange_server(
        json!({"choices": [{"index": 0, "finish_reason": "tool_calls", "message": {
            "role": "assistant",
            "content": null,
            "tool_calls": [
                {"id": "call_a", "type": "function",
                 "function": {"name": "read", "arguments": "{\"path\":\"a.txt\"}"},
                 "extra_content": {"google": {"thought_signature": "sig-a"}}},
                {"id": "call_b", "type": "function",
                 "function": {"name": "read", "arguments": "{\"path\":\"b.txt\"}"}}
            ]
        }}]})
        .to_string(),
        "application/json",
    )
    .await;

    // Act
    let calls = first_step(&server).await?;
    let read_signatures = signatures(&calls);
    let origin = calls[0].thought_signature().map(|signature| {
        (
            signature.model().to_string(),
            signature.origin().to_string(),
        )
    });
    // A trailing `/` on the base URL names the same server.
    let slashed = ProviderSpec::new(
        "custom",
        WireProtocol::ChatCompletions,
        format!("{}/v1/", server.uri()),
    );
    let replayed = replay_calls(&server, slashed, "custom/gemini-3-flash", calls).await?;

    // Assert
    assert_eq!(
        read_signatures,
        [Some(("custom".to_string(), "sig-a".to_string())), None]
    );
    assert_eq!(
        origin,
        Some((
            "gemini-3-flash".to_string(),
            signature_origin(&format!("{}/v1", server.uri()))
        ))
    );
    assert_eq!(
        replayed["tool_calls"][0]["extra_content"],
        json!({"google": {"thought_signature": "sig-a"}})
    );
    assert_eq!(replayed["tool_calls"][1].get("extra_content"), None);

    Ok(())
}

#[tokio::test]
async fn replays_the_thought_signatures_of_streamed_calls_to_their_provider()
-> Result<(), Box<dyn Error>> {
    // Arrange
    let fragment = |fragment: Value| json!({"choices": [{"index": 0, "delta": {"tool_calls": [fragment]}, "finish_reason": null}]});
    // A signature may come with a call's first fragment or a later one, and
    // an empty one before it is none.
    let mut body = events(&[
        fragment(json!({"index": 0, "id": "call_a", "type": "function",
            "function": {"name": "read", "arguments": ""},
            "extra_content": {"google": {"thought_signature": "sig-a"}}})),
        fragment(json!({"index": 0, "function": {"arguments": "{\"path\":\"a.txt\"}"}})),
        fragment(json!({"index": 1, "id": "call_b", "type": "function",
            "function": {"name": "read", "arguments": "{\"path\":"},
            "extra_content": {"google": {"thought_signature": ""}}})),
        fragment(json!({"index": 1, "function": {"arguments": "\"b.txt\"}"},
            "extra_content": {"google": {"thought_signature": "sig-b"}}})),
        json!({"choices": [{"index": 0, "delta": {}, "finish_reason": "tool_calls"}]}),
    ]);
    body.push_str("data: [DONE]\n\n");
    let server = exchange_server(body, "text/event-stream").await;

    // Act
    let calls = first_step(&server).await?;
    let read_signatures = signatures(&calls);
    let replayed = replay_calls(&server, custom(&server), "custom/gemini-3-flash", calls).await?;

    // Assert
    assert_eq!(
        read_signatures,
        [
            Some(("custom".to_string(), "sig-a".to_string())),
            Some(("custom".to_string(), "sig-b".to_string()))
        ]
    );
    let replayed_signatures = replayed["tool_calls"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|call| call["extra_content"]["google"]["thought_signature"].clone())
        .collect::<Vec<_>>();
    assert_eq!(replayed_signatures, [json!("sig-a"), json!("sig-b")]);

    Ok(())
}

#[tokio::test]
async fn never_sends_a_thought_signature_to_another_provider_server_model_or_protocol()
-> Result<(), Box<dyn Error>> {
    // Arrange
    // Each case differs from where the signature came from in one way only.
    let signed = |base_url: String| -> Result<Vec<ag_router::ToolCall>, ModelError> {
        Ok(vec![
            ag_router::ToolCall::from_json("call_a".to_string(), "read", "{}", None)?
                .with_thought_signature(Some(ag_router::ThoughtSignature::new(
                    "custom",
                    "gemini-3-flash",
                    signature_origin(&base_url),
                    "sig-a",
                )))?,
        ])
    };
    let any_path = || async {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .respond_with(mock::reply(400, "{}", "application/json"))
            .mount(&server)
            .await;
        server
    };
    let other_id = any_path().await;
    let other_model = any_path().await;
    let other_server = any_path().await;
    let responses = any_path().await;
    let anthropic = any_path().await;
    let base_url = |server: &MockServer| format!("{}/v1", server.uri());
    let chat = |id: &str, server: &MockServer| {
        ProviderSpec::new(id, WireProtocol::ChatCompletions, base_url(server))
    };
    let cases = [
        (
            &other_id,
            chat("other", &other_id),
            "other/gemini-3-flash",
            base_url(&other_id),
        ),
        (
            &other_model,
            chat("custom", &other_model),
            "custom/gemini-3-pro",
            base_url(&other_model),
        ),
        (
            &other_server,
            chat("custom", &other_server),
            "custom/gemini-3-flash",
            "http://127.0.0.1:1/v1".to_string(),
        ),
        (
            &responses,
            ProviderSpec::new("custom", WireProtocol::Responses, base_url(&responses)),
            "custom/gemini-3-flash",
            base_url(&responses),
        ),
        (
            &anthropic,
            ProviderSpec::new(
                "custom",
                WireProtocol::AnthropicMessages,
                base_url(&anthropic),
            )
            .with_auth(Auth::Header {
                name: "x-api-key".to_string(),
                value: "test-key".to_string(),
            }),
            "custom/gemini-3-flash",
            base_url(&anthropic),
        ),
    ];

    for (server, spec, model, signed_at) in cases {
        // Act
        let _ = replay_calls(server, spec, model, signed(signed_at)?).await?;

        // Assert
        let body = String::from_utf8(conformance::only_request(server).await?.body)?;
        assert!(body.contains("call_a"), "{model}: {body}");
        assert!(!body.contains("sig-a"), "{model}: {body}");
        assert!(!body.contains("thought_signature"), "{model}: {body}");
    }

    Ok(())
}

#[tokio::test]
async fn moves_the_signature_of_a_dropped_forced_tool_answer_to_the_first_kept_call()
-> Result<(), Box<dyn Error>> {
    // Arrange
    // Gemini signed only the answer, which comes first and is dropped so the
    // read runs before the model answers again.
    let server = exchange_server(
        json!({"choices": [{"index": 0, "finish_reason": "tool_calls", "message": {
            "role": "assistant",
            "content": null,
            "tool_calls": [
                {"id": "call_answer", "type": "function",
                 "function": {"name": "final_output", "arguments": "{\"name\":\"Ada\"}"},
                 "extra_content": {"google": {"thought_signature": "sig-step"}}},
                {"id": "call_read", "type": "function",
                 "function": {"name": "read", "arguments": "{\"path\":\"a.txt\"}"}}
            ]
        }}]})
        .to_string(),
        "application/json",
    )
    .await;
    let request = conformance::golden_request("custom/gemini-3-flash", true, forced_tool())?;

    // Act
    let completion = Router::new([custom(&server)])?.execute(request).await?;
    let calls = completed_calls(completion)?;
    let read_signatures = signatures(&calls);
    let replayed = replay_calls(&server, custom(&server), "custom/gemini-3-flash", calls).await?;

    // Assert
    assert_eq!(
        read_signatures,
        [Some(("custom".to_string(), "sig-step".to_string()))]
    );
    assert_eq!(replayed["tool_calls"][0]["id"], "call_read");
    assert_eq!(
        replayed["tool_calls"][0]["extra_content"],
        json!({"google": {"thought_signature": "sig-step"}})
    );

    Ok(())
}

/// Returns the reasoning state `calls` carry, as `(provider, value)` pairs.
fn reasoning_details(calls: &[ag_router::ToolCall]) -> Vec<Option<(String, Value)>> {
    calls
        .iter()
        .map(|call| {
            call.reasoning_details()
                .map(|details| (details.provider().to_string(), details.value().clone()))
        })
        .collect()
}

/// Returns the text of the last request `server` received.
async fn last_request_body(server: &MockServer) -> Result<String, Box<dyn Error>> {
    let requests = server
        .received_requests()
        .await
        .ok_or("request recording disabled")?;

    Ok(String::from_utf8(
        requests.last().ok_or("no request")?.body.clone(),
    )?)
}

#[tokio::test]
async fn replays_the_reasoning_details_of_an_unstreamed_step_to_its_provider()
-> Result<(), Box<dyn Error>> {
    // Arrange
    // As `OpenRouter` returns a reasoning model's state on the message, with
    // fields in an order and numbers in a form a re-encoding could change.
    let details = r#"[{"type":"reasoning.text","text":"Read both.","signature":null,"id":"rt-1","format":"google-gemini-v1","index":0},{"type":"reasoning.encrypted","data":"Q2lRQlZ5","id":"tool_call_a","format":"google-gemini-v1","index":1,"weight":1.50}]"#;
    let server = exchange_server(
        format!(
            r#"{{"choices":[{{"index":0,"finish_reason":"tool_calls","message":{{"role":"assistant","content":null,"reasoning_details":{details},"tool_calls":[{{"id":"call_a","type":"function","function":{{"name":"read","arguments":"{{\"path\":\"a.txt\"}}"}}}},{{"id":"call_b","type":"function","function":{{"name":"read","arguments":"{{\"path\":\"b.txt\"}}"}}}}]}}}}]}}"#
        ),
        "application/json",
    )
    .await;

    // Act
    let calls = first_step(&server).await?;
    let read_details = reasoning_details(&calls);
    let origin = calls[0]
        .reasoning_details()
        .map(|details| (details.model().to_string(), details.origin().to_string()));
    let replayed = replay_calls(&server, custom(&server), "custom/gemini-3-flash", calls).await?;
    let body = last_request_body(&server).await?;

    // Assert
    assert_eq!(
        read_details,
        [
            Some(("custom".to_string(), serde_json::from_str(details)?)),
            None
        ]
    );
    assert_eq!(
        origin,
        Some((
            "gemini-3-flash".to_string(),
            signature_origin(&format!("{}/v1", server.uri()))
        ))
    );
    assert_eq!(replayed["role"], "assistant");
    assert_eq!(replayed["tool_calls"][1]["id"], "call_b");
    assert!(
        body.contains(&format!(r#""reasoning_details":{details}"#)),
        "{body}"
    );
    assert_eq!(body.matches("reasoning_details").count(), 1, "{body}");

    Ok(())
}

#[tokio::test]
async fn replays_the_reasoning_details_of_a_streamed_step_to_its_provider()
-> Result<(), Box<dyn Error>> {
    // Arrange
    let delta =
        |delta: Value| json!({"choices": [{"index": 0, "delta": delta, "finish_reason": null}]});
    let text = |text: &str| {
        json!({"type": "reasoning.text", "text": text, "signature": null,
            "format": "google-gemini-v1", "index": 0})
    };
    let encrypted = json!({"type": "reasoning.encrypted", "data": "Q2lRQlZ5",
        "id": "tool_call_a", "format": "google-gemini-v1", "index": 1});
    let mut body = events(&[
        delta(json!({"reasoning": "Read ", "reasoning_details": [text("Read ")]})),
        delta(json!({"reasoning": "both.", "reasoning_details": [text("both.")]})),
        delta(json!({"reasoning_details": [encrypted], "tool_calls": [
            {"index": 0, "id": "call_a", "type": "function",
             "function": {"name": "read", "arguments": "{\"path\":\"a.txt\"}"}}]})),
        delta(json!({"tool_calls": [
            {"index": 1, "id": "call_b", "type": "function",
             "function": {"name": "read", "arguments": "{\"path\":\"b.txt\"}"}}]})),
        json!({"choices": [{"index": 0, "delta": {}, "finish_reason": "tool_calls"}]}),
    ]);
    body.push_str("data: [DONE]\n\n");
    let server = exchange_server(body, "text/event-stream").await;
    let expected = json!([text("Read both."), encrypted]);

    // Act
    let calls = first_step(&server).await?;
    let read_details = reasoning_details(&calls);
    let replayed = replay_calls(&server, custom(&server), "custom/gemini-3-flash", calls).await?;

    // Assert
    assert_eq!(
        read_details,
        [Some(("custom".to_string(), expected.clone())), None]
    );
    assert_eq!(replayed["reasoning_details"], expected);
    assert_eq!(replayed["tool_calls"][0].get("reasoning_details"), None);

    Ok(())
}

#[tokio::test]
async fn never_sends_reasoning_details_to_another_provider_server_model_or_protocol()
-> Result<(), Box<dyn Error>> {
    // Arrange
    // Each case differs from where the state came from in one way only.
    let detailed = |base_url: String| -> Result<Vec<ag_router::ToolCall>, ModelError> {
        Ok(vec![
            ag_router::ToolCall::from_json("call_a".to_string(), "read", "{}", None)?
                .with_reasoning_details(Some(ag_router::ReasoningDetails::new(
                    "custom",
                    "gemini-3-flash",
                    signature_origin(&base_url),
                    json!([{"type": "reasoning.encrypted", "data": "enc-secret"}]),
                )))?,
        ])
    };
    let any_path = || async {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .respond_with(mock::reply(400, "{}", "application/json"))
            .mount(&server)
            .await;
        server
    };
    let other_id = any_path().await;
    let other_model = any_path().await;
    let other_server = any_path().await;
    let responses = any_path().await;
    let anthropic = any_path().await;
    let base_url = |server: &MockServer| format!("{}/v1", server.uri());
    let chat = |id: &str, server: &MockServer| {
        ProviderSpec::new(id, WireProtocol::ChatCompletions, base_url(server))
    };
    let cases = [
        (
            &other_id,
            chat("other", &other_id),
            "other/gemini-3-flash",
            base_url(&other_id),
        ),
        (
            &other_model,
            chat("custom", &other_model),
            "custom/gemini-3-pro",
            base_url(&other_model),
        ),
        (
            &other_server,
            chat("custom", &other_server),
            "custom/gemini-3-flash",
            "http://127.0.0.1:1/v1".to_string(),
        ),
        (
            &responses,
            ProviderSpec::new("custom", WireProtocol::Responses, base_url(&responses)),
            "custom/gemini-3-flash",
            base_url(&responses),
        ),
        (
            &anthropic,
            ProviderSpec::new(
                "custom",
                WireProtocol::AnthropicMessages,
                base_url(&anthropic),
            )
            .with_auth(Auth::Header {
                name: "x-api-key".to_string(),
                value: "test-key".to_string(),
            }),
            "custom/gemini-3-flash",
            base_url(&anthropic),
        ),
    ];

    for (server, spec, model, detailed_at) in cases {
        // Act
        let _ = replay_calls(server, spec, model, detailed(detailed_at)?).await?;

        // Assert
        let body = String::from_utf8(conformance::only_request(server).await?.body)?;
        assert!(body.contains("call_a"), "{model}: {body}");
        assert!(!body.contains("enc-secret"), "{model}: {body}");
        assert!(!body.contains("reasoning_details"), "{model}: {body}");
    }

    Ok(())
}
