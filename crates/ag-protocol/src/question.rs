//! Clarification question model shared across domain, UI, and protocol code.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use super::schema::without_own_description;

/// One extracted question with predefined answer choices.
///
/// The UI, persistence, and structured agent protocol all use this as the
/// canonical clarification question representation.
///
/// The schema describes its two fields and not the object, which the
/// field holding the questions already introduces.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[schemars(transform = without_own_description)]
pub struct QuestionItem {
    /// Predefined answer choices the user can select from.
    #[serde(default)]
    #[schemars(
        description = "1-3 likely answers the user can pick, recommended first; no deferral or \
                       non-answer choices."
    )]
    pub options: Vec<String>,
    /// The clarification question text.
    #[schemars(
        description = "One specific, actionable question in Markdown, about a single decision."
    )]
    pub text: String,
}

impl QuestionItem {
    /// Most answer options one question may offer. The contract asks for
    /// one to three; the bound leaves room for a model that offers a few
    /// more and rejects a runaway list.
    pub const MAX_OPTIONS: usize = 5;
    /// Most characters one answer option may hold: a choice the user picks
    /// from a list, with room for a clause of rationale.
    pub const MAX_OPTION_CHARS: usize = 300;
    /// Most characters the question text may hold. A question is a prompt
    /// the user reads in the question panel, not a document, so the bound
    /// is a generous few paragraphs.
    pub const MAX_TEXT_CHARS: usize = 2000;

    /// Constructs one clarification question without predefined answer
    /// options.
    pub fn new(text: impl Into<String>) -> Self {
        Self {
            options: Vec::new(),
            text: text.into(),
        }
    }

    /// Constructs one clarification question with predefined answer options.
    pub fn with_options(text: impl Into<String>, options: Vec<String>) -> Self {
        Self {
            options,
            text: text.into(),
        }
    }
}

#[cfg(test)]
#[path = "question_test.rs"]
mod tests;
