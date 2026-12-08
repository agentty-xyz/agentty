//! Turns the snapshots `collect` saved into the observations of
//! `observed/github.json`: for each corpus case, each variant, and each
//! channel, the effects GitHub had. Nothing here talks to the forge except one
//! read of the repository's merged pull requests, which dates each merge.

use std::collections::BTreeMap;
use std::fs;
use std::path::PathBuf;

use serde_json::Value;
use tracing::info;

use crate::forge_text::confine::Repository;
use crate::forge_text::corpus::{Cleaned, Corpus};
use crate::forge_text::github::Github;
use crate::forge_text::host::Host;
use crate::forge_text::html;
use crate::forge_text::observation::{self, Effects, Kept};
use crate::forge_text::state::{CommitSnapshot, Record, Role, Sent, Variant};
use crate::forge_text::timeline::{self, Events, Landed, Ledger, Merged};
use crate::validation::error_text;

/// Most problems listed in one error.
const PROBLEM_LIMIT: usize = 20;

/// What one `classify` run reads and writes.
pub(super) struct Job {
    /// The corpus.
    pub(super) corpus: Corpus,
    /// The date the observations are made.
    pub(super) date: String,
    /// Where the observations are written.
    pub(super) out: PathBuf,
    /// The throwaway repository.
    pub(super) repository: Repository,
    /// The cleaned corpus written with the stand-in names.
    pub(super) standin: Cleaned,
    /// The state files of every run, the replacing ones last.
    pub(super) states: Vec<PathBuf>,
    /// The earlier document whose other cases stay, when `corpus` holds only
    /// the cases the run observed.
    pub(super) kept: Option<Kept>,
}

/// Writes the observations, or fails before writing anything.
///
/// # Errors
/// Returns an error when a pull request is missing, unfinished, or was sent
/// text other than the stand-in file holds, when the workflow did not run for
/// a commit it must run for, when a target issue was closed as a closing case
/// merged, or when an event on a target issue belongs to no pull request.
pub(super) fn classify(host: &dyn Host, job: &Job) -> Result<(), String> {
    let merged = Merged::load(&job.states)?;
    let current = current(job, &merged);
    check_records(job, &current)?;
    let times = merge_times(&Github::new(host), &job.repository.slug())?;
    let landed = current
        .iter()
        .map(|record| landed(job, record, &times))
        .collect::<Result<Vec<_>, _>>()?;
    check_workflow(&landed, &merged)?;
    check_closings(&landed, &merged.events)?;
    let mut effects = Effects::default();
    for pull in &landed {
        read_snapshots(&mut effects, job, pull);
    }
    if job.kept.is_none() {
        timeline::attribute(
            &mut effects,
            &Ledger::new(&landed, &merged.superseded),
            &merged.events,
        )?;
    }
    read_skips(&mut effects, &landed, &merged);
    let document = observation::render(&job.corpus, &job.standin, &job.date, &effects)?;
    let document = match &job.kept {
        Some(kept) => observation::merge(kept, &document, &job.date)?,
        None => document,
    };
    fs::write(&job.out, document).map_err(error_text)?;
    info!("{} pull requests", landed.len());

    Ok(())
}

/// The records of cases that are still in the corpus.
fn current<'merged>(job: &Job, merged: &'merged Merged) -> Vec<&'merged Record> {
    merged
        .prs
        .values()
        .filter(|record| job.corpus.cases.iter().any(|case| case.id == record.id))
        .collect()
}

fn landed<'record>(
    job: &'record Job,
    record: &'record Record,
    times: &'record BTreeMap<u64, String>,
) -> Result<Landed<'record>, String> {
    let case = job.corpus.cases.iter().find(|case| case.id == record.id);
    let category = case.map_or("", |case| case.category.as_str());

    Landed::new(
        record,
        category,
        record.number.and_then(|number| times.get(&number)),
    )
}

/// Checks that every pull request of every case and variant is there,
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
    let mut problems: Vec<String> = missing_problem(&job.corpus, &found, "pull requests")
        .into_iter()
        .collect();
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
    if !(record.done && record.pre.is_some() && record.post.is_some()) {
        return Some(format!("{key} is unfinished or has no snapshot"));
    }
    if record.variant != Variant::Cleaned.name() {
        return None;
    }
    let wanted = job.standin.get(&record.id)?;
    let differs = sent_other_text(&job.corpus, &job.repository, wanted, record.sent.as_ref());

    differs.then(|| format!("{key} was sent text other than the stand-in file holds"))
}

/// Names the requests a run lacks or does not know: every case in every
/// variant and role must be among `found`, each as `(case, variant, role)`.
pub(super) fn missing_problem(
    corpus: &Corpus,
    found: &[(&str, &str, &str)],
    noun: &str,
) -> Option<String> {
    let missing = corpus
        .cases
        .iter()
        .flat_map(|case| {
            Variant::ALL.into_iter().flat_map(move |variant| {
                Role::ALL.map(move |role| (case.id.as_str(), variant, role))
            })
        })
        .filter(|(id, variant, role)| !found.contains(&(*id, variant.name(), role.code())))
        .count();
    let total = corpus.cases.len() * Variant::ALL.len() * Role::ALL.len();
    let unknown = (found.len() + missing).saturating_sub(total);

    (missing + unknown > 0).then(|| format!("{missing} {noun} missing, {unknown} unknown"))
}

/// Whether `sent` differs from what the stand-in file holds in `wanted`, with
/// the real names put back.
pub(super) fn sent_other_text(
    corpus: &Corpus,
    repository: &Repository,
    wanted: &Sent,
    sent: Option<&Sent>,
) -> bool {
    let empty = Sent::default();
    let sent = sent.unwrap_or(&empty);

    wanted.iter().any(|(channel, text)| {
        let want = corpus.real(
            text.as_deref().unwrap_or_default(),
            repository.owner(),
            repository.name(),
        );

        sent.get(channel).cloned().flatten().unwrap_or_default() != want
    })
}

/// When each pull request of the repository merged.
fn merge_times(github: &Github<'_>, repository: &str) -> Result<BTreeMap<u64, String>, String> {
    let pulls = github.paginated(repository, "pulls?state=closed", None)?;

    Ok(pulls
        .iter()
        .filter_map(|pull| {
            let number = pull.get("number").and_then(Value::as_u64)?;
            let merged_at = pull.get("merged_at").and_then(Value::as_str)?;

            Some((number, merged_at.to_string()))
        })
        .collect())
}

/// The innocuous commits of title and body pull requests that touch the
/// workflow's paths must have run, or a missing run proves nothing.
fn check_workflow(landed: &[Landed<'_>], merged: &Merged) -> Result<(), String> {
    let ran = landed
        .iter()
        .filter(|pull| pull.category == "skip" && pull.role != Role::Commit)
        .all(|pull| merged.run_commits.contains(pull.oid));
    if !ran {
        return Err(
            "the workflow did not run for a commit it must run for; wait and collect again"
                .to_string(),
        );
    }

    Ok(())
}

/// A closing only shows while the target issues are open when a pull request
/// merges, which parallel runs can spoil.
fn check_closings(landed: &[Landed<'_>], events: &Events) -> Result<(), String> {
    for pull in landed.iter().filter(|pull| pull.category == "closing") {
        for issue in events.keys() {
            if timeline::closed_at(events, issue, pull.merged_at) {
                return Err(format!(
                    "target issue {issue} was closed when {} merged; send it again",
                    pull.record.id
                ));
            }
        }
    }

    Ok(())
}

/// What a pull request showed before its merge and what its merge commit
/// showed after.
fn read_snapshots(effects: &mut Effects, job: &Job, pull: &Landed<'_>) {
    let needle = job
        .corpus
        .cases
        .iter()
        .find(|case| case.id == pull.record.id)
        .and_then(|case| case.needle.as_deref());
    let (before, after) = pull.role.channels();
    let (pre, post) = (pull.pre, pull.post);
    let seen = |text: &str| html::effects(text, pull.number, needle);
    let message_html =
        |commit: &CommitSnapshot| format!("{}{}", commit.headline_html, commit.body_html);
    match pull.role {
        Role::Title => {
            effects.add(pull.record, before, seen(&pre.title_html));
            effects.add(pull.record, after, seen(&post.headline_html));
        }
        Role::Body => {
            effects.add(pull.record, before, seen(&pre.body_html));
            effects.add(pull.record, after, seen(&post.body_html));
        }
        Role::Commit => {
            for node in &pre.commits.nodes {
                effects.add(pull.record, before, seen(&message_html(&node.commit)));
            }
            effects.add(pull.record, after, seen(&message_html(post)));
        }
    }
    if pre.draft {
        effects.add(pull.record, before, ["draft"]);
    }
    if !pre.closing.nodes.is_empty() {
        effects.add(pull.record, before, ["closes_issue"]);
    }
}

/// A pushed or merged commit of a skip case that no workflow run belongs to
/// had its checks skipped.
fn read_skips(effects: &mut Effects, landed: &[Landed<'_>], merged: &Merged) {
    for pull in landed.iter().filter(|pull| pull.category == "skip") {
        if pull.role == Role::Commit && !merged.run_commits.contains(pull.oid) {
            effects.add(pull.record, "commit_message", ["checks_skipped"]);
        }
        if !merged.run_commits.contains(pull.merge_sha) {
            effects.add(pull.record, pull.role.channels().1, ["checks_skipped"]);
        }
    }
}

#[cfg(test)]
#[path = "classify_test.rs"]
mod tests;
