//! The settings of a live evaluation and the end of its run.
//!
//! The live evaluations of Sync's instructions and of its idea planner run
//! the graded cases on a named model, and these variables describe the run:
//!
//! - `AGENTTY_EVAL_PROVIDER`: a provider of this crate's `ag-harness` build,
//!   such as `muse`, `deepseek`, `gemini`, `kimi`, `qwen`, `tencent`, `zai`, or
//!   `openai-compatible`;
//! - `AGENTTY_EVAL_MODEL`: one of the provider's cataloged models, or any model
//!   a local server serves when the provider is `openai-compatible`;
//! - `AGENTTY_EVAL_EFFORT`: `low`, `medium`, `high`, `xhigh`, or `max`;
//! - `AGENTTY_EVAL_REPETITIONS`: 2 to 20 repetitions of every case;
//! - the provider's API key variable, which the failure names when unset;
//!   `openai-compatible` needs none.
//!
//! A run on a local model, such as one Ollama serves, needs no key:
//!
//! ```text
//! AGENTTY_EVAL_PROVIDER=openai-compatible AGENTTY_EVAL_MODEL=qwen3:latest \
//! AGENTTY_EVAL_EFFORT=low AGENTTY_EVAL_REPETITIONS=2 \
//! OPENAI_COMPATIBLE_BASE_URL=http://127.0.0.1:11434/v1
//! ```
//!
//! `AGENTTY_EVAL_PARALLEL`, 1 to the number of repetitions, runs that many
//! repetitions of a case side by side; it defaults to 1. `AGENTTY_EVAL_CASES`,
//! a comma-separated list of case names, limits a run to the cases a prompt
//! change affects. `AGENTTY_EVAL_OUTPUT`, a file path, replaces the default
//! `evaluations/results/<date>-<provider>-<model>-<effort>-<suite>.jsonl`,
//! where the suite is `sync-instructions` or `sync-planner`, so the two
//! evaluations of a day keep apart.
//! `AGENTTY_EVAL_BASELINE`, the records of an earlier run, prints a Markdown
//! table of the run against it on standard error.

use std::env::VarError;
use std::error::Error;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::str::FromStr;

use ag_evaluation::{Record, compare, read_records, write_records};
use ag_harness::catalog::{ModelId, ModelSpec};
use ag_harness::model::{ModelClient, ReasoningEffort};
use ag_harness::provider::{ModelConfiguration, ModelProvider};

/// The fewest repetitions of a case a run may ask for.
const MIN_REPETITIONS: usize = 2;
/// The most repetitions of a case a run may ask for.
const MAX_REPETITIONS: usize = 20;

/// What one live run was asked to do.
#[derive(Debug)]
pub(crate) struct Settings {
    /// The records of an earlier run to compare with.
    pub(crate) baseline: Option<Vec<Record>>,
    /// Names of the cases to run; every case when empty.
    pub(crate) cases: Vec<String>,
    /// The reasoning depth of every request.
    pub(crate) effort: ReasoningEffort,
    /// The model the provider lists.
    pub(crate) model: String,
    /// The file that receives the records.
    pub(crate) output: PathBuf,
    /// How many repetitions of a case run side by side.
    pub(crate) parallel: usize,
    /// The provider that serves the model.
    pub(crate) provider: ModelProvider,
    /// How many times every case runs.
    pub(crate) repetitions: usize,
}

impl Settings {
    /// Reads the settings the module documentation lists from `environment`.
    /// `results` is the directory the default output file goes in, `date`
    /// starts its name and `suite` ends it, and `known_cases` are the names
    /// of the cases a run may name.
    ///
    /// # Errors
    /// Returns what is missing or invalid, or the baseline that cannot be
    /// read, before any model is called.
    pub(crate) fn from_environment(
        environment: impl Fn(&str) -> Result<String, VarError>,
        results: &Path,
        (date, suite): (&str, &str),
        known_cases: &[&str],
    ) -> Result<Self, String> {
        let value = |name: &str| {
            environment(name)
                .ok()
                .filter(|value| !value.trim().is_empty())
        };
        let required = |name: &str| value(name).ok_or_else(|| format!("set {name}"));
        let provider = required("AGENTTY_EVAL_PROVIDER")?;
        let provider = ModelProvider::from_str(&provider).map_err(|error| error.to_string())?;
        let model = required("AGENTTY_EVAL_MODEL")?;
        if provider != ModelProvider::OpenAiCompatible && provider.model_spec(&model).is_none() {
            return Err(format!(
                "{provider} lists no model `{model}`; its models are {}",
                provider.known_models().join(", ")
            ));
        }
        let effort = required("AGENTTY_EVAL_EFFORT")?;
        let effort = ReasoningEffort::ALL
            .into_iter()
            .find(|candidate| candidate.as_str() == effort)
            .ok_or("AGENTTY_EVAL_EFFORT must be low, medium, high, xhigh, or max")?;
        let repetitions: usize = required("AGENTTY_EVAL_REPETITIONS")?
            .parse()
            .map_err(|_| "AGENTTY_EVAL_REPETITIONS must be an integer")?;
        if !(MIN_REPETITIONS..=MAX_REPETITIONS).contains(&repetitions) {
            return Err(format!(
                "use {MIN_REPETITIONS} to {MAX_REPETITIONS} repetitions"
            ));
        }
        let parallel = value("AGENTTY_EVAL_PARALLEL").map_or(Ok(1), |parallel| {
            parallel
                .parse::<usize>()
                .ok()
                .filter(|parallel| (1..=repetitions).contains(parallel))
                .ok_or_else(|| {
                    format!("AGENTTY_EVAL_PARALLEL must be an integer from 1 to {repetitions}")
                })
        })?;
        let cases: Vec<String> = value("AGENTTY_EVAL_CASES")
            .unwrap_or_default()
            .split(',')
            .map(str::trim)
            .filter(|name| !name.is_empty())
            .map(str::to_owned)
            .collect();
        if let Some(unknown) = cases
            .iter()
            .find(|name| !known_cases.contains(&name.as_str()))
        {
            return Err(format!(
                "no case is named `{unknown}`; the cases are {}",
                known_cases.join(", ")
            ));
        }
        let baseline = value("AGENTTY_EVAL_BASELINE")
            .map(|path| read_records(Path::new(&path)).map_err(|error| error.to_string()))
            .transpose()?;
        let output = value("AGENTTY_EVAL_OUTPUT").map_or_else(
            || {
                results.join(format!(
                    "{date}-{provider}-{}-{effort}-{suite}.jsonl",
                    model.replace('/', "-"),
                    effort = effort.as_str()
                ))
            },
            PathBuf::from,
        );

        Ok(Self {
            baseline,
            cases,
            effort,
            model,
            output,
            parallel,
            provider,
            repetitions,
        })
    }

    /// Returns the repetitions of a case in the groups that run side by side,
    /// each group's numbers in order.
    pub(crate) fn groups(&self) -> Vec<Vec<usize>> {
        (0..self.repetitions)
            .collect::<Vec<_>>()
            .chunks(self.parallel)
            .map(<[usize]>::to_vec)
            .collect()
    }

    /// Returns whether this run includes the case `name`: every case when the
    /// run names none.
    pub(crate) fn selects(&self, name: &str) -> bool {
        self.cases.is_empty() || self.cases.iter().any(|case| case == name)
    }

    /// Returns the catalog's specification of the model; a model a local
    /// server serves declares only tool calls and no prices.
    fn spec(&self) -> Option<ModelSpec> {
        if self.provider != ModelProvider::OpenAiCompatible {
            return self.provider.model_spec(&self.model);
        }

        Some(
            ModelSpec::new(ModelId::cataloged(self.provider, &self.model))
                .with_provider(self.provider)
                .with_capabilities(self.provider.capabilities(&self.model)?),
        )
    }

    /// Returns the settings' model and the client that calls it through the
    /// provider's endpoint, or through `base_url` when given.
    ///
    /// # Errors
    /// Returns why the client cannot be built: a catalog without the model, a
    /// missing API key, or a provider the harness build omits.
    pub(crate) fn client(
        &self,
        base_url: Option<&str>,
        environment: impl FnMut(&str) -> Result<String, VarError>,
    ) -> Result<(ModelSpec, ModelClient), String> {
        let spec = self.spec().ok_or("the harness catalog has no such model")?;
        let mut configuration = ModelConfiguration::new(self.provider, &self.model);
        if let Some(base_url) = base_url {
            configuration = configuration.base_url(base_url);
        }
        let client = configuration
            .client_from_environment(environment)
            .map_err(|error| error.to_string())?;

        Ok((spec, client))
    }

    /// Returns the record of repetition `repetition` of the case `case`, with
    /// the model, provider, and effort filled in.
    pub(crate) fn record(&self, case: &str, repetition: usize) -> Record {
        let mut record = Record::new(case, repetition);
        self.effort.as_str().clone_into(&mut record.effort);
        record.model.clone_from(&self.model);
        self.provider.as_str().clone_into(&mut record.provider);

        record
    }
}

/// Ends a run: writes `records` to the results file, writes the comparison
/// with the baseline to `err`, and fails when a repetition did.
///
/// # Errors
/// Returns the error that stops the writing, or the repetitions that failed
/// after every record was written.
pub(crate) fn finish(
    settings: &Settings,
    records: &[Record],
    err: &mut impl Write,
) -> Result<(), Box<dyn Error>> {
    write_records(&settings.output, records)?;
    if let Some(baseline) = &settings.baseline {
        writeln!(err, "{}", compare(baseline, records))?;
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

#[path = "live_test_support_settings_test.rs"]
mod tests;
