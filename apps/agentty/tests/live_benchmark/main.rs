//! Manual, key-gated live benchmark: runs each repository task through
//! `agentty run` on every harness provider whose credentials are set, or on
//! the agent CLI selected by name, in a scratch clone of this repository, and
//! records pass/fail with the run's summary.
//!
//! It makes live model calls, so it never runs in CI; see `README.md`.

mod answer;
mod case;
mod clone;
mod delegation;
// `ag-agent` owns the model table so its catalog test runs on a packaged
// crate; this benchmark reads the same file.
#[path = "../../../../crates/ag-agent/tests/support/benchmark_models.rs"]
mod model;
mod provider;
mod spend;
mod summary;

use std::env;
use std::fs::{self, File};
use std::io::{self, Write as _};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use ag_session::{AgentKind, SettingName};
use agentty::db::{DB_DIR, DB_FILE, Database};
use serde_json::{Map, Value, json};

use crate::case::{CASES, Case, RunOutcome};
use crate::clone::{BASE_BRANCH, DynError, UNPROTECTED_REVISION_VARIABLE, clone_repository, git};
use crate::delegation::{DelegationMode, MODES_ENV, ModeTally};
use crate::provider::Provider;
use crate::spend::{
    PlannedRun, SPEND_LIMIT_VARIABLE, SpendLimit, cost_cap_arguments, run_within_limit,
};

/// Settings that pick the agent and model of work besides the session's own
/// turns, such as the focused review, titles, and commit messages; each run
/// sets them to its model so every model call goes to the provider under
/// test.
const ROLE_SETTINGS: [(SettingName, SettingName); 3] = [
    (SettingName::DefaultFastAgent, SettingName::DefaultFastModel),
    (
        SettingName::DefaultReviewAgent,
        SettingName::DefaultReviewModel,
    ),
    (
        SettingName::DefaultSmartAgent,
        SettingName::DefaultSmartModel,
    ),
];

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<(), DynError> {
    let config = Config::from_env()?;
    let mut mode_tally = ModeTally::default();
    let mut stdout = io::stdout().lock();
    let mut results = File::options()
        .create(true)
        .append(true)
        .open(&config.results)?;
    let mut runs = Vec::new();
    for repetition in 1..=config.repetitions {
        for run in &config.runs {
            let on_harness = run.provider.agent() == AgentKind::Harness;
            for &case in &config.cases {
                runs.push(PlannedRun {
                    case: case.name,
                    input: (run, case, repetition),
                    label: run.mode.run_label(config.compares_delegation),
                    provider: run.provider.as_str(),
                    reports_requests: on_harness,
                    takes_cost_cap: on_harness,
                });
            }
        }
    }

    let outcome = run_within_limit(
        &runs,
        config.spend_limit,
        &mut results,
        &mut stdout,
        async |&(run, case, repetition): &(&ProviderRun, &Case, usize), cost_cap| {
            let record = run_case(&config, run, case, repetition, cost_cap).await?;
            mode_tally.record(run.mode, record["passed"] == true);

            Ok::<_, DynError>(record)
        },
    )
    .await?;
    if config.compares_delegation {
        for line in mode_tally.lines() {
            writeln!(stdout, "{line}")?;
        }
    }
    let passed = outcome.tally.passed();
    let total = outcome.tally.total();
    writeln!(
        stdout,
        "SUMMARY passed={passed} total={total} results={}",
        config.results.display()
    )?;
    if let Some(stop) = outcome.stop {
        return Err(format!(
            "benchmark stopped ({stop}) with {} planned runs not started; {passed} of {total} \
             runs passed",
            outcome.not_run
        )
        .into());
    }
    if passed != total {
        return Err(format!("benchmark failed: {passed} of {total} runs passed").into());
    }

    Ok(())
}

/// One provider in one delegation mode.
struct ProviderRun {
    /// Model that answers delegated questions, when the mode names one.
    child_model: Option<String>,
    mode: DelegationMode,
    provider: Provider,
}

impl ProviderRun {
    /// Returns the runs of `provider` in each of `modes` it supports, and
    /// one `SKIP` note for each mode it does not.
    fn plan(provider: Provider, modes: &[DelegationMode]) -> (Vec<Self>, Vec<String>) {
        let on_harness = provider.agent() == AgentKind::Harness;
        let mut runs = Vec::new();
        let mut notes = Vec::new();
        for &mode in modes {
            match mode.child_model(on_harness, &provider.model(), provider.smaller_model()) {
                Ok(child_model) => runs.push(Self {
                    child_model,
                    mode,
                    provider,
                }),
                Err(reason) => notes.push(format!(
                    "SKIP provider={} delegation={} {reason}",
                    provider.as_str(),
                    mode.as_str()
                )),
            }
        }

        (runs, notes)
    }

    /// Returns the log file of `case`'s `repetition` in this run, under
    /// `output`. A run without delegation keeps the log name it always had.
    fn log_path(&self, output: &Path, case: &Case, repetition: usize) -> PathBuf {
        let mode_suffix = match self.mode {
            DelegationMode::Off => String::new(),
            mode => format!("-{}", mode.as_str()),
        };

        output.join("logs").join(format!(
            "{}-{}{mode_suffix}-{repetition}.log",
            self.provider.as_str(),
            case.name
        ))
    }
}

/// What each run keeps besides its log and record.
struct Artifacts {
    /// Whether scratch directories stay for the terminal UI to open.
    keep: bool,
    /// Whether each run records its provider exchanges beside its log.
    record_exchanges: bool,
}

/// What the benchmark runs, read from the environment.
struct Config {
    /// Whether a revision from before the expected answers were hidden may
    /// run, although its clone spells them out.
    allow_unprotected: bool,
    /// What each run leaves behind besides its log and record.
    artifacts: Artifacts,
    cases: Vec<&'static Case>,
    /// Whether [`MODES_ENV`] selects delegation modes, set to a value that
    /// is not blank: runs and records then name their mode, and the summary
    /// breaks pass counts down by mode.
    compares_delegation: bool,
    /// OTLP traces URL every run exports to, when set.
    otlp_endpoint: Option<String>,
    /// Directory holding run logs.
    output: PathBuf,
    repetitions: usize,
    /// JSON Lines file each run's record is appended to.
    results: PathBuf,
    /// Commit of this repository the scratch clones check out.
    revision: String,
    /// Every selected provider in every delegation mode it supports, in the
    /// order runs go through them.
    runs: Vec<ProviderRun>,
    /// Repository the scratch clones come from.
    source: PathBuf,
    /// Most the invocation may spend before it starts no further run.
    spend_limit: SpendLimit,
}

impl Config {
    /// Reads the selection and outputs, skipping agent CLIs and providers
    /// whose credentials are unset unless one was selected by name, and the
    /// delegation modes a selected provider cannot run.
    fn from_env() -> Result<Self, DynError> {
        let source = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../..")
            .canonicalize()?;
        let output = source.join("target/agentty-live-benchmark");
        fs::create_dir_all(output.join("logs"))?;
        let provider_filter = env::var("AGENTTY_BENCHMARK_PROVIDER").ok();
        if provider_filter.is_none() && Provider::has_model_override() {
            return Err(
                "AGENTTY_BENCHMARK_MODEL requires AGENTTY_BENCHMARK_PROVIDER, because one model \
                 id belongs to one provider"
                    .into(),
            );
        }
        let mut providers = Vec::new();
        let mut stderr = io::stderr().lock();
        for provider in Provider::ALL {
            if provider_filter
                .as_deref()
                .is_some_and(|filter| filter != provider.as_str())
            {
                continue;
            }
            if provider_filter.is_none() && provider.agent() != AgentKind::Harness {
                writeln!(
                    stderr,
                    "SKIP provider={} an agent CLI runs only when AGENTTY_BENCHMARK_PROVIDER \
                     names it",
                    provider.as_str()
                )?;

                continue;
            }
            match provider.credentials() {
                Ok(_) => providers.push(provider),
                Err(reason) if provider_filter.is_some() => {
                    return Err(format!("cannot run {}: {reason}", provider.as_str()).into());
                }
                Err(reason) => writeln!(stderr, "SKIP provider={} {reason}", provider.as_str())?,
            }
        }
        if providers.is_empty() {
            return Err("no provider selected or configured; see the benchmark README".into());
        }
        let delegation_selection = env::var(MODES_ENV).ok();
        let modes = DelegationMode::parse_list(delegation_selection.as_deref())?;
        let mut runs = Vec::new();
        for provider in providers {
            let (provider_runs, notes) = ProviderRun::plan(provider, &modes);
            runs.extend(provider_runs);
            for note in notes {
                writeln!(stderr, "{note}")?;
            }
        }
        if runs.is_empty() {
            return Err(format!("no selected provider runs a mode of {MODES_ENV}").into());
        }
        let case_filter = env::var("AGENTTY_BENCHMARK_CASE").ok();
        let cases = CASES
            .iter()
            .filter(|case| {
                case_filter
                    .as_deref()
                    .is_none_or(|filter| filter == case.name)
            })
            .collect::<Vec<_>>();
        if cases.is_empty() {
            return Err("AGENTTY_BENCHMARK_CASE names no case".into());
        }
        let spend_limit = SpendLimit::parse(env::var(SPEND_LIMIT_VARIABLE).ok().as_deref())?;
        let revision = env::var("AGENTTY_BENCHMARK_REVISION").unwrap_or_else(|_| "HEAD".into());
        let revision = git(
            &source,
            &["rev-parse", "--verify", &format!("{revision}^{{commit}}")],
        )?;

        Ok(Self {
            allow_unprotected: env::var_os(UNPROTECTED_REVISION_VARIABLE).is_some(),
            artifacts: Artifacts {
                keep: env::var_os("AGENTTY_BENCHMARK_KEEP").is_some(),
                record_exchanges: env::var_os("AGENTTY_BENCHMARK_EXCHANGES").is_some(),
            },
            cases,
            compares_delegation: delegation_selection
                .as_deref()
                .is_some_and(|value| !value.trim().is_empty()),
            otlp_endpoint: env::var("AGENTTY_BENCHMARK_OTLP_ENDPOINT").ok(),
            repetitions: env::var("AGENTTY_BENCHMARK_REPETITIONS")
                .ok()
                .and_then(|value| value.parse().ok())
                .unwrap_or(1),
            results: env::var_os("AGENTTY_BENCHMARK_RESULTS")
                .map_or_else(|| output.join("results.jsonl"), PathBuf::from),
            output,
            revision,
            runs,
            source,
            spend_limit,
        })
    }
}

/// Warns that `revision` predates the hidden expected answers, so a session
/// can read them in its clone.
fn warn_unprotected(revision: &str) -> io::Result<()> {
    writeln!(
        io::stderr().lock(),
        "WARN revision {revision} predates the hidden expected answers: the session can read them \
         in its clone, and they are scored against today's"
    )
}

/// Runs `case` on the provider of `run` in its delegation mode, in a fresh
/// scratch clone and Agentty root, capping its harness model requests at
/// `cost_cap` micro-USD when given, and returns its record: the selection,
/// pass/fail with the reason, and every field of the run's summary.
async fn run_case(
    config: &Config,
    run: &ProviderRun,
    case: &Case,
    repetition: usize,
    cost_cap: Option<u64>,
) -> Result<Value, DynError> {
    let provider = run.provider;
    let scratch = tempfile::Builder::new()
        .prefix("agentty-benchmark-")
        .tempdir()?;
    let project = scratch.path().canonicalize()?.join("project");
    let agentty_root = scratch.path().join("root");
    let mut clone = clone_repository(
        &config.source,
        &config.revision,
        &project,
        config.allow_unprotected,
    )?;
    if !clone.protected {
        warn_unprotected(&config.revision)?;
    }
    let agent = provider.agent().to_string();
    let model = provider.model();
    seed_settings(&agentty_root, &project, &agent, &model).await?;
    let summary_path = scratch.path().join("summary.json");
    let log_path = run.log_path(&config.output, case, repetition);
    let log = File::create(&log_path)?;

    let mut command = Command::new(env!("CARGO_BIN_EXE_agentty"));
    command
        .arg("run")
        .arg("--project")
        .arg(&project)
        .args(["--agent", &agent, "--model", &model])
        .args(["--prompt", case.prompt])
        .args(cost_cap_arguments(cost_cap))
        .args(["--answer-questions", "fail", "--json-out"])
        .arg(&summary_path)
        .args(run.mode.run_arguments(run.child_model.as_deref()))
        .env("AGENTTY_ROOT", &agentty_root)
        .envs(provider.credentials()?)
        .stdout(Stdio::from(log.try_clone()?))
        .stderr(Stdio::from(log));
    if let Some(endpoint) = &config.otlp_endpoint {
        command.args(["--otlp-endpoint", endpoint]);
    }
    if config.artifacts.record_exchanges {
        command.env(
            "AG_HARNESS_EXCHANGE_DIR",
            log_path.with_extension("exchanges"),
        );
    }
    let status = command.status()?;

    let summary = fs::read(&summary_path)
        .ok()
        .and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok());
    let detail = match &summary {
        Some(summary) => (case.score)(&RunOutcome {
            answer: clone.answers.remove(case.name),
            exit_code: status.code(),
            project: project.clone(),
            summary: summary.clone(),
            worktree: session_worktree(&project),
        })
        .err(),
        None => Some(format!(
            "the run wrote no summary (exit {:?}); see the log",
            status.code()
        )),
    };
    let mut record = Map::new();
    if let Some(Value::Object(fields)) = summary {
        record.extend(fields);
    }
    record.extend(
        json!({
            "agent": agent,
            "case": case.name,
            "clone_protected": clone.protected,
            "clone_revision": clone.revision,
            "detail": detail,
            "exit_code": status.code(),
            "log": log_path,
            "model": model,
            "passed": detail.is_none(),
            "provider": provider.as_str(),
            "repetition": repetition,
            "revision": config.revision,
        })
        .as_object()
        .cloned()
        .unwrap_or_default(),
    );
    if config.compares_delegation {
        record.insert("delegate_model".to_string(), json!(run.child_model));
        record.insert("delegation_mode".to_string(), json!(run.mode.as_str()));
    }
    if config.artifacts.keep {
        let kept = scratch.keep();
        record.insert("scratch".to_string(), json!(kept));
    }

    Ok(Value::Object(record))
}

/// Registers `project` in a new database under `agentty_root` with every
/// role setting on the backend `agent` and its model `model`.
async fn seed_settings(
    agentty_root: &Path,
    project: &Path,
    agent: &str,
    model: &str,
) -> Result<(), DynError> {
    let database = Database::open(&agentty_root.join(DB_DIR).join(DB_FILE)).await?;
    let project_id = database
        .projects()
        .upsert_project(&project.to_string_lossy(), Some(BASE_BRANCH.to_string()))
        .await?;
    let settings = ROLE_SETTINGS
        .into_iter()
        .flat_map(|(agent_setting, model_setting)| {
            [
                (agent_setting, agent.to_string()),
                (model_setting, model.to_string()),
            ]
        })
        .collect();
    database
        .settings()
        .upsert_project_settings(project_id, settings)
        .await?;
    database.pool().close().await;

    Ok(())
}

/// Returns the worktree the session created beside the clone's own
/// checkout.
fn session_worktree(project: &Path) -> Option<PathBuf> {
    let worktrees = git(project, &["worktree", "list", "--porcelain"]).ok()?;

    worktrees
        .lines()
        .filter_map(|line| line.strip_prefix("worktree "))
        .map(PathBuf::from)
        .find(|worktree| worktree != project)
}
