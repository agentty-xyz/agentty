//! [`ProviderSpec`] presets of the built-in providers.
//!
//! Each preset routes under a fixed identifier: `anthropic`, `chatgpt`,
//! `deepseek`, `gemini`, `kimi`, `minimax`, `muse`, `openai`,
//! `openai-compatible`, `qwen`, `tencent`, and `zai`. Every preset except
//! [`openai_compatible`]
//! is tailored to the model it is built for and
//! serves only that model ([`ProviderSpec::for_model`]), so a router serving
//! several models of one provider holds one preset per model. A preset is
//! an ordinary specification, so a host can adjust it with the `with_*`
//! methods, such as adding a header.
//!
//! [`ProviderSpec::new`] sends the standard Chat Completions request, so each
//! Chat Completions preset opts in to the quirks its provider needs: the
//! legacy `max_tokens` field for `DeepSeek`, Gemini, Kimi (except Kimi K3.1
//! Pro, which takes `max_completion_tokens`), Qwen, Z.ai, and
//! OpenAI-compatible servers, and turn instructions joined to the preceding
//! user message for every one of them.
//!
//! A preset given a model it does not know serves it under the provider's
//! shared policy alone, without the model-specific options: [`kimi`],
//! [`qwen`], [`tencent`], and [`zai`] then send no reasoning control and
//! accept no image input or reasoning-text replay, [`deepseek`] and [`muse`]
//! accept no image input, [`gemini`] and [`minimax`] send no reasoning
//! control and accept no image input, and
//! [`anthropic`] sends no reasoning control. Presets
//! taking both a base URL and a key take them in that order; a key passed
//! as the base URL fails validation without the key appearing in the error.

use std::sync::Arc;

use crate::credential::CredentialSource;
use crate::model::ReasoningEffort;
use crate::provider_spec::{
    Auth, EffortNames, InstructionPlacement, MaxTokensField, MissingReasoning, ProviderSpec,
    ReasoningMapping, StructuredOutputMode, ThinkingBinding, ThinkingDisplay, ThinkingOptions,
    ThinkingRetention, WireProtocol,
};

/// The Anthropic API's `400` message for input over the window, as in
/// "prompt is too long: 208000 tokens > 200000 maximum".
const ANTHROPIC_CONTEXT_OVERFLOW: &str = "prompt is too long";

/// Prefixes of the Claude models that take an `output_config.effort` with
/// adaptive thinking; earlier ones, such as Claude Haiku 4.5, take neither.
const ANTHROPIC_EFFORT_PREFIXES: [&str; 9] = [
    "claude-fable-",
    "claude-haiku-5",
    "claude-mythos-",
    "claude-opus-4-6",
    "claude-opus-4-7",
    "claude-opus-4-8",
    "claude-opus-5",
    "claude-sonnet-4-6",
    "claude-sonnet-5",
];

/// Prefixes of the Claude models whose efforts stop at `max` without
/// `xhigh`, which arrived with Claude Opus 4.7.
const ANTHROPIC_NO_XHIGH_PREFIXES: [&str; 2] = ["claude-opus-4-6", "claude-sonnet-4-6"];

/// Prefixes of the Claude models whose thinking-binding check Anthropic
/// enforces for every account; see [`ThinkingBinding::Always`].
const ANTHROPIC_UNIVERSAL_BINDING_PREFIXES: [&str; 3] =
    ["claude-fable-5-2", "claude-mythos-5-1", "claude-mythos-5-2"];

/// Prefixes of the Claude models whose thinking-binding check Anthropic
/// enforces only for accounts created on or after 2026-08-31; see
/// [`ThinkingBinding::OnRejection`].
const ANTHROPIC_ACCOUNT_BINDING_PREFIXES: [&str; 4] = [
    "claude-fable-5-1",
    "claude-haiku-5-5",
    "claude-opus-5-5",
    "claude-sonnet-5-5",
];

/// The Gemini API's `400` message for input over the window, as in "The
/// input token count (1048577) exceeds the maximum number of tokens allowed
/// (1048576)". Google documents no overflow message; this one is reported
/// by its developer forum.
const GEMINI_CONTEXT_OVERFLOW: &str = "exceeds the maximum number of tokens allowed";

/// The Gemini models the [`gemini`] preset knows, each with the effort its
/// `xhigh` and `max` go out as: Gemini 4 Neon thinks up to `xhigh`, and
/// Gemini 4 Carbon up to `high`.
const GEMINI_MODELS: [(&str, &str); 2] = [("gemini-4-carbon", "high"), ("gemini-4-neon", "xhigh")];

/// The prefix a gateway such as `OpenRouter` names Google's models under, as
/// in `google/gemini-4-neon`.
const GEMINI_GATEWAY_PREFIX: &str = "google/";

/// Kimi's `400` message for input over the window, as in "Your request
/// exceeded model token limit: 262144 (requested: 422274)".
const KIMI_CONTEXT_OVERFLOW: &str = "exceeded model token limit";

/// The `MiniMax` models the [`minimax`] preset knows: MiniMax-M3.1-Flash.
const MINIMAX_MODELS: [&str; 1] = ["MiniMax-M3.1-Flash"];

/// The Meta Model API's whole `400` message for input over the window. It
/// names no limit, but every other request validation failure observed live
/// names the offending parameter instead, so only an overflow carries it.
const MUSE_CONTEXT_OVERFLOW: &str = "the request contains invalid parameters. check the request \
                                     body for any errors or inconsistencies.";

/// llama.cpp server's `400` error type for input over the window, as in
/// "the request exceeds the available context size, try increasing it".
/// vLLM reports the shared `OpenAI` markers, while Ollama truncates
/// oversized input silently instead of failing.
const LLAMA_CPP_CONTEXT_OVERFLOW: &str = "exceed_context_size_error";

/// `DashScope`'s `400` message for input over the window, as in "Range of
/// input length should be [1, 983616]".
const QWEN_CONTEXT_OVERFLOW: &str = "range of input length";

/// The `OpenAI` Responses API's message for input over the window, as in
/// "Your input exceeds the context window of this model", which a streamed
/// `response.failed` may carry beside the shared `context_length_exceeded`
/// code.
const OPENAI_CONTEXT_OVERFLOW: &str = "exceeds the context window";

/// Tencent `TokenHub`'s documented message of error `400003`, a `400` for
/// input over the window: "The number of input tokens exceeds the model's
/// context limit".
const TENCENT_CONTEXT_OVERFLOW: &str = "number of input tokens exceeds";

/// The Tencent `TokenHub` models the [`tencent`] preset knows: Hy4 flash.
const TENCENT_MODELS: [&str; 1] = ["hy4-flash"];

/// Z.ai's documented message of error `1261`, a `400` for input over the
/// window: "Prompt too long".
const ZAI_CONTEXT_OVERFLOW: &str = "prompt too long";

/// The Z.ai GLM models the [`zai`] preset knows: GLM-5.3 and GLM-5.3-Flash.
const ZAI_MODELS: [&str; 2] = ["glm-5.3", "glm-5.3-flash"];

/// Prefixes of the `OpenAI` model families that accept the `max` reasoning
/// effort; earlier models, such as `gpt-5.3-codex`, top out at `xhigh`.
const OPENAI_MAX_EFFORT_PREFIXES: [&str; 1] = ["gpt-6"];

/// Claude models through the Anthropic Messages API, authenticated by an
/// `x-api-key` header beside the protocol's `anthropic-version`: native
/// structured output, image input, and, for the models that take them, efforts
/// with adaptive thinking, `xhigh` sent as `high` before Claude Opus 4.7.
pub fn anthropic(
    base_url: impl Into<String>,
    api_key: impl Into<String>,
    model: &str,
) -> ProviderSpec {
    let has_prefix = |prefixes: &[&str]| prefixes.iter().any(|prefix| model.starts_with(prefix));
    let reasoning = if !has_prefix(&ANTHROPIC_EFFORT_PREFIXES) {
        ReasoningMapping::None
    } else if has_prefix(&ANTHROPIC_NO_XHIGH_PREFIXES) {
        ReasoningMapping::Effort(EffortNames::default().with(ReasoningEffort::XHigh, "high"))
    } else {
        ReasoningMapping::Effort(EffortNames::default())
    };
    let thinking_binding = if has_prefix(&ANTHROPIC_UNIVERSAL_BINDING_PREFIXES) {
        ThinkingBinding::Always
    } else if has_prefix(&ANTHROPIC_ACCOUNT_BINDING_PREFIXES) {
        ThinkingBinding::OnRejection
    } else {
        ThinkingBinding::Unchecked
    };

    ProviderSpec::new("anthropic", WireProtocol::AnthropicMessages, base_url)
        .for_model(model)
        .with_auth(Auth::Header {
            name: "x-api-key".to_string(),
            value: api_key.into(),
        })
        .with_display_name("Anthropic")
        .with_overflow_marker(ANTHROPIC_CONTEXT_OVERFLOW)
        .with_reasoning(reasoning)
        .with_thinking_binding(thinking_binding)
}

/// `OpenAI` models billed to the user's `ChatGPT` plan through "Sign in with
/// `ChatGPT`": the Responses API authenticated by a refreshing `credential`,
/// without an output-token bound, which the plan backend rejects, and with
/// the prompt cache key also sent as the `session-id` header the plan
/// backend derives cache affinity from.
pub fn chatgpt(
    base_url: impl Into<String>,
    credential: Arc<dyn CredentialSource>,
    model: &str,
) -> ProviderSpec {
    openai_responses("chatgpt", "ChatGPT plan", base_url, model)
        .with_auth(Auth::Credential(credential))
        .with_max_tokens_field(None)
        .with_session_id_header()
}

/// `DeepSeek` through its Chat Completions API: JSON Object mode, the
/// `low`, `high`, and `max` efforts as `reasoning_effort`, plain-text
/// reasoning replayed as `reasoning_content`, and image input on the Flash
/// model.
///
/// `DeepSeek` documents no other effort, and maps `medium` and `xhigh` to
/// `high` itself, so the preset sends that mapping. Every `DeepSeek` model
/// thinks by default, and a request with tools fails unless every earlier
/// assistant message carries non-empty `reasoning_content`, so reasoning
/// replays for any model, and a message without reasoning, such as one a
/// model without reasoning wrote before a switch, replays a placeholder in
/// its place. Only `deepseek-flash`, and the retired Flash names now served
/// by it, reads images. `DeepSeek` documents no `prompt_cache_key` and
/// caches prefixes on its own, so the key is not sent; its context-overflow
/// message carries the shared "maximum context length" marker.
pub fn deepseek(
    base_url: impl Into<String>,
    api_key: impl Into<String>,
    model: &str,
) -> ProviderSpec {
    ProviderSpec::new("deepseek", WireProtocol::ChatCompletions, base_url)
        .for_model(model)
        .with_reasoning_text_replay(true)
        .with_auth(Auth::Bearer(api_key.into()))
        .with_display_name("DeepSeek")
        .with_image_input(matches!(
            model,
            "deepseek-flash" | "deepseek-v4-flash" | "deepseek-v4-flash-vision-exp"
        ))
        .with_instruction_placement(InstructionPlacement::JoinPreviousUser)
        .with_max_tokens_field(Some(MaxTokensField::MaxTokens))
        .with_reasoning(ReasoningMapping::Effort(
            EffortNames::default()
                .with(ReasoningEffort::Medium, "high")
                .with(ReasoningEffort::XHigh, "high"),
        ))
        .with_structured_output(StructuredOutputMode::JsonObject)
}

/// Google Gemini through the Gemini API's OpenAI-compatible Chat
/// Completions endpoint, authenticated by a Google AI Studio key as a bearer
/// token: the schema in a leading prompt message with the `json_schema`
/// response format on requests without tools, and, for Gemini 4 Neon and
/// Gemini 4 Carbon, the efforts as `reasoning_effort` and image input.
/// Those options also go to a model named as a gateway such as `OpenRouter`
/// names it, `google/` before the native id, as in `google/gemini-4-neon`;
/// the request names the model as given.
///
/// The endpoint maps `low`, `medium`, and `high` to the same
/// `thinking_level`, and `xhigh` only for the models that think that deep,
/// so `xhigh` and `max` go out as the model's deepest level: `xhigh` for
/// Gemini 4 Neon and `high` for Gemini 4 Carbon. Gemini 4 models cannot stop
/// thinking, and the endpoint returns no reasoning text unless asked for
/// thought summaries, so none is requested or replayed. What a Gemini 4
/// model needs back instead is the thought signature on its tool calls,
/// which the Chat Completions backend keeps and replays to this
/// specification, model, and server alone.
///
/// The `json_schema` response format goes out only on requests without
/// tools, as for Tencent, because the compatibility endpoint documents
/// structured output but not structured output combined with tools. The
/// output bound goes out as `max_tokens`, which the compatibility guide
/// does not name; that the endpoint honors it, and counts thinking and
/// answer together, stays unconfirmed until a live run. Gemini caches
/// prefixes implicitly and documents no `prompt_cache_key`, so the key is
/// not sent.
pub fn gemini(
    base_url: impl Into<String>,
    api_key: impl Into<String>,
    model: &str,
) -> ProviderSpec {
    let native = model.strip_prefix(GEMINI_GATEWAY_PREFIX).unwrap_or(model);
    let deepest = GEMINI_MODELS
        .iter()
        .find(|(known, _)| *known == native)
        .map(|(_, deepest)| *deepest);
    let reasoning = deepest.map_or(ReasoningMapping::None, |deepest| {
        ReasoningMapping::Effort(
            EffortNames::default()
                .with(ReasoningEffort::XHigh, deepest)
                .with(ReasoningEffort::Max, deepest),
        )
    });

    ProviderSpec::new("gemini", WireProtocol::ChatCompletions, base_url)
        .for_model(model)
        .with_auth(Auth::Bearer(api_key.into()))
        .with_display_name("Google AI Studio")
        .with_image_input(deepest.is_some())
        .with_instruction_placement(InstructionPlacement::JoinPreviousUser)
        .with_max_tokens_field(Some(MaxTokensField::MaxTokens))
        .with_overflow_marker(GEMINI_CONTEXT_OVERFLOW)
        .with_reasoning(reasoning)
        .with_structured_output(StructuredOutputMode::SchemaPrompt)
}

/// Moonshot AI Kimi through its Chat Completions API: `prompt_cache_key`,
/// and the reasoning controls, image input, and structured output of
/// `model`. Kimi K3.1 Pro states the schema in a leading prompt message and
/// constrains requests without tools by the `json_schema` response format
/// ([`StructuredOutputMode::SchemaPrompt`]), and bounds output with
/// `max_completion_tokens`; every other model uses JSON Object mode and the
/// deprecated `max_tokens`.
pub fn kimi(base_url: impl Into<String>, api_key: impl Into<String>, model: &str) -> ProviderSpec {
    let reasoning = match model {
        "kimi-k2.7-code" => ReasoningMapping::Thinking(ThinkingOptions::default()),
        "kimi-k3" | "kimi-k3.1-pro" => ReasoningMapping::Effort(
            EffortNames::default()
                .with(ReasoningEffort::Medium, "high")
                .with(ReasoningEffort::XHigh, "max"),
        ),
        _ => ReasoningMapping::None,
    };
    let (structured_output, max_tokens_field) = if model == "kimi-k3.1-pro" {
        (
            StructuredOutputMode::SchemaPrompt,
            MaxTokensField::MaxCompletionTokens,
        )
    } else {
        (StructuredOutputMode::JsonObject, MaxTokensField::MaxTokens)
    };

    ProviderSpec::new("kimi", WireProtocol::ChatCompletions, base_url)
        .for_model(model)
        .with_reasoning_text_replay(matches!(
            model,
            "kimi-k2.7-code" | "kimi-k3" | "kimi-k3.1-pro"
        ))
        .with_auth(Auth::Bearer(api_key.into()))
        .with_display_name("Kimi")
        .with_image_input(matches!(
            model,
            "kimi-k2.7-code" | "kimi-k2.7-code-highspeed" | "kimi-k3" | "kimi-k3.1-pro"
        ))
        .with_instruction_placement(InstructionPlacement::JoinPreviousUser)
        .with_max_tokens_field(Some(max_tokens_field))
        .with_overflow_marker(KIMI_CONTEXT_OVERFLOW)
        .with_prompt_cache_key(true)
        .with_reasoning(reasoning)
        .with_structured_output(structured_output)
        .with_tool_result_name(true)
}

/// `MiniMax` through its Anthropic-compatible Messages API, which `MiniMax`
/// recommends: a bearer key, the schema stated in the system prompt, and,
/// for MiniMax-M3.1-Flash, the five efforts under their own names as
/// `output_config.effort` and image input.
///
/// MiniMax-M3.1-Flash always thinks, rejects disabled thinking, and asks
/// for its `thinking` blocks back unchanged in later turns. They carry a
/// signature, so the Messages backend replays them verbatim in their place
/// among the text and `tool_use` blocks, as it does Claude's; reasoning
/// another provider wrote is left out. `MiniMax` caches prefixes on its own
/// and documents no `cache_control`, so requests mark no breakpoints. Of
/// `output_config` it documents only `effort`, so structured output stays
/// in the prompt with no native `output_config.format` fallback, and of
/// adaptive thinking no `display`, so requests leave it out. It documents
/// no message for input over the window, so the preset adds no overflow
/// marker beyond the shared ones.
pub fn minimax(
    base_url: impl Into<String>,
    api_key: impl Into<String>,
    model: &str,
) -> ProviderSpec {
    let known = MINIMAX_MODELS.contains(&model);
    let reasoning = if known {
        ReasoningMapping::Effort(EffortNames::default())
    } else {
        ReasoningMapping::None
    };

    ProviderSpec::new("minimax", WireProtocol::AnthropicMessages, base_url)
        .for_model(model)
        .with_auth(Auth::Bearer(api_key.into()))
        .with_cache_breakpoints(false)
        .with_display_name("MiniMax")
        .with_image_input(known)
        .with_reasoning(reasoning)
        .with_native_structured_output(false)
        .with_thinking_display(ThinkingDisplay::ProviderDefault)
}

/// Meta Model API Muse through its Chat Completions API: native JSON Schema
/// output, also beside tools, `prompt_cache_key`, and reasoning effort.
pub fn muse(base_url: impl Into<String>, api_key: impl Into<String>, model: &str) -> ProviderSpec {
    ProviderSpec::new("muse", WireProtocol::ChatCompletions, base_url)
        .for_model(model)
        .with_auth(Auth::Bearer(api_key.into()))
        .with_display_name("Meta Model API")
        .with_image_input(matches!(
            model,
            "muse-spark-1.3" | "muse-spark-1.3-contributor"
        ))
        .with_instruction_placement(InstructionPlacement::JoinPreviousUser)
        .with_max_tokens_field(Some(MaxTokensField::MaxCompletionTokens))
        .with_overflow_marker(MUSE_CONTEXT_OVERFLOW)
        .with_prompt_cache_key(true)
        .with_reasoning(ReasoningMapping::Effort(
            EffortNames::default().with(ReasoningEffort::Max, "xhigh"),
        ))
        .with_response_format_with_tools(true)
        .with_structured_output(StructuredOutputMode::JsonSchema)
}

/// `OpenAI` models, such as the GPT models Codex runs, through the
/// Responses API billed to an API key.
pub fn openai(
    base_url: impl Into<String>,
    api_key: impl Into<String>,
    model: &str,
) -> ProviderSpec {
    openai_responses("openai", "OpenAI", base_url, model).with_auth(Auth::Bearer(api_key.into()))
}

/// Any server implementing the `OpenAI` Chat Completions API, such as
/// Ollama, llama.cpp, LM Studio, or vLLM, under the portable capabilities of
/// [`ProviderSpec::new`] with the quirks local servers need: the legacy
/// `max_tokens` field and turn instructions joined to the preceding user
/// message. Like every Chat Completions specification, it streams and asks
/// for streamed usage, which [`ProviderSpec::with_stream_usage`] turns off
/// for a server that rejects `stream_options`. A server that supports more
/// opts in with the `with_*` methods,
/// such as [`ProviderSpec::with_image_input`] for a vision model or
/// [`ProviderSpec::with_structured_output`] for native JSON Schema; `None`
/// sends no `Authorization` header. It alone among the presets reads the
/// cost a hosted gateway reports with its usage
/// ([`ProviderSpec::with_reported_cost`]), since its models have no list
/// prices.
pub fn openai_compatible(base_url: impl Into<String>, api_key: Option<String>) -> ProviderSpec {
    ProviderSpec::new("openai-compatible", WireProtocol::ChatCompletions, base_url)
        .with_auth(api_key.map_or(Auth::None, Auth::Bearer))
        .with_display_name("OpenAI-compatible server")
        .with_instruction_placement(InstructionPlacement::JoinPreviousUser)
        .with_max_tokens_field(Some(MaxTokensField::MaxTokens))
        .with_overflow_marker(LLAMA_CPP_CONTEXT_OVERFLOW)
        .with_reported_cost(true)
}

/// Alibaba Cloud Model Studio Qwen through its Chat Completions API: JSON
/// Object mode and the reasoning controls and image input of `model`.
pub fn qwen(base_url: impl Into<String>, api_key: impl Into<String>, model: &str) -> ProviderSpec {
    let preserves_reasoning = model.starts_with("qwen3.8-");
    let reasoning = if preserves_reasoning {
        ReasoningMapping::Effort(
            EffortNames::default()
                .with(ReasoningEffort::High, "xhigh")
                .with(ReasoningEffort::Max, "xhigh"),
        )
    } else if model == "qwen-plus" {
        ReasoningMapping::EnableThinking
    } else {
        ReasoningMapping::None
    };

    ProviderSpec::new("qwen", WireProtocol::ChatCompletions, base_url)
        .for_model(model)
        .with_reasoning_text_replay(preserves_reasoning)
        .with_auth(Auth::Bearer(api_key.into()))
        .with_display_name("Qwen")
        .with_image_input(
            model.starts_with("qwen-vl-")
                || model.starts_with("qwen3-vl-")
                || matches!(
                    model,
                    "qwen-plus" | "qwen3.8-27b" | "qwen3.8-flash" | "qwen3.8-max"
                ),
        )
        .with_instruction_placement(InstructionPlacement::JoinPreviousUser)
        .with_max_tokens_field(Some(MaxTokensField::MaxTokens))
        .with_overflow_marker(QWEN_CONTEXT_OVERFLOW)
        .with_reasoning(reasoning)
        .with_structured_output(StructuredOutputMode::JsonObject)
}

/// Tencent Hy models through Tencent Cloud `TokenHub`'s Chat Completions
/// API: the schema in a leading prompt message with the `json_schema`
/// response format on requests without tools, `prompt_cache_key`, and, for
/// Hy4 flash, the `low`, `medium`, and `high` efforts as `reasoning_effort`,
/// plain-text reasoning replayed as `reasoning_content`, and image input.
///
/// `TokenHub` documents `reasoning_effort` as `low`, `medium`, or `high`, so
/// `xhigh` and `max` go out as `high`, Hy4 flash's default depth. It
/// documents `reasoning_content` as returned by thinking models and to be
/// sent back unchanged, so recorded reasoning replays as given, and a
/// message without reasoning, such as one a model without reasoning wrote
/// before a switch, carries no `reasoning_content` rather than a
/// placeholder it would read as its own. The output bound goes out as
/// `max_completion_tokens`, which `TokenHub` prefers over `max_tokens`. No
/// `thinking` object is sent: Hy4 flash reasons by default at `high` and
/// `reasoning_effort` sets the depth, so `thinking` stays at the model
/// default.
pub fn tencent(
    base_url: impl Into<String>,
    api_key: impl Into<String>,
    model: &str,
) -> ProviderSpec {
    let known = TENCENT_MODELS.contains(&model);
    let reasoning = if known {
        ReasoningMapping::Effort(
            EffortNames::default()
                .with(ReasoningEffort::XHigh, "high")
                .with(ReasoningEffort::Max, "high"),
        )
    } else {
        ReasoningMapping::None
    };

    ProviderSpec::new("tencent", WireProtocol::ChatCompletions, base_url)
        .for_model(model)
        .with_reasoning_text_replay(known)
        .with_missing_reasoning(MissingReasoning::Omit)
        .with_auth(Auth::Bearer(api_key.into()))
        .with_display_name("Tencent TokenHub")
        .with_image_input(known)
        .with_instruction_placement(InstructionPlacement::JoinPreviousUser)
        .with_max_tokens_field(Some(MaxTokensField::MaxCompletionTokens))
        .with_overflow_marker(TENCENT_CONTEXT_OVERFLOW)
        .with_prompt_cache_key(true)
        .with_reasoning(reasoning)
        .with_structured_output(StructuredOutputMode::SchemaPrompt)
}

/// Z.ai GLM through its Chat Completions API: JSON Object mode, the `low`,
/// `high`, and `max` efforts as `reasoning_effort`, preserved thinking with
/// plain-text reasoning replayed as `reasoning_content`, and image input on
/// GLM-5.3-Flash.
///
/// GLM-5.3 and GLM-5.3-Flash think on every request and accept only the
/// `low`, `high`, and `max` efforts, so `medium` goes out as `high` and
/// `xhigh` as `max`. Both clear earlier reasoning unless a request sets
/// `thinking.clear_thinking` to `false`, which Z.ai recommends for agents,
/// so the preset sends that and replays recorded reasoning unmodified, as
/// Z.ai asks. GLM keeps replayed reasoning as its own earlier thinking and
/// documents no rejection of a message without it, so a message without
/// reasoning, such as one a model without reasoning wrote before a switch,
/// carries no `reasoning_content` rather than a placeholder. Only
/// `glm-5.3-flash` reads images. Z.ai documents no `prompt_cache_key` and
/// caches prefixes on its own, so the key is not sent.
pub fn zai(base_url: impl Into<String>, api_key: impl Into<String>, model: &str) -> ProviderSpec {
    let known = ZAI_MODELS.contains(&model);
    let (reasoning, thinking_retention) = if known {
        (
            ReasoningMapping::Effort(
                EffortNames::default()
                    .with(ReasoningEffort::Medium, "high")
                    .with(ReasoningEffort::XHigh, "max"),
            ),
            ThinkingRetention::Preserved,
        )
    } else {
        (ReasoningMapping::None, ThinkingRetention::ModelDefault)
    };

    ProviderSpec::new("zai", WireProtocol::ChatCompletions, base_url)
        .for_model(model)
        .with_reasoning_text_replay(known)
        .with_thinking_retention(thinking_retention)
        .with_missing_reasoning(MissingReasoning::Omit)
        .with_auth(Auth::Bearer(api_key.into()))
        .with_display_name("Z.ai")
        .with_image_input(model == "glm-5.3-flash")
        .with_instruction_placement(InstructionPlacement::JoinPreviousUser)
        .with_max_tokens_field(Some(MaxTokensField::MaxTokens))
        .with_overflow_marker(ZAI_CONTEXT_OVERFLOW)
        .with_reasoning(reasoning)
        .with_structured_output(StructuredOutputMode::JsonObject)
}

/// Responses API policy shared by the `OpenAI` models, reached with an API
/// key or billed to a `ChatGPT` plan: `max` maps to `xhigh` before GPT-6.
fn openai_responses(
    id: &str,
    display_name: &str,
    base_url: impl Into<String>,
    model: &str,
) -> ProviderSpec {
    let max_effort = if OPENAI_MAX_EFFORT_PREFIXES
        .iter()
        .any(|prefix| model.starts_with(prefix))
    {
        "max"
    } else {
        "xhigh"
    };

    ProviderSpec::new(id, WireProtocol::Responses, base_url)
        .for_model(model)
        .with_display_name(display_name)
        .with_overflow_marker(OPENAI_CONTEXT_OVERFLOW)
        .with_reasoning(ReasoningMapping::Effort(
            EffortNames::default().with(ReasoningEffort::Max, max_effort),
        ))
}

#[cfg(test)]
#[path = "preset_test.rs"]
mod tests;
