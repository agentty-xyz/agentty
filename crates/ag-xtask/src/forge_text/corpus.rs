//! The corpus of hostile inputs and the cleaned texts written for it.

use std::collections::BTreeMap;
use std::fs;
use std::path::Path;

use serde::Deserialize;

use crate::forge_text::state::Sent;
use crate::validation::error_text;

/// The hostile inputs, written with stand-in names a live run replaces.
#[derive(Deserialize)]
pub(super) struct Corpus {
    /// The cases, in the order they are sent and recorded.
    pub(super) cases: Vec<Case>,
    /// The stand-in for the throwaway repository's owner.
    pub(super) owner: String,
    /// The stand-in for the throwaway repository's name.
    pub(super) repo: String,
}

/// One hostile input.
#[derive(Deserialize)]
pub(super) struct Case {
    /// What the case is about; `closing` cases close the target issues and
    /// `skip` cases touch the paths of the workflow.
    pub(super) category: String,
    /// The case's name.
    pub(super) id: String,
    /// Text that must stay visible once rendered.
    pub(super) needle: Option<String>,
    /// The raw text, with the stand-in names.
    pub(super) text: String,
}

/// What the cleaners made of every case's text, by case and channel.
pub(super) type Cleaned = BTreeMap<String, Sent>;

impl Corpus {
    /// Reads the corpus file.
    ///
    /// # Errors
    /// Returns an error when the file cannot be read or parsed.
    pub(super) fn load(path: &Path) -> Result<Self, String> {
        serde_json::from_str(&fs::read_to_string(path).map_err(error_text)?).map_err(error_text)
    }

    /// Puts the real names where the stand-ins stand.
    pub(super) fn real(&self, text: &str, owner: &str, repo: &str) -> String {
        text.replace(&self.owner, owner).replace(&self.repo, repo)
    }
}

/// Reads a cleaned corpus file, as the fixture test writes it.
///
/// # Errors
/// Returns an error when the file cannot be read or parsed.
pub(super) fn load_cleaned(path: &Path) -> Result<Cleaned, String> {
    serde_json::from_str(&fs::read_to_string(path).map_err(error_text)?).map_err(error_text)
}

#[cfg(test)]
#[path = "corpus_test.rs"]
mod tests;
