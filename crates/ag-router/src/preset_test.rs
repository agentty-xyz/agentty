//! Built-in preset policy tests: per-model reasoning, structured-output,
//! image, and output-bound choices.

use std::error::Error;
use std::sync::Arc;

use async_trait::async_trait;

use crate::credential::CredentialSource;
use crate::model::ReasoningEffort;
use crate::preset;
use crate::provider_spec::{
    Auth, CacheBreakpoints, InstructionPlacement, MaxTokensField, MissingReasoning, ProviderSpec,
    ReasoningMapping, ReportedCost, SessionHeader, StructuredOutputMode, ThinkingDisplay,
    ThinkingOptions, ThinkingRetention, WireProtocol,
};

const BASE_URL: &str = "https://example.com/v1";

struct StubCredential;

#[async_trait]
impl CredentialSource for StubCredential {
    async fn bearer_token(&self) -> Result<String, Box<dyn Error + Send + Sync>> {
        Ok("stub-token".to_string())
    }
}

/// Returns the wire name `spec` sends for `effort`, or `None` when it maps
/// efforts some other way.
fn effort_name(spec: &ProviderSpec, effort: ReasoningEffort) -> Option<String> {
    match &spec.reasoning {
        ReasoningMapping::Effort(names) => Some(names.name(effort).to_string()),
        ReasoningMapping::None
        | ReasoningMapping::EnableThinking
        | ReasoningMapping::Thinking(_) => None,
    }
}

#[test]
fn selects_reasoning_and_structured_output_by_model() {
    // Arrange
    let kimi_code = preset::kimi(BASE_URL, "key", "kimi-k2.7-code");
    let kimi_k3 = preset::kimi(BASE_URL, "key", "kimi-k3");
    let kimi_legacy = preset::kimi(BASE_URL, "key", "kimi-legacy");
    let muse = preset::muse(BASE_URL, "key", "muse-spark-1.3");
    let qwen_plus = preset::qwen(BASE_URL, "key", "qwen-plus");
    let qwen_38 = preset::qwen(BASE_URL, "key", "qwen3.8-max");
    let qwen_max = preset::qwen(BASE_URL, "key", "qwen3-max");

    // Act / Assert
    assert_eq!(kimi_code.model(), Some("kimi-k2.7-code"));
    assert_eq!(
        kimi_code.reasoning,
        ReasoningMapping::Thinking(ThinkingOptions::default())
    );
    assert_eq!(kimi_legacy.reasoning, ReasoningMapping::None);
    assert_eq!(
        effort_name(&kimi_k3, ReasoningEffort::Max).as_deref(),
        Some("max")
    );
    assert_eq!(
        effort_name(&kimi_k3, ReasoningEffort::Medium).as_deref(),
        Some("high")
    );
    assert_eq!(
        effort_name(&muse, ReasoningEffort::Max).as_deref(),
        Some("xhigh")
    );
    assert_eq!(
        effort_name(&muse, ReasoningEffort::Medium).as_deref(),
        Some("medium")
    );
    assert_eq!(qwen_plus.reasoning, ReasoningMapping::EnableThinking);
    assert_eq!(qwen_max.reasoning, ReasoningMapping::None);
    assert_eq!(
        effort_name(&qwen_38, ReasoningEffort::High).as_deref(),
        Some("xhigh")
    );
    assert_eq!(
        effort_name(&qwen_38, ReasoningEffort::Low).as_deref(),
        Some("low")
    );
    assert_eq!(muse.structured_output, StructuredOutputMode::JsonSchema);
    assert_eq!(
        kimi_code.structured_output,
        StructuredOutputMode::JsonObject
    );
    assert!(kimi_code.replay.reasoning_text && kimi_code.replay.tool_result_name);
    assert_eq!(
        qwen_plus.structured_output,
        StructuredOutputMode::JsonObject
    );
    assert!(!qwen_plus.replay.reasoning_text && !qwen_plus.replay.tool_result_name);
    assert!(qwen_38.replay.reasoning_text);
    assert!(!qwen_plus.response_format_with_tools);
    assert!(muse.response_format_with_tools);
    assert_eq!(
        muse.max_tokens_field,
        Some(MaxTokensField::MaxCompletionTokens)
    );
    assert!(kimi_code.prompt_cache_key && muse.prompt_cache_key && !qwen_plus.prompt_cache_key);
}

#[test]
fn chat_completions_presets_opt_in_to_their_compat_quirks() {
    // Arrange
    // The golden requests place instructions after a tool result, where both
    // placements send the same messages, so the opt-in is pinned here.
    let cases = [
        (
            preset::deepseek(BASE_URL, "key", "deepseek-flash"),
            MaxTokensField::MaxTokens,
        ),
        (
            preset::gemini(BASE_URL, "key", "gemini-4-neon"),
            MaxTokensField::MaxTokens,
        ),
        (
            preset::kimi(BASE_URL, "key", "kimi-k3"),
            MaxTokensField::MaxTokens,
        ),
        (
            preset::muse(BASE_URL, "key", "muse-spark-1.3"),
            MaxTokensField::MaxCompletionTokens,
        ),
        (
            preset::openai_compatible(BASE_URL, None),
            MaxTokensField::MaxTokens,
        ),
        (
            preset::qwen(BASE_URL, "key", "qwen3.8-max"),
            MaxTokensField::MaxTokens,
        ),
        (
            preset::tencent(BASE_URL, "key", "hy4-flash"),
            MaxTokensField::MaxCompletionTokens,
        ),
        (
            preset::zai(BASE_URL, "key", "glm-5.3"),
            MaxTokensField::MaxTokens,
        ),
    ];

    for (spec, field) in cases {
        // Act / Assert
        assert_eq!(
            spec.instruction_placement,
            InstructionPlacement::JoinPreviousUser,
            "{}",
            spec.id()
        );
        assert_eq!(spec.max_tokens_field, Some(field), "{}", spec.id());
        // Only the generic server, whose models have no list prices, reads
        // the cost its endpoint reports.
        assert_eq!(
            spec.reported_cost == ReportedCost::Read,
            spec.id() == "openai-compatible",
            "{}",
            spec.id()
        );
    }
}

#[test]
fn deepseek_sends_documented_efforts_json_object_and_replayed_reasoning() {
    // Arrange
    let flash = preset::deepseek(BASE_URL, "key", "deepseek-flash");
    let pro = preset::deepseek(BASE_URL, "key", "deepseek-v4-pro");
    let legacy_flash = preset::deepseek(BASE_URL, "key", "deepseek-v4-flash");
    let wire_names = [
        (ReasoningEffort::Low, "low"),
        (ReasoningEffort::Medium, "high"),
        (ReasoningEffort::High, "high"),
        (ReasoningEffort::XHigh, "high"),
        (ReasoningEffort::Max, "max"),
    ];

    // Act / Assert
    for spec in [&flash, &pro] {
        assert_eq!(spec.id(), "deepseek");
        assert_eq!(spec.protocol, WireProtocol::ChatCompletions);
        assert!(matches!(spec.auth, Auth::Bearer(ref key) if key == "key"));
        for (effort, name) in wire_names {
            assert_eq!(effort_name(spec, effort).as_deref(), Some(name));
        }
        assert_eq!(spec.structured_output, StructuredOutputMode::JsonObject);
        assert!(spec.replay.reasoning_text && !spec.replay.tool_result_name);
        assert!(!spec.prompt_cache_key && !spec.response_format_with_tools);
    }
    assert_eq!(pro.model(), Some("deepseek-v4-pro"));
    assert!(flash.image_input && legacy_flash.image_input);
    assert!(!pro.image_input);
}

#[test]
fn kimi_k3_1_pro_maps_efforts_and_asks_for_json_schema_output() {
    // Arrange
    let k3_1_pro = preset::kimi(BASE_URL, "key", "kimi-k3.1-pro");
    let k3 = preset::kimi(BASE_URL, "key", "kimi-k3");
    let efforts = [
        (ReasoningEffort::Low, "low"),
        (ReasoningEffort::Medium, "high"),
        (ReasoningEffort::High, "high"),
        (ReasoningEffort::XHigh, "max"),
        (ReasoningEffort::Max, "max"),
    ];

    // Act / Assert
    assert_eq!(k3_1_pro.model(), Some("kimi-k3.1-pro"));
    for (effort, name) in efforts {
        assert_eq!(
            effort_name(&k3_1_pro, effort).as_deref(),
            Some(name),
            "{effort:?}"
        );
    }
    assert_eq!(
        k3_1_pro.structured_output,
        StructuredOutputMode::SchemaPrompt
    );
    assert_eq!(
        k3_1_pro.structured_output_fallback(),
        Some(StructuredOutputMode::ForcedTool)
    );
    assert!(!k3_1_pro.response_format_with_tools);
    assert_eq!(k3.structured_output, StructuredOutputMode::JsonObject);
    assert!(k3_1_pro.image_input);
    assert!(k3_1_pro.replay.reasoning_text && k3_1_pro.replay.tool_result_name);
    assert!(k3_1_pro.prompt_cache_key);
    assert_eq!(
        k3_1_pro.max_tokens_field,
        Some(MaxTokensField::MaxCompletionTokens)
    );
    assert_eq!(k3.max_tokens_field, Some(MaxTokensField::MaxTokens));
}

#[test]
fn zai_sends_documented_efforts_json_object_and_preserved_reasoning() {
    // Arrange
    let flash = preset::zai(BASE_URL, "key", "glm-5.3-flash");
    let full = preset::zai(BASE_URL, "key", "glm-5.3");
    let unknown = preset::zai(BASE_URL, "key", "glm-4.5");
    let wire_names = [
        (ReasoningEffort::Low, "low"),
        (ReasoningEffort::Medium, "high"),
        (ReasoningEffort::High, "high"),
        (ReasoningEffort::XHigh, "max"),
        (ReasoningEffort::Max, "max"),
    ];

    // Act / Assert
    for spec in [&flash, &full, &unknown] {
        assert_eq!(spec.id(), "zai");
        assert_eq!(spec.protocol, WireProtocol::ChatCompletions);
        assert!(matches!(spec.auth, Auth::Bearer(ref key) if key == "key"));
        assert_eq!(spec.structured_output, StructuredOutputMode::JsonObject);
        assert_eq!(spec.overflow_markers, ["prompt too long"]);
        assert!(!spec.prompt_cache_key && !spec.response_format_with_tools);
    }
    for spec in [&flash, &full] {
        for (effort, name) in wire_names {
            assert_eq!(effort_name(spec, effort).as_deref(), Some(name));
        }
        assert!(spec.replay.reasoning_text);
        assert_eq!(spec.thinking_retention, ThinkingRetention::Preserved);
        assert_eq!(spec.replay.missing_reasoning, MissingReasoning::Omit);
    }
    // Every other preset that replays reasoning, except Tencent's, sends the
    // placeholder.
    for spec in [
        preset::deepseek(BASE_URL, "key", "deepseek-flash"),
        preset::kimi(BASE_URL, "key", "kimi-k3"),
        preset::kimi(BASE_URL, "key", "kimi-k3.1-pro"),
        preset::qwen(BASE_URL, "key", "qwen3.8-max"),
    ] {
        assert!(spec.replay.reasoning_text, "{}", spec.id());
        assert_eq!(
            spec.replay.missing_reasoning,
            MissingReasoning::Placeholder,
            "{}",
            spec.id()
        );
    }
    assert_eq!(full.model(), Some("glm-5.3"));
    assert!(flash.image_input);
    assert!(!full.image_input && !unknown.image_input);
    assert_eq!(unknown.reasoning, ReasoningMapping::None);
    assert!(!unknown.replay.reasoning_text);
    assert_eq!(unknown.thinking_retention, ThinkingRetention::ModelDefault);
}

#[test]
fn minimax_sends_messages_with_a_bearer_key_native_efforts_and_no_breakpoints() {
    // Arrange
    let flash = preset::minimax(BASE_URL, "key", "MiniMax-M3.1-Flash");
    let unknown = preset::minimax(BASE_URL, "key", "MiniMax-M3");
    let wire_names = [
        (ReasoningEffort::Low, "low"),
        (ReasoningEffort::Medium, "medium"),
        (ReasoningEffort::High, "high"),
        (ReasoningEffort::XHigh, "xhigh"),
        (ReasoningEffort::Max, "max"),
    ];

    // Act / Assert
    for spec in [&flash, &unknown] {
        assert_eq!(spec.id(), "minimax");
        assert_eq!(spec.display_name, "MiniMax");
        assert_eq!(spec.protocol, WireProtocol::AnthropicMessages);
        assert!(matches!(spec.auth, Auth::Bearer(ref key) if key == "key"));
        assert_eq!(spec.structured_output, StructuredOutputMode::Prompt);
        // `MiniMax` documents no `output_config.format` and no thinking
        // `display`, so neither is ever sent.
        assert_eq!(spec.structured_output_fallback(), None);
        assert_eq!(spec.thinking_display, ThinkingDisplay::ProviderDefault);
        assert_eq!(spec.cache_breakpoints, CacheBreakpoints::Unmarked);
        assert_eq!(spec.overflow_markers, Vec::<String>::new());
        assert!(!spec.replay.reasoning_text);
        assert!(spec.validate().is_ok());
    }
    for (effort, name) in wire_names {
        assert_eq!(effort_name(&flash, effort).as_deref(), Some(name));
    }
    assert_eq!(flash.model(), Some("MiniMax-M3.1-Flash"));
    assert!(flash.image_input);
    assert!(!unknown.image_input);
    assert_eq!(unknown.reasoning, ReasoningMapping::None);
}

#[test]
fn gemini_sends_each_models_deepest_effort_schema_prompt_and_no_reasoning_text() {
    // Arrange
    let neon = preset::gemini(BASE_URL, "key", "gemini-4-neon");
    let carbon = preset::gemini(BASE_URL, "key", "gemini-4-carbon");
    let unknown = preset::gemini(BASE_URL, "key", "gemini-3-flash");
    // Gemini 4 Neon thinks up to `xhigh`, Gemini 4 Carbon up to `high`.
    let wire_names = [
        (ReasoningEffort::Low, "low", "low"),
        (ReasoningEffort::Medium, "medium", "medium"),
        (ReasoningEffort::High, "high", "high"),
        (ReasoningEffort::XHigh, "xhigh", "high"),
        (ReasoningEffort::Max, "xhigh", "high"),
    ];

    // Act / Assert
    for spec in [&neon, &carbon, &unknown] {
        assert_eq!(spec.id(), "gemini");
        assert_eq!(spec.display_name, "Google AI Studio");
        assert_eq!(spec.protocol, WireProtocol::ChatCompletions);
        assert!(matches!(spec.auth, Auth::Bearer(ref key) if key == "key"));
        assert_eq!(spec.structured_output, StructuredOutputMode::SchemaPrompt);
        assert_eq!(
            spec.overflow_markers,
            ["exceeds the maximum number of tokens allowed"]
        );
        assert!(!spec.prompt_cache_key && !spec.response_format_with_tools);
        // The endpoint returns no reasoning text without thought summaries;
        // thought signatures replay on the calls instead.
        assert!(!spec.replay.reasoning_text);
        assert_eq!(spec.thinking_retention, ThinkingRetention::ModelDefault);
        assert!(spec.validate().is_ok());
    }
    for (effort, neon_name, carbon_name) in wire_names {
        assert_eq!(effort_name(&neon, effort).as_deref(), Some(neon_name));
        assert_eq!(effort_name(&carbon, effort).as_deref(), Some(carbon_name));
    }
    assert_eq!(neon.model(), Some("gemini-4-neon"));
    assert_eq!(carbon.model(), Some("gemini-4-carbon"));
    assert!(neon.image_input && carbon.image_input);
    assert_eq!(unknown.reasoning, ReasoningMapping::None);
    assert!(!unknown.image_input);
}

#[test]
fn gemini_gives_a_gateway_model_id_its_native_ids_options() {
    // Arrange
    let cases = [
        ("google/gemini-4-neon", "gemini-4-neon"),
        ("google/gemini-4-carbon", "gemini-4-carbon"),
    ];

    // Act / Assert
    for (gateway_id, native_id) in cases {
        let gateway = preset::gemini(BASE_URL, "key", gateway_id);
        let native = preset::gemini(BASE_URL, "key", native_id);
        // The request names the model as the gateway knows it.
        assert_eq!(gateway.model(), Some(gateway_id));
        assert_eq!(gateway.reasoning, native.reasoning);
        assert_eq!(gateway.image_input, native.image_input);
        assert_eq!(gateway.max_tokens_field, native.max_tokens_field);
    }
    // Only Google's gateway prefix names a native model.
    for unknown_id in ["google/gemini-3-flash", "vertex/gemini-4-neon"] {
        let unknown = preset::gemini(BASE_URL, "key", unknown_id);
        assert_eq!(unknown.reasoning, ReasoningMapping::None);
        assert!(!unknown.image_input);
    }
}

#[test]
fn tencent_sends_documented_efforts_schema_prompt_and_replayed_reasoning() {
    // Arrange
    let flash = preset::tencent(BASE_URL, "key", "hy4-flash");
    let unknown = preset::tencent(BASE_URL, "key", "hy3");
    let wire_names = [
        (ReasoningEffort::Low, "low"),
        (ReasoningEffort::Medium, "medium"),
        (ReasoningEffort::High, "high"),
        (ReasoningEffort::XHigh, "high"),
        (ReasoningEffort::Max, "high"),
    ];

    // Act / Assert
    for spec in [&flash, &unknown] {
        assert_eq!(spec.id(), "tencent");
        assert_eq!(spec.protocol, WireProtocol::ChatCompletions);
        assert!(matches!(spec.auth, Auth::Bearer(ref key) if key == "key"));
        assert_eq!(spec.structured_output, StructuredOutputMode::SchemaPrompt);
        assert_eq!(spec.overflow_markers, ["number of input tokens exceeds"]);
        assert!(spec.prompt_cache_key && !spec.response_format_with_tools);
        // TokenHub documents no `clear_thinking`, so no `thinking` is sent.
        assert_eq!(spec.thinking_retention, ThinkingRetention::ModelDefault);
        assert_eq!(spec.replay.missing_reasoning, MissingReasoning::Omit);
    }
    for (effort, name) in wire_names {
        assert_eq!(effort_name(&flash, effort).as_deref(), Some(name));
    }
    assert_eq!(flash.model(), Some("hy4-flash"));
    assert!(flash.replay.reasoning_text && flash.image_input);
    assert_eq!(unknown.reasoning, ReasoningMapping::None);
    assert!(!unknown.replay.reasoning_text && !unknown.image_input);
}

#[test]
fn openai_compatible_sends_only_portable_fields() {
    // Arrange / Act
    let keyless = preset::openai_compatible(BASE_URL, None);
    let keyed = preset::openai_compatible(BASE_URL, Some("key".to_string()));

    // Assert
    assert_eq!(keyless.id(), "openai-compatible");
    assert_eq!(keyless.model(), None);
    assert_eq!(keyless.protocol, WireProtocol::ChatCompletions);
    assert!(matches!(keyless.auth, Auth::None));
    assert!(matches!(keyed.auth, Auth::Bearer(ref key) if key == "key"));
    assert!(!keyless.prompt_cache_key);
    assert!(!keyless.image_input);
    assert!(!keyless.response_format_with_tools);
    assert_eq!(keyless.reasoning, ReasoningMapping::None);
    assert_eq!(
        keyless.structured_output,
        StructuredOutputMode::SchemaPrompt
    );
    assert_eq!(keyless.max_tokens_field, Some(MaxTokensField::MaxTokens));
}

#[test]
fn openai_maps_max_effort_by_model_family() {
    // Arrange
    let current = [
        "gpt-6.2-sol",
        "gpt-6.2-astra",
        "gpt-6.1-sol",
        "gpt-6-astra",
        "gpt-6-luna",
    ];
    let earlier = ["gpt-5.3-codex", "gpt-5.5"];

    // Act / Assert
    for model in current {
        let spec = preset::openai(BASE_URL, "key", model);
        assert_eq!(
            effort_name(&spec, ReasoningEffort::Max).as_deref(),
            Some("max"),
            "{model}"
        );
        assert_eq!(
            effort_name(&spec, ReasoningEffort::XHigh).as_deref(),
            Some("xhigh"),
            "{model}"
        );
    }
    for model in earlier {
        let spec = preset::openai(BASE_URL, "key", model);
        assert_eq!(
            effort_name(&spec, ReasoningEffort::Max).as_deref(),
            Some("xhigh"),
            "{model}"
        );
        assert_eq!(
            effort_name(&spec, ReasoningEffort::Low).as_deref(),
            Some("low"),
            "{model}"
        );
    }
}

#[test]
fn chatgpt_names_the_plan_and_rejects_an_output_bound() {
    // Arrange / Act
    let chatgpt = preset::chatgpt(BASE_URL, Arc::new(StubCredential), "gpt-6-luna");
    let openai = preset::openai(BASE_URL, "key", "gpt-6-luna");

    // Assert
    assert_eq!(chatgpt.id(), "chatgpt");
    assert_eq!(chatgpt.display_name, "ChatGPT plan");
    assert_eq!(openai.display_name, "OpenAI");
    assert!(matches!(chatgpt.auth, Auth::Credential(_)));
    assert_eq!(chatgpt.max_tokens_field, None);
    assert_eq!(
        openai.max_tokens_field,
        Some(MaxTokensField::MaxOutputTokens)
    );
    assert_eq!(
        effort_name(&chatgpt, ReasoningEffort::Max).as_deref(),
        Some("max")
    );
    assert!(chatgpt.image_input && openai.image_input);
    // Only the plan backend derives cache affinity from the header.
    assert_eq!(chatgpt.session_header, SessionHeader::Sent);
    assert_eq!(openai.session_header, SessionHeader::Unsent);
    assert!(chatgpt.validate().is_ok());
}

#[test]
fn qualifies_image_input_by_model_name() {
    // Arrange
    let cases = [
        (preset::kimi(BASE_URL, "key", "kimi-k2.7-code"), true),
        (preset::kimi(BASE_URL, "key", "kimi-legacy"), false),
        (
            preset::muse(BASE_URL, "key", "muse-spark-1.3-contributor"),
            true,
        ),
        (preset::muse(BASE_URL, "key", "muse-legacy"), false),
        (preset::qwen(BASE_URL, "key", "qwen-vl-plus"), true),
        (preset::qwen(BASE_URL, "key", "qwen3-vl-plus"), true),
        (preset::qwen(BASE_URL, "key", "qwen-plus"), true),
        (preset::qwen(BASE_URL, "key", "qwen3-max"), false),
    ];

    // Act / Assert
    for (spec, accepts_images) in cases {
        assert_eq!(spec.image_input, accepts_images, "{spec:?}");
    }
}
