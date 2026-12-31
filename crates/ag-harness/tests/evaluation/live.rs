//! The ignored run of the cases on a live model.
//!
//! [`live_instruction_evaluation`] runs the cases on a named model, repeated,
//! and writes one `ag-evaluation` record per repetition. These variables
//! describe the run:
//!
//! - `AGENTTY_EVAL_PROVIDER`: a provider, such as `openai-compatible` for a
//!   local server;
//! - `AGENTTY_EVAL_MODEL`: one of its models;
//! - `AGENTTY_EVAL_EFFORT`: `low`, `medium`, `high`, `xhigh`, or `max`;
//! - `AGENTTY_EVAL_REPETITIONS`: 2 to 20 repetitions of every case;
//! - `AGENTTY_EVAL_CASES`: optional comma-separated names of the cases to run
//!   instead of all;
//! - `AGENTTY_EVAL_OUTPUT`: the new file that receives the records;
//! - `AGENTTY_EVAL_BASELINE`: optional records of an earlier run, compared with
//!   this one on standard error;
//! - what the provider's client reads, such as `OPENAI_COMPATIBLE_BASE_URL`.
//!
//! A repetition that fails, or a run that cannot start, fails the test; none
//! counts as a pass.

use std::collections::BTreeMap;
use std::env;
use std::error::Error;
use std::io::{self, Write};
use std::num::{NonZeroU32, NonZeroU64};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use ag_evaluation::{Record, compare, fingerprint, inventory, read_records, write_records};
use ag_harness::RunLimits;
use ag_harness::model::ReasoningEffort;
use ag_harness::provider::ModelProvider;
use serde_json::Value;

use crate::agent::{self, Finished, Model, Setup};
use crate::case::{self, Case};
use crate::provider::{MUSE, answer};

/// How many times a run may repeat every case.
const REPETITIONS: std::ops::RangeInclusive<usize> = 2..=20;

/// What one live run was asked to do. It holds API keys, so it has no
/// `Debug`.
struct Settings {
    /// The records of an earlier run to compare with.
    baseline: Option<Vec<Record>>,
    /// The cases to run.
    cases: Vec<Case>,
    /// The reasoning depth of every request.
    effort: ReasoningEffort,
    /// The variables the provider's client reads.
    environment: BTreeMap<String, String>,
    /// The model the provider lists.
    model: String,
    /// The file that receives the records.
    output: PathBuf,
    /// The provider that serves the model.
    provider: ModelProvider,
    /// How many times every case runs.
    repetitions: usize,
}

impl Settings {
    /// Reads the settings the module documentation lists from `environment`.
    ///
    /// # Errors
    /// Returns what is missing or invalid, before any model is called.
    fn from_environment(environment: BTreeMap<String, String>) -> Result<Self, Box<dyn Error>> {
        let value = |name: &str| {
            environment
                .get(name)
                .filter(|value| !value.trim().is_empty())
        };
        let required = |name: &str| value(name).ok_or_else(|| format!("set {name}"));
        let provider = required("AGENTTY_EVAL_PROVIDER")?.parse()?;
        let model = required("AGENTTY_EVAL_MODEL")?.clone();
        let effort = required("AGENTTY_EVAL_EFFORT")?;
        let effort = ReasoningEffort::ALL
            .into_iter()
            .find(|candidate| candidate.as_str() == effort)
            .ok_or("AGENTTY_EVAL_EFFORT must be low, medium, high, xhigh, or max")?;
        let repetitions = required("AGENTTY_EVAL_REPETITIONS")?
            .parse()
            .ok()
            .filter(|repetitions| REPETITIONS.contains(repetitions))
            .ok_or("AGENTTY_EVAL_REPETITIONS must be an integer from 2 to 20")?;
        let output = PathBuf::from(required("AGENTTY_EVAL_OUTPUT")?);
        if output.exists() {
            return Err(format!("{} exists already", output.display()).into());
        }
        let known = case::cases();
        let cases = match value("AGENTTY_EVAL_CASES") {
            Some(names) => names
                .split(',')
                .map(|name| {
                    known
                        .iter()
                        .find(|case| case.name == name.trim())
                        .cloned()
                        .ok_or_else(|| format!("no case is named `{}`", name.trim()))
                })
                .collect::<Result<_, _>>()?,
            None => known,
        };
        let baseline = value("AGENTTY_EVAL_BASELINE")
            .map(|path| read_records(Path::new(path)))
            .transpose()?;

        Ok(Self {
            baseline,
            cases,
            effort,
            environment,
            model,
            output,
            provider,
            repetitions,
        })
    }

    /// Returns what the session of one repetition runs with.
    fn setup(&self) -> Setup {
        Setup {
            effort: self.effort,
            environment: self.environment.clone(),
            limits: RunLimits::default()
                .with_max_model_requests(NonZeroU32::MIN.saturating_add(29))
                .with_max_total_tokens(NonZeroU64::MIN.saturating_add(499_999))
                .with_max_wall_time(Duration::from_secs(300)),
            ..Setup::default()
        }
    }

    /// Runs `case` once in a repository of its own and returns its record.
    async fn repetition(&self, case: &Case, repetition: usize) -> Result<Record, Box<dyn Error>> {
        let folder = tempfile::tempdir()?;
        case::write_fixture(folder.path(), case.name)?;
        let model: Model<'_> = (self.provider, &self.model);
        let turns: Vec<_> = case
            .history
            .iter()
            .copied()
            .chain([case.prompt.as_str()])
            .map(|prompt| (model, prompt))
            .collect();
        let started = Instant::now();
        let Finished { answer, usage } =
            agent::run_turns(&self.setup(), case, folder.path(), &turns).await?;
        let mut record = Record::new(case.name, repetition);
        record.latency_ms = u64::try_from(started.elapsed().as_millis())?;
        record.case_fingerprint = Some(case_fingerprint(case.name)?);
        self.effort.as_str().clone_into(&mut record.effort);
        record.model.clone_from(&self.model);
        self.provider.as_str().clone_into(&mut record.provider);
        case.prompt.clone_into(&mut record.task_prompt);
        record.input_tokens = Some(usage.input);
        record.output_tokens = Some(usage.output);
        match answer {
            Ok(answer) => {
                record.grade = Some(case.grade_in(&answer, folder.path()).to_json());
                record.response = Some(Value::String(answer));
            }
            Err(error) => record.error = Some(error),
        }

        Ok(record)
    }
}

/// Returns the fingerprint of the instructions that list the case `name`.
fn case_fingerprint(name: &str) -> Result<String, Box<dyn Error>> {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let listed = std::fs::read_to_string(root.join("evaluations/inventory.toml"))?;
    let mut texts = Vec::new();
    for entry in inventory::parse(&listed)?.entries {
        if entry.cases.iter().any(|case| case == name) {
            texts.push(std::fs::read_to_string(root.join(entry.source))?);
        }
    }

    Ok(fingerprint(
        &texts.iter().map(String::as_str).collect::<Vec<_>>(),
    ))
}

/// Runs what `environment` describes, writes the records, and reports to
/// `log`.
///
/// # Errors
/// Returns why the run could not start or finish, or, once every record is
/// written, the repetitions that failed.
async fn evaluate(
    environment: BTreeMap<String, String>,
    log: &mut impl Write,
) -> Result<(), Box<dyn Error>> {
    let settings = Settings::from_environment(environment)?;
    let mut records = Vec::new();
    for case in &settings.cases {
        for repetition in 0..settings.repetitions {
            let record = settings.repetition(case, repetition).await?;
            let verdict = if record.passed() { "passed" } else { "failed" };
            writeln!(log, "{} repetition {repetition}: {verdict}", case.name)?;
            records.push(record);
        }
    }
    write_records(&settings.output, &records)?;
    if let Some(baseline) = &settings.baseline {
        writeln!(log, "{}", compare(baseline, &records))?;
    }
    let failed: Vec<String> = records
        .iter()
        .filter(|record| !record.passed())
        .map(|record| format!("{} repetition {}", record.case, record.repetition))
        .collect();
    if failed.is_empty() {
        return Ok(());
    }

    Err(format!("evaluation failures: {}", failed.join("; ")).into())
}

#[tokio::test]
#[ignore = "calls a live model"]
async fn live_instruction_evaluation() -> Result<(), Box<dyn Error>> {
    // Arrange
    let environment = env::vars_os()
        .filter_map(|(name, value)| Some((name.into_string().ok()?, value.into_string().ok()?)))
        .collect();

    // Act
    let outcome = evaluate(environment, &mut io::stderr().lock()).await;

    // Assert
    outcome
}

/// Returns the settings of a run of the case that needs no tool, on the
/// scripted provider at `server`, whose records go to `output`.
fn scripted_settings(server: &str, output: &Path) -> BTreeMap<String, String> {
    [
        ("AGENTTY_EVAL_PROVIDER", MUSE.0.as_str()),
        ("AGENTTY_EVAL_MODEL", MUSE.1),
        ("AGENTTY_EVAL_EFFORT", "low"),
        ("AGENTTY_EVAL_REPETITIONS", "2"),
        ("AGENTTY_EVAL_CASES", case::EMPTY_RESPONSE_CASE),
        ("AGENTTY_EVAL_OUTPUT", &output.to_string_lossy()),
        ("MODEL_API_BASE_URL", server),
        ("MODEL_API_KEY", "test-key"),
    ]
    .map(|(name, value)| (name.to_string(), value.to_string()))
    .into()
}

#[tokio::test]
async fn a_run_records_every_repetition_and_fails_when_one_does() {
    // Arrange
    let server = wiremock::MockServer::start().await;
    for reply in ["empty-ok", "something else"] {
        wiremock::Mock::given(wiremock::matchers::method("POST"))
            .respond_with(answer(reply))
            .up_to_n_times(if reply == "empty-ok" { 3 } else { 1 })
            .mount(&server)
            .await;
    }
    let folder = tempfile::tempdir().expect("results folder");
    let first = folder.path().join("first.jsonl");
    let second = folder.path().join("second.jsonl");
    let mut compared = scripted_settings(&server.uri(), &second);
    compared.insert(
        "AGENTTY_EVAL_BASELINE".to_string(),
        first.to_string_lossy().into_owned(),
    );
    let mut log = Vec::new();

    // Act
    let passed = evaluate(scripted_settings(&server.uri(), &first), &mut log).await;
    let failed = evaluate(compared, &mut log).await;

    // Assert
    passed.expect("both repetitions pass");
    assert_eq!(
        failed.expect_err("one repetition fails").to_string(),
        format!(
            "evaluation failures: {} repetition 1",
            case::EMPTY_RESPONSE_CASE
        )
    );
    let records = read_records(&second).expect("records");
    let verdicts: Vec<bool> = records.iter().map(Record::passed).collect();
    assert_eq!(verdicts, [true, false]);
    assert_eq!(records[0].input_tokens, Some(30));
    assert!(records[0].case_fingerprint.is_some());
    let log = String::from_utf8(log).expect("UTF-8 log");
    assert!(log.contains("repetition 1: failed"), "{log}");
    assert!(log.contains('|'), "{log}");
}

#[tokio::test]
async fn a_repetition_whose_turn_fails_records_the_error() {
    // Arrange: the server has no reply, so it answers every request with 404.
    let server = wiremock::MockServer::start().await;
    let folder = tempfile::tempdir().expect("results folder");
    let output = folder.path().join("records.jsonl");

    // Act
    let outcome = evaluate(scripted_settings(&server.uri(), &output), &mut io::sink()).await;

    // Assert
    assert!(outcome.is_err());
    let records = read_records(&output).expect("records");
    assert!(records.iter().all(|record| record.error.is_some()));
}

#[test]
fn settings_name_what_is_missing_or_invalid() {
    // Arrange
    let folder = tempfile::tempdir().expect("results folder");
    let valid = scripted_settings("http://127.0.0.1:9", &folder.path().join("records.jsonl"));
    let existing = folder.path().to_string_lossy().into_owned();
    let changes = [
        ("AGENTTY_EVAL_PROVIDER", "", "set AGENTTY_EVAL_PROVIDER"),
        ("AGENTTY_EVAL_MODEL", " ", "set AGENTTY_EVAL_MODEL"),
        ("AGENTTY_EVAL_EFFORT", "most", "AGENTTY_EVAL_EFFORT must be"),
        ("AGENTTY_EVAL_REPETITIONS", "1", "from 2 to 20"),
        ("AGENTTY_EVAL_REPETITIONS", "21", "from 2 to 20"),
        ("AGENTTY_EVAL_REPETITIONS", "two", "from 2 to 20"),
        (
            "AGENTTY_EVAL_CASES",
            "missing",
            "no case is named `missing`",
        ),
        ("AGENTTY_EVAL_OUTPUT", &existing, "exists already"),
    ];

    for (name, value, message) in changes {
        let mut environment = valid.clone();
        environment.insert(name.to_string(), value.to_string());

        // Act
        let error = Settings::from_environment(environment).err().expect(name);

        // Assert
        assert!(error.to_string().contains(message), "{name}: {error}");
    }
}

#[test]
fn a_run_without_named_cases_takes_them_all() {
    // Arrange
    let folder = tempfile::tempdir().expect("results folder");
    let mut environment =
        scripted_settings("http://127.0.0.1:9", &folder.path().join("records.jsonl"));
    environment.remove("AGENTTY_EVAL_CASES");

    // Act
    let settings = Settings::from_environment(environment).expect("valid settings");

    // Assert
    assert_eq!(settings.cases.len(), case::cases().len());
}
