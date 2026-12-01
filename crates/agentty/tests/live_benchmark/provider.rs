//! Providers the benchmark runs, the credentials that gate each, and the
//! harness model each runs by default.

use std::env;
use std::path::PathBuf;

/// Variable that replaces a provider's default model for every run.
const MODEL_ENV: &str = "AGENTTY_BENCHMARK_MODEL";
/// Variable naming the `ChatGPT` sign-in file the harness reads.
const CHATGPT_AUTH_FILE_ENV: &str = "CHATGPT_AUTH_FILE";

/// One harness provider.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Provider {
    Anthropic,
    ChatGpt,
    Kimi,
    Muse,
    OpenAi,
    OpenAiCompatible,
    Qwen,
}

impl Provider {
    /// Every provider, in the order runs go through them.
    pub(crate) const ALL: [Self; 7] = [
        Self::Anthropic,
        Self::OpenAi,
        Self::ChatGpt,
        Self::Muse,
        Self::Kimi,
        Self::Qwen,
        Self::OpenAiCompatible,
    ];

    /// Returns the name `AGENTTY_BENCHMARK_PROVIDER` selects this provider
    /// by.
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::Anthropic => "anthropic",
            Self::ChatGpt => "chatgpt",
            Self::Kimi => "kimi",
            Self::Muse => "muse",
            Self::OpenAi => "openai",
            Self::OpenAiCompatible => "openai-compatible",
            Self::Qwen => "qwen",
        }
    }

    /// Returns the variables `agentty run` needs beyond the inherited
    /// environment, or why this provider cannot run: a missing key, server,
    /// or sign-in.
    pub(crate) fn credentials(self) -> Result<Vec<(&'static str, String)>, String> {
        let required = match self {
            Self::Anthropic => &["ANTHROPIC_API_KEY"][..],
            Self::ChatGpt => return chatgpt_sign_in(),
            Self::Kimi => &["KIMI_API_KEY"],
            Self::Muse => &["MODEL_API_KEY"],
            Self::OpenAi => &["OPENAI_API_KEY"],
            Self::OpenAiCompatible => &["OPENAI_COMPATIBLE_BASE_URL", "OPENAI_COMPATIBLE_MODEL"],
            Self::Qwen => &["DASHSCOPE_API_KEY", "DASHSCOPE_BASE_URL"],
        };
        match required.iter().find(|name| nonblank(name).is_none()) {
            Some(missing) => Err(format!("{missing} is unset")),
            None => Ok(Vec::new()),
        }
    }

    /// Returns whether `AGENTTY_BENCHMARK_MODEL` replaces the default model,
    /// which only makes sense when one provider is selected.
    pub(crate) fn has_model_override() -> bool {
        nonblank(MODEL_ENV).is_some()
    }

    /// Returns the harness model id runs select: `AGENTTY_BENCHMARK_MODEL`
    /// when set, otherwise this provider's default.
    pub(crate) fn model(self) -> String {
        if let Some(model) = nonblank(MODEL_ENV) {
            return model;
        }

        match self {
            Self::Anthropic => "claude-sonnet-5-5".to_string(),
            Self::ChatGpt => "chatgpt/gpt-6.1-sol".to_string(),
            Self::Kimi => "kimi-k3".to_string(),
            Self::Muse => "muse-spark-1.3".to_string(),
            Self::OpenAi => "gpt-6.1-sol".to_string(),
            Self::OpenAiCompatible => format!(
                "openai-compatible/{}",
                nonblank("OPENAI_COMPATIBLE_MODEL").unwrap_or_default()
            ),
            Self::Qwen => "qwen-plus".to_string(),
        }
    }
}

/// Returns the `ChatGPT` sign-in a run reads: `CHATGPT_AUTH_FILE` when set,
/// otherwise the one `ag-harness login chatgpt` stored under the inherited
/// `AGENTTY_ROOT` or `~/.agentty`, which the run's scratch root does not
/// hold.
fn chatgpt_sign_in() -> Result<Vec<(&'static str, String)>, String> {
    let auth_file = nonblank(CHATGPT_AUTH_FILE_ENV)
        .map(PathBuf::from)
        .or_else(|| {
            nonblank("AGENTTY_ROOT")
                .map(PathBuf::from)
                .or_else(|| nonblank("HOME").map(|home| PathBuf::from(home).join(".agentty")))
                .map(|root| root.join("auth/chatgpt.json"))
        });
    match auth_file {
        Some(auth_file) if auth_file.is_file() => Ok(vec![(
            CHATGPT_AUTH_FILE_ENV,
            auth_file.to_string_lossy().into_owned(),
        )]),
        _ => Err("no ChatGPT sign-in; run `ag-harness login chatgpt`".to_string()),
    }
}

/// Returns the variable `name` when it holds more than whitespace.
fn nonblank(name: &str) -> Option<String> {
    env::var(name).ok().filter(|value| !value.trim().is_empty())
}
