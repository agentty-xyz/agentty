//! Command-line entry of the live check: argument validation and the wiring
//! of the two steps to their files.

use std::path::{Path, PathBuf};

use clap::{Args, Subcommand};

use crate::forge_text::confine::{self, Directory, Repository};
use crate::forge_text::corpus::{self, Corpus};
use crate::forge_text::host::{Host, ProcessHost};
use crate::forge_text::state::Variant;
use crate::forge_text::{classify, collect};

/// The corpus, relative to the repository root.
const CORPUS: &str = "crates/ag-session/tests/contract/forge_text/corpus.json";

/// The observations, relative to the repository root.
const OBSERVED: &str = "crates/ag-session/tests/contract/forge_text/observed/github.json";

/// The cleaned corpus with the stand-in names, in the run directory.
const STANDIN: &str = "cleaned.json";

/// The cleaned corpus with the real names, in the run directory.
const REAL: &str = "cleaned-real.json";

/// Arguments of `forge-text`.
#[derive(Args)]
pub(crate) struct Options {
    #[command(subcommand)]
    step: Step,
}

/// The steps of the live check.
#[derive(Subcommand)]
enum Step {
    /// Sends the corpus through a private throwaway repository and saves
    /// what GitHub rendered and did.
    Collect(CollectOptions),
    /// Turns the saved snapshots into the observations the fixture test
    /// reads.
    Classify(ClassifyOptions),
}

/// Arguments of `forge-text collect`.
#[derive(Args)]
struct CollectOptions {
    /// Directory holding the run's `cleaned-real.json`, its clones, and its
    /// state files; keep it outside the checkout.
    #[arg(long)]
    dir: PathBuf,
    /// Case ids to send; all when omitted. Runs that go at once need
    /// disjoint lists.
    #[arg(long, value_delimiter = ',')]
    only: Vec<String>,
    /// The throwaway repository, `owner/name`.
    #[arg(long)]
    repo: String,
    /// Name of this process: its clone of the repository is `clone-<slot>`,
    /// whose `origin` is the repository, and its state `state-<slot>.json`.
    #[arg(long)]
    slot: String,
    /// Added to branch names, to send a case again.
    #[arg(long, default_value = "")]
    suffix: String,
    /// Variants to send.
    #[arg(long, value_delimiter = ',', default_values = ["cleaned", "control"])]
    variants: Vec<Variant>,
}

/// Arguments of `forge-text classify`.
#[derive(Args)]
struct ClassifyOptions {
    /// Date of the observations, `YYYY-MM-DD`.
    #[arg(long)]
    date: String,
    /// Directory holding the run's `cleaned.json`, written with the stand-in
    /// names, and its state files.
    #[arg(long)]
    dir: PathBuf,
    /// The throwaway repository, `owner/name`.
    #[arg(long)]
    repo: String,
    /// Slots of every run, the ones that replace earlier cases last.
    #[arg(long, value_delimiter = ',', required = true)]
    slots: Vec<String>,
}

/// Runs one step of the live check from the repository root.
///
/// # Errors
/// Returns an error for an invalid argument, an unreadable input, a step that
/// keeps failing, or observations that cannot be trusted.
pub(crate) fn run(options: &Options) -> Result<(), String> {
    execute(options, &ProcessHost, Path::new("."))
}

fn execute(options: &Options, host: &dyn Host, root: &Path) -> Result<(), String> {
    match &options.step {
        Step::Collect(options) => collect_step(options, host, root),
        Step::Classify(options) => classify_step(options, host, root),
    }
}

fn collect_step(options: &CollectOptions, host: &dyn Host, root: &Path) -> Result<(), String> {
    let repository = Repository::parse(&options.repo)?;
    confine::word("slot", &options.slot, &['-', '_'])?;
    let directory = Directory::open(&options.dir)?;
    let job = collect::Job {
        cleaned: corpus::load_cleaned(&directory.join(REAL)?)?,
        clone: directory.join(&format!("clone-{}", options.slot))?,
        corpus: Corpus::load(&root.join(CORPUS))?,
        only: options.only.clone(),
        repository,
        state: directory.join(&format!("state-{}.json", options.slot))?,
        suffix: options.suffix.clone(),
        variants: options.variants.clone(),
    };

    collect::collect(host, &job)
}

fn classify_step(options: &ClassifyOptions, host: &dyn Host, root: &Path) -> Result<(), String> {
    let repository = Repository::parse(&options.repo)?;
    confine::date(&options.date)?;
    let directory = Directory::open(&options.dir)?;
    let mut states = Vec::new();
    for slot in &options.slots {
        confine::word("slot", slot, &['-', '_'])?;
        states.push(directory.join(&format!("state-{slot}.json"))?);
    }
    let job = classify::Job {
        corpus: Corpus::load(&root.join(CORPUS))?,
        date: options.date.clone(),
        out: root.join(OBSERVED),
        repository,
        standin: corpus::load_cleaned(&directory.join(STANDIN)?)?,
        states,
    };

    classify::classify(host, &job)
}

#[cfg(test)]
#[path = "task_test.rs"]
mod tests;
