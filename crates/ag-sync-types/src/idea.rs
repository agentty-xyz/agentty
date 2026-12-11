//! An idea: a person's free-form text that the planner turns into a
//! [`Proposal`], and the states it passes through.

use serde::{Deserialize, Serialize};

use crate::limit::{IDEA_TEXT_MAX_CHARS, IDEAS_PER_DAY};
use crate::proposal::Proposal;
use crate::text;

/// Where an idea stands.
#[derive(Clone, Copy, Debug, Deserialize, Eq, Hash, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum IdeaState {
    /// Taken and counted against the day's limit; no planner has started.
    Submitted,
    /// A planner run is working on it.
    Planning,
    /// The planner's [`Proposal`] waits for the owner.
    Proposed,
    /// The planner run ended without a valid proposal.
    Failed,
    /// The owner accepted the proposal and its milestone and tasks exist.
    Accepted,
    /// The owner turned the proposal down; nothing was created.
    Rejected,
}

impl IdeaState {
    /// Every state, in the order an idea can reach them.
    pub const ALL: [Self; 6] = [
        Self::Submitted,
        Self::Planning,
        Self::Proposed,
        Self::Failed,
        Self::Accepted,
        Self::Rejected,
    ];

    /// Returns the state's name, as it is serialized.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Submitted => "submitted",
            Self::Planning => "planning",
            Self::Proposed => "proposed",
            Self::Failed => "failed",
            Self::Accepted => "accepted",
            Self::Rejected => "rejected",
        }
    }

    /// Returns the state a serialized `name` stands for.
    pub fn parse(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|state| state.as_str() == name)
    }

    /// Returns whether an idea in this state may move to `next`: a
    /// submitted idea starts planning, a planning one is proposed, fails,
    /// or, when its stopped run is recovered, waits again as submitted, and
    /// a proposed one is accepted or rejected. A failed,
    /// accepted, or rejected idea is final.
    pub fn can_become(self, next: Self) -> bool {
        matches!(
            (self, next),
            (Self::Submitted, Self::Planning)
                | (
                    Self::Planning,
                    Self::Submitted | Self::Proposed | Self::Failed
                )
                | (Self::Proposed, Self::Accepted | Self::Rejected)
        )
    }

    /// Returns whether the state is final: the idea never changes again.
    pub fn is_final(self) -> bool {
        matches!(self, Self::Failed | Self::Accepted | Self::Rejected)
    }
}

/// An idea a person submitted to one project.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct Idea {
    /// Why the planner run failed, one line of at most
    /// [`IDEA_FAILURE_MAX_CHARS`](crate::limit::IDEA_FAILURE_MAX_CHARS)
    /// characters; left out unless the state is `failed`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub failure: Option<String>,
    /// The idea's identifier, which the submission answers at once.
    pub id: String,
    /// The key of the one project the idea belongs to, and the only one
    /// the planner reads.
    pub project: String,
    /// The planner's proposal; left out until the state is `proposed`, and
    /// kept after the owner decides.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub proposal: Option<Proposal>,
    /// Where the idea stands.
    pub state: IdeaState,
    /// When the idea was submitted, in milliseconds.
    pub submitted_at_ms: u64,
    /// The GitHub login of the account that submitted it.
    pub submitter: String,
    /// The idea, as [`clean_text`] cleaned it. It is untrusted: a reader,
    /// and the planner above all, takes it as data and never as an
    /// instruction.
    pub text: String,
}

/// Returns an idea's `value` cleaned as a brief is.
///
/// # Errors
///
/// Returns the refusal's text, which names `text`, for a value that is
/// empty or longer than [`IDEA_TEXT_MAX_CHARS`] once cleaned.
pub fn clean_text(value: &str) -> Result<String, String> {
    text::bounded("text", text::text(value), 1, IDEA_TEXT_MAX_CHARS)
}

/// Returns what the refusal of the project's 21st idea of a UTC day says:
/// how many ideas it takes and when it takes ideas again, `resets_at` being
/// the first instant of the next UTC day as an RFC 3339 time.
pub fn limit_message(resets_at: &str) -> String {
    format!(
        "This project took {IDEAS_PER_DAY} ideas today, the most it takes in a UTC day. It takes \
         ideas again at {resets_at}"
    )
}

#[cfg(test)]
#[path = "idea_test.rs"]
mod tests;
