//! Providers the benchmark runs, on the native harness or through an agent
//! CLI, the credentials or executable that gate each, and the model each
//! runs by default.

use std::env;
use std::path::PathBuf;

use ag_session::AgentKind;

/// Variable that replaces a provider's default model for every run.
const MODEL_ENV: &str = "AGENTTY_BENCHMARK_MODEL";
/// Variable naming the `ChatGPT` sign-in file the harness reads.
const CHATGPT_AUTH_FILE_ENV: &str = "CHATGPT_AUTH_FILE";

/// One harness provider, or one agent CLI backend.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Provider {
    Anthropic,
    ChatGpt,
    /// Claude Code CLI, on the Anthropic provider's default model.
    ClaudeCli,
    /// Codex CLI, on the `OpenAI` provider's default model.
    CodexCli,
    Kimi,
    Muse,
    OpenAi,
    OpenAiCompatible,
    Qwen,
}

impl Provider {
    /// Every provider, in the order runs go through them.
    pub(crate) const ALL: [Self; 9] = [
        Self::Anthropic,
        Self::OpenAi,
        Self::ChatGpt,
        Self::Muse,
        Self::Kimi,
        Self::Qwen,
        Self::OpenAiCompatible,
        Self::ClaudeCli,
        Self::CodexCli,
    ];

    /// Returns the backend `agentty run --agent` selects for this provider:
    /// its agent CLI, or the native harness.
    pub(crate) fn agent(self) -> AgentKind {
        match self {
            Self::ClaudeCli => AgentKind::Claude,
            Self::CodexCli => AgentKind::Codex,
            Self::Anthropic
            | Self::ChatGpt
            | Self::Kimi
            | Self::Muse
            | Self::OpenAi
            | Self::OpenAiCompatible
            | Self::Qwen => AgentKind::Harness,
        }
    }

    /// Returns the name `AGENTTY_BENCHMARK_PROVIDER` selects this provider
    /// by.
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::Anthropic => "anthropic",
            Self::ChatGpt => "chatgpt",
            Self::ClaudeCli => "claude-cli",
            Self::CodexCli => "codex-cli",
            Self::Kimi => "kimi",
            Self::Muse => "muse",
            Self::OpenAi => "openai",
            Self::OpenAiCompatible => "openai-compatible",
            Self::Qwen => "qwen",
        }
    }

    /// Returns the variables `agentty run` needs beyond the inherited
    /// environment, or why this provider cannot run: a missing key, server,
    /// sign-in, or agent CLI. An agent CLI uses its own sign-in.
    pub(crate) fn credentials(self) -> Result<Vec<(&'static str, String)>, String> {
        let required = match self {
            Self::Anthropic => &["ANTHROPIC_API_KEY"][..],
            Self::ChatGpt => return chatgpt_sign_in(),
            Self::ClaudeCli | Self::CodexCli => return agent_cli(self.agent()),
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

    /// Returns the model id runs select: `AGENTTY_BENCHMARK_MODEL` when
    /// set, otherwise this provider's default. An agent CLI defaults to the
    /// model of the harness provider serving the same models, so their runs
    /// compare.
    pub(crate) fn model(self) -> String {
        if let Some(model) = nonblank(MODEL_ENV) {
            return model;
        }

        match self {
            Self::Anthropic | Self::ClaudeCli => "claude-sonnet-5-5".to_string(),
            Self::ChatGpt => "chatgpt/gpt-6.1-sol".to_string(),
            Self::Kimi => "kimi-k3".to_string(),
            Self::Muse => "muse-spark-1.3".to_string(),
            Self::OpenAi | Self::CodexCli => "gpt-6.1-sol".to_string(),
            Self::OpenAiCompatible => format!(
                "openai-compatible/{}",
                nonblank("OPENAI_COMPATIBLE_MODEL").unwrap_or_default()
            ),
            Self::Qwen => "qwen-plus".to_string(),
        }
    }

    /// Returns the smaller model of this provider's harness catalog that
    /// answers delegated questions in the `smaller` delegation mode, written
    /// as `agentty run --delegate-model` takes it, or `None` for a provider
    /// without one: Muse's other tier is the same model on terms that train
    /// on prompts, a local server lists no catalog models, and an agent CLI
    /// never delegates.
    pub(crate) fn smaller_model(self) -> Option<&'static str> {
        match self {
            Self::Anthropic => Some("claude-haiku-5-5"),
            Self::ChatGpt => Some("chatgpt/gpt-6-luna"),
            Self::Kimi => Some("kimi-k2.6"),
            Self::OpenAi => Some("gpt-6-luna"),
            Self::Qwen => Some("qwen3.8-flash"),
            Self::ClaudeCli | Self::CodexCli | Self::Muse | Self::OpenAiCompatible => None,
        }
    }
}

/// Checks that the executable of the agent CLI `agent` is on `PATH`, where
/// `agentty run` looks for it.
fn agent_cli(agent: AgentKind) -> Result<Vec<(&'static str, String)>, String> {
    let executable = agent.executable_name().unwrap_or_default();
    let is_on_path = env::var_os("PATH")
        .is_some_and(|path| env::split_paths(&path).any(|entry| entry.join(executable).is_file()));
    if is_on_path {
        Ok(Vec::new())
    } else {
        Err(format!("`{executable}` is not on PATH"))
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
