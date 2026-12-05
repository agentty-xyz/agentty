//! What a GitLab run saves after every step: its records, and the notes,
//! pipelines, and facts read once the last merge settled. A run resumes where
//! it stopped, and `classify` reads the saved snapshots.

use std::collections::BTreeMap;
use std::fs;
use std::path::Path;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::forge_text::state::Sent;
use crate::validation::error_text;

/// Everything a run saves.
#[derive(Default, Deserialize, Serialize)]
pub(super) struct State {
    /// The closings of the target issues, read once the last merge settled.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) closings: Option<Vec<Closing>>,
    /// The target issues' and merge request's system notes, by target, read
    /// once the last merge settled.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) notes: Option<BTreeMap<String, Vec<Note>>>,
    /// The pipelines of the project, read after the last merge.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) pipelines: Option<Vec<Pipeline>>,
    /// One record per case, variant, and role, by `id:variant:role`.
    #[serde(default)]
    pub(super) records: BTreeMap<String, Record>,
    /// The merge request an owner edits by hand.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) rich: Option<Rich>,
}

impl State {
    /// Reads a state file; a missing one is an empty state.
    ///
    /// # Errors
    /// Returns an error when the file exists and cannot be read or parsed.
    pub(super) fn load(path: &Path) -> Result<Self, String> {
        if !path.exists() {
            return Ok(Self::default());
        }

        serde_json::from_str(&fs::read_to_string(path).map_err(error_text)?).map_err(error_text)
    }

    /// Writes the state next to `path` and renames it over, so an interrupted
    /// write never leaves half a file.
    ///
    /// # Errors
    /// Returns an error when the file cannot be written.
    pub(super) fn save(&self, path: &Path) -> Result<(), String> {
        let temporary = path.with_extension("json.tmp");
        fs::write(&temporary, serde_json::to_string(self).map_err(error_text)?)
            .map_err(error_text)?;

        fs::rename(&temporary, path).map_err(error_text)
    }
}

/// One merge request of a case, in one variant and one role, and how far its
/// run has come.
#[derive(Clone, Default, Deserialize, Serialize)]
pub(super) struct Record {
    /// The commit that starts the branch, before the text is pushed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) base: Option<String>,
    /// The branch the commits were pushed to.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) branch: Option<String>,
    /// Whether every step finished.
    #[serde(default)]
    pub(super) done: bool,
    /// The case.
    pub(super) id: String,
    /// The merge, once it happened; a merge request closed by what the text
    /// did is never merged.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) merge: Option<Merge>,
    /// The merge request's number, once opened.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) number: Option<u64>,
    /// The head commit once the text is pushed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) oid: Option<String>,
    /// When the merge request was opened.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) opened_at: Option<String>,
    /// The title and description the merge request was opened with.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) opened_with: Option<Opened>,
    /// The commits of the merge, as GitLab rendered them after it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) post: Option<Vec<Message>>,
    /// The merge request as GitLab rendered it before the merge.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) pre: Option<Snapshot>,
    /// The merge request's identifier, which the closings of an issue name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) request_id: Option<u64>,
    /// The letter of the record's role.
    pub(super) role: String,
    /// The texts that were sent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) sent: Option<Sent>,
    /// `cleaned` or `control`.
    pub(super) variant: String,
}

/// What a merge request is opened with.
#[derive(Clone, Deserialize, Serialize)]
pub(super) struct Opened {
    /// The description.
    pub(super) description: String,
    /// The title.
    pub(super) title: String,
}

/// The merge's answer.
#[derive(Clone, Deserialize, Serialize)]
pub(super) struct Merge {
    /// The merge commit.
    pub(super) sha: String,
    /// The squash commit, when the merge squashed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) squash: Option<String>,
}

/// A commit message a merge wrote, as GitLab rendered it.
#[derive(Clone, Deserialize, Serialize)]
pub(super) struct Message {
    /// The rendered message.
    pub(super) html: String,
    /// The commit.
    pub(super) sha: String,
}

/// A merge request as GitLab showed it before the merge.
#[derive(Clone, Deserialize, Serialize)]
pub(super) struct Snapshot {
    /// The issues the merge request closes.
    pub(super) closes: Vec<u64>,
    /// The commits, as rendered.
    pub(super) commits: Vec<CommitHtml>,
    /// The description as GitLab kept it.
    pub(super) description: String,
    /// The rendered description.
    pub(super) description_html: String,
    /// Whether the merge request is a draft.
    pub(super) draft: bool,
    /// The labels.
    pub(super) labels: Vec<String>,
    /// `opened`, `closed`, or `merged`.
    pub(super) state: String,
    /// The branch it merges into.
    pub(super) target_branch: String,
    /// The title as GitLab kept it.
    pub(super) title: String,
    /// The rendered title.
    pub(super) title_html: String,
}

/// A commit of a merge request, as rendered.
#[derive(Clone, Deserialize, Serialize)]
pub(super) struct CommitHtml {
    /// The rendered description, the message after its first line.
    pub(super) description_html: String,
    /// The commit.
    pub(super) sha: String,
    /// The rendered first line.
    pub(super) title_html: String,
}

/// A system note of a target.
#[derive(Clone, Deserialize, Serialize)]
pub(super) struct Note {
    /// The note's text.
    pub(super) body: String,
    /// When it was written.
    pub(super) created_at: String,
    /// The note's identifier.
    pub(super) id: u64,
}

impl Note {
    /// Reads the notes of an API answer, system notes only.
    pub(super) fn system(notes: &[Value]) -> Vec<Self> {
        notes
            .iter()
            .filter(|note| note.get("system").and_then(Value::as_bool) == Some(true))
            .filter_map(|note| serde_json::from_value(note.clone()).ok())
            .collect()
    }
}

/// A closing of a target issue.
#[derive(Clone, Deserialize, Serialize)]
pub(super) struct Closing {
    /// When the issue was closed.
    pub(super) created_at: String,
    /// The event's identifier.
    pub(super) id: u64,
    /// The commit that closed it, when one did.
    #[serde(default)]
    pub(super) source_commit: Option<String>,
    /// The merge request that closed it, by identifier, when one did.
    #[serde(default)]
    pub(super) source_merge_request_id: Option<u64>,
}

impl Closing {
    /// Reads the state events of an API answer, closings only.
    pub(super) fn of(events: &[Value]) -> Vec<Self> {
        events
            .iter()
            .filter(|event| event.get("state").and_then(Value::as_str) == Some("closed"))
            .filter_map(|event| serde_json::from_value(event.clone()).ok())
            .collect()
    }
}

/// A pipeline of the project.
#[derive(Clone, Deserialize, Serialize)]
pub(super) struct Pipeline {
    /// The pipeline's identifier.
    pub(super) id: u64,
    /// The ref it ran for.
    #[serde(rename = "ref")]
    pub(super) reference: String,
    /// The commit it ran for.
    pub(super) sha: String,
    /// Its status; GitLab lists a pipeline it skipped as `skipped`.
    pub(super) status: String,
}

impl Pipeline {
    /// Whether the pipeline ran checks, which a `skipped` one did not.
    pub(super) fn ran(&self) -> bool {
        self.status != "skipped"
    }
}

/// The merge request an owner edits in the rich text editor.
#[derive(Clone, Deserialize, Serialize)]
pub(super) struct Rich {
    /// The description as saved before the edit.
    pub(super) before: Snapshot,
    /// The merge request's number.
    pub(super) number: u64,
    /// What the edit did, once it was read.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) result: Option<RichResult>,
}

/// What an owner's edit did.
#[derive(Clone, Deserialize, Serialize)]
pub(super) struct RichResult {
    /// Whether every escaped line-leading slash survived the edit.
    pub(super) escapes_kept: bool,
    /// Whether a quick action ran when the edit was saved.
    pub(super) quick_action: bool,
}

#[cfg(test)]
#[path = "state_test.rs"]
mod tests;
