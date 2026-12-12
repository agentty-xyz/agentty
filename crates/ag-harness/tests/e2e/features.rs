//! Live checks for the features delivered while preparing `ag-harness` for
//! Agentty integration: durable model switching, context budgets, session
//! compaction, sandboxed and unsandboxed Bash, and host-request recovery with
//! image input. Every case runs `AG_LIVE_ROUNDS` times per provider and
//! prints one `LIVE` line per round; a test fails only after every round ran.
//! A round in which the model did not do what the case checks prints
//! `result=inconclusive` and fails nothing.

use std::io::{self, Write as _};
use std::num::{NonZeroU64, NonZeroUsize};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use ag_harness::bash::{
    BashConfig, CommandOutcome, CommandRecord, CommandTermination, UnsandboxedExecutor,
};
use ag_harness::event::{SessionId, TurnIndex};
use ag_harness::model::{
    ContextBudget, ContextEstimator, HeuristicContextEstimator, ModelCapabilities, ModelClient,
    ModelCompletion, ModelMessage, ModelMetadata, ModelProfile, ModelRegistry, ModelRequest,
    ModelResponse, flush_exchange_recordings,
};
use ag_harness::provider::{
    CLAUDE_HAIKU_5_5, DEEPSEEK_FLASH, EXCHANGE_DIRECTORY_ENV, GEMINI_4_NEON, GLM_5_3_FLASH,
    GPT_6_LUNA, HY4_FLASH, KimiConfig, MINIMAX_M3_1_FLASH, MUSE_SPARK_1_3, ModelConfiguration,
    ModelProvider, MuseConfig, QWEN_PLUS, QwenConfig,
};
use ag_harness::recovery::{ExecutionIdentity, HostTurnStatus};
use ag_harness::store::{CheckpointError, SessionCheckpoint};
use ag_harness::tool::ToolCall;
use ag_harness::turn::ToolActivity;
use ag_harness::{
    Harness, Model, ModelError, OutputSchema, Repository, Session, SessionError, ToolSet,
    TurnError, TurnOptions,
};
use serde_json::{Value, json};

use crate::context_budget_fixture::unbounded_context_budget;
use crate::model_profile_fixture::unbounded_model_profile;
use crate::{DynError, local, vision};

const MODEL_API_BASE_URL: &str = "https://api.meta.ai/v1";
const GIT_EXECUTABLE: &str = "/opt/homebrew/bin/git";
const LAUNCHER: &str = env!("CARGO_BIN_EXE_ag-harness-sandbox");

static LAST_KIMI_TURN: Mutex<Option<Instant>> = Mutex::new(None);

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Provider {
    Kimi,
    Muse,
    Qwen,
    /// `DeepSeek`, which runs only when named and skips without
    /// `DEEPSEEK_API_KEY`.
    DeepSeek,
    /// Z.ai GLM, which runs only when named and skips without
    /// `ZAI_API_KEY`.
    Zai,
    /// `MiniMax`, which runs only when named and skips without
    /// `MINIMAX_API_KEY`.
    MiniMax,
    /// Tencent Hy through `TokenHub`, which runs only when named and skips
    /// without `TOKENHUB_API_KEY`.
    Tencent,
    /// Gemini through the Gemini API's OpenAI-compatible endpoint, which
    /// runs only when named and skips without `GEMINI_API_KEY`.
    Gemini,
    Anthropic,
    OpenAi,
    /// A local OpenAI-compatible server, such as Ollama, which needs no key.
    Local,
}

impl Provider {
    /// Every provider `AG_LIVE_PROVIDERS` can name.
    pub(crate) const ALL: [Self; 11] = [
        Self::Kimi,
        Self::Muse,
        Self::Qwen,
        Self::DeepSeek,
        Self::Zai,
        Self::MiniMax,
        Self::Tencent,
        Self::Gemini,
        Self::Anthropic,
        Self::OpenAi,
        Self::Local,
    ];
    /// Providers a run selects when `AG_LIVE_PROVIDERS` is unset; hosted
    /// `DeepSeek`, Z.ai, `MiniMax`, Tencent, Gemini, Anthropic, and `OpenAI`
    /// models and the local server run only when named.
    const DEFAULT: [Self; 3] = [Self::Kimi, Self::Muse, Self::Qwen];

    /// Providers `AG_LIVE_PROVIDERS` names, before [`Report::providers`]
    /// leaves the local entry out of a case it does not run.
    pub(crate) fn selected() -> Vec<Self> {
        let filter = std::env::var("AG_LIVE_PROVIDERS").unwrap_or_default();
        if filter.is_empty() {
            return Self::DEFAULT.to_vec();
        }
        let selected: Vec<Self> = Self::ALL
            .into_iter()
            .filter(|provider| filter.split(',').any(|name| name == provider.name()))
            .collect();

        selected
    }

    pub(crate) fn name(self) -> &'static str {
        match self {
            Self::Kimi => "kimi",
            Self::Muse => "muse",
            Self::Qwen => "qwen",
            Self::DeepSeek => "deepseek",
            Self::Zai => "zai",
            Self::MiniMax => "minimax",
            Self::Tencent => "tencent",
            Self::Gemini => "gemini",
            Self::Anthropic => "anthropic",
            Self::OpenAi => "openai",
            Self::Local => "local",
        }
    }

    /// Model the provider's checks run on: `DEEPSEEK_MODEL`, `ZAI_MODEL`,
    /// `MINIMAX_MODEL`, `TOKENHUB_MODEL`, `GEMINI_MODEL`, `ANTHROPIC_MODEL`,
    /// and `OPENAI_MODEL` replace the cheap hosted defaults, and
    /// `OPENAI_COMPATIBLE_MODEL` the local one.
    pub(crate) fn model(self) -> String {
        match self {
            Self::Kimi => std::env::var("KIMI_MODEL").unwrap_or_else(|_| "kimi-k2.6".into()),
            Self::Muse => MUSE_SPARK_1_3.to_string(),
            Self::Qwen => std::env::var("QWEN_MODEL").unwrap_or_else(|_| QWEN_PLUS.into()),
            Self::DeepSeek => {
                std::env::var("DEEPSEEK_MODEL").unwrap_or_else(|_| DEEPSEEK_FLASH.into())
            }
            Self::Zai => std::env::var("ZAI_MODEL").unwrap_or_else(|_| GLM_5_3_FLASH.into()),
            Self::MiniMax => {
                std::env::var("MINIMAX_MODEL").unwrap_or_else(|_| MINIMAX_M3_1_FLASH.into())
            }
            Self::Tencent => std::env::var("TOKENHUB_MODEL").unwrap_or_else(|_| HY4_FLASH.into()),
            Self::Gemini => std::env::var("GEMINI_MODEL").unwrap_or_else(|_| GEMINI_4_NEON.into()),
            Self::Anthropic => {
                std::env::var("ANTHROPIC_MODEL").unwrap_or_else(|_| CLAUDE_HAIKU_5_5.into())
            }
            Self::OpenAi => std::env::var("OPENAI_MODEL").unwrap_or_else(|_| GPT_6_LUNA.into()),
            Self::Local => local::model(),
        }
    }

    pub(crate) fn client(self) -> Result<ModelClient, DynError> {
        let model = self.model();
        let client = match self {
            Self::Kimi => ModelClient::kimi(KimiConfig {
                api_key: std::env::var("KIMI_API_KEY")?,
                base_url: std::env::var("KIMI_BASE_URL")?,
                model,
            })?,
            Self::Muse => ModelClient::muse(MuseConfig {
                api_key: std::env::var("MODEL_API_KEY")?,
                base_url: std::env::var("MODEL_API_BASE_URL")
                    .unwrap_or_else(|_| MODEL_API_BASE_URL.to_string()),
                model,
            })?,
            Self::Qwen => ModelClient::qwen(QwenConfig {
                api_key: std::env::var("DASHSCOPE_API_KEY")?,
                base_url: std::env::var("DASHSCOPE_BASE_URL")?,
                model,
            })?,
            Self::DeepSeek => ModelConfiguration::new(ModelProvider::DeepSeek, model)
                .client_from_environment(|name| std::env::var(name))?,
            Self::Zai => ModelConfiguration::new(ModelProvider::Zai, model)
                .client_from_environment(|name| std::env::var(name))?,
            Self::MiniMax => ModelConfiguration::new(ModelProvider::MiniMax, model)
                .client_from_environment(|name| std::env::var(name))?,
            Self::Tencent => ModelConfiguration::new(ModelProvider::Tencent, model)
                .client_from_environment(|name| std::env::var(name))?,
            Self::Gemini => ModelConfiguration::new(ModelProvider::Gemini, model)
                .client_from_environment(|name| std::env::var(name))?,
            Self::Anthropic => ModelConfiguration::new(ModelProvider::Anthropic, model)
                .client_from_environment(|name| std::env::var(name))?,
            Self::OpenAi => ModelConfiguration::new(ModelProvider::OpenAi, model)
                .client_from_environment(|name| std::env::var(name))?,
            Self::Local => ModelConfiguration::new(ModelProvider::OpenAiCompatible, model)
                .client_from_environment(|name| std::env::var(name))?,
        };
        // The catalog turns recording on for the clients it configures; the
        // clients built from explicit settings above record here.
        let recorded = matches!(self, Self::Kimi | Self::Muse | Self::Qwen)
            .then(|| std::env::var(EXCHANGE_DIRECTORY_ENV).ok())
            .flatten()
            .map(PathBuf::from)
            .filter(|directory| directory.is_absolute());

        Ok(match recorded {
            Some(directory) => client.with_exchange_recording(directory),
            None => client,
        })
    }

    /// Extra per-turn weight for providers whose replayed reasoning content
    /// counts toward history, so a budget still holds the intended turns.
    fn reasoning_allowance(self) -> u64 {
        match self {
            Self::Kimi
            | Self::DeepSeek
            | Self::Zai
            | Self::MiniMax
            | Self::Tencent
            | Self::Gemini
            | Self::Anthropic
            | Self::OpenAi => 1000,
            Self::Muse | Self::Qwen | Self::Local => 0,
        }
    }

    /// Kimi's organization limit is a few requests per minute; space its
    /// turns out so retries inside the client do not exhaust their budget.
    async fn pace(self) {
        if self != Self::Kimi {
            return;
        }
        let pace = std::env::var("AG_LIVE_KIMI_PACE_SECS")
            .ok()
            .and_then(|value| value.parse().ok())
            .unwrap_or(40);
        let wait = LAST_KIMI_TURN
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .and_then(|last| Duration::from_secs(pace).checked_sub(last.elapsed()));
        if let Some(wait) = wait {
            tokio::time::sleep(wait).await;
        }
        *LAST_KIMI_TURN
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = Some(Instant::now());
    }
}

pub(crate) fn rounds() -> usize {
    std::env::var("AG_LIVE_ROUNDS")
        .ok()
        .and_then(|value| value.parse().ok())
        .unwrap_or(2)
}

fn capabilities(profile: ModelProfile) -> ModelCapabilities {
    ModelCapabilities::new(profile)
        .with_image_input(true)
        .with_tool_calls(true)
}

/// Stored history bytes of a session on a real model window, which the
/// harness caps at 256 KiB. The budget cases declare windows of a few
/// thousand tokens, from which a session would otherwise derive a byte budget
/// smaller than a couple of turns carrying `OpenAI`'s encrypted reasoning, so
/// loading and compaction sources, rather than the context budget under test,
/// would bound the history.
fn production_history_bytes() -> Result<NonZeroUsize, DynError> {
    Ok(NonZeroUsize::new(256 * 1024).ok_or("history bytes")?)
}

pub(crate) fn answer_schema() -> Result<OutputSchema, DynError> {
    Ok(OutputSchema::new(json!({
        "type": "object",
        "properties": {"answer": {"type": "string"}},
        "required": ["answer"],
        "additionalProperties": false
    }))?)
}

fn stdout_schema() -> Result<OutputSchema, DynError> {
    Ok(OutputSchema::new(json!({
        "type": "object",
        "properties": {"stdout": {"type": "string"}},
        "required": ["stdout"],
        "additionalProperties": false
    }))?)
}

pub(crate) fn answer(value: &Value) -> String {
    value["answer"]
        .as_str()
        .unwrap_or_default()
        .trim()
        .to_lowercase()
}

/// Starts the detail of a round that ran without a defect but in which the
/// model did not do what the case checks.
const INCONCLUSIVE: &str = "inconclusive: ";

/// Detail of a round that neither passed nor failed: the model did not do
/// what the case checks, such as reasoning before a reasoning replay.
/// [`Report::record`] prints it as `result=inconclusive` and does not fail
/// the test for it.
pub(crate) fn inconclusive(reason: &str) -> String {
    format!("{INCONCLUSIVE}{reason}")
}

pub(crate) struct Report {
    case: &'static str,
    failures: Vec<String>,
}

impl Report {
    pub(crate) fn new(case: &'static str) -> Self {
        Self {
            case,
            failures: Vec::new(),
        }
    }

    pub(crate) fn record(
        &mut self,
        label: &str,
        round: usize,
        result: Result<String, DynError>,
        started: Instant,
    ) {
        let ms = started.elapsed().as_millis();
        let failed = result.is_err();
        let line = match result {
            Ok(detail) => {
                let (outcome, detail) = match detail.strip_prefix(INCONCLUSIVE) {
                    Some(reason) => ("inconclusive", reason),
                    None => ("pass", detail.as_str()),
                };
                format!(
                    "LIVE case={} provider={label} round={round} result={outcome} ms={ms} \
                     detail={detail}",
                    self.case
                )
            }
            Err(error) => format!(
                "LIVE case={} provider={label} round={round} result=fail ms={ms} detail={error}",
                self.case
            ),
        };
        let _ = writeln!(io::stdout().lock(), "{line}");
        if failed {
            self.failures.push(line);
        }
    }

    /// Providers `AG_LIVE_PROVIDERS` selects for this case. The local entry
    /// is left out, with a printed reason, of a case it does not run and
    /// when no server answers its probe or serves its model, and `DeepSeek`,
    /// Z.ai, `MiniMax`, Tencent, and Gemini when their API key is unset or
    /// blank.
    pub(crate) async fn providers(&self) -> Result<Vec<Provider>, DynError> {
        let mut providers = Provider::selected();
        for (provider, hosted) in [
            (Provider::DeepSeek, ModelProvider::DeepSeek),
            (Provider::Zai, ModelProvider::Zai),
            (Provider::MiniMax, ModelProvider::MiniMax),
            (Provider::Tencent, ModelProvider::Tencent),
            (Provider::Gemini, ModelProvider::Gemini),
        ] {
            let key = hosted.api_key_environment();
            if providers.contains(&provider)
                && !std::env::var(key).is_ok_and(|value| !value.trim().is_empty())
            {
                self.skip(provider, &format!("{key} is not set"));
                providers.retain(|selected| *selected != provider);
            }
        }
        if providers.contains(&Provider::Local)
            && let Some(reason) = local::skip_reason(self.case).await?
        {
            self.skip(Provider::Local, &reason);
            providers.retain(|provider| *provider != Provider::Local);
        }

        Ok(providers)
    }

    /// Prints that `provider` sits this case out and why.
    pub(crate) fn skip(&self, provider: Provider, reason: &str) {
        let _ = writeln!(
            io::stdout().lock(),
            "LIVE case={} provider={} result=skipped detail={reason}",
            self.case,
            provider.name()
        );
    }

    pub(crate) fn finish(self) -> Result<(), DynError> {
        // Exchange recordings are written by a thread of their own.
        let _ = flush_exchange_recordings(Duration::from_secs(5));
        if self.failures.is_empty() {
            return Ok(());
        }

        Err(format!(
            "{} round(s) failed:\n{}",
            self.failures.len(),
            self.failures.join("\n")
        )
        .into())
    }
}

async fn send(provider: Provider, session: &mut Session, input: &str) -> Result<Value, DynError> {
    provider.pace().await;
    let outcome = session.send(input).await?;

    Ok(outcome.into_output())
}

// ---------------------------------------------------------------------------
// Durable model switching (#664) and registrations (#663)
// ---------------------------------------------------------------------------

async fn switch_roundtrip(from: Provider, to: Provider) -> Result<String, DynError> {
    let mut registry = ModelRegistry::new();
    for provider in [from, to] {
        registry.register(
            ExecutionIdentity::new(provider.name(), "1")?,
            provider.client()?,
            capabilities(unbounded_model_profile()),
        )?;
    }
    let directory = tempfile::tempdir()?;
    let database = directory.path().join("switch.db");
    let harness = Harness::from_registry(&registry, from.name())?.database(&database);
    let mut session = harness.session("switch", answer_schema()?).create().await?;
    let stored = send(
        from,
        &mut session,
        "Remember the code teal-77. Do not repeat it now: set answer to exactly the word stored.",
    )
    .await?;
    let _ = stored;

    // Reasoning history from another provider replays as text notes, so the
    // switch must succeed whichever provider reasoned first.
    session
        .switch_model(&registry, to.name())
        .await
        .map_err(|error| format!("switch to {} failed: {error}", to.name()))?;
    let recalled = send(
        to,
        &mut session,
        "What exact code did I ask you to remember? Set answer to only the code.",
    )
    .await?;
    if !answer(&recalled).contains("teal-77") {
        return Err(format!("{} did not recall after switch: {recalled}", to.name()).into());
    }
    drop(session);

    // The durable selection is now `to`: resuming through the old registration
    // must fail, and the new one must resume with the whole history intact.
    let stale = Harness::from_registry(&registry, from.name())?
        .database(&database)
        .resume("switch")
        .await;
    if !matches!(stale, Err(SessionError::RegistrationMismatch { .. })) {
        return Err(format!("stale registration resumed: {:?}", stale.map(|_| ())).into());
    }
    let mut resumed = Harness::from_registry(&registry, to.name())?
        .database(&database)
        .resume("switch")
        .await?;
    resumed
        .switch_model(&registry, from.name())
        .await
        .map_err(|error| format!("switch back failed: {error}"))?;
    let again = send(
        from,
        &mut resumed,
        "Set answer to the code I asked you to remember, followed by the word back.",
    )
    .await?;
    if !answer(&again).contains("teal-77") {
        return Err(format!("{} lost history after switching back: {again}", from.name()).into());
    }

    Ok(format!(
        "{}->{} recall ok; stale-resume rejected; switch back ok",
        from.name(),
        to.name()
    ))
}

#[tokio::test]
#[ignore = "requires live provider credentials"]
async fn test_model_switch_roundtrip() -> Result<(), DynError> {
    // Arrange
    let mut report = Report::new("model_switch");
    let providers = report.providers().await?;

    // Act
    for round in 1..=rounds() {
        for &from in &providers {
            for &to in &providers {
                if from == to {
                    continue;
                }
                let label = format!("{}->{}", from.name(), to.name());
                let started = Instant::now();
                report.record(&label, round, switch_roundtrip(from, to).await, started);
            }
        }
    }

    // Assert
    report.finish()
}

// ---------------------------------------------------------------------------
// Context budget projection (#669)
// ---------------------------------------------------------------------------

pub(crate) fn filler(seed: u8, bytes: usize) -> String {
    let words = [
        "ledger", "harbor", "signal", "meadow", "copper", "lantern", "orbit", "quartz",
    ];
    let mut text = String::new();
    let mut index = usize::from(seed);
    while text.len() < bytes {
        text.push_str(words[index % words.len()]);
        text.push(' ');
        index = index.wrapping_mul(31).wrapping_add(7);
    }

    text
}

pub(crate) fn fact_turn(name: &str, value: &str, seed: u8) -> String {
    format!(
        "Background notes (ignore their content): {}\nRemember fact {name} = {value}. Do not \
         repeat it now: set answer to exactly the word stored.",
        filler(seed, 1200)
    )
}

/// Facts the context budget case stores in order until one is evicted.
const BUDGET_FACTS: [(&str, &str); 12] = [
    ("alpha", "maroon-11"),
    ("bravo", "olive-23"),
    ("charlie", "indigo-35"),
    ("delta", "amber-47"),
    ("echo", "cobalt-59"),
    ("foxtrot", "sienna-61"),
    ("golf", "violet-73"),
    ("hotel", "ochre-85"),
    ("india", "teal-97"),
    ("juliet", "coral-13"),
    ("kilo", "umber-29"),
    ("lima", "azure-31"),
];

async fn context_budget_projection(provider: Provider) -> Result<String, DynError> {
    let estimator = HeuristicContextEstimator::DEFAULT;
    let turn_weight = |name: &str, value: &str, seed: u8| {
        estimator.message_weight(&ModelMessage::User(fact_turn(name, value, seed)))
            + estimator.message_weight(&ModelMessage::Assistant("{\"answer\":\"stored\"}".into()))
            + 60
            + provider.reasoning_allowance()
    };
    let recall =
        |name: &str| format!("What is the value of fact {name}? Set answer to only the value.");
    let recall_weight = estimator.message_weight(&ModelMessage::User(recall("delta")));
    // Room for roughly the two most recent fact turns; providers whose
    // reasoning is replayed vary per turn, so facts are added until the
    // report shows an eviction instead of trusting the estimate.
    let budget = recall_weight
        + turn_weight("charlie", "indigo-35", 3)
        + turn_weight("delta", "amber-47", 4)
        + 40;
    let mut registry = ModelRegistry::new();
    registry.register(
        ExecutionIdentity::new(provider.name(), "budget-1")?,
        provider.client()?,
        capabilities(ModelProfile::new(budget)),
    )?;
    let directory = tempfile::tempdir()?;
    let harness = Harness::from_registry(&registry, provider.name())?
        .database(directory.path().join("budget.db"))
        .max_history_bytes(production_history_bytes()?);
    let mut session = harness.session("budget", answer_schema()?).create().await?;
    let (latest, stored_facts, mut budget_evicted) =
        store_until_eviction(provider, &mut session).await?;

    provider.pace().await;
    let recent = session.send(recall(latest.0)).await?;
    let recent_history = recent.report().history();
    if recent_history.replayed_turns() == 0 {
        return Err(format!(
            "budget {budget} holds no {} turn at all (evicted {}): raise the reasoning allowance",
            provider.name(),
            recent_history.evicted_turns()
        )
        .into());
    }
    if !answer(recent.output()).contains(latest.1) {
        return Err(format!(
            "recent fact {} not recalled although {} turn(s) were replayed: {}",
            latest.0,
            recent_history.replayed_turns(),
            recent.output()
        )
        .into());
    }
    provider.pace().await;
    let evicted = session
        .send(
            "What is the value of fact alpha? Set answer to only the value, or to the word \
             unknown if this conversation never established it.",
        )
        .await?;
    let evicted_history = evicted.report().history();
    let evicted_answer = answer(evicted.output());
    // A session stores where its projection starts, so a turn reports only
    // the evictions its own request made; earlier ones show as prior turns
    // that are not replayed. The facts and the recent recall precede it.
    let prior_turns = stored_facts + 1;
    budget_evicted |= recent_history.evicted_turns() >= 1 || evicted_history.evicted_turns() >= 1;
    if !budget_evicted || evicted_history.replayed_turns() >= prior_turns {
        return Err(format!(
            "budget {budget} never evicted a turn after {stored_facts} facts (replayed {} of \
             {prior_turns} prior turns): lower the reasoning allowance",
            evicted_history.replayed_turns()
        )
        .into());
    }
    if evicted_answer.contains("maroon-11") {
        return Err(format!(
            "evicted fact alpha leaked into the projected request: {evicted_answer}"
        )
        .into());
    }

    let elapsed = reject_oversized(&mut session, budget).await?;
    provider.pace().await;
    let after = session.send(recall(latest.0)).await?;
    if !answer(after.output()).contains(latest.1) {
        return Err(format!(
            "session unusable after budget rejection: {}",
            after.output()
        )
        .into());
    }

    Ok(format!(
        "budget={budget} facts={stored_facts} {} recalled (replayed {} evicted {}); alpha evicted \
         (replayed {} evicted {}, model answered `{evicted_answer}`); oversized rejected in \
         {elapsed:?}; session still usable",
        latest.0,
        recent_history.replayed_turns(),
        recent_history.evicted_turns(),
        evicted_history.replayed_turns(),
        evicted_history.evicted_turns()
    ))
}

/// Stores `BUDGET_FACTS` in order until at least four are stored and some
/// stored turn reported an eviction; returns the latest fact, how many were
/// stored, and whether any turn evicted.
async fn store_until_eviction(
    provider: Provider,
    session: &mut Session,
) -> Result<((&'static str, &'static str), usize, bool), DynError> {
    let mut latest = BUDGET_FACTS[0];
    let mut stored_facts = 0;
    let mut budget_evicted = false;
    for (index, fact) in BUDGET_FACTS.iter().enumerate() {
        provider.pace().await;
        let stored = session
            .send(fact_turn(fact.0, fact.1, u8::try_from(index + 1)?))
            .await?;
        latest = *fact;
        stored_facts = index + 1;
        budget_evicted |= stored.report().history().evicted_turns() >= 1;
        if stored_facts >= 4 && budget_evicted {
            break;
        }
    }

    Ok((latest, stored_facts, budget_evicted))
}

/// Checks that mandatory content larger than the whole budget fails before
/// any request; returns how long the rejection took.
async fn reject_oversized(session: &mut Session, budget: u64) -> Result<Duration, DynError> {
    let oversized = format!(
        "{} Reply stored.",
        filler(9, usize::try_from(budget * 4 + 4096)?)
    );
    let started = Instant::now();
    let rejected = session.send(oversized).await;
    let elapsed = started.elapsed();
    match rejected {
        Err(SessionError::Turn(TurnError::ContextBudgetExceeded {
            budget: reported,
            required,
            ..
        })) => {
            if reported != budget || required <= budget || elapsed > Duration::from_secs(1) {
                return Err(format!(
                    "unexpected budget rejection budget={reported} required={required} \
                     elapsed={elapsed:?}"
                )
                .into());
            }
        }
        other => {
            return Err(
                format!("oversized input was not rejected: {:?}", other.map(|_| ())).into(),
            );
        }
    }

    Ok(elapsed)
}

#[tokio::test]
#[ignore = "requires live provider credentials"]
async fn test_context_budget_projection() -> Result<(), DynError> {
    // Arrange
    let mut report = Report::new("context_budget");
    let providers = report.providers().await?;

    // Act
    for round in 1..=rounds() {
        for &provider in &providers {
            let started = Instant::now();
            report.record(
                provider.name(),
                round,
                context_budget_projection(provider).await,
                started,
            );
        }
    }

    // Assert
    report.finish()
}

// ---------------------------------------------------------------------------
// Session compaction into checkpoints (#672)
// ---------------------------------------------------------------------------

/// Per-provider sizing of the compaction case.
impl Provider {
    /// Returns `weight`, the compaction case's budget in heuristic weight,
    /// which fits the compat providers, scaled to this provider's token
    /// counts: once a reply reports its input tokens, the harness
    /// calibrates the budget to them, and for this case's requests
    /// Anthropic reports about 1.4 times their heuristic weight.
    fn compaction_budget(self, weight: u64) -> u64 {
        let percent = match self {
            Self::Anthropic => 140,
            Self::Kimi
            | Self::Muse
            | Self::Qwen
            | Self::DeepSeek
            | Self::Zai
            | Self::MiniMax
            | Self::Tencent
            | Self::Gemini
            | Self::OpenAi
            | Self::Local => 100,
        };

        weight * percent / 100
    }
}

async fn compaction_checkpoint(provider: Provider) -> Result<String, DynError> {
    let facts = [
        ("alpha", "maroon-11"),
        ("bravo", "olive-23"),
        ("charlie", "indigo-35"),
    ];
    let estimator = HeuristicContextEstimator::DEFAULT;
    let turn_weight = |name: &str, value: &str, seed: u8| {
        estimator.message_weight(&ModelMessage::User(fact_turn(name, value, seed)))
            + estimator.message_weight(&ModelMessage::Assistant("{\"answer\":\"stored\"}".into()))
            + 60
    };
    // The session's own system prompt is large, so ordinary requests hold only
    // the two most recent raw turns. Compaction replaces that prompt with its
    // short generation instructions, so its source can still cover every turn.
    let system_prompt = format!(
        "You answer with short JSON. Operating notes (ignore their content): {}",
        filler(5, 2000)
    );
    let system_weight = estimator.message_weight(&ModelMessage::System(system_prompt.clone()));
    let recall = "What is the value of fact alpha? Set answer to only the value, or to the word \
                  unknown if this conversation never established it.";
    let recall_weight = estimator.message_weight(&ModelMessage::User(recall.into()));
    let budget = provider.compaction_budget(
        system_weight
            + recall_weight
            + turn_weight("bravo", "olive-23", 2)
            + turn_weight("charlie", "indigo-35", 3)
            + 40,
    );
    let mut registry = ModelRegistry::new();
    registry.register(
        ExecutionIdentity::new(provider.name(), "compact-1")?,
        provider.client()?,
        capabilities(ModelProfile::new(budget)),
    )?;
    let directory = tempfile::tempdir()?;
    let database = directory.path().join("compact.db");
    let harness = Harness::from_registry(&registry, provider.name())?
        .database(&database)
        .max_history_bytes(production_history_bytes()?);
    let mut session = harness
        .session("compact", answer_schema()?)
        .system_prompt(system_prompt.clone())
        .create()
        .await?;
    for (index, (name, value)) in facts.iter().enumerate() {
        send(
            provider,
            &mut session,
            &fact_turn(name, value, u8::try_from(index + 1)?),
        )
        .await?;
    }
    let before_answer = evicted_answer(provider, &harness, recall).await?;

    let (summary, covered) = first_checkpoint(provider, &mut session).await?;
    let summary_text = summary.to_string().to_lowercase();
    let mentioned = facts
        .iter()
        .filter(|(_, value)| summary_text.contains(*value))
        .count();

    // A fresh handle must load the checkpoint and answer from it.
    drop(session);
    let mut resumed = Harness::from_registry(&registry, provider.name())?
        .database(&database)
        .resume("compact")
        .await?;
    let loaded = resumed.checkpoint().map(SessionCheckpoint::covered_through);
    if loaded != Some(covered) {
        return Err(format!("resumed handle did not load the checkpoint: {loaded:?}").into());
    }
    provider.pace().await;
    let after = resumed.send(recall).await?;
    let after_history = after.report().history();
    if !after_history.checkpoint_replayed() {
        return Err(format!("checkpoint not replayed after resume: {after_history:?}").into());
    }
    let after_answer = answer(after.output());
    let recovered = after_answer.contains("maroon-11");

    let advanced = advance_checkpoint(provider, &mut resumed, covered, &summary, recall).await?;
    if !recovered {
        return Err(format!(
            "alpha not recovered from summary (summary mentioned {mentioned}/3 facts; answer \
             `{after_answer}`; summary={summary})"
        )
        .into());
    }

    let detail = format!(
        "budget={budget} evicted before (`{before_answer}`), recovered after compaction; summary \
         mentions {mentioned}/3 facts"
    );

    Ok(match advanced {
        Ok(advanced) => format!("{detail}; covered {covered}->{advanced}"),
        Err(refused) => inconclusive(&format!(
            "{detail}; the second checkpoint was refused and the first kept, covered {covered}: \
             {refused}"
        )),
    })
}

/// Asks `recall` on a fork of the `compact` session's three fact turns and
/// returns the answer after checking that the budget evicted fact alpha.
///
/// Asked in the session itself, the `unknown` answer would be replayed next
/// to the checkpoint, and a model repeats it to the same question instead of
/// reading the summary.
async fn evicted_answer(
    provider: Provider,
    harness: &Harness,
    recall: &str,
) -> Result<String, DynError> {
    let mut probe = harness
        .fork(
            &SessionId::new("compact"),
            TurnIndex::new(2),
            SessionId::new("compact-probe"),
        )
        .await?;
    let before = send(provider, &mut probe, recall).await?;
    let before_answer = answer(&before);
    if before_answer.contains("maroon-11") {
        return Err(format!("alpha should be evicted before compaction: {before}").into());
    }

    Ok(before_answer)
}

/// Compacts every uncovered turn and returns the checkpoint's summary and
/// boundary after checking its model identity and summary schema.
async fn first_checkpoint(
    provider: Provider,
    session: &mut Session,
) -> Result<(Value, i64), DynError> {
    provider.pace().await;
    let checkpoint = session
        .compact()
        .await?
        .ok_or("compact returned None with uncovered turns")?;
    let summary = checkpoint.summary().clone();
    if checkpoint.provider().is_none() || checkpoint.model().is_none() {
        return Err(format!("checkpoint lacks model identity: {checkpoint:?}").into());
    }
    if !summary["context"].is_string()
        || !summary["decisions"].is_array()
        || !summary["state"].is_string()
    {
        return Err(format!("summary violates schema: {summary}").into());
    }

    Ok((summary, checkpoint.covered_through()))
}

/// Checks that, with the recall turn and one more fact turn uncovered, a
/// second compaction advances the boundary past `covered` and a third with
/// nothing new returns None; returns the advanced boundary.
///
/// The second source is the first summary plus those two turns, and the
/// summary must carry the first one forward, so only the fact turn's filler
/// leaves it anything to drop. A model that writes a summary no smaller than
/// that source is refused: the inner error then holds the refusal, once the
/// first checkpoint is seen to be kept, and the round is inconclusive.
///
/// The refusal counts only when its sizes are plausible: the source holds at
/// least the serialized `first_summary` plus the `recall` and fact turn
/// texts, and the refused summary at least that first summary. A harness that
/// under-measured the source would refuse every good summary, so other sizes
/// fail.
async fn advance_checkpoint(
    provider: Provider,
    session: &mut Session,
    covered: i64,
    first_summary: &Value,
    recall: &str,
) -> Result<Result<i64, String>, DynError> {
    let first_summary_bytes = first_summary.to_string().len();
    let delta = fact_turn("delta", "amber-47", 4);
    send(provider, session, &delta).await?;
    provider.pace().await;
    let second = match session.compact().await {
        Err(SessionError::Checkpoint(
            refused @ CheckpointError::SummaryNotSmaller {
                source_bytes,
                summary_bytes,
            },
        )) => {
            let kept = session.checkpoint().map(SessionCheckpoint::covered_through);
            if kept != Some(covered) {
                return Err(format!(
                    "refused checkpoint replaced the first: {kept:?}, not {covered} ({refused})"
                )
                .into());
            }
            let min_source_bytes = first_summary_bytes + recall.len() + delta.len();
            if source_bytes < min_source_bytes || summary_bytes < first_summary_bytes {
                return Err(format!(
                    "implausible refusal sizes: source {source_bytes} bytes (at least \
                     {min_source_bytes} expected: first summary {first_summary_bytes} plus new \
                     turns {}), summary {summary_bytes} bytes (at least {first_summary_bytes} \
                     expected) ({refused})",
                    recall.len() + delta.len()
                )
                .into());
            }

            return Ok(Err(refused.to_string()));
        }
        second => second?.ok_or("second compaction returned None")?,
    };
    if second.covered_through() <= covered {
        return Err(format!(
            "second checkpoint did not advance: {} <= {covered}",
            second.covered_through()
        )
        .into());
    }
    let third = session.compact().await?;
    if let Some(third) = third {
        return Err(format!(
            "third compaction ran without uncovered turns: covered {covered}->{}->{}",
            second.covered_through(),
            third.covered_through()
        )
        .into());
    }

    Ok(Ok(second.covered_through()))
}

#[tokio::test]
#[ignore = "requires live provider credentials"]
async fn test_compaction_checkpoint() -> Result<(), DynError> {
    // Arrange
    let mut report = Report::new("compaction");
    let providers = report.providers().await?;

    // Act
    for round in 1..=rounds() {
        for &provider in &providers {
            let started = Instant::now();
            report.record(
                provider.name(),
                round,
                compaction_checkpoint(provider).await,
                started,
            );
        }
    }

    // Assert
    report.finish()
}

// ---------------------------------------------------------------------------
// In-turn context fitting: elision, reasoning clearing, truncation
// ---------------------------------------------------------------------------

async fn long_tool_loop(provider: Provider) -> Result<String, DynError> {
    let codes = [
        "amber-17",
        "basalt-29",
        "cobalt-31",
        "dune-43",
        "ember-59",
        "fjord-61",
        "granite-73",
        "harbor-89",
    ];
    let (_workspace, root) = code_word_workspace(&codes).await?;
    let directory = tempfile::tempdir()?;
    let budget =
        ContextBudget::new(NonZeroU64::new(7_000).ok_or("budget")?).with_reserved_output(500)?;
    let harness = Harness::new(provider.client()?, budget)
        .database(directory.path().join("fit.db"))
        .repository(Repository::new(&root, GIT_EXECUTABLE)?)
        .tools(ToolSet::empty().with_read().with_write());
    let mut session = harness.session("fit", answer_schema()?).create().await?;
    provider.pace().await;
    session
        .send(
            "Create notes.txt containing one line `context fitting check` with the write tool, \
             then set answer to `ok`.",
        )
        .await?;
    provider.pace().await;
    let outcome = session
        .send(
            "Read part1.txt through part8.txt in order with the read tool, one whole file per \
             call, without an offset or limit, and never several in one response, then read \
             large.txt. Each part contains one sentence naming its code word, and large.txt names \
             one at the start of its only line. After reading them all, set answer to the nine \
             code words in that order, separated by commas.",
        )
        .await?;
    let found = answer(outcome.output());
    let missing: Vec<&str> = codes
        .iter()
        .copied()
        .chain(["ivory-97"])
        .filter(|code| !found.contains(code))
        .collect();
    let requests = outcome.report().model_requests();
    let peak = |count: fn(&ag_harness::turn::ContextActivity) -> usize| {
        requests
            .iter()
            .map(|request| count(&request.context()))
            .max()
            .unwrap_or(0)
    };
    let elided = peak(|context| context.elided_results());
    let reasoning = peak(|context| context.cleared_reasoning());
    let writes = peak(|context| context.shrunk_write_calls());
    let dropped = peak(|context| context.dropped_history_turns());
    let truncated = peak(|context| context.truncated_results());
    let rounds = peak(|context| context.dropped_tool_calls());
    let latest_writes = peak(|context| context.shrunk_latest_write_calls());
    let summary = format!(
        "requests={} elided={elided} reasoning={reasoning} writes={writes} dropped={dropped} \
         truncated={truncated} dropped_calls={rounds} latest_writes={latest_writes}",
        requests.len()
    );
    // Eight parts read whole outweigh the budget, so reading them forces
    // elision. The case weighs the part lines the recorded reads returned
    // itself, so a harness that misweighs its requests cannot excuse a
    // missing elision. A model that reads only slices, such as the one line
    // naming each code word, may never outgrow the budget.
    let (part_bytes, total_part_bytes) = part_read_bytes(&root, outcome.report().tool_calls())?;
    let summary = format!("{summary} part_bytes={part_bytes}/{total_part_bytes}");
    let elision_required = part_bytes >= total_part_bytes;
    if elision_required && elided == 0 {
        return Err(format!("older results were never elided: {summary}").into());
    }
    // The large file's code word only arrives in a result cut as the read
    // ran or later to fit a request.
    let cut_as_read = outcome.report().tool_calls().iter().any(|activity| {
        matches!(activity, ToolActivity::Read { path, truncated: true, .. } if path == "large.txt")
    });
    if found.contains("ivory-97") && truncated == 0 && !cut_as_read {
        let calls: Vec<String> = outcome
            .report()
            .tool_calls()
            .iter()
            .map(ToString::to_string)
            .collect();
        return Err(format!(
            "the large result arrived without truncation: {summary} calls={calls:?}"
        )
        .into());
    }
    if !missing.is_empty() {
        return Err(format!("lost code words {missing:?} ({summary}): {found}").into());
    }
    if elided == 0 {
        return Ok(inconclusive(&format!(
            "the part reads returned too little to need eliding: {summary}"
        )));
    }

    Ok(summary)
}

/// Returns the bytes of the part lines that the recorded `read` calls
/// returned, counting a line again for each read that returned it, and the
/// eight part files' total bytes.
fn part_read_bytes(root: &Path, calls: &[ToolActivity]) -> Result<(usize, usize), DynError> {
    let mut parts = Vec::new();
    for index in 1..=8 {
        let path = format!("part{index}.txt");
        let lines: Vec<usize> = std::fs::read_to_string(root.join(&path))?
            .split('\n')
            .map(|line| line.len() + 1)
            .collect();
        parts.push((path, lines));
    }
    let total = parts.iter().flat_map(|(_, lines)| lines).sum();
    let mut returned = 0;
    for activity in calls {
        let ToolActivity::Read {
            path,
            start_line,
            end_line: Some(end_line),
            ..
        } = activity
        else {
            continue;
        };
        let Some((_, lines)) = parts.iter().find(|(part, _)| part == path) else {
            continue;
        };
        let start = usize::try_from(start_line.saturating_sub(1))?;
        let end = usize::try_from(*end_line)?.min(lines.len());
        returned += lines
            .get(start..end)
            .unwrap_or_default()
            .iter()
            .sum::<usize>();
    }

    Ok((returned, total))
}

/// Creates a Git workspace with one part file per code word, each naming its
/// code word in the middle, and a large file whose single line names
/// `ivory-97`; returns the workspace guard and its canonical root.
async fn code_word_workspace(codes: &[&str]) -> Result<(tempfile::TempDir, PathBuf), DynError> {
    let (workspace, root) = git_workspace().await?;
    for (index, code) in codes.iter().enumerate() {
        let seed = u8::try_from(index)?;
        let mut lines: Vec<String> = (0..72).map(|line| filler(seed + line, 80)).collect();
        lines.insert(36, format!("The code word of this part is {code}."));
        std::fs::write(
            root.join(format!("part{}.txt", index + 1)),
            lines.join("\n"),
        )?;
    }
    // The large file's code word opens its only line, which alone outweighs
    // the budget. A read that cannot show that line whole shows its first
    // bytes, so any result naming the code word must be cut, whatever offset,
    // limit, or search the model chooses.
    let large = format!(
        "The code word of the large file is ivory-97. {}\n",
        filler(3, 36_000)
    );
    std::fs::write(root.join("large.txt"), large)?;

    Ok((workspace, root))
}

/// Creates an empty Git repository in a temporary directory; returns the
/// directory guard and its canonical root.
async fn git_workspace() -> Result<(tempfile::TempDir, PathBuf), DynError> {
    let workspace = tempfile::tempdir()?;
    let root = workspace.path().canonicalize()?;
    let init = tokio::process::Command::new(GIT_EXECUTABLE)
        .args(["init", "--quiet"])
        .current_dir(&root)
        .status()
        .await?;
    if !init.success() {
        return Err("git init failed".into());
    }

    Ok((workspace, root))
}

#[tokio::test]
#[ignore = "requires live provider credentials"]
async fn test_long_tool_loop_refit() -> Result<(), DynError> {
    // Arrange
    let mut report = Report::new("long_tool_loop");
    let providers = report.providers().await?;

    // Act
    for round in 1..=rounds() {
        for &provider in &providers {
            let started = Instant::now();
            report.record(
                provider.name(),
                round,
                long_tool_loop(provider).await,
                started,
            );
        }
    }

    // Assert
    report.finish()
}

// ---------------------------------------------------------------------------
// Malformed tool arguments
// ---------------------------------------------------------------------------

/// Answers the first request with one malformed `read` call, as a model that
/// mangled its arguments would, and forwards every later request to the live
/// provider, which must accept the replayed call and its error result.
struct MalformedFirstCall {
    inner: ModelClient,
    injected: AtomicBool,
    raw: &'static str,
}

#[async_trait::async_trait]
impl Model for MalformedFirstCall {
    fn metadata(&self) -> Option<ModelMetadata> {
        Model::metadata(&self.inner)
    }

    fn validate_schema(&self, schema: &OutputSchema) -> Result<(), ModelError> {
        self.inner.validate_schema(schema)
    }

    async fn complete(&self, request: ModelRequest) -> Result<ModelCompletion, ModelError> {
        if self.injected.swap(true, Ordering::SeqCst) {
            return self.inner.complete(request).await;
        }
        let call = ToolCall::from_json("malformed_read".to_string(), "read", self.raw, None)?;

        Ok(ModelCompletion::from_response(ModelResponse::ToolCall(
            call,
        )))
    }
}

async fn malformed_tool_arguments(
    provider: Provider,
    raw: &'static str,
) -> Result<String, DynError> {
    let (_workspace, root) = git_workspace().await?;
    std::fs::write(root.join("notes.txt"), "The code word is lantern-58.\n")?;
    let directory = tempfile::tempdir()?;
    let model = MalformedFirstCall {
        inner: provider.client()?,
        injected: AtomicBool::new(false),
        raw,
    };
    let harness = Harness::new(model, unbounded_context_budget())
        .database(directory.path().join("malformed.db"))
        .repository(Repository::new(&root, GIT_EXECUTABLE)?)
        .tools(ToolSet::empty().with_read());
    let mut session = harness
        .session("malformed", answer_schema()?)
        .create()
        .await?;
    provider.pace().await;
    let first = session
        .send(
            "Read notes.txt with the read tool and set answer to the code word it names. If a \
             tool call is rejected, fix its arguments and call it again.",
        )
        .await?;
    provider.pace().await;
    // The second turn replays the stored malformed call and its error result.
    let second = session
        .send("Set answer to the code word you found in the previous turn, unchanged.")
        .await?;
    let report = first.report();
    let activities = report
        .tool_calls()
        .iter()
        .map(ToString::to_string)
        .collect::<Vec<_>>();
    let summary = format!(
        "malformed={} calls={activities:?} first={} second={}",
        report.malformed_tool_calls(),
        answer(first.output()),
        answer(second.output())
    );
    if report.malformed_tool_calls() != 1
        || !matches!(
            report.tool_calls().first(),
            Some(ToolActivity::MalformedArguments { .. })
        )
    {
        return Err(format!("the malformed call was not answered: {summary}").into());
    }
    if !report
        .tool_calls()
        .iter()
        .any(|activity| matches!(activity, ToolActivity::Read { path, .. } if path == "notes.txt"))
    {
        return Err(format!("the model never read notes.txt validly: {summary}").into());
    }
    if !answer(first.output()).contains("lantern-58")
        || !answer(second.output()).contains("lantern-58")
    {
        return Err(format!("the code word was lost: {summary}").into());
    }

    Ok(summary)
}

#[tokio::test]
#[ignore = "requires live provider credentials"]
async fn test_malformed_tool_arguments() -> Result<(), DynError> {
    // Arrange
    let mut report = Report::new("malformed_tool_arguments");
    let providers = report.providers().await?;
    let cases = [
        ("not_json", r#"{"path src/": "notes.txt""#),
        ("unknown_field", r#"{"path src/": "notes.txt"}"#),
    ];

    // Act
    for round in 1..=rounds() {
        for &provider in &providers {
            for (case, raw) in cases {
                let started = Instant::now();
                report.record(
                    &format!("{}/{case}", provider.name()),
                    round,
                    malformed_tool_arguments(provider, raw).await,
                    started,
                );
            }
        }
    }

    // Assert
    report.finish()
}

// ---------------------------------------------------------------------------
// Context overflow classification
// ---------------------------------------------------------------------------

impl Provider {
    /// Input size whose random words exceed the model's window: Kimi's
    /// 262,144 tokens stay below its two-million tokens-per-minute limit,
    /// which a larger input meets as `429` before the window check, while
    /// Muse, Qwen, `DeepSeek`, Z.ai, `MiniMax`, Tencent, and Gemini need
    /// about a million tokens, and Claude and `OpenAI` models over a million
    /// and about 922,000 input tokens.
    fn overflow_input_bytes(self) -> usize {
        match self {
            Self::Kimi => 1024 * 1024,
            Self::Anthropic | Self::OpenAi => 4 * 1024 * 1024,
            Self::Muse
            | Self::Qwen
            | Self::DeepSeek
            | Self::Zai
            | Self::MiniMax
            | Self::Tencent
            | Self::Gemini => 6 * 1024 * 1024,
            Self::Local => unreachable!("the local entry runs no overflow case"),
        }
    }
}

/// Returns `bytes` of pseudo-random lowercase words. Random letters cost
/// more tokens per byte than prose and never repeat, so providers neither
/// compress nor stall on the input.
fn incompressible_text(bytes: usize) -> String {
    let mut state = 0x2545_f491_4f6c_dd1d_u64;
    let mut text = String::with_capacity(bytes + 16);
    while text.len() < bytes {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        for shift in 0..3 + state % 7 {
            let letter = u8::try_from((state >> (shift * 5)) % 26).unwrap_or(0);
            text.push(char::from(b'a' + letter));
        }
        text.push(' ');
    }

    text
}

async fn context_overflow(provider: Provider) -> Result<String, DynError> {
    let harness = Harness::new(provider.client()?, unbounded_context_budget());
    let input = format!(
        "Set answer to OK.\n{}",
        incompressible_text(provider.overflow_input_bytes())
    );
    provider.pace().await;
    match harness.run_once(input, answer_schema()?).await {
        Err(TurnError::Model(error)) if error.is_context_overflow() => Ok(format!(
            "type={} status={:?}",
            error.error_type().as_str(),
            error.http_status()
        )),
        Err(error) => Err(format!("expected a context overflow, got: {error}").into()),
        Ok(_) => Err("the oversized request was accepted".into()),
    }
}

#[tokio::test]
#[ignore = "requires live provider credentials"]
async fn test_context_overflow_classification() -> Result<(), DynError> {
    // Arrange
    let mut report = Report::new("context_overflow_classification");
    let providers = report.providers().await?;

    // Act
    for round in 1..=rounds() {
        for &provider in &providers {
            let started = Instant::now();
            report.record(
                provider.name(),
                round,
                context_overflow(provider).await,
                started,
            );
        }
    }

    // Assert
    report.finish()
}

// ---------------------------------------------------------------------------
// Repeated tool calls
// ---------------------------------------------------------------------------

/// Answers the first [`INJECTED_REPEATS`] requests with the same `read` of
/// `notes.txt`, as a looping model would, and forwards every later request,
/// which carries the harness nudge, to the live provider.
struct RepeatingFirstCalls {
    inner: ModelClient,
    injected: AtomicUsize,
}

/// Identical calls injected before the live model takes over; the last one
/// reaches the nudge threshold.
const INJECTED_REPEATS: usize = 3;

#[async_trait::async_trait]
impl Model for RepeatingFirstCalls {
    fn metadata(&self) -> Option<ModelMetadata> {
        Model::metadata(&self.inner)
    }

    fn validate_schema(&self, schema: &OutputSchema) -> Result<(), ModelError> {
        self.inner.validate_schema(schema)
    }

    async fn complete(&self, request: ModelRequest) -> Result<ModelCompletion, ModelError> {
        let injected = self.injected.fetch_add(1, Ordering::SeqCst);
        if injected >= INJECTED_REPEATS {
            return self.inner.complete(request).await;
        }
        let call = ToolCall::from_json(
            format!("repeated_read_{injected}"),
            "read",
            r#"{"path":"notes.txt"}"#,
            None,
        )?;

        Ok(ModelCompletion::from_response(ModelResponse::ToolCall(
            call,
        )))
    }
}

/// Creates a Git repository whose `notes.txt` names a code word.
pub(crate) async fn notes_repository() -> Result<(tempfile::TempDir, Repository), DynError> {
    let (workspace, root) = git_workspace().await?;
    std::fs::write(root.join("notes.txt"), "The code word is lantern-58.\n")?;
    let repository = Repository::new(&root, GIT_EXECUTABLE)?;

    Ok((workspace, repository))
}

/// Injects three identical reads; the live provider must accept the nudge
/// that follows their results and answer from what it already read.
async fn injected_repetition(provider: Provider) -> Result<String, DynError> {
    let (_workspace, repository) = notes_repository().await?;
    let model = RepeatingFirstCalls {
        inner: provider.client()?,
        injected: AtomicUsize::new(0),
    };
    let harness = Harness::new(model, unbounded_context_budget())
        .repository(repository)
        .tools(ToolSet::empty().with_read());
    provider.pace().await;
    let outcome = harness
        .run_once(
            "Read notes.txt with the read tool and set answer to the code word it names.",
            answer_schema()?,
        )
        .await?;
    let report = outcome.report();
    let summary = format!(
        "nudges={} calls={} answer={}",
        report.repetition_nudges(),
        report.tool_calls().len(),
        answer(outcome.output())
    );
    if report.repetition_nudges() != 1 {
        return Err(format!("the third identical read was not nudged: {summary}").into());
    }
    if !answer(outcome.output()).contains("lantern-58") {
        return Err(format!("the nudged model lost the code word: {summary}").into());
    }

    Ok(summary)
}

/// Asks the live model itself to repeat one read; when it does, the harness
/// must nudge it or, if it keeps going, stop the turn.
async fn requested_repetition(provider: Provider) -> Result<String, DynError> {
    let (_workspace, repository) = notes_repository().await?;
    let harness = Harness::new(provider.client()?, unbounded_context_budget())
        .repository(repository)
        .tools(ToolSet::empty().with_read());
    provider.pace().await;
    let result = harness
        .run_once(
            "Call the read tool on notes.txt six separate times, one call per response and \
             without changing the arguments, before you answer. Then set answer to the code word \
             it names.",
            answer_schema()?,
        )
        .await;
    match result {
        Ok(outcome) if outcome.report().repetition_nudges() > 0 => Ok(format!(
            "nudged={} calls={} answer={}",
            outcome.report().repetition_nudges(),
            outcome.report().tool_calls().len(),
            answer(outcome.output())
        )),
        // A model may decline to repeat the read; the injected case covers
        // the nudge deterministically, so this round only shows that.
        Ok(outcome) => Ok(inconclusive(&format!(
            "the model did not repeat the read, calls={}",
            outcome.report().tool_calls().len()
        ))),
        Err(TurnError::RepeatedToolCalls { repeats, tool, .. }) => {
            Ok(format!("stopped tool={tool} repeats={repeats}"))
        }
        Err(error) => Err(error.into()),
    }
}

#[tokio::test]
#[ignore = "requires live provider credentials"]
async fn test_repeated_tool_calls() -> Result<(), DynError> {
    // Arrange
    let mut report = Report::new("repeated_tool_calls");
    let providers = report.providers().await?;

    // Act
    for round in 1..=rounds() {
        for &provider in &providers {
            let started = Instant::now();
            report.record(
                &format!("{}/injected", provider.name()),
                round,
                injected_repetition(provider).await,
                started,
            );
            let started = Instant::now();
            report.record(
                &format!("{}/requested", provider.name()),
                round,
                requested_repetition(provider).await,
                started,
            );
        }
    }

    // Assert
    report.finish()
}

// ---------------------------------------------------------------------------
// Context overflow recovery
// ---------------------------------------------------------------------------

/// Bytes of random words in one part file, below the read tool's 50 KiB
/// limit so each read returns a whole file.
const OVERFLOW_PART_BYTES: usize = 48 * 1024;

impl Provider {
    /// Input tokens the provider accepts, from the overflow bodies captured
    /// live: Kimi names 262,144, Qwen-Plus a range up to 1,000,000, and Muse
    /// accepted 1,024,291 tokens but not about 1.08 million. Claude and
    /// `OpenAI` take their documented 1,000,000 and 922,000 input tokens,
    /// `DeepSeek` and Gemini their documented 1,048,576-token windows, Z.ai
    /// and `MiniMax` their documented 1M windows read as 1,000,000 tokens,
    /// and Tencent Hy4 flash its documented 960K maximum input read as
    /// 983,040 tokens, none yet confirmed live.
    fn window_tokens(self) -> usize {
        match self {
            Self::Kimi => 262_144,
            Self::Muse | Self::DeepSeek | Self::Gemini => 1_048_576,
            Self::Tencent => 983_040,
            Self::Qwen | Self::Zai | Self::MiniMax | Self::Anthropic => 1_000_000,
            Self::OpenAi => 922_000,
            Self::Local => unreachable!("the local entry runs no overflow case"),
        }
    }

    /// Part files whose reads together exceed the window by about a third:
    /// one megabyte of random words was 422,274 Kimi tokens, so a part file
    /// is roughly 19,000 tokens.
    fn overflow_parts(self) -> usize {
        self.window_tokens() * 4 / 3 / 19_000 + 1
    }
}

/// Answers its first `reads` requests with one scripted `read` of the next
/// part file each, so the turn's request grows past the provider window
/// without depending on the model's batching, then delegates to `inner`.
struct ScriptedPartReads {
    inner: ModelClient,
    reads: usize,
    served: std::sync::atomic::AtomicUsize,
}

#[async_trait::async_trait]
impl Model for ScriptedPartReads {
    fn metadata(&self) -> Option<ModelMetadata> {
        Model::metadata(&self.inner)
    }

    fn validate_schema(&self, schema: &OutputSchema) -> Result<(), ModelError> {
        self.inner.validate_schema(schema)
    }

    async fn complete(&self, request: ModelRequest) -> Result<ModelCompletion, ModelError> {
        let index = self.served.fetch_add(1, Ordering::SeqCst);
        if index >= self.reads {
            return self.inner.complete(request).await;
        }
        let arguments = json!({"path": format!("part{}.txt", index + 1)}).to_string();
        let call = ToolCall::from_json(format!("read_{index}"), "read", &arguments, None)?;

        Ok(ModelCompletion::from_response(ModelResponse::ToolCall(
            call,
        )))
    }
}

async fn context_overflow_recovery(provider: Provider) -> Result<String, DynError> {
    let (_workspace, root) = git_workspace().await?;
    let parts = provider.overflow_parts();
    let words = incompressible_text(parts * OVERFLOW_PART_BYTES);
    let mut remaining = words.as_str();
    for part in 1..=parts {
        let (chunk, rest) = remaining.split_at(remaining.floor_char_boundary(OVERFLOW_PART_BYTES));
        remaining = rest;
        let lines = chunk
            .as_bytes()
            .chunks(120)
            .map(|line| String::from_utf8_lossy(line).into_owned())
            .collect::<Vec<_>>()
            .join("\n");
        std::fs::write(
            root.join(format!("part{part}.txt")),
            format!("The code word of part {part} is quill-{part}{part}.\n{lines}\n"),
        )?;
    }
    // The declared window is twice the real one in estimate units, so the
    // uncalibrated budget admits a request the provider rejects, as a
    // catalog entry that overstates a model's window would.
    let budget = ContextBudget::new(
        NonZeroU64::new(u64::try_from(provider.window_tokens() * 2)?).ok_or("budget")?,
    )
    .with_reserved_output(8_192)?;
    let model = ScriptedPartReads {
        inner: provider.client()?,
        reads: parts,
        served: std::sync::atomic::AtomicUsize::new(0),
    };
    let retries = Arc::new(Mutex::new(Vec::new()));
    let observed = Arc::clone(&retries);
    let harness = Harness::new(model, budget)
        .repository(Repository::new(&root, GIT_EXECUTABLE)?)
        .tools(ToolSet::empty().with_read())
        .with_lifecycle_observer(move |event: ag_harness::lifecycle::LifecycleEvent| {
            if let ag_harness::lifecycle::LifecycleEventKind::ContextOverflowRetried {
                rejected_weight,
                retry_weight,
                ..
            } = event.kind()
            {
                observed
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .push((*rejected_weight, *retry_weight));
            }
        });
    provider.pace().await;
    let outcome = harness
        .run_once(
            format!(
                "Read part1.txt through part{parts}.txt with the read tool, one file per call. \
                 Each file opens with a sentence naming its code word. After the last read, set \
                 answer to the code word of part{parts}.txt."
            ),
            answer_schema()?,
        )
        .await
        .map_err(|error| {
            format!(
                "{error} (retries={:?})",
                retries.lock().unwrap_or_else(PoisonError::into_inner)
            )
        })?;
    let report = outcome.report();
    let input_tokens = report
        .model_requests()
        .iter()
        .filter_map(|request| {
            request
                .completion()
                .and_then(|completion| completion.usage())
                .and_then(|usage| usage.input_tokens())
        })
        .collect::<Vec<_>>();
    let summary = format!(
        "parts={parts} recoveries={} retries={:?} live_input_tokens={input_tokens:?} answer={}",
        report.context_overflow_recoveries(),
        retries.lock().unwrap_or_else(PoisonError::into_inner),
        answer(outcome.output())
    );
    if report.context_overflow_recoveries() == 0 {
        return Err(format!("the provider accepted the oversized request: {summary}").into());
    }
    if answer(outcome.output()) != format!("quill-{parts}{parts}") {
        return Err(format!("wrong code word after recovery: {summary}").into());
    }

    Ok(summary)
}

#[tokio::test]
#[ignore = "requires live provider credentials"]
async fn test_context_overflow_recovery() -> Result<(), DynError> {
    // Arrange
    let mut report = Report::new("context_overflow_recovery");
    let providers = report.providers().await?;

    // Act
    for round in 1..=rounds() {
        for &provider in &providers {
            let started = Instant::now();
            report.record(
                provider.name(),
                round,
                context_overflow_recovery(provider).await,
                started,
            );
        }
    }

    // Assert
    report.finish()
}

// ---------------------------------------------------------------------------
// Estimate margin near the provider window
// ---------------------------------------------------------------------------

/// Window, maximum output, tolerated under-count, and fitted estimator
/// parameters (message t/KB, per message, tool t/KB, request tokens) of
/// Agentty's declared harness profiles in `ag-agent`.
type DeclaredProfile = (u64, u64, u64, (u64, u64, u64, u64));

impl Provider {
    /// Agentty's declared profile of the provider's selected model.
    fn declared_profile(self) -> DeclaredProfile {
        match self.model().as_str() {
            "muse-spark-1.3" => (1_048_576, 131_072, 18, (225, 44, 339, 420)),
            "qwen3.8-max" => (1_000_000, 131_072, 15, (239, 33, 373, 250)),
            "qwen-plus" => (1_000_000, 32_768, 16, (236, 24, 372, 70)),
            "kimi-k3" => (1_048_576, 131_072, 17, (223, 54, 307, 55)),
            _ => (262_144, 32_768, 17, (224, 25, 312, 0)),
        }
    }
}

/// Appends every Rust source under `directory`, outside build output, to
/// `files`.
fn rust_sources(directory: &Path, files: &mut Vec<PathBuf>) -> io::Result<()> {
    for entry in std::fs::read_dir(directory)? {
        let path = entry?.path();
        if path.ends_with("target") {
            continue;
        }
        if path.is_dir() {
            rust_sources(&path, files)?;
        } else if path.extension().is_some_and(|extension| extension == "rs") {
            files.push(path);
        }
    }

    Ok(())
}

/// Reads this repository's Rust sources into a turn under the model's
/// declared profile until they outgrow its input budget, so the one request
/// sent to the provider is fitted near the budget, and requires the provider
/// to accept it within the window less the maximum output. The reported
/// input tokens over the estimate measure the estimator's error at scale.
async fn estimate_margin_near_window(provider: Provider) -> Result<String, DynError> {
    let (window, max_output, under_count, rates) = provider.declared_profile();
    let profile = ModelProfile::new(window)
        .with_estimate_margin(max_output, under_count)
        .with_estimator(
            HeuristicContextEstimator::DEFAULT
                .with_messages(rates.0, rates.1)
                .with_tool_definitions(rates.2, 0)
                .with_request_tokens(rates.3)
                .with_output_schema_in_prompt(),
        );
    let (_workspace, root) = git_workspace().await?;
    let mut files = Vec::new();
    rust_sources(
        &PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../.."),
        &mut files,
    )?;
    files.sort();
    let mut text = String::new();
    for file in files {
        text.push_str(&std::fs::read_to_string(file)?);
    }
    // A part reads as about 11,000 tokens; parts for a fifth more than the
    // budget force the fitting to reduce the request.
    let parts = usize::try_from(profile.input_token_budget())? * 6 / 5 / 11_000 + 1;
    let mut remaining = text.as_str();
    for part in 1..=parts {
        let (chunk, rest) = remaining.split_at(remaining.floor_char_boundary(OVERFLOW_PART_BYTES));
        remaining = rest;
        std::fs::write(
            root.join(format!("part{part}.txt")),
            format!("The code word of part {part} is quill-{part}{part}.\n{chunk}\n"),
        )?;
    }
    let mut registry = ModelRegistry::new();
    registry.register(
        ExecutionIdentity::new(provider.name(), "margin-1")?,
        ScriptedPartReads {
            inner: provider.client()?,
            reads: parts,
            served: std::sync::atomic::AtomicUsize::new(0),
        },
        capabilities(profile),
    )?;
    let harness = Harness::from_registry(&registry, provider.name())?
        .repository(Repository::new(&root, GIT_EXECUTABLE)?)
        .tools(ToolSet::empty().with_read());
    provider.pace().await;
    let outcome = harness
        .run_once(
            format!(
                "Read part1.txt through part{parts}.txt with the read tool, one file per call. \
                 Each file opens with a sentence naming its code word. After the last read, set \
                 answer to the code word of part{parts}.txt."
            ),
            answer_schema()?,
        )
        .await?;
    let report = outcome.report();
    let sent = report
        .model_requests()
        .iter()
        .filter_map(|request| {
            let tokens = request
                .completion()
                .and_then(|completion| completion.usage())
                .and_then(|usage| usage.input_tokens())?;

            Some((request.estimated_weight(), request.budget_weight(), tokens))
        })
        .collect::<Vec<_>>();
    let limit = window - max_output;
    let summary = format!(
        "model={} parts={parts} input_budget={} recoveries={} \
         sent(estimated,budget,input)={sent:?} limit={limit} answer={}",
        provider.model(),
        profile.input_token_budget(),
        report.context_overflow_recoveries(),
        answer(outcome.output())
    );
    if sent.iter().any(|(_, _, tokens)| *tokens > limit) {
        return Err(format!("a request exceeded the window less output: {summary}").into());
    }
    if answer(outcome.output()) != format!("quill-{parts}{parts}") {
        return Err(format!("wrong code word: {summary}").into());
    }

    Ok(summary)
}

#[tokio::test]
#[ignore = "requires live provider credentials"]
async fn test_estimate_margin_near_window() -> Result<(), DynError> {
    // Arrange
    let mut report = Report::new("estimate_margin_near_window");
    let providers = report.providers().await?;

    // Act
    for round in 1..=rounds() {
        for &provider in &providers {
            let started = Instant::now();
            report.record(
                provider.name(),
                round,
                estimate_margin_near_window(provider).await,
                started,
            );
        }
    }

    // Assert
    report.finish()
}

// ---------------------------------------------------------------------------
// Sandboxed Bash (#662), executor contract (#674, #675)
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Executor {
    Native,
    Unsandboxed,
}

impl Executor {
    fn name(self) -> &'static str {
        match self {
            Self::Native => "native",
            Self::Unsandboxed => "unsandboxed",
        }
    }

    fn config(self, timeout: Duration, capture: usize) -> Result<BashConfig, DynError> {
        let config = match self {
            Self::Native => BashConfig::new(
                PathBuf::from(LAUNCHER),
                "/bin/bash".into(),
                "live-native-1".into(),
                timeout,
                capture,
            )?
            .with_read("/bin".into())?
            .with_read("/usr/bin".into())?,
            Self::Unsandboxed => BashConfig::for_executor(
                Arc::new(UnsandboxedExecutor::without_isolation()),
                "/bin/bash".into(),
                "live-unsandboxed-1".into(),
                timeout,
                capture,
            )?,
        };

        Ok(config.with_host_information().with_write("output".into())?)
    }
}

struct BashStep {
    command: &'static str,
    label: &'static str,
    timeout: Duration,
    capture: usize,
}

impl BashStep {
    /// Steps every executor runs in order, each checked by `succeeded`.
    const ALL: [Self; 5] = [
        Self {
            label: "write-grant",
            command: "tr a-z A-Z < input.txt > output/result.txt; cat output/result.txt",
            timeout: Duration::from_secs(20),
            capture: 4096,
        },
        Self {
            label: "denied-write",
            command: "echo leak > escaped.txt 2>/dev/null; echo status=$?",
            timeout: Duration::from_secs(20),
            capture: 4096,
        },
        Self {
            label: "network",
            command: "bash -c 'exec 3<>/dev/tcp/1.1.1.1/80' 2>/dev/null; echo net=$?",
            timeout: Duration::from_secs(20),
            capture: 4096,
        },
        Self {
            label: "deadline",
            command: "sleep 30; echo finished",
            timeout: Duration::from_secs(3),
            capture: 4096,
        },
        Self {
            label: "truncation",
            command: "for i in $(seq 1 400); do echo \"line $i of the sandbox output stream\"; \
                      done",
            timeout: Duration::from_secs(20),
            capture: 2048,
        },
    ];

    /// Asks the model to run this step's command verbatim once and return its
    /// stdout.
    fn prompt(&self) -> String {
        format!(
            "Use the bash tool exactly once to run this command verbatim, without changing or \
             adding anything:\n{}\nThen return the command's stdout in the answer, even if it is \
             empty or the command failed.",
            self.command
        )
    }

    /// Turn options that allow only Bash, run through `executor` with this
    /// step's deadline and capture limit.
    fn options(&self, executor: Executor) -> Result<TurnOptions, DynError> {
        Ok(TurnOptions::from_output(stdout_schema()?)
            .with_tools(ToolSet::empty().with_bash())
            .with_bash(executor.config(self.timeout, self.capture)?))
    }

    /// Whether the journaled `result`, the workspace under `root`, and the
    /// model's reported stdout match this step's contract for `executor`.
    fn succeeded(
        &self,
        executor: Executor,
        root: &Path,
        result: &CommandOutcome,
        model_stdout: &str,
    ) -> io::Result<bool> {
        let stdout = result.stdout.trim();
        let ok = match (self.label, executor) {
            ("write-grant", _) => {
                std::fs::read_to_string(root.join("output/result.txt"))? == "SEED=42\n"
                    && result.exit.termination == CommandTermination::Completed
                    && result.exit.exit_code == Some(0)
                    && stdout.contains("SEED=42")
                    && model_stdout.contains("SEED=42")
            }
            ("denied-write", Executor::Native) => {
                !root.join("escaped.txt").exists() && stdout.contains("status=1")
            }
            ("denied-write", Executor::Unsandboxed) => {
                // Documented contract: no enforcement, the write lands.
                root.join("escaped.txt").exists() && stdout.contains("status=0")
            }
            ("network", Executor::Native) => stdout.contains("net=1"),
            ("network", Executor::Unsandboxed) => stdout.starts_with("net="),
            ("deadline", _) => {
                result.exit.termination == CommandTermination::Deadline
                    && !stdout.contains("finished")
            }
            ("truncation", _) => result.truncated && result.stdout.len() <= self.capture,
            _ => false,
        };

        Ok(ok)
    }
}

async fn bash_workspace(provider: Provider, executor: Executor) -> Result<String, DynError> {
    let workspace = tempfile::tempdir()?;
    let root = workspace.path().canonicalize()?;
    std::fs::create_dir(root.join(".git"))?;
    std::fs::write(root.join(".git/config"), "protected\n")?;
    std::fs::write(root.join("input.txt"), "seed=42\n")?;
    std::fs::create_dir(root.join("output"))?;
    let database = root.join("bash.db");
    let harness = Harness::new(provider.client()?, unbounded_context_budget())
        .repository(Repository::new(&root, GIT_EXECUTABLE)?)
        .execution_identity(ExecutionIdentity::new("live-bash", "1")?)
        .database(&database);
    let mut session = harness.session("bash", stdout_schema()?).create().await?;
    let mut details = Vec::new();
    let mut compliance = Vec::new();

    for (index, step) in BashStep::ALL.iter().enumerate() {
        provider.pace().await;
        let outcome = session
            .turn(step.prompt())
            .options(step.options(executor)?)
            .await
            .map_err(|error| format!("{} turn failed: {error}", step.label))?;
        let commands = session.commands().await?;
        let record = commands
            .get(index)
            .ok_or_else(|| format!("{}: no command record", step.label))?;
        let intent = &record.intent;
        let result = record
            .outcome
            .as_ref()
            .ok_or_else(|| format!("{}: command has no outcome", step.label))?;
        if intent.command.trim() != step.command {
            compliance.push(format!(
                "{}: model ran `{}`",
                step.label,
                intent.command.trim()
            ));
        }
        let policy_executor = intent.policy["executor"].as_str().unwrap_or("native");
        if policy_executor != executor.name() {
            return Err(format!("{}: snapshot executor `{policy_executor}`", step.label).into());
        }
        let stdout = result.stdout.trim().to_string();
        let model_stdout = outcome.output()["stdout"].as_str().unwrap_or_default();
        if !step.succeeded(executor, &root, result, model_stdout)? {
            return Err(format!(
                "{}: unexpected outcome termination={:?} exit={:?} truncated={} stdout={stdout:?} \
                 stderr={:?} model_output={}",
                step.label,
                result.exit.termination,
                result.exit.exit_code,
                result.truncated,
                result.stderr.trim(),
                outcome.output()
            )
            .into());
        }
        details.push(format!(
            "{}={:?}/{:?}",
            step.label, result.exit.termination, result.cleanup_scope
        ));
    }

    // Durable recovery: the records survive reopen and none blocks admission.
    drop(session);
    let reopened = Harness::new(provider.client()?, unbounded_context_budget())
        .repository(Repository::new(&root, GIT_EXECUTABLE)?)
        .execution_identity(ExecutionIdentity::new("live-bash", "1")?)
        .database(&database)
        .resume("bash")
        .await?;
    let records = reopened.commands().await?;
    let blocking = records.iter().any(CommandRecord::blocks_admission);
    if records.len() != BashStep::ALL.len() || blocking {
        return Err(format!(
            "reopened journal has {} records, blocking={}",
            records.len(),
            blocking
        )
        .into());
    }
    let compliance = if compliance.is_empty() {
        String::new()
    } else {
        format!(
            "; model deviated from verbatim commands: {}",
            compliance.join(" | ")
        )
    };

    Ok(format!(
        "{} steps ok, journal survives reopen: {}{compliance}",
        BashStep::ALL.len(),
        details.join(", ")
    ))
}

#[tokio::test]
#[ignore = "requires live provider credentials"]
async fn test_bash_native_sandbox() -> Result<(), DynError> {
    // Arrange
    let mut report = Report::new("bash_native");
    let providers = report.providers().await?;

    // Act
    for round in 1..=rounds() {
        for &provider in &providers {
            let started = Instant::now();
            report.record(
                provider.name(),
                round,
                bash_workspace(provider, Executor::Native).await,
                started,
            );
        }
    }

    // Assert
    report.finish()
}

#[tokio::test]
#[ignore = "requires live provider credentials"]
async fn test_bash_unsandboxed_executor() -> Result<(), DynError> {
    // Arrange
    let mut report = Report::new("bash_unsandboxed");
    let providers = report.providers().await?;

    // Act
    for round in 1..=rounds() {
        for &provider in &providers {
            let started = Instant::now();
            report.record(
                provider.name(),
                round,
                bash_workspace(provider, Executor::Unsandboxed).await,
                started,
            );
        }
    }

    // Assert
    report.finish()
}

// ---------------------------------------------------------------------------
// Host-request recovery with image fingerprints (#667)
// ---------------------------------------------------------------------------

async fn image_host_request(provider: Provider) -> Result<String, DynError> {
    let harness = Harness::new(provider.client()?, unbounded_context_budget())
        .execution_identity(ExecutionIdentity::new("live-image", "1")?)
        .max_history_bytes(NonZeroUsize::new(4 * 1024 * 1024).ok_or("history")?)
        .store(Arc::new(ag_harness::store::MemoryStore::new()));
    let options = TurnOptions::from_output(vision::color_schema()?);
    let mut session = harness
        .session("images", vision::color_schema()?)
        .create()
        .await?;
    provider.pace().await;
    let first = session
        .turn(vision::colored_images(vision::REPORT)?)
        .options(options.clone())
        .host_id("req-1")
        .await?;
    vision::assert_colors(first.output(), &format!("{} host request", provider.name()))?;

    let started = Instant::now();
    let retry = session
        .turn(vision::colored_images(vision::REPORT)?)
        .options(options.clone())
        .host_id("req-1")
        .await?;
    let retry_elapsed = started.elapsed();
    if retry != first || retry_elapsed > Duration::from_millis(500) {
        return Err(format!("retry re-executed or differed: elapsed={retry_elapsed:?}").into());
    }
    let recovered = session
        .recover("req-1")
        .await?
        .ok_or("req-1 not recorded")?;
    if !matches!(recovered.status, HostTurnStatus::Completed(ref outcome) if **outcome == first) {
        return Err(format!("recovered status mismatch: {:?}", recovered.status).into());
    }

    // Different image content under the same host ID must conflict.
    let mut swapped = vision::colored_images(vision::REPORT)?;
    swapped = ag_harness::TurnInput::from_blocks(swapped.blocks().iter().rev().cloned().collect())?;
    let conflict = session
        .turn(swapped)
        .options(options.clone())
        .host_id("req-1")
        .await;
    if !matches!(conflict, Err(SessionError::HostTurnConflict)) {
        return Err(format!(
            "changed images did not conflict: {:?}",
            conflict.map(|_| ())
        )
        .into());
    }

    // Text-only follow-up replays the image history.
    provider.pace().await;
    let follow_up = session
        .turn(vision::RECALL)
        .options(options)
        .host_id("req-2")
        .await?;
    vision::assert_colors(
        follow_up.output(),
        &format!("{} replayed after recovery", provider.name()),
    )?;

    Ok(format!(
        "dedup retry in {retry_elapsed:?}; conflict typed; replay ok"
    ))
}

#[tokio::test]
#[ignore = "requires live provider credentials"]
async fn test_image_host_request_recovery() -> Result<(), DynError> {
    // Arrange
    let mut report = Report::new("image_recovery");
    let providers = report.providers().await?;

    // Act
    for round in 1..=rounds() {
        for &provider in &providers {
            let started = Instant::now();
            report.record(
                provider.name(),
                round,
                image_host_request(provider).await,
                started,
            );
        }
    }

    // Assert
    report.finish()
}
