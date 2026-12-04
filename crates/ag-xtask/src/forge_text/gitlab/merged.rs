//! The saved states of every run, merged: records a later file replaces, and
//! the notes, closings, and pipelines every run read.

use std::collections::BTreeMap;
use std::path::PathBuf;

use crate::forge_text::gitlab::state::{Closing, Note, Pipeline, Record, Rich, State};

/// The state files of every run, merged.
pub(super) struct Merged {
    /// The closings of the target issues, by identifier.
    pub(super) closings: BTreeMap<u64, Closing>,
    /// The system notes of the targets, by identifier.
    pub(super) notes: BTreeMap<u64, Note>,
    /// The pipelines of the project, by identifier.
    pub(super) pipelines: BTreeMap<u64, Pipeline>,
    /// The records, by key; a key of a later file replaces an earlier one.
    pub(super) records: BTreeMap<String, Record>,
    /// The merge request an owner edited, once one was opened.
    pub(super) rich: Option<Rich>,
    /// The replaced records, whose notes GitLab still shows.
    pub(super) superseded: Vec<Record>,
}

impl Merged {
    /// Reads and merges the state files, in the order given.
    ///
    /// # Errors
    /// Returns an error when a file cannot be read, or when no file holds the
    /// notes, closings, and pipelines, which means a run did not finish.
    pub(super) fn load(paths: &[PathBuf]) -> Result<Self, String> {
        let mut merged = Self {
            closings: BTreeMap::new(),
            notes: BTreeMap::new(),
            pipelines: BTreeMap::new(),
            records: BTreeMap::new(),
            rich: None,
            superseded: Vec::new(),
        };
        let mut collected = false;
        for path in paths {
            let state = State::load(path)?;
            collected |=
                state.notes.is_some() && state.closings.is_some() && state.pipelines.is_some();
            merged.absorb(state);
        }
        if !collected {
            return Err(
                "no state file holds the notes, closings, and pipelines: a run did not finish"
                    .to_string(),
            );
        }

        Ok(merged)
    }

    fn absorb(&mut self, state: State) {
        for (key, record) in state.records {
            if let Some(replaced) = self.records.insert(key, record) {
                self.superseded.push(replaced);
            }
        }
        for closing in state.closings.unwrap_or_default() {
            self.closings.insert(closing.id, closing);
        }
        for note in state.notes.unwrap_or_default().into_values().flatten() {
            self.notes.insert(note.id, note);
        }
        for pipeline in state.pipelines.unwrap_or_default() {
            self.pipelines.insert(pipeline.id, pipeline);
        }
        self.rich = state.rich.or_else(|| self.rich.take());
    }
}

#[cfg(test)]
#[path = "merged_test.rs"]
mod tests;
