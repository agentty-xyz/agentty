//! The saved states of every run, merged, and what the target issues'
//! timelines say about which pull request caused what.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::PathBuf;

use serde_json::Value;

use crate::forge_text::observation::Effects;
use crate::forge_text::state::{CommitSnapshot, PullSnapshot, Record, Role, State};
use crate::validation::error_text;

/// Events of the target issues, by issue number and then event key.
pub(super) type Events = BTreeMap<String, BTreeMap<String, Value>>;

/// The state files of every run, merged.
pub(super) struct Merged {
    /// The timelines of the target issues.
    pub(super) events: Events,
    /// The records, by key; a key of a later file replaces an earlier one.
    pub(super) prs: BTreeMap<String, Record>,
    /// The commits some workflow run belongs to.
    pub(super) run_commits: BTreeSet<String>,
    /// The replaced records, whose events the forge still shows.
    pub(super) superseded: Vec<Record>,
}

impl Merged {
    /// Reads and merges the state files, in the order given.
    ///
    /// # Errors
    /// Returns an error when a file cannot be read, or when no file holds the
    /// timelines and workflow runs, which means a run did not finish.
    pub(super) fn load(paths: &[PathBuf]) -> Result<Self, String> {
        let mut merged = Self {
            events: BTreeMap::new(),
            prs: BTreeMap::new(),
            run_commits: BTreeSet::new(),
            superseded: Vec::new(),
        };
        let mut collected = false;
        for path in paths {
            let state: State = serde_json::from_str(&fs::read_to_string(path).map_err(error_text)?)
                .map_err(error_text)?;
            collected |= state.timelines.is_some() && state.runs.is_some();
            merged.absorb(state);
        }
        if !collected {
            return Err(
                "no state file holds the timelines and workflow runs: a run did not finish"
                    .to_string(),
            );
        }

        Ok(merged)
    }

    fn absorb(&mut self, state: State) {
        for (key, record) in state.prs {
            if let Some(replaced) = self.prs.insert(key, record) {
                self.superseded.push(replaced);
            }
        }
        for (issue, timeline) in state.timelines.unwrap_or_default() {
            let events = self.events.entry(issue).or_default();
            for event in timeline {
                events.insert(event_key(&event), event);
            }
        }
        for run in state.runs.unwrap_or_default() {
            self.run_commits.insert(run.head_sha);
        }
    }
}

/// The identifier of an event, or the event itself for one without.
fn event_key(event: &Value) -> String {
    match event.get("id") {
        Some(identifier) if !identifier.is_null() => identifier.to_string(),
        _ => event.to_string(),
    }
}

/// Whether target issue `issue` was closed just before `moment`, replaying its
/// timeline.
pub(super) fn closed_at(events: &Events, issue: &str, moment: &str) -> bool {
    let mut timeline: Vec<&Value> = events
        .get(issue)
        .map_or_else(Vec::new, |events| events.values().collect());
    timeline.sort_by_key(|event| text(event, "created_at"));
    let mut closed = false;
    for event in timeline {
        if text(event, "created_at") >= moment {
            break;
        }
        match text(event, "event") {
            "closed" => closed = true,
            "reopened" => closed = false,
            _ => {}
        }
    }

    closed
}

fn text<'event>(event: &'event Value, field: &str) -> &'event str {
    event.get(field).and_then(Value::as_str).unwrap_or_default()
}

/// A finished pull request of this run, with when it merged.
pub(super) struct Landed<'record> {
    /// The category of the pull request's case.
    pub(super) category: &'record str,
    /// The pull request's merge commit.
    pub(super) merge_sha: &'record str,
    /// When it merged.
    pub(super) merged_at: &'record str,
    /// The pull request's number.
    pub(super) number: u64,
    /// The pushed commit.
    pub(super) oid: &'record str,
    /// The commit as GitHub rendered it after the merge.
    pub(super) post: &'record CommitSnapshot,
    /// The pull request as GitHub rendered it before the merge.
    pub(super) pre: &'record PullSnapshot,
    /// The record.
    pub(super) record: &'record Record,
    /// Its role.
    pub(super) role: Role,
}

impl<'record> Landed<'record> {
    /// Reads a finished record.
    ///
    /// # Errors
    /// Returns an error when the record lacks a step or a merge time.
    pub(super) fn new(
        record: &'record Record,
        category: &'record str,
        merged_at: Option<&'record String>,
    ) -> Result<Self, String> {
        let key = format!("{}:{}:{}", record.id, record.variant, record.role);
        let unfinished = format!("{key} is unfinished or has no snapshot");
        let number = record.number.ok_or(unfinished.as_str())?;
        let merged_at = merged_at.ok_or(format!("pull request {number} did not merge"))?;

        Ok(Self {
            category,
            merge_sha: record
                .merge
                .as_ref()
                .ok_or(unfinished.as_str())?
                .sha
                .as_str(),
            merged_at,
            number,
            oid: record.oid.as_deref().ok_or(unfinished.as_str())?,
            post: record.post.as_ref().ok_or(unfinished.as_str())?,
            pre: record.pre.as_ref().ok_or(unfinished.as_str())?,
            record,
            role: Role::parse(&record.role)?,
        })
    }
}

/// Who owns which pull request, commit, and merge time, so every event of the
/// target issues is attributed to the pull request that caused it.
pub(super) struct Ledger<'record> {
    bodies: Vec<&'record Landed<'record>>,
    by_commit: BTreeMap<&'record str, (&'record Landed<'record>, &'static str)>,
    by_number: BTreeMap<u64, &'record Landed<'record>>,
    old_bodies: bool,
    old_commits: BTreeSet<&'record str>,
    old_numbers: BTreeSet<u64>,
}

impl<'record> Ledger<'record> {
    /// Indexes the pull requests of this run, and the ones it replaced.
    pub(super) fn new(landed: &'record [Landed<'record>], superseded: &'record [Record]) -> Self {
        let mut by_commit = BTreeMap::new();
        for pull in landed {
            if pull.role == Role::Commit {
                by_commit.insert(pull.oid, (pull, "commit_message"));
            }
            by_commit.insert(pull.merge_sha, (pull, pull.role.channels().1));
        }

        Self {
            bodies: landed
                .iter()
                .filter(|pull| pull.role == Role::Body && pull.category == "closing")
                .collect(),
            by_commit,
            by_number: landed.iter().map(|pull| (pull.number, pull)).collect(),
            old_bodies: superseded
                .iter()
                .any(|record| record.role == Role::Body.code() && record.merge.is_some()),
            old_commits: superseded
                .iter()
                .flat_map(|record| {
                    [
                        record.oid.as_deref(),
                        record.merge.as_ref().map(|merge| merge.sha.as_str()),
                    ]
                })
                .flatten()
                .collect(),
            old_numbers: superseded
                .iter()
                .filter_map(|record| record.number)
                .collect(),
        }
    }
}

/// How many events of each kind were attributed.
#[derive(Debug, Default)]
struct Attributed {
    closed: usize,
    cross_referenced: usize,
    referenced: usize,
}

/// An event no pull request owns.
type Unowned = (String, String);

/// Attributes every event of the target issues to a pull request: a cross
/// reference names the pull request it came from; a commit reference or
/// closing names the commit, and a closing with no commit is a pull request
/// body's, made by the merge just before it. Every event belongs to a pull
/// request of this run or to one it replaced.
///
/// # Errors
/// Returns an error when an event belongs to no pull request, or when a kind
/// of event was never seen, which means the run did not exercise it.
pub(super) fn attribute(
    effects: &mut Effects,
    ledger: &Ledger<'_>,
    events: &Events,
) -> Result<(), String> {
    let mut attributed = Attributed::default();
    let mut unowned = Vec::new();
    for event in events.values().flat_map(BTreeMap::values) {
        if let Err(orphan) = attribute_event(effects, ledger, event, &mut attributed) {
            unowned.push(orphan);
        }
    }
    let seen =
        attributed.closed > 0 && attributed.cross_referenced > 0 && attributed.referenced > 0;
    if !unowned.is_empty() || !seen {
        return Err(format!(
            "events no pull request owns: {unowned:?}; attributed: {attributed:?}"
        ));
    }

    Ok(())
}

fn attribute_event(
    effects: &mut Effects,
    ledger: &Ledger<'_>,
    event: &Value,
    attributed: &mut Attributed,
) -> Result<(), Unowned> {
    let kind = text(event, "event");
    let commit = text(event, "commit_id");
    match kind {
        "cross-referenced" => cross_reference(effects, ledger, event, attributed),
        "referenced" | "closed" if !commit.is_empty() => {
            commit_event(effects, ledger, kind, commit, attributed)
        }
        "closed" => body_closing(effects, ledger, event, attributed),
        _ => Ok(()),
    }
}

fn cross_reference(
    effects: &mut Effects,
    ledger: &Ledger<'_>,
    event: &Value,
    attributed: &mut Attributed,
) -> Result<(), Unowned> {
    let number = event
        .pointer("/source/issue/number")
        .and_then(Value::as_u64);
    if let Some(pull) = number.and_then(|number| ledger.by_number.get(&number)) {
        effects.add(pull.record, pull.role.channels().0, ["issue_reference"]);
        attributed.cross_referenced += 1;

        return Ok(());
    }
    match number {
        Some(number) if ledger.old_numbers.contains(&number) => Ok(()),
        _ => Err(("cross-referenced".to_string(), format!("{number:?}"))),
    }
}

fn commit_event(
    effects: &mut Effects,
    ledger: &Ledger<'_>,
    kind: &str,
    commit: &str,
    attributed: &mut Attributed,
) -> Result<(), Unowned> {
    let Some((pull, channel)) = ledger.by_commit.get(commit) else {
        let replaced = ledger.old_commits.contains(commit);

        return if replaced {
            Ok(())
        } else {
            Err((kind.to_string(), commit.chars().take(7).collect()))
        };
    };
    if kind == "referenced" {
        effects.add(pull.record, channel, ["issue_reference"]);
        attributed.referenced += 1;
    } else {
        effects.add(pull.record, channel, ["closes_issue"]);
        attributed.closed += 1;
    }

    Ok(())
}

fn body_closing(
    effects: &mut Effects,
    ledger: &Ledger<'_>,
    event: &Value,
    attributed: &mut Attributed,
) -> Result<(), Unowned> {
    let moment = text(event, "created_at");
    let merged_before = ledger
        .bodies
        .iter()
        .filter(|pull| pull.merged_at <= moment)
        .rev()
        .max_by_key(|pull| pull.merged_at);
    let Some(pull) = merged_before else {
        // A body this run replaced merged before every one it kept.
        return if ledger.old_bodies {
            Ok(())
        } else {
            Err(("closed".to_string(), moment.to_string()))
        };
    };
    effects.add(pull.record, "squash_message", ["closes_issue"]);
    attributed.closed += 1;

    Ok(())
}

#[cfg(test)]
#[path = "timeline_test.rs"]
mod tests;
