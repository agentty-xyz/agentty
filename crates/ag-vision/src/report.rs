//! What a program says about a review: what of the repository it read, why
//! it failed, and why a pull request gets none. Every report says whether
//! the review ran, never whether the code is good.
//!
//! The program passes the name it reviews under, as its check shows it, and
//! may pass a [`Notice`] that every submitted or failed report carries, such
//! as what the model's provider may do with what it reads. A skipped report
//! ends with [`NOTHING_SENT`] instead.

use crate::agent::Failure;

/// The sentence a report of a pull request no model read ends with.
pub const NOTHING_SENT: &str = "No code was sent to a model.";

/// What of the repository a review read.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ContextScope {
    /// The whole tree of the head commit.
    Repository,
    /// The diff and the files the pull request changes.
    ChangedFiles,
    /// The diff alone: the program could not read the repository's files.
    DiffOnly,
}

impl ContextScope {
    /// Every scope, from the widest to the narrowest.
    pub const ALL: [Self; 3] = [Self::Repository, Self::ChangedFiles, Self::DiffOnly];

    /// Returns the sentence a review and its report add, if any, for a
    /// program named `name`.
    pub fn note(self, name: &str) -> Option<String> {
        match self {
            Self::Repository => None,
            Self::ChangedFiles => Some(
                "The repository is too large to read whole, so the review read the diff and the \
                 changed files only."
                    .to_owned(),
            ),
            Self::DiffOnly => Some(format!(
                "{name} could not read the repository's files, so the review read the diff only."
            )),
        }
    }
}

/// A sentence the program adds to every review and to every submitted or
/// failed report.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Notice {
    label: String,
    text: String,
}

impl Notice {
    /// Returns the notice `text`, which a review body leads with as
    /// `**label:** text`.
    pub fn new(label: impl Into<String>, text: impl Into<String>) -> Self {
        Self {
            label: label.into(),
            text: text.into(),
        }
    }

    /// Returns the notice as a review body leads with it.
    pub(crate) fn lead(&self) -> String {
        format!("**{}:** {}", self.label, self.text)
    }
}

/// Why a pull request gets no review, with the figures its report names.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Skip {
    /// A bot opened the pull request.
    BotAuthor,
    /// The pull request is a draft.
    Draft,
    /// The diff is larger than the program reviews.
    DiffTooLarge {
        /// The diff's size.
        bytes: u64,
        /// The largest diff the program reviews.
        limit: u64,
    },
    /// The pull request was closed before its review started.
    Closed,
    /// The pull request's head lives in a fork, or in a repository that no
    /// longer exists.
    Fork,
    /// GitHub does not render the diff because it is too large.
    DiffNotRendered,
}

impl Skip {
    /// Returns the sentence that says why, for a program named `name`.
    pub fn summary(self, name: &str) -> String {
        match self {
            Self::BotAuthor => format!("{name} does not review pull requests a bot opened."),
            Self::Draft => format!("{name} does not review draft pull requests."),
            Self::DiffTooLarge { bytes, limit } => {
                format!("The diff is {bytes} bytes, more than the {limit} bytes {name} reviews.")
            }
            Self::Closed => "The pull request was closed before its review started.".to_owned(),
            Self::Fork => format!("{name} does not review pull requests from forks."),
            Self::DiffNotRendered => {
                format!("GitHub does not render a diff this large, so {name} does not review it.")
            }
        }
    }
}

/// How a review ended.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Outcome {
    /// The review was submitted, having read `scope`.
    Submitted {
        /// What of the repository the review read.
        scope: ContextScope,
    },
    /// The review could not be finished.
    Failed(Failure),
    /// The pull request gets no review.
    Skipped(Skip),
}

impl Outcome {
    /// Returns the report's title.
    pub fn title(self) -> &'static str {
        match self {
            Self::Submitted { .. } => "Review submitted",
            Self::Failed(_) => "Review failed",
            Self::Skipped(_) => "Review skipped",
        }
    }

    /// Returns the report's summary for a program named `name`. A submitted
    /// or failed report ends with `notice`; a skipped one ends with
    /// [`NOTHING_SENT`].
    pub fn summary(self, name: &str, notice: Option<&Notice>) -> String {
        let notice = notice.map(|notice| notice.text.as_str());
        let sentences = match self {
            Self::Submitted { scope } => [
                Some(format!("{name} submitted its review.")),
                scope.note(name),
                notice.map(str::to_owned),
            ],
            Self::Failed(failure) => [
                Some(failure_summary(failure, name)),
                None,
                notice.map(str::to_owned),
            ],
            Self::Skipped(skip) => [
                Some(skip.summary(name)),
                Some(NOTHING_SENT.to_owned()),
                None,
            ],
        };

        sentences
            .into_iter()
            .flatten()
            .collect::<Vec<_>>()
            .join(" ")
    }
}

/// Returns the sentence that says why a review failed, for a program named
/// `name`.
pub fn failure_summary(failure: Failure, name: &str) -> String {
    match failure {
        Failure::Github => {
            format!("A GitHub request failed, so {name} could not finish the review.")
        }
        Failure::Storage => format!("{name} could not use its own storage."),
        Failure::Model => "The model request failed.".to_owned(),
        Failure::InvalidOutput => "The model did not return a valid review.".to_owned(),
        Failure::CostLimit => "The review reached its cost limit before it finished.".to_owned(),
        Failure::TurnLimit => {
            "The review reached its limit of model turns before it finished.".to_owned()
        }
        Failure::TimeLimit => "The review ran out of time.".to_owned(),
        Failure::ContextLimit => "The review did not fit the model's context budget.".to_owned(),
    }
}

#[cfg(test)]
#[path = "report_test.rs"]
mod tests;
