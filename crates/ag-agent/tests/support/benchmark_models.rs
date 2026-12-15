//! Harness catalog models Agentty's live benchmark runs on by default and
//! delegates to.
//!
//! The `benchmark_models` test of this crate checks every entry against the
//! harness provider catalog, which the `agentty` app's benchmark cannot
//! reach, so a retired or repriced model fails a test instead of a live run.
//! The benchmark includes this file by path.

/// The models of one harness provider.
pub(crate) struct ProviderModels {
    /// Model runs select by default, as `agentty run --model` takes it.
    pub(crate) default: &'static str,
    /// Name `AGENTTY_BENCHMARK_PROVIDER` selects the provider by.
    pub(crate) provider: &'static str,
    /// Model that answers delegated questions in the `smaller` delegation
    /// mode, as `agentty run --delegate-model` takes it, or `None` for a
    /// provider without one.
    pub(crate) smaller: Option<&'static str>,
}

/// Every harness provider with catalog models. A smaller model must be a
/// current entry of the provider's harness catalog, one the provider has not
/// announced it retires, that makes tool calls and costs less by list price
/// than the default model.
///
/// Muse's other tier is the same model on terms that train on prompts, and
/// Kimi's only other model, `kimi-k2.6`, is retired by the end of 2026, so
/// neither has a smaller model.
pub(crate) const PROVIDER_MODELS: [ProviderModels; 6] = [
    ProviderModels {
        default: "claude-sonnet-5-5",
        provider: "anthropic",
        smaller: Some("claude-haiku-5-5"),
    },
    ProviderModels {
        default: "gpt-6.1-sol",
        provider: "openai",
        smaller: Some("gpt-6-luna"),
    },
    ProviderModels {
        default: "chatgpt/gpt-6.1-sol",
        provider: "chatgpt",
        smaller: Some("chatgpt/gpt-6-luna"),
    },
    ProviderModels {
        default: "muse-spark-1.3",
        provider: "muse",
        smaller: None,
    },
    ProviderModels {
        default: "kimi-k3",
        provider: "kimi",
        smaller: None,
    },
    ProviderModels {
        default: "qwen-plus",
        provider: "qwen",
        smaller: Some("qwen3.8-flash"),
    },
];
