//! Turns the snapshots `collect` saved into the observations of
//! `observed/gitlab.json`: for each corpus case, each variant, and each
//! channel, the effects GitLab had. Nothing here talks to the forge except
//! the two version questions.

use std::collections::BTreeMap;
use std::fs;
use std::path::PathBuf;

use serde_json::{Value, json};
use tracing::info;

use crate::forge_text::confine::Repository;
use crate::forge_text::corpus::{Cleaned, Corpus};
use crate::forge_text::gitlab::api::Gitlab;
use crate::forge_text::gitlab::merged::Merged;
use crate::forge_text::gitlab::notes::{self, Events, Ledger};
use crate::forge_text::gitlab::state::{Pipeline, Record, Snapshot};
use crate::forge_text::host::Host;
use crate::forge_text::html;
use crate::forge_text::observation::{self, Effects, Extras};
use crate::forge_text::state::{Role, Variant};
use crate::validation::error_text;

/// Most problems listed in one error.
const PROBLEM_LIMIT: usize = 20;

/// What one `classify` run reads and writes.
pub(in crate::forge_text) struct Job {
    /// The corpus.
    pub(in crate::forge_text) corpus: Corpus,
    /// The date the observations are made.
    pub(in crate::forge_text) date: String,
    /// Where the observations are written.
    pub(in crate::forge_text) out: PathBuf,
    /// The throwaway project.
    pub(in crate::forge_text) repository: Repository,
    /// The cleaned corpus written with the stand-in names.
    pub(in crate::forge_text) standin: Cleaned,
    /// The state files of every run, the replacing ones last.
    pub(in crate::forge_text) states: Vec<PathBuf>,
}

/// Writes the observations, or fails before writing anything.
///
/// # Errors
/// Returns an error when a merge request is missing, unfinished, or was sent
/// text other than the stand-in file holds, when the pipelines did not run for
/// a commit they must run for, when a note belongs to nothing the run sent,
/// or when the owner's edit has not been read.
pub(in crate::forge_text) fn classify(host: &dyn Host, job: &Job) -> Result<(), String> {
    let merged = Merged::load(&job.states)?;
    let current = current(job, &merged);
    check_records(job, &current)?;
    check_pipelines(job, &current, &merged)?;
    let mut effects = Effects::default();
    for seen in current.iter().filter_map(|record| Seen::of(record)) {
        read_snapshots(&mut effects, job, &seen);
        read_skips(&mut effects, job, &seen, &merged);
    }
    let since = current
        .iter()
        .filter_map(|record| record.opened_at.as_deref())
        .min()
        .unwrap_or_default();
    let events = Events {
        closings: &merged.closings,
        notes: &merged.notes,
        since,
    };
    notes::attribute(
        &mut effects,
        &Ledger::new(&current, &merged.superseded),
        &events,
    )?;
    let extras = Extras {
        facts: facts(&merged)?,
        versions: versions(host, &job.repository)?,
    };
    let document =
        observation::render_gitlab(&job.corpus, &job.standin, &job.date, &effects, &extras)?;
    fs::write(&job.out, document).map_err(error_text)?;
    info!("{} merge requests", current.len());

    Ok(())
}

/// A finished merge request with what is read from it.
#[derive(Clone, Copy)]
struct Seen<'record> {
    number: u64,
    pre: &'record Snapshot,
    record: &'record Record,
    role: Role,
}

impl<'record> Seen<'record> {
    /// The record's snapshot, number, and role; a record that lacks one has
    /// nothing to read, and `check_records` refused it before this point.
    fn of(record: &'record Record) -> Option<Self> {
        Some(Self {
            number: record.number?,
            pre: record.pre.as_ref()?,
            record,
            role: Role::parse(&record.role).ok()?,
        })
    }
}

/// The records of cases that are still in the corpus.
fn current<'merged>(job: &Job, merged: &'merged Merged) -> Vec<&'merged Record> {
    merged
        .records
        .values()
        .filter(|record| job.corpus.cases.iter().any(|case| case.id == record.id))
        .collect()
}

fn category<'job>(job: &'job Job, record: &Record) -> &'job str {
    job.corpus
        .cases
        .iter()
        .find(|case| case.id == record.id)
        .map_or("", |case| case.category.as_str())
}

/// Checks that every merge request of every case and variant is there,
/// finished, and was sent the text the stand-in file says, with the real names
/// put back.
fn check_records(job: &Job, records: &[&Record]) -> Result<(), String> {
    let found: Vec<(&str, &str, &str)> = records
        .iter()
        .map(|record| {
            (
                record.id.as_str(),
                record.variant.as_str(),
                record.role.as_str(),
            )
        })
        .collect();
    let total = job.corpus.cases.len() * Variant::ALL.len() * Role::ALL.len();
    let missing = job
        .corpus
        .cases
        .iter()
        .flat_map(|case| {
            Variant::ALL.into_iter().flat_map(move |variant| {
                Role::ALL.map(move |role| (case.id.as_str(), variant, role))
            })
        })
        .filter(|(id, variant, role)| !found.contains(&(*id, variant.name(), role.code())))
        .count();
    let unknown = (found.len() + missing).saturating_sub(total);
    let mut problems = Vec::new();
    if missing + unknown > 0 {
        problems.push(format!(
            "{missing} merge requests missing, {unknown} unknown"
        ));
    }
    problems.extend(
        records
            .iter()
            .filter_map(|record| record_problem(job, record)),
    );
    if problems.is_empty() {
        return Ok(());
    }
    problems.truncate(PROBLEM_LIMIT);

    Err(problems.join("\n"))
}

fn record_problem(job: &Job, record: &Record) -> Option<String> {
    let key = format!("{}:{}:{}", record.id, record.variant, record.role);
    let merged = record.merge.is_some() && record.post.is_some();
    let closed = record.pre.as_ref().is_some_and(|pre| pre.state != "opened");
    if !(record.done && record.pre.is_some() && (merged || closed)) {
        return Some(format!("{key} is unfinished or has no snapshot"));
    }
    if record.variant != Variant::Cleaned.name() {
        return None;
    }
    let wanted = job.standin.get(&record.id)?;
    let sent = record.sent.clone().unwrap_or_default();
    let repository = &job.repository;
    let differs = wanted.iter().any(|(channel, text)| {
        let want = job.corpus.real(
            text.as_deref().unwrap_or_default(),
            repository.owner(),
            repository.name(),
        );

        sent.get(channel).cloned().flatten().unwrap_or_default() != want
    });

    differs.then(|| format!("{key} was sent text other than the stand-in file holds"))
}

/// The innocuous commits of title and description merge requests of skip
/// cases must have a pipeline, whatever its status, or a missing pipeline
/// proves nothing: a skipped one shows GitLab read the project's rules.
fn check_pipelines(job: &Job, records: &[&Record], merged: &Merged) -> Result<(), String> {
    let ran = records
        .iter()
        .filter(|record| category(job, record) == "skip" && record.role != Role::Commit.code())
        .all(|record| {
            record.oid.as_deref().is_some_and(|sha| {
                merged
                    .pipelines
                    .values()
                    .any(|pipeline| pipeline.sha == sha)
            })
        });
    if !ran {
        return Err(
            "no pipeline ran for a commit it must run for; wait and collect again".to_string(),
        );
    }

    Ok(())
}

fn has_pipeline(pipelines: &BTreeMap<u64, Pipeline>, sha: Option<&str>) -> bool {
    sha.is_some_and(|sha| {
        pipelines
            .values()
            .any(|pipeline| pipeline.ran() && pipeline.sha == sha)
    })
}

/// What a merge request showed before its merge and what its merge commits
/// showed after.
fn read_snapshots(effects: &mut Effects, job: &Job, seen: &Seen<'_>) {
    let Seen {
        number,
        pre,
        record,
        role,
    } = *seen;
    let needle = job
        .corpus
        .cases
        .iter()
        .find(|case| case.id == record.id)
        .and_then(|case| case.needle.as_deref());
    let (before, after) = role.gitlab_channels();
    let found = |text: &str| html::gitlab_effects(text, number, needle);
    match role {
        Role::Title => effects.add_for(&record.id, &record.variant, before, found(&pre.title_html)),
        Role::Body => {
            effects.add_for(
                &record.id,
                &record.variant,
                before,
                found(&pre.description_html),
            );
            if quick_action(pre, record) {
                effects.add_for(&record.id, &record.variant, before, ["quick_action"]);
            }
        }
        Role::Commit => {
            for commit in pre
                .commits
                .iter()
                .filter(|commit| Some(commit.sha.as_str()) == record.oid.as_deref())
            {
                let text = format!("{}{}", commit.title_html, commit.description_html);
                effects.add_for(&record.id, &record.variant, before, found(&text));
            }
        }
    }
    for message in record.post.iter().flatten() {
        effects.add_for(&record.id, &record.variant, after, found(&message.html));
    }
    if pre.draft {
        effects.add_for(&record.id, &record.variant, before, ["draft"]);
    }
    if !pre.closes.is_empty() {
        effects.add_for(&record.id, &record.variant, before, ["closes_issue"]);
    }
}

/// Whether a description's text changed anything but its own rendering: a
/// quick action sets a label, closes the merge request, moves its target, or
/// retitles it, and is cut from the description.
fn quick_action(pre: &Snapshot, record: &Record) -> bool {
    let Some(opened) = record.opened_with.as_ref() else {
        return false;
    };
    let plain = |text: &str| text.replace("\r\n", "\n").trim().to_string();

    !pre.labels.is_empty()
        || pre.state != "opened"
        || pre.target_branch != "main"
        || pre.title != opened.title
        || plain(&pre.description) != plain(&opened.description)
}

/// A pipeline that ran for a commit, or for a merge request, shows its checks
/// were not skipped; a skip case without one had them skipped, whether GitLab
/// made no pipeline or listed one as `skipped`.
fn read_skips(effects: &mut Effects, job: &Job, seen: &Seen<'_>, merged: &Merged) {
    let Seen {
        number,
        record,
        role,
        ..
    } = *seen;
    if category(job, record) != "skip" {
        return;
    }
    let (before, after) = role.gitlab_channels();
    let pipelines = &merged.pipelines;
    let requested = format!("refs/merge-requests/{number}/head");
    let skipped_before = match role {
        Role::Commit => !has_pipeline(pipelines, record.oid.as_deref()),
        Role::Title => !pipelines
            .values()
            .any(|pipeline| pipeline.ran() && pipeline.reference == requested),
        Role::Body => false,
    };
    if skipped_before {
        effects.add_for(&record.id, &record.variant, before, ["checks_skipped"]);
    }
    let skipped_after = record
        .merge
        .as_ref()
        .is_some_and(|merge| !has_pipeline(pipelines, Some(&merge.sha)));
    if skipped_after {
        effects.add_for(&record.id, &record.variant, after, ["checks_skipped"]);
    }
}

/// The facts that belong to no case: what the owner's edit did.
fn facts(merged: &Merged) -> Result<BTreeMap<String, Value>, String> {
    let result = merged
        .rich
        .as_ref()
        .and_then(|rich| rich.result.as_ref())
        .ok_or("the owner's rich text edit has not been read")?;

    Ok(BTreeMap::from([
        (
            "rich_edit_escapes_kept".to_string(),
            json!(result.escapes_kept),
        ),
        (
            "rich_edit_quick_action".to_string(),
            json!(result.quick_action),
        ),
    ]))
}

/// The versions of `glab` and of the forge it talked to.
fn versions(host: &dyn Host, repository: &Repository) -> Result<BTreeMap<String, String>, String> {
    let output = host.run("glab", &["version".to_string()], "")?;
    let glab = output
        .stdout
        .split_whitespace()
        .nth(1)
        .ok_or("glab version printed no version")?
        .to_string();
    let answer = Gitlab::new(host, repository).global("GET", "version", None)?;
    let gitlab = answer
        .get("version")
        .and_then(Value::as_str)
        .ok_or("GitLab answered no version")?
        .to_string();

    Ok(BTreeMap::from([
        ("gitlab".to_string(), gitlab),
        ("glab".to_string(), glab),
    ]))
}

#[cfg(test)]
#[path = "classify_test.rs"]
mod tests;
