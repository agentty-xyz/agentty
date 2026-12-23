//! What all runs of this machine used, by task: finds their files, counts each
//! response once, and leaves out what belongs to no single task.

use std::collections::{BTreeMap, HashSet};
use std::ffi::OsStr;
use std::fs::{self, File};
use std::io::{self, BufReader};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use ag_sync_types::usage::{Basis, Figures, UsageReport};
use sha2::{Digest, Sha256};

use crate::attribution::Attribution;
use crate::record::{self, Kind, Response, Run};

/// What the reports name as the program that counted.
const MEASURED_BY: &str = env!("CARGO_PKG_NAME");
/// The bytes of a run's hash that name its source: enough that two never meet.
const SOURCE_BYTES: usize = 16;

/// What to report, and what is left out.
#[derive(Debug, Default)]
pub(crate) struct Collection {
    /// The runs that belong to no single task.
    pub(crate) left_out: Vec<LeftOut>,
    /// The reports of each task.
    pub(crate) reports: BTreeMap<u64, Vec<UsageReport>>,
    /// The files whose runs cannot be counted, relative to the folder, with
    /// the reason.
    pub(crate) unreadable: Vec<(PathBuf, String)>,
    /// The sources that an earlier report may have put on a task, though
    /// their run no longer belongs to it or other runs count its responses.
    pub(crate) withdrawn: Vec<(u64, String)>,
}

/// A run that belongs to no single task.
#[derive(Debug)]
pub(crate) struct LeftOut {
    /// Why.
    pub(crate) attribution: Attribution,
    /// What it used.
    pub(crate) figures: Figures,
    /// Which kind of run it is.
    pub(crate) kind: Kind,
}

/// A run's file, read.
struct Found {
    /// When the file was created, in Unix epoch milliseconds.
    created_ms: u64,
    file: PathBuf,
    id: String,
    kind: Kind,
    run: Run,
}

impl Collection {
    /// Collects the runs under the folder `records` for reports to the
    /// project with the key `project`, of the runs active since `since_ms`.
    ///
    /// Older runs are read as well: a run copied from one repeats its
    /// responses, which count for the run whose file was created first. When
    /// an active run shares responses with an older one, the older one is
    /// collected too, so that a report made before the two were told apart is
    /// replaced or withdrawn.
    ///
    /// # Errors
    ///
    /// Returns an error when a folder cannot be listed.
    pub(crate) fn read(records: &Path, project: &str, since_ms: u64) -> io::Result<Self> {
        let mut collection = Self::default();
        let found = collection.find(records, since_ms)?;
        collection.count(found, project, since_ms);

        Ok(collection)
    }

    /// Reads the runs under the folder `records`, and notes the files changed
    /// since `since_ms` that cannot be read.
    fn find(&mut self, records: &Path, since_ms: u64) -> io::Result<Vec<Found>> {
        let mut files = Vec::new();
        list(records, &mut files)?;
        files.sort();
        let mut found = Vec::new();
        for file in files {
            let stem = file.file_stem().and_then(OsStr::to_str);
            let Some((kind, id)) = stem.and_then(Kind::of) else {
                continue;
            };
            let id = id.to_owned();
            let read = File::open(&file)
                .map_err(record::Unreadable::from)
                .and_then(|open| record::read(BufReader::new(open)));
            let metadata = fs::metadata(&file);
            let file = file.strip_prefix(records).unwrap_or(&file).to_owned();
            match read {
                Ok(run) => found.push(Found {
                    created_ms: epoch_ms(metadata.and_then(|metadata| metadata.created())),
                    file,
                    id,
                    kind,
                    run,
                }),
                Err(reason)
                    if epoch_ms(metadata.and_then(|metadata| metadata.modified())) >= since_ms =>
                {
                    self.unreadable.push((file, reason.to_string()));
                }
                Err(_) => {}
            }
        }

        Ok(found)
    }

    /// Counts each response of `found` for one run, and adds the runs active
    /// since `since_ms` with those that share a response with one of them.
    fn count(&mut self, mut found: Vec<Found>, project: &str, since_ms: u64) {
        // A later copy cannot come before its original by the creation time.
        // The rest only settles ties, where the file system tells no time.
        found.sort_by(|left, right| {
            let key = |found: &Found| (found.created_ms, found.run.start_ms, found.kind);

            key(left)
                .cmp(&key(right))
                .then_with(|| left.id.cmp(&right.id))
        });
        let is_active = |found: &Found| found.run.last_ms >= since_ms;
        let active: HashSet<&str> = found
            .iter()
            .filter(|found| is_active(found))
            .flat_map(|found| &found.run.responses)
            .map(|response| response.id.as_str())
            .collect();
        let mut counted = HashSet::new();
        for found in &found {
            let mut models: BTreeMap<&str, Vec<&Response>> = BTreeMap::new();
            let mut is_shared = false;
            for response in &found.run.responses {
                let responses = models.entry(&response.model).or_default();
                if counted.insert(response.id.as_str()) {
                    responses.push(response);
                }
                is_shared |= active.contains(response.id.as_str());
            }
            if is_active(found) || is_shared {
                self.add(found, &models, project);
            }
        }
    }

    /// Adds a run with the responses that count for it, by model. A model
    /// without any is one whose responses all count for other runs.
    fn add(&mut self, found: &Found, models: &BTreeMap<&str, Vec<&Response>>, project: &str) {
        let mut reports = Vec::new();
        let mut lost = Vec::new();
        for (model, responses) in models {
            let source = source(&found.id, model);
            if responses.is_empty() {
                lost.push(source);

                continue;
            }
            let report = UsageReport {
                as_of_ms: Some(found.run.last_ms),
                basis: Some(Basis::Measured),
                figures: figures(responses),
                label: Some(found.kind.as_str().to_owned()),
                measured_by: Some(MEASURED_BY.to_owned()),
                model: Some((*model).to_owned()),
                source,
            };
            if let Err(reason) = report.check() {
                self.unreadable.push((found.file.clone(), reason));

                return;
            }
            reports.push(report);
        }
        let attribution = Attribution::of(&found.run, project);
        for task in attribution.outgrown(&found.run, project) {
            let sources = reports.iter().map(|report| &report.source).chain(&lost);
            self.withdrawn
                .extend(sources.map(|source| (task, source.clone())));
        }
        if let Attribution::Task(task) = attribution {
            self.withdrawn
                .extend(lost.into_iter().map(|source| (task, source)));
            if !reports.is_empty() {
                self.reports.entry(task).or_default().extend(reports);
            }
        } else if !reports.is_empty() {
            self.left_out.push(LeftOut {
                attribution,
                figures: add_up(reports.iter().map(|report| &report.figures)),
                kind: found.kind,
            });
        }
    }
}

/// Returns the sum of `figures`. A figure that none of them knows stays
/// unknown.
pub(crate) fn add_up<'figures>(figures: impl Iterator<Item = &'figures Figures>) -> Figures {
    let sum = |left: Option<u64>, right: Option<u64>| {
        left.map_or(right, |left| {
            Some(left.saturating_add(right.unwrap_or_default()))
        })
    };

    figures.fold(Figures::default(), |total, figures| Figures {
        active_seconds: sum(total.active_seconds, figures.active_seconds),
        cached_input_tokens: sum(total.cached_input_tokens, figures.cached_input_tokens),
        input_tokens: sum(total.input_tokens, figures.input_tokens),
        output_tokens: sum(total.output_tokens, figures.output_tokens),
        ..Figures::default()
    })
}

/// Returns what `responses` used. Processor time and memory stay unknown,
/// because the records do not hold them.
fn figures(responses: &[&Response]) -> Figures {
    let sum = |tokens: fn(&Response) -> u64| {
        responses.iter().fold(0_u64, |total, response| {
            total.saturating_add(tokens(response))
        })
    };
    let cached = sum(|response| response.tokens.cached);
    let written = sum(|response| response.tokens.cache_written);
    let input = sum(|response| response.tokens.input);
    let work: Vec<(u64, u64)> = responses
        .iter()
        .flat_map(|response| response.work.iter().copied())
        .collect();

    Figures {
        active_seconds: (!work.is_empty()).then(|| covered_ms(work) / 1_000),
        cached_input_tokens: Some(cached),
        input_tokens: Some(input.saturating_add(written).saturating_add(cached)),
        output_tokens: Some(sum(|response| response.tokens.output)),
        ..Figures::default()
    }
}

/// Returns the time that `spans` cover, counting where they overlap once.
fn covered_ms(mut spans: Vec<(u64, u64)>) -> u64 {
    spans.sort_unstable();
    let mut covered = 0;
    let mut reached = 0;
    for (start, end) in spans {
        covered += end.saturating_sub(start.max(reached));
        reached = reached.max(end);
    }

    covered
}

/// Returns the source of what the run `id` used with `model`: a hash, which
/// is the same each time and tells nothing about the run. A report is about
/// one model, so a run that used two has two sources.
fn source(id: &str, model: &str) -> String {
    let hash = Sha256::digest(format!("{id}\n{model}"));

    format!("run-{}", hex::encode(&hash[..SOURCE_BYTES]))
}

/// Appends the record files under `folder` to `files`.
fn list(folder: &Path, files: &mut Vec<PathBuf>) -> io::Result<()> {
    for entry in fs::read_dir(folder)? {
        let entry = entry?;
        let path = entry.path();
        if entry.file_type()?.is_dir() {
            list(&path, files)?;
        } else if path
            .extension()
            .is_some_and(|extension| extension == "jsonl")
        {
            files.push(path);
        }
    }

    Ok(())
}

/// Returns `time` in Unix epoch milliseconds, or the largest time when the
/// file system does not tell it.
fn epoch_ms(time: io::Result<SystemTime>) -> u64 {
    time.ok()
        .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
        .and_then(|elapsed| u64::try_from(elapsed.as_millis()).ok())
        .unwrap_or(u64::MAX)
}

#[cfg(test)]
#[path = "collection_test.rs"]
mod tests;
