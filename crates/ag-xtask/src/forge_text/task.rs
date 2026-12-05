//! Command-line entry of the live check: argument validation and the wiring
//! of the two steps to their files.

use std::fs;
use std::path::{Path, PathBuf};

use clap::{Args, Subcommand};

use crate::forge_text::confine::{self, Directory, Repository};
use crate::forge_text::corpus::{self, Corpus};
use crate::forge_text::host::{Host, ProcessHost};
use crate::forge_text::observation::Kept;
use crate::forge_text::state::Variant;
use crate::forge_text::{classify, collect, gitlab};
use crate::validation::error_text;

/// The corpus, relative to the repository root.
const CORPUS: &str = "crates/ag-session/tests/contract/forge_text/corpus.json";

/// The directory of the observations, relative to the repository root.
const OBSERVED: &str = "crates/ag-session/tests/contract/forge_text/observed";

/// The cleaned corpus with the stand-in names, in the run directory.
const STANDIN: &str = "cleaned.json";

/// The cleaned corpus with the real names, in the run directory.
const REAL: &str = "cleaned-real.json";

/// The forges the live check runs against.
#[derive(Clone, Copy, Debug, Default, PartialEq, clap::ValueEnum)]
pub(super) enum Forge {
    /// A private throwaway repository, through `gh`.
    #[default]
    Github,
    /// A private throwaway project, through `glab`.
    Gitlab,
}

impl Forge {
    /// The name the forge's corpus filter and observations use.
    fn name(self) -> &'static str {
        match self {
            Self::Github => "github",
            Self::Gitlab => "gitlab",
        }
    }

    fn repository(self, text: &str) -> Result<Repository, String> {
        match self {
            Self::Github => Repository::parse(text),
            Self::Gitlab => Repository::parse_gitlab(text),
        }
    }
}

/// Arguments of `forge-text`.
#[derive(Args)]
pub(crate) struct Options {
    #[command(subcommand)]
    step: Step,
}

/// The steps of the live check.
#[derive(Subcommand)]
enum Step {
    /// Sends the corpus through a private throwaway repository or project and
    /// saves what the forge rendered and did.
    Collect(CollectOptions),
    /// Turns the saved snapshots into the observations the fixture test
    /// reads.
    Classify(ClassifyOptions),
    /// Opens the GitLab merge request the owner edits by hand, or reads the
    /// edit.
    Rich(RichOptions),
}

/// Arguments of `forge-text collect`.
#[derive(Args)]
struct CollectOptions {
    /// Directory holding the run's `cleaned-real.json`, its clones, and its
    /// state files; keep it outside the checkout.
    #[arg(long)]
    dir: PathBuf,
    /// The forge to send to.
    #[arg(long, value_enum, default_value = "github")]
    forge: Forge,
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
    /// The forge whose run is classified.
    #[arg(long, value_enum, default_value = "github")]
    forge: Forge,
    /// The throwaway repository, `owner/name`.
    #[arg(long)]
    repo: String,
    /// Slots of every run, the ones that replace earlier cases last.
    #[arg(long, value_delimiter = ',', required = true)]
    slots: Vec<String>,
    /// Case ids this run observed, when the run sent only those: they replace
    /// their earlier observations and every other case, the facts, and the
    /// versions stay. Only cases whose effects are read from rendered text
    /// qualify.
    #[arg(long, value_delimiter = ',')]
    only: Vec<String>,
}

/// Arguments of `forge-text rich`.
#[derive(Args)]
struct RichOptions {
    /// Directory holding the run's `cleaned-real.json`, its clones, and its
    /// state files.
    #[arg(long)]
    dir: PathBuf,
    /// The throwaway project, `owner/name`.
    #[arg(long)]
    repo: String,
    /// Name of the process whose clone and state the step uses.
    #[arg(long)]
    slot: String,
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
        Step::Rich(options) => rich_step(options, host, root),
    }
}

/// The corpus, kept to the cases that run on `forge`.
fn corpus_of(root: &Path, forge: Forge) -> Result<Corpus, String> {
    Ok(Corpus::load(&root.join(CORPUS))?.for_forge(forge.name()))
}

fn collect_step(options: &CollectOptions, host: &dyn Host, root: &Path) -> Result<(), String> {
    let repository = options.forge.repository(&options.repo)?;
    confine::word("slot", &options.slot, &['-', '_'])?;
    let directory = Directory::open(&options.dir)?;
    let cleaned = corpus::load_cleaned(&directory.join(REAL)?)?;
    let clone = directory.join(&format!("clone-{}", options.slot))?;
    let corpus = corpus_of(root, options.forge)?;
    let state = directory.join(&format!("state-{}.json", options.slot))?;
    match options.forge {
        Forge::Github => collect::collect(
            host,
            &collect::Job {
                cleaned,
                clone,
                corpus,
                only: options.only.clone(),
                repository,
                state,
                suffix: options.suffix.clone(),
                variants: options.variants.clone(),
            },
        ),
        Forge::Gitlab => gitlab::collect(
            host,
            &gitlab::CollectJob {
                cleaned,
                clone,
                corpus,
                only: options.only.clone(),
                repository,
                state,
                suffix: options.suffix.clone(),
                variants: options.variants.clone(),
            },
        ),
    }
}

fn classify_step(options: &ClassifyOptions, host: &dyn Host, root: &Path) -> Result<(), String> {
    let repository = options.forge.repository(&options.repo)?;
    confine::date(&options.date)?;
    let directory = Directory::open(&options.dir)?;
    let mut states = Vec::new();
    for slot in &options.slots {
        confine::word("slot", slot, &['-', '_'])?;
        states.push(directory.join(&format!("state-{slot}.json"))?);
    }
    let corpus = corpus_of(root, options.forge)?;
    let out = root
        .join(OBSERVED)
        .join(format!("{}.json", options.forge.name()));
    let (corpus, kept) = if options.only.is_empty() {
        (corpus, None)
    } else {
        let (corpus, ids) = corpus.only(&options.only)?;
        let previous = fs::read_to_string(&out)
            .map_err(|error| format!("Cannot read {}: {}", out.display(), error_text(error)))?;

        (corpus, Some(Kept { ids, previous }))
    };
    let standin = corpus::load_cleaned(&directory.join(STANDIN)?)?;
    match options.forge {
        Forge::Github => classify::classify(
            host,
            &classify::Job {
                corpus,
                date: options.date.clone(),
                out,
                repository,
                standin,
                states,
                kept,
            },
        ),
        Forge::Gitlab => gitlab::classify(
            host,
            &gitlab::ClassifyJob {
                corpus,
                date: options.date.clone(),
                out,
                repository,
                standin,
                states,
                kept,
            },
        ),
    }
}

fn rich_step(options: &RichOptions, host: &dyn Host, root: &Path) -> Result<(), String> {
    let repository = Repository::parse_gitlab(&options.repo)?;
    confine::word("slot", &options.slot, &['-', '_'])?;
    let directory = Directory::open(&options.dir)?;
    let job = gitlab::RichJob {
        cleaned: corpus::load_cleaned(&directory.join(REAL)?)?,
        clone: directory.join(&format!("clone-{}", options.slot))?,
        corpus: corpus_of(root, Forge::Gitlab)?,
        repository,
        state: directory.join(&format!("state-{}.json", options.slot))?,
    };

    gitlab::rich(host, &job)
}

#[cfg(test)]
#[path = "task_test.rs"]
mod tests;
