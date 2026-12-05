//! What a run saves after every step: its records, and the timelines and
//! workflow runs read once the last merge settled. A run resumes where it
//! stopped, and `classify` reads the saved snapshots.

use std::collections::BTreeMap;
use std::fs;
use std::path::Path;

use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::validation::error_text;

/// The three channels a case is sent through, each in its own pull request.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum Role {
    /// The text is the pull request title, squash merged: the title becomes
    /// the squash commit's subject.
    Title,
    /// The text is the pull request body, squash merged.
    Body,
    /// The text is the message of the pushed commit, rebase merged, which
    /// lands it unchanged.
    Commit,
}

impl Role {
    /// Every role, in the order a case is sent.
    pub(super) const ALL: [Self; 3] = [Self::Title, Self::Body, Self::Commit];

    /// The letter a record stores.
    pub(super) fn code(self) -> &'static str {
        match self {
            Self::Title => "A",
            Self::Body => "B",
            Self::Commit => "C",
        }
    }

    /// The role a stored letter names.
    pub(super) fn parse(code: &str) -> Result<Self, String> {
        Self::ALL
            .into_iter()
            .find(|role| role.code() == code)
            .ok_or_else(|| format!("Unknown role `{code}`"))
    }

    /// The channels a text is read through on GitLab, before the merge and
    /// after it.
    pub(super) fn gitlab_channels(self) -> (&'static str, &'static str) {
        match self {
            Self::Title => ("mr_title", "squash_subject"),
            Self::Body => ("mr_body", "squash_message"),
            Self::Commit => ("commit_message", "commit_message"),
        }
    }

    /// How the pull request is merged.
    pub(super) fn merge_method(self) -> &'static str {
        match self {
            Self::Commit => "rebase",
            Self::Title | Self::Body => "squash",
        }
    }

    /// The channel the text is read through before the merge, and the one
    /// its merge commit is read through after.
    pub(super) fn channels(self) -> (&'static str, &'static str) {
        match self {
            Self::Title => ("pr_title", "squash_subject"),
            Self::Body => ("pr_body", "squash_message"),
            Self::Commit => ("commit_message", "commit_message"),
        }
    }
}

/// What is sent through a case: the cleaned text, or the raw text as the
/// control that proves the input hostile.
#[derive(Clone, Copy, Debug, PartialEq, clap::ValueEnum)]
pub(super) enum Variant {
    /// What the cleaners made of the text.
    Cleaned,
    /// The raw text.
    Control,
}

impl Variant {
    /// Every variant.
    pub(super) const ALL: [Self; 2] = [Self::Cleaned, Self::Control];

    /// The name a record stores.
    pub(super) fn name(self) -> &'static str {
        match self {
            Self::Cleaned => "cleaned",
            Self::Control => "control",
        }
    }
}

/// The texts one variant sends, by channel the host sends them through.
pub(super) type Sent = BTreeMap<String, Option<String>>;

/// Everything a run saves.
#[derive(Default, Deserialize, Serialize)]
pub(super) struct State {
    /// One record per case, variant, and role, by `id:variant:role`.
    pub(super) prs: BTreeMap<String, Record>,
    /// Workflow runs of the repository, read after the last merge.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) runs: Option<Vec<WorkflowRun>>,
    /// Timelines of the two target issues, by issue number.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) timelines: Option<BTreeMap<String, Vec<Value>>>,
}

impl State {
    /// Reads a state file; a missing one is an empty state.
    ///
    /// # Errors
    /// Returns an error when the file exists and cannot be read or parsed.
    pub(super) fn load(path: &Path) -> Result<Self, String> {
        read_state(path)
    }

    /// Writes the state next to `path` and renames it over, so an interrupted
    /// write never leaves half a file.
    ///
    /// # Errors
    /// Returns an error when the file cannot be written.
    pub(super) fn save(&self, path: &Path) -> Result<(), String> {
        write_state(self, path)
    }
}

/// Reads a state file; a missing one is an empty state.
///
/// # Errors
/// Returns an error when the file exists and cannot be read or parsed.
pub(super) fn read_state<Saved: DeserializeOwned + Default>(path: &Path) -> Result<Saved, String> {
    if !path.exists() {
        return Ok(Saved::default());
    }

    serde_json::from_str(&fs::read_to_string(path).map_err(error_text)?).map_err(error_text)
}

/// Writes a state next to `path` and renames it over, so an interrupted write
/// never leaves half a file.
///
/// # Errors
/// Returns an error when the file cannot be written.
pub(super) fn write_state<Saved: Serialize>(state: &Saved, path: &Path) -> Result<(), String> {
    let temporary = path.with_extension("json.tmp");
    fs::write(
        &temporary,
        serde_json::to_string(state).map_err(error_text)?,
    )
    .map_err(error_text)?;

    fs::rename(&temporary, path).map_err(error_text)
}

/// One pull request of a case, in one variant and one role, and how far its
/// run has come.
#[derive(Clone, Default, Deserialize, Serialize)]
pub(super) struct Record {
    /// The branch the commit was pushed to.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) branch: Option<String>,
    /// Whether every step finished.
    #[serde(default)]
    pub(super) done: bool,
    /// The case.
    pub(super) id: String,
    /// The merge, once it happened.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) merge: Option<Merge>,
    /// The pull request's number, once opened.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) number: Option<u64>,
    /// The pushed commit.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) oid: Option<String>,
    /// The commit as GitHub rendered it after the merge.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) post: Option<CommitSnapshot>,
    /// The pull request as GitHub rendered it before the merge.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) pre: Option<PullSnapshot>,
    /// The letter of the record's role.
    pub(super) role: String,
    /// The texts that were sent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) sent: Option<Sent>,
    /// `cleaned` or `control`.
    pub(super) variant: String,
}

impl Record {
    /// A record that no step has touched.
    pub(super) fn new(id: &str, variant: &str, role: Role) -> Self {
        Self {
            id: id.to_string(),
            role: role.code().to_string(),
            variant: variant.to_string(),
            ..Self::default()
        }
    }
}

/// The merge's answer.
#[derive(Clone, Deserialize, Serialize)]
pub(super) struct Merge {
    /// The commit the merge made, or for a rebase merge its last one.
    pub(super) sha: String,
}

/// A list the GraphQL API wraps in `nodes`.
#[derive(Clone, Deserialize, Serialize)]
pub(super) struct Nodes<Item> {
    /// The items.
    pub(super) nodes: Vec<Item>,
}

/// A pull request as GitHub rendered it.
#[derive(Clone, Deserialize, Serialize)]
pub(super) struct PullSnapshot {
    /// The rendered body.
    #[serde(rename = "bodyHTML")]
    pub(super) body_html: String,
    /// The issues the pull request closes.
    #[serde(rename = "closingIssuesReferences")]
    pub(super) closing: Nodes<IssueNumber>,
    /// The pull request's commits.
    pub(super) commits: Nodes<CommitNode>,
    /// Whether the pull request is a draft.
    #[serde(default, rename = "isDraft")]
    pub(super) draft: bool,
    /// The rendered title.
    #[serde(rename = "titleHTML")]
    pub(super) title_html: String,
}

/// An issue a pull request closes.
#[derive(Clone, Deserialize, Serialize)]
pub(super) struct IssueNumber {
    /// The issue's number.
    pub(super) number: u64,
}

/// A commit of a pull request.
#[derive(Clone, Deserialize, Serialize)]
pub(super) struct CommitNode {
    /// The commit.
    pub(super) commit: CommitSnapshot,
}

/// A commit message as GitHub rendered it.
#[derive(Clone, Deserialize, Serialize)]
pub(super) struct CommitSnapshot {
    /// The rendered body.
    #[serde(rename = "messageBodyHTML")]
    pub(super) body_html: String,
    /// The rendered first line.
    #[serde(rename = "messageHeadlineHTML")]
    pub(super) headline_html: String,
}

/// A workflow run of the throwaway repository.
#[derive(Clone, Deserialize, Serialize)]
pub(super) struct WorkflowRun {
    /// The commit the run belongs to.
    pub(super) head_sha: String,
    /// The run's identifier.
    pub(super) id: u64,
}

#[cfg(test)]
#[path = "state_test.rs"]
mod tests;
