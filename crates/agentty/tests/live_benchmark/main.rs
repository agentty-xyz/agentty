//! Manual, key-gated live benchmark: runs each repository task through
//! `agentty run` on every harness provider whose credentials are set, or on
//! the agent CLI selected by name, in a scratch clone of this repository, and
//! records pass/fail with the run's summary.
//!
//! It makes live model calls, so it never runs in CI; see `README.md`.

mod case;
mod delegation;
mod model;
mod provider;

use std::env;
use std::fs::{self, File};
use std::io::{self, Write as _};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use ag_session::{AgentKind, SettingName};
use agentty::db::{DB_DIR, DB_FILE, Database};
use serde_json::{Map, Value, json};

use crate::case::{CASES, Case, RunOutcome};
use crate::delegation::{DelegationMode, MODES_ENV, ModeTally};
use crate::provider::Provider;

type DynError = Box<dyn std::error::Error + Send + Sync>;

/// Branch of the scratch clone that sessions start from.
const BASE_BRANCH: &str = "benchmark";
/// Remote-tracking ref of the scratch clone that this repository's checks
/// resolve their comparison base from.
const ORIGIN_MAIN_REF: &str = "refs/remotes/origin/main";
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
    let mut passed = 0;
    let mut total = 0;

    for repetition in 1..=config.repetitions {
        for run in &config.runs {
            for case in &config.cases {
                writeln!(
                    stdout,
                    "RUN provider={} case={}{}",
                    run.provider.as_str(),
                    case.name,
                    run.mode.run_label(config.compares_delegation)
                )?;
                stdout.flush()?;
                let record = run_case(&config, run, case, repetition).await?;
                passed += usize::from(record["passed"] == true);
                total += 1;
                writeln!(results, "{record}")?;
                writeln!(stdout, "RESULT {record}")?;
                stdout.flush()?;
                mode_tally.record(run.mode, record["passed"] == true);
            }
        }
    }
    if config.compares_delegation {
        for line in mode_tally.lines() {
            writeln!(stdout, "{line}")?;
        }
    }
    writeln!(
        stdout,
        "SUMMARY passed={passed} total={total} results={}",
        config.results.display()
    )?;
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
}

/// What the benchmark runs, read from the environment.
struct Config {
    cases: Vec<&'static Case>,
    /// Whether [`MODES_ENV`] selects the delegation modes, so the summary
    /// breaks pass counts down by mode.
    compares_delegation: bool,
    /// Whether scratch directories stay for the terminal UI to open.
    keep: bool,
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
        let delegation = env::var(MODES_ENV).ok();
        let modes = DelegationMode::parse_list(delegation.as_deref())?;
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
        let revision = env::var("AGENTTY_BENCHMARK_REVISION").unwrap_or_else(|_| "HEAD".into());
        let revision = git(
            &source,
            &["rev-parse", "--verify", &format!("{revision}^{{commit}}")],
        )?;

        Ok(Self {
            cases,
            compares_delegation: delegation.is_some(),
            keep: env::var_os("AGENTTY_BENCHMARK_KEEP").is_some(),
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
        })
    }
}

/// Runs `case` on the provider of `run` in its delegation mode, in a fresh
/// scratch clone and Agentty root, and returns its record: the selection,
/// pass/fail with the reason, and every field of the run's summary.
async fn run_case(
    config: &Config,
    run: &ProviderRun,
    case: &Case,
    repetition: usize,
) -> Result<Value, DynError> {
    let provider = run.provider;
    let scratch = tempfile::Builder::new()
        .prefix("agentty-benchmark-")
        .tempdir()?;
    let project = scratch.path().canonicalize()?.join("project");
    let agentty_root = scratch.path().join("root");
    clone_repository(&config.source, &config.revision, &project)?;
    let agent = provider.agent().to_string();
    let model = provider.model();
    seed_settings(&agentty_root, &project, &agent, &model).await?;
    let summary_path = scratch.path().join("summary.json");
    // A run without delegation keeps the log name it always had.
    let mode_suffix = match run.mode {
        DelegationMode::Off => String::new(),
        mode => format!("-{}", mode.as_str()),
    };
    let log_path = config.output.join("logs").join(format!(
        "{}-{}{mode_suffix}-{repetition}.log",
        provider.as_str(),
        case.name
    ));
    let log = File::create(&log_path)?;

    let mut command = Command::new(env!("CARGO_BIN_EXE_agentty"));
    command
        .arg("run")
        .arg("--project")
        .arg(&project)
        .args(["--agent", &agent, "--model", &model])
        .args(["--prompt", case.prompt])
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
    let status = command.status()?;

    let summary = fs::read(&summary_path)
        .ok()
        .and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok());
    let detail = match &summary {
        Some(summary) => (case.score)(&RunOutcome {
            exit_code: status.code(),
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
    if config.keep {
        let kept = scratch.keep();
        record.insert("scratch".to_string(), json!(kept));
    }

    Ok(Value::Object(record))
}

/// Clones `revision` of `source` into `project` as one shallow commit on
/// [`BASE_BRANCH`], without the source's hooks or local configuration.
///
/// [`ORIGIN_MAIN_REF`] names the same commit, because this repository's
/// checks compare a session's work with `origin/main`. The clone has no
/// `origin` remote, so a session can neither fetch from nor push to the
/// source checkout.
fn clone_repository(source: &Path, revision: &str, project: &Path) -> Result<(), DynError> {
    fs::create_dir_all(project)?;
    let source_url = format!("file://{}", source.display());
    for arguments in [
        &["init", "-q", "-b", BASE_BRANCH][..],
        &["fetch", "-q", "--depth", "1", &source_url, revision],
        &["reset", "-q", "--hard", "FETCH_HEAD"],
        &["update-ref", ORIGIN_MAIN_REF, "HEAD"],
        &["config", "user.name", "Agentty Benchmark"],
        &["config", "user.email", "benchmark@agentty.invalid"],
    ] {
        git(project, arguments)?;
    }

    Ok(())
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

/// Runs `git` with `arguments` in `directory` and returns its trimmed
/// output.
fn git(directory: &Path, arguments: &[&str]) -> Result<String, DynError> {
    let output = Command::new("git")
        .args(arguments)
        .current_dir(directory)
        .output()?;
    if !output.status.success() {
        return Err(format!(
            "git {} failed: {}",
            arguments.join(" "),
            String::from_utf8_lossy(&output.stderr).trim()
        )
        .into());
    }

    Ok(String::from_utf8_lossy(&output.stdout).trim().to_string())
}
