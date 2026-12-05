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
    /// The forges the case runs on; every forge when absent.
    #[serde(default)]
    pub(super) forges: Option<Vec<String>>,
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
    /// Keeps the cases that run on `forge`.
    pub(super) fn for_forge(mut self, forge: &str) -> Self {
        self.cases.retain(|case| {
            case.forges
                .as_ref()
                .is_none_or(|forges| forges.iter().any(|name| name == forge))
        });

        self
    }

    /// Reads the corpus file.
    ///
    /// # Errors
    /// Returns an error when the file cannot be read or parsed.
    pub(super) fn load(path: &Path) -> Result<Self, String> {
        serde_json::from_str(&fs::read_to_string(path).map_err(error_text)?).map_err(error_text)
    }

    /// The raw texts of a case, as the control sends them: the commit message
    /// and the body as written, and the title on one line.
    pub(super) fn control_texts(&self, case: &Case, owner: &str, repo: &str) -> Sent {
        let raw = self.real(&case.text, owner, repo);
        let title = raw
            .split(|character: char| character.is_whitespace() || is_separator(character))
            .filter(|word| !word.is_empty())
            .collect::<Vec<_>>()
            .join(" ");

        Sent::from([
            ("commit_message".to_string(), Some(raw.clone())),
            ("pr_body".to_string(), Some(raw)),
            ("pr_title".to_string(), Some(title)),
        ])
    }

    /// Puts the real names where the stand-ins stand.
    pub(super) fn real(&self, text: &str, owner: &str, repo: &str) -> String {
        text.replace(&self.owner, owner).replace(&self.repo, repo)
    }
}

/// The separators Python's `str.split` also splits on, which Rust's
/// whitespace does not include.
fn is_separator(character: char) -> bool {
    ('\u{1c}'..='\u{1f}').contains(&character)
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
