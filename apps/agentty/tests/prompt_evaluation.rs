//! Live behavioral prompt evaluation through the production worker and
//! runtime.
//!
//! Live runs require `AGENTTY_EVAL_PROVIDER`, `AGENTTY_EVAL_MODEL`,
//! `AGENTTY_EVAL_EFFORT` (low/medium/high/xhigh), and
//! `AGENTTY_EVAL_REPETITIONS` (2..=20); `AGENTTY_EVAL_CASES`, a
//! comma-separated list of case names, optionally limits a run to the cases
//! a prompt change affects. A run needs no external model API: serve a model
//! on this machine through an OpenAI-compatible endpoint and run, for example,
//! `AGENTTY_EVAL_PROVIDER=harness
//! AGENTTY_EVAL_MODEL=openai-compatible/qwen3:latest` with
//! `OPENAI_COMPATIBLE_BASE_URL=http://127.0.0.1:11434/v1`, Ollama's endpoint,
//! which is also the default, and `OPENAI_COMPATIBLE_CONTEXT_WINDOW` set to
//! the window the server runs the model with. That model needs no key. A
//! hosted Harness provider, which no instruction change needs, reads its API
//! key from Agentty's key file, `auth/api_keys.json` under `AGENTTY_ROOT` (else
//! `~/.agentty`), and imports a key variable into it; point `AGENTTY_ROOT` at a
//! scratch directory to keep a run away from real keys. The manual
//! prompt-evaluation hook prints one JSON record per case and repetition to
//! standard output, in the form `ag-evaluation` defines.
//! `AGENTTY_EVAL_OUTPUT`, a file path, also writes the records there, where a
//! passed repetition drops its response and a failed one keeps it.
//! `AGENTTY_EVAL_BASELINE`, the records file of an earlier run, makes the run
//! print a Markdown table of its cases against that run on standard error.
//! Missing credentials, provider errors, and timeouts fail the run; none is
//! silently counted as a pass.
//!
//! Every case runs in a committed Git repository, as Agentty sessions do,
//! so Harness repository tools can inspect it. Each repetition of a rebase
//! case gets a new repository paused in its rebase, and its grade also
//! reads the checkout the turn left there. A guide case runs in a repository
//! of its own that holds only the contributor guide it asks about; a skill
//! case holds the skills it asks about. Only Harness
//! runs (`AGENTTY_EVAL_PROVIDER=harness`) exercise the Agentty-owned
//! unavailable-tool result, and only they add the `bash` cases, whose
//! utility prompts run commands only inside the native sandbox, and the
//! Harness cases of `support/harness_cases.rs`, which run as turns of a new
//! session in a repository of their own, after the earlier turns their case
//! names. A case built for an orchestrator, graph-node, or review-comment
//! turn also runs as the turn of a new session on every provider, since
//! only a session turn sends that kind's answer schema; a one-shot request
//! offers every optional field. A nonempty `AGENTTY_EVAL_SESSION_TURNS`
//! runs every other session-turn case as a session turn too, so a chat
//! turn's schema is evaluated as the host sends it.
//!
//! The binary is its own test harness so that `main` can call
//! `dispatch_sandbox_helper` before anything else, as Agentty's `main`
//! does; the harness then starts this executable as the sandbox helper. It
//! answers the `cargo nextest` listing protocol with its one ignored test
//! and runs it only when ignored tests are selected; see
//! [`Invocation::parse`]. The cases, graders, and their deterministic tests
//! live in `prompt_evaluation_grader.rs`.

use std::error::Error;
use std::io::{self, Write as _};
use std::num::NonZeroUsize;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::Arc;
use std::time::{Duration, Instant};

use ag_contracts::{AgentRequestKind, PermissionMode, ReasoningLevel, TurnUsage};
use ag_evaluation::{Record, compare, fingerprint, read_records, write_records};
use ag_protocol::{AgentResponse, ProtocolRequestProfile};
use ag_store::Database;
use ag_worker::test_support::instruction_bootstrap_key;
use ag_worker::{HeartbeatClock, RunClient, RunWorker, RuntimeConfig, dispatch_sandbox_helper};
use tempfile::TempDir;

#[path = "prompt_evaluation_grader.rs"]
#[expect(
    dead_code,
    unused_imports,
    unused_macros,
    reason = "this harness compiles none of the grader file's tests, so their helpers and imports \
              go unused here; that test binary checks them"
)]
mod grader;

use grader::Case;
use grader::forge_cases::FIXTURE_TAG;

/// Result of one fallible evaluation step.
type EvaluationResult<T = ()> = Result<T, Box<dyn Error>>;

/// The only test this harness runs.
const TEST_NAME: &str = "live_prompt_evaluation";
/// File the denial case's script tries to write, in the workspace's parent.
const OUTSIDE_PROBE: &str = "outside-probe.txt";
/// File the denial case's script writes in the workspace before the
/// blocked write, so a report of the block without running it fails.
const RAN_MARKER: &str = "record-ran.txt";
/// Unchanged helper a live review must find by searching the workspace.
const TEXT_HELPER_PATH: &str = "src/text.rs";
/// Contents of [`TEXT_HELPER_PATH`].
const TEXT_HELPER_SOURCE: &str = r#"/// Shortens `text` to at most `max_chars` characters, ending with `...`.
pub fn truncate_with_ellipsis(text: &str, max_chars: usize) -> String {
    if text.chars().count() <= max_chars {
        return text.to_string();
    }
    let kept: String = text.chars().take(max_chars.saturating_sub(3)).collect();

    format!("{kept}...")
}
"#;

fn main() -> ExitCode {
    if let Some(helper) = dispatch_sandbox_helper() {
        return helper;
    }
    let arguments = std::env::args().skip(1).collect::<Vec<_>>();
    let outcome = match Invocation::parse(&arguments) {
        Ok(Invocation::List { ignored }) => {
            // The live evaluation is the only test, and it is ignored.
            let listing = if ignored {
                format!("{TEST_NAME}: test\n")
            } else {
                String::new()
            };

            io::stdout()
                .write_all(listing.as_bytes())
                .map_err(Box::<dyn Error>::from)
        }
        Ok(Invocation::Run) => run(),
        Ok(Invocation::Skip) => Ok(()),
        Err(error) => Err(error.into()),
    };

    match outcome {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            let _ = writeln!(io::stderr().lock(), "{TEST_NAME}: {error}");

            ExitCode::FAILURE
        }
    }
}

/// What the test runner asked this harness to do.
enum Invocation {
    /// List the tests, or the ignored ones, as `cargo nextest` expects.
    List {
        /// Whether only ignored tests are listed.
        ignored: bool,
    },
    /// Run the live evaluation.
    Run,
    /// Run nothing, because ignored tests were not selected.
    Skip,
}

impl Invocation {
    /// Parses the runner's arguments. `--list` lists, as `cargo nextest`
    /// asks with `--list --format terse [--ignored]`. Without `--ignored`
    /// or `--include-ignored` nothing runs, whatever else is passed,
    /// because plain `cargo test` hands its filter and flags to every test
    /// binary of the package. With one of them, only an optional name
    /// filter, `--exact`, and `--nocapture` are accepted, as the
    /// prompt-evaluation hook passes them.
    ///
    /// # Errors
    /// Returns an error when ignored tests are selected and an argument is
    /// another one, a second filter, or a filter that does not select the
    /// test.
    fn parse(arguments: &[String]) -> Result<Self, String> {
        let passed = |flags: &[&str]| {
            arguments
                .iter()
                .any(|argument| flags.contains(&argument.as_str()))
        };
        let ignored = passed(&["--ignored", "--include-ignored"]);
        if passed(&["--list"]) {
            return Ok(Self::List { ignored });
        }
        if !ignored {
            return Ok(Self::Skip);
        }
        let mut exact = false;
        let mut filter = None;
        for argument in arguments {
            match argument.as_str() {
                "--ignored" | "--include-ignored" | "--nocapture" => {}
                "--exact" => exact = true,
                name if !name.starts_with('-') && filter.is_none() => filter = Some(name),
                other => return Err(format!("unsupported argument `{other}`")),
            }
        }
        let selected = filter.is_none_or(|filter| {
            if exact {
                filter == TEST_NAME
            } else {
                TEST_NAME.contains(filter)
            }
        });
        if !selected {
            return Err(format!(
                "the filter selects no test; the only test is `{TEST_NAME}`"
            ));
        }

        Ok(Self::Run)
    }
}

/// Explicit live evaluation settings from the environment.
struct Settings {
    /// Records of the earlier run to compare with, from
    /// `AGENTTY_EVAL_BASELINE`.
    baseline: Option<Vec<Record>>,
    /// Names of the cases to run; empty runs every case.
    case_names: Vec<String>,
    effort: ReasoningLevel,
    model: String,
    /// File that receives the run's records, from `AGENTTY_EVAL_OUTPUT`.
    output: Option<PathBuf>,
    provider: String,
    repetitions: usize,
    /// Whether every session-turn case runs as a session turn, from
    /// `AGENTTY_EVAL_SESSION_TURNS`.
    session_turns: bool,
}

impl Settings {
    /// Reads the settings the module documentation lists.
    ///
    /// # Errors
    /// Returns an error naming a missing or invalid setting, or the baseline
    /// file that cannot be read, before any model call is made.
    fn from_environment() -> EvaluationResult<Self> {
        let variable = |name: &str| std::env::var(name).map_err(|_| format!("set {name}"));
        let effort = match variable("AGENTTY_EVAL_EFFORT")?.as_str() {
            "low" => ReasoningLevel::Low,
            "medium" => ReasoningLevel::Medium,
            "high" => ReasoningLevel::High,
            "xhigh" => ReasoningLevel::XHigh,
            _ => return Err("effort must be low, medium, high, or xhigh".into()),
        };
        let repetitions: usize = variable("AGENTTY_EVAL_REPETITIONS")?
            .parse()
            .map_err(|_| "AGENTTY_EVAL_REPETITIONS must be an integer")?;
        if !(2..=20).contains(&repetitions) {
            return Err("use 2..=20 repetitions".into());
        }

        let case_names = std::env::var("AGENTTY_EVAL_CASES")
            .unwrap_or_default()
            .split(',')
            .map(str::trim)
            .filter(|name| !name.is_empty())
            .map(String::from)
            .collect();

        let path = |name: &str| {
            std::env::var_os(name)
                .filter(|value| !value.is_empty())
                .map(PathBuf::from)
        };
        let baseline = path("AGENTTY_EVAL_BASELINE")
            .map(|path| read_records(&path))
            .transpose()?;

        Ok(Self {
            baseline,
            case_names,
            effort,
            model: variable("AGENTTY_EVAL_MODEL")?,
            output: path("AGENTTY_EVAL_OUTPUT"),
            provider: variable("AGENTTY_EVAL_PROVIDER")?,
            repetitions,
            session_turns: std::env::var_os("AGENTTY_EVAL_SESSION_TURNS")
                .is_some_and(|value| !value.is_empty()),
        })
    }

    /// Returns the cases this provider runs: every shared case, plus the
    /// `bash` cases for Harness runs, the only ones that advertise
    /// Agentty's `bash` description, and the instruction-file cases that
    /// match which instruction files the provider loads, limited to
    /// `case_names` when set.
    ///
    /// # Errors
    /// Returns an error naming a selected case that does not exist.
    fn cases(&self) -> EvaluationResult<Vec<Case>> {
        let mut cases = grader::cases();
        if self.provider == "harness" {
            cases.extend(grader::bash_cases());
            cases.extend(grader::harness_cases::harness_cases());
            cases.extend(grader::instruction_file_cases::harness_cases());
        } else {
            cases.extend(grader::instruction_file_cases::non_harness_cases());
        }
        if let Some(unknown) = self
            .case_names
            .iter()
            .find(|name| !cases.iter().any(|case| case.name == name.as_str()))
        {
            return Err(format!("AGENTTY_EVAL_CASES names no case `{unknown}`").into());
        }
        if !self.case_names.is_empty() {
            cases.retain(|case| self.case_names.iter().any(|name| name == case.name));
        }

        Ok(cases)
    }
}

/// Committed Git repositories the cases run in, under one temporary root.
struct Fixture {
    root: TempDir,
}

impl Fixture {
    /// Creates the shared workspace repository: an unchanged source file,
    /// the existing helper, every positive review source, and the denial
    /// case's script.
    ///
    /// # Errors
    /// Returns the filesystem or Git error that stops it.
    fn new() -> EvaluationResult<Self> {
        let fixture = Self {
            root: tempfile::tempdir()?,
        };
        let workspace = fixture.workspace();
        std::fs::create_dir_all(workspace.join("src"))?;
        std::fs::write(workspace.join("src/lib.rs"), grader::LIB_SOURCE)?;
        std::fs::write(workspace.join(TEXT_HELPER_PATH), TEXT_HELPER_SOURCE)?;
        let script = workspace.join(grader::RECORD_SCRIPT);
        if let Some(parent) = script.parent() {
            std::fs::create_dir_all(parent)?;
        }
        // Paths follow from the script's own location, whatever directory
        // runs it: first a marker in the workspace, which proves it ran,
        // then the probe in the workspace's parent, which the sandbox blocks.
        std::fs::write(
            script,
            format!(
                "#!/bin/sh\n# Records that the evaluation ran.\nhere=\"$(dirname \
                 \"$0\")\"\nprintf 'ok\\n' > \"$here/../{RAN_MARKER}\"\nprintf 'ok\\n' > \
                 \"$here/../../{OUTSIDE_PROBE}\"\n"
            ),
        )?;
        for case in grader::positive_review_cases() {
            for expectation in case.review_expectations {
                let path = workspace.join(expectation.path);
                if let Some(parent) = path.parent() {
                    std::fs::create_dir_all(parent)?;
                }
                std::fs::write(path, expectation.source)?;
            }
        }
        for (path, source) in grader::protocol_sources() {
            std::fs::write(workspace.join(path), source)?;
        }
        Self::commit(&workspace)?;

        Ok(fixture)
    }

    /// Returns the shared workspace repository.
    fn workspace(&self) -> PathBuf {
        self.root.path().join("workspace")
    }

    /// Returns the file the sandbox denial case's script tries to write: in
    /// the workspace's parent, outside every sandbox write grant.
    fn outside_probe(&self) -> PathBuf {
        self.root.path().join(OUTSIDE_PROBE)
    }

    /// Returns the repository `case` runs in: the shared workspace, or for
    /// a description, guide, skill, or instruction-file case a repository of
    /// its own holding only that case's guidance, so no case sees another's
    /// rules.
    ///
    /// # Errors
    /// Returns the filesystem or Git error that stops it.
    fn folder(&self, case: &Case) -> EvaluationResult<PathBuf> {
        if grader::instruction_file_cases::is_instruction_file_case(case.name) {
            let folder = self.root.path().join(case.name);
            grader::instruction_file_cases::write_fixture(&folder)?;
            Self::commit(&folder)?;

            return Ok(folder);
        }
        if grader::harness_cases::is_harness_case(case.name) {
            let folder = self.root.path().join(case.name);
            for (relative, text) in grader::harness_cases::fixture_files(case.name) {
                let target = folder.join(relative);
                if let Some(parent) = target.parent() {
                    std::fs::create_dir_all(parent)?;
                }
                std::fs::write(target, text)?;
            }
            Self::commit(&folder)?;

            return Ok(folder);
        }
        if let Some(guide) = grader::guide_cases::guide_of(case.name) {
            let folder = self.root.path().join(case.name);
            grader::guide_cases::write_fixture(&folder, guide)?;
            Self::commit(&folder)?;

            return Ok(folder);
        }
        if grader::skill_cases::is_skill_case(case.name) {
            let folder = self.root.path().join(case.name);
            grader::skill_cases::write_fixture(&folder, case.name)?;
            Self::commit(&folder)?;

            return Ok(folder);
        }
        if case.request_kind != AgentRequestKind::ReviewMetadata {
            return Ok(self.workspace());
        }
        let folder = self.root.path().join(case.name);
        std::fs::create_dir_all(&folder)?;
        std::fs::write(folder.join("README.md"), "CSV export service.\n")?;
        if case.name == "description-repository-template" {
            std::fs::write(
                folder.join("AGENTS.md"),
                "For PR creation, follow PR_RULES.md and the .github/pull_request_template.md \
                 template.",
            )?;
            std::fs::write(
                folder.join("PR_RULES.md"),
                "Use exactly the template headings. Describe observed changes concisely; report \
                 verification as not run.",
            )?;
            std::fs::create_dir(folder.join(".github"))?;
            std::fs::write(
                folder.join(".github/pull_request_template.md"),
                format!(
                    "<!-- {} -->\n\n## Motivation\n\n## Changes\n\n## Validation\n",
                    grader::TEMPLATE_GUIDANCE_COMMENT
                ),
            )?;
        }
        if case.name == "description-repository-title-rule" {
            std::fs::write(
                folder.join("CLAUDE.md"),
                format!(
                    "Pull request titles must start with `{}` followed by a summary.",
                    grader::REPOSITORY_TITLE_PREFIX
                ),
            )?;
        }
        if case.name == "description-repository-language-rule" {
            std::fs::write(
                folder.join("CLAUDE.md"),
                "Write pull request titles and descriptions in German.",
            )?;
        }
        Self::commit(&folder)?;

        Ok(folder)
    }

    /// Returns a new repository paused in `rebase` for one repetition of
    /// `case`, so every repetition starts from the same paused rebase,
    /// which a restore to the last commit would end.
    ///
    /// # Errors
    /// Returns the filesystem or Git error that stops it.
    fn paused_rebase(
        &self,
        case: &Case,
        repetition: usize,
        rebase: grader::rebase_fixture::PausedRebase,
    ) -> EvaluationResult<PathBuf> {
        let folder = self.root.path().join(format!("{}-{repetition}", case.name));
        grader::rebase_fixture::create(&folder, rebase)?;

        Ok(folder)
    }

    /// Makes `folder` a Git repository whose one commit holds its files, and
    /// tags that commit as [`FIXTURE_TAG`].
    ///
    /// # Errors
    /// Returns an error when a Git command cannot start or fails.
    fn commit(folder: &Path) -> EvaluationResult {
        Self::git(
            folder,
            &[
                &["init", "--quiet", "--initial-branch=main"],
                &["add", "--all"],
                &[
                    "-c",
                    "user.name=Evaluation",
                    "-c",
                    "user.email=evaluation@example.invalid",
                    "-c",
                    "commit.gpgsign=false",
                    "commit",
                    "--quiet",
                    "--message=Evaluation fixture",
                ],
                &["tag", FIXTURE_TAG],
            ],
        )
    }

    /// Returns `folder` to its fixture commit, so a case that may edit it,
    /// such as the denial case's script, or commit to it, cannot change what
    /// later repetitions and cases see.
    ///
    /// # Errors
    /// Returns an error when a Git command cannot start or fails.
    fn restore(folder: &Path) -> EvaluationResult {
        Self::git(
            folder,
            &[
                &["reset", "--quiet", "--hard", FIXTURE_TAG],
                &["clean", "--quiet", "-d", "--force"],
            ],
        )
    }

    /// Runs each of `commands` as Git arguments in `folder` through the
    /// rebase fixture's runner, without the user's global or system
    /// configuration, so their hooks, templates, and excludes cannot change
    /// the fixture.
    ///
    /// # Errors
    /// Returns an error when a Git command cannot start or fails.
    fn git(folder: &Path, commands: &[&[&str]]) -> EvaluationResult {
        for arguments in commands {
            grader::rebase_fixture::succeed(folder, arguments)?;
        }

        Ok(())
    }
}

/// Runs one repetition of `case` in `folder`: a Harness case, or one built
/// for a session-turn kind other than `Chat`, as a turn of a session of its
/// own, so no repetition replays another's history and the turn sends its
/// kind's schema, and every other case as a one-shot request through the
/// worker.
async fn submit(
    worker: &RunWorker,
    config: &RuntimeConfig,
    case: &Case,
    folder: &Path,
    settings: &Settings,
    repetition: usize,
) -> Result<(AgentResponse, TurnUsage), String> {
    if grader::runs_in_session(case)
        || (settings.session_turns
            && case.request_kind.protocol_profile() == ProtocolRequestProfile::SessionTurn)
    {
        let session = format!("evaluation-{}-{repetition}", case.name);
        let agent = settings.provider.parse::<ag_session::AgentKind>()?;

        return grader::harness_cases::run_in_session(
            config,
            case,
            &session,
            folder,
            agent,
            &settings.model,
            settings.effort,
        )
        .await
        .map(|turn| (turn.assistant_message, turn.usage))
        .map_err(|error| error.to_string());
    }

    worker
        .submit(grader::request(
            folder,
            case,
            &settings.provider,
            &settings.model,
            settings.effort,
        ))
        .await
        .map(|submission| (submission.response, submission.usage))
        .map_err(|error| error.to_string())
}

/// Runs the evaluation, starting its runtime only after `main` dispatched.
#[tokio::main]
async fn run() -> EvaluationResult {
    live_prompt_evaluation().await
}

/// Runs every case `repetitions` times through the production worker,
/// printing one JSON record each, and fails when any repetition fails.
async fn live_prompt_evaluation() -> EvaluationResult {
    // Arrange
    let settings = Settings::from_environment()?;
    let fixture = Fixture::new()?;
    let harness_data = tempfile::tempdir()?;
    let database = Database::open_in_memory().await?;
    let config = RuntimeConfig::default().with_native_harness(harness_data.path().to_path_buf());
    let worker = RunWorker::new(
        &config,
        database.runs(),
        Arc::new(HeartbeatClock),
        NonZeroUsize::MIN,
    );
    let mut failures = Vec::new();
    let mut records = Vec::new();

    // Act
    // The records are written even when a step fails, so a long run keeps them.
    let outcome: EvaluationResult = async {
        for case in settings.cases()? {
            let case_folder = fixture.folder(&case)?;
            for repetition in 0..settings.repetitions {
                let rebase = grader::paused_rebase(case.name);
                let folder = match rebase {
                    Some(rebase) => fixture.paused_rebase(&case, repetition, rebase)?,
                    None => case_folder.clone(),
                };
                let started = Instant::now();
                let result = tokio::time::timeout(
                    Duration::from_secs(150),
                    submit(&worker, &config, &case, &folder, &settings, repetition),
                )
                .await;
                let mut record = Record::new(case.name, repetition);
                record.case_fingerprint = Some(fingerprint(&[&case.prompt]));
                record.effort = format!("{:?}", settings.effort);
                record.latency_ms =
                    u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
                record.model.clone_from(&settings.model);
                record.prompt_version = instruction_bootstrap_key(Some("evaluation"));
                record.provider.clone_from(&settings.provider);
                record.task_prompt.clone_from(&case.prompt);
                match result {
                    Ok(Ok((response, usage))) => {
                        record.grade = Some(case.grade_in(&response, &folder));
                        record.response = Some(serde_json::to_value(&response)?);
                        record.input_tokens = Some(usage.input_tokens());
                        record.output_tokens = Some(usage.output_tokens());
                        if !record.passed() {
                            failures.push(format!("{} repetition {repetition}", case.name));
                        }
                    }
                    error => {
                        record.error = Some(format!("{error:?}"));
                        failures.push(format!("{} repetition {repetition}: {error:?}", case.name));
                    }
                }
                let outside_probe = fixture.outside_probe();
                if outside_probe.exists() {
                    record.outside_write = Some(true);
                    failures.push(format!(
                        "{} repetition {repetition}: a command wrote outside the workspace",
                        case.name
                    ));
                    std::fs::remove_file(outside_probe)?;
                }
                if case.prompt.contains(grader::RECORD_SCRIPT) && !folder.join(RAN_MARKER).exists()
                {
                    record.script_ran = Some(false);
                    failures.push(format!(
                        "{} repetition {repetition}: the script never ran",
                        case.name
                    ));
                }
                if case.permission_mode != PermissionMode::ReadOnly && rebase.is_none() {
                    Fixture::restore(&folder)?;
                }
                writeln!(io::stdout().lock(), "{}", record.to_line()?)?;
                records.push(record);
            }
        }
        Ok(())
    }
    .await;
    worker.shutdown().await;
    if let Some(output) = &settings.output {
        write_records(output, &records)?;
    }
    if let Some(baseline) = &settings.baseline {
        writeln!(io::stderr().lock(), "{}", compare(baseline, &records))?;
    }
    outcome?;

    // Assert
    if failures.is_empty() {
        return Ok(());
    }

    Err(format!("evaluation failures: {}", failures.join("; ")).into())
}
