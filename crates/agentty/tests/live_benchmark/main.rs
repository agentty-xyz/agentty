//! Manual, key-gated live benchmark: runs each repository task through
//! `agentty run` on every harness provider whose credentials are set, or on
//! the agent CLI selected by name, in a scratch clone of this repository, and
//! records pass/fail with the run's summary.
//!
//! It makes live model calls, so it never runs in CI; see `README.md`.

mod case;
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
    let mut stdout = io::stdout().lock();
    let mut results = File::options()
        .create(true)
        .append(true)
        .open(&config.results)?;
    let mut passed = 0;
    let mut total = 0;

    for repetition in 1..=config.repetitions {
        for &provider in &config.providers {
            for case in &config.cases {
                writeln!(
                    stdout,
                    "RUN provider={} case={}",
                    provider.as_str(),
                    case.name
                )?;
                stdout.flush()?;
                let record = run_case(&config, provider, case, repetition).await?;
                passed += usize::from(record["passed"] == true);
                total += 1;
                writeln!(results, "{record}")?;
                writeln!(stdout, "RESULT {record}")?;
                stdout.flush()?;
            }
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

/// What the benchmark runs, read from the environment.
struct Config {
    cases: Vec<&'static Case>,
    /// Whether scratch directories stay for the terminal UI to open.
    keep: bool,
    /// OTLP traces URL every run exports to, when set.
    otlp_endpoint: Option<String>,
    /// Directory holding run logs.
    output: PathBuf,
    providers: Vec<Provider>,
    /// Whether each run records its provider exchanges beside its log.
    record_exchanges: bool,
    repetitions: usize,
    /// JSON Lines file each run's record is appended to.
    results: PathBuf,
    /// Commit of this repository the scratch clones check out.
    revision: String,
    /// Repository the scratch clones come from.
    source: PathBuf,
}

impl Config {
    /// Reads the selection and outputs, skipping agent CLIs and providers
    /// whose credentials are unset unless one was selected by name.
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
            keep: env::var_os("AGENTTY_BENCHMARK_KEEP").is_some(),
            otlp_endpoint: env::var("AGENTTY_BENCHMARK_OTLP_ENDPOINT").ok(),
            providers,
            record_exchanges: env::var_os("AGENTTY_BENCHMARK_EXCHANGES").is_some(),
            repetitions: env::var("AGENTTY_BENCHMARK_REPETITIONS")
                .ok()
                .and_then(|value| value.parse().ok())
                .unwrap_or(1),
            results: env::var_os("AGENTTY_BENCHMARK_RESULTS")
                .map_or_else(|| output.join("results.jsonl"), PathBuf::from),
            output,
            revision,
            source,
        })
    }
}

/// Runs `case` on `provider` in a fresh scratch clone and Agentty root and
/// returns its record: the selection, pass/fail with the reason, and every
/// field of the run's summary.
async fn run_case(
    config: &Config,
    provider: Provider,
    case: &Case,
    repetition: usize,
) -> Result<Value, DynError> {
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
    let log_path = config.output.join("logs").join(format!(
        "{}-{}-{repetition}.log",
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
        .env("AGENTTY_ROOT", &agentty_root)
        .envs(provider.credentials()?)
        .stdout(Stdio::from(log.try_clone()?))
        .stderr(Stdio::from(log));
    if let Some(endpoint) = &config.otlp_endpoint {
        command.args(["--otlp-endpoint", endpoint]);
    }
    if config.record_exchanges {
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
