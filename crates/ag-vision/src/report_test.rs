//! Unit tests for what a program says about a review.

use crate::agent::Failure;
use crate::report::{ContextScope, NOTHING_SENT, Notice, Outcome, Skip, failure_summary};

/// The name the program reviews under: any name but `Vision`, so a sentence
/// that still names `Vision` itself fails.
const NAME: &str = "Reviewer";

/// The sentence a data-use notice adds.
const NOTICE: &str = "The model's provider may keep what the review sends it.";

fn notice() -> Notice {
    Notice::new("Data notice", NOTICE)
}

#[test]
fn notes_what_a_narrower_scope_read_under_the_programs_name() {
    // Arrange
    let scopes = ContextScope::ALL;

    // Act
    let notes = scopes.map(|scope| scope.note("Reviewer"));

    // Assert
    assert_eq!(
        notes,
        [
            None,
            Some(
                "The repository is too large to read whole, so the review read the diff and the \
                 changed files only."
                    .to_owned()
            ),
            Some(
                "Reviewer could not read the repository's files, so the review read the diff only."
                    .to_owned()
            ),
        ]
    );
}

#[test]
fn ends_every_report_the_model_read_with_the_notice() {
    // Arrange
    let outcomes = [
        Outcome::Submitted {
            scope: ContextScope::Repository,
        },
        Outcome::Submitted {
            scope: ContextScope::DiffOnly,
        },
        Outcome::Failed(Failure::Model),
        Outcome::Skipped(Skip::Draft),
    ];

    // Act
    let summaries = outcomes.map(|outcome| outcome.summary(NAME, Some(&notice())));

    // Assert
    assert_eq!(
        summaries,
        [
            format!("Reviewer submitted its review. {NOTICE}"),
            format!(
                "Reviewer submitted its review. Reviewer could not read the repository's files, \
                 so the review read the diff only. {NOTICE}"
            ),
            format!("The model request failed. {NOTICE}"),
            format!("Reviewer does not review draft pull requests. {NOTHING_SENT}"),
        ]
    );
}

#[test]
fn says_only_what_happened_without_a_notice() {
    // Arrange
    let outcomes = [
        Outcome::Submitted {
            scope: ContextScope::ChangedFiles,
        },
        Outcome::Failed(Failure::TimeLimit),
    ];

    // Act
    let summaries = outcomes.map(|outcome| outcome.summary(NAME, None));

    // Assert
    assert_eq!(
        summaries,
        [
            "Reviewer submitted its review. The repository is too large to read whole, so the \
             review read the diff and the changed files only."
                .to_owned(),
            "The review ran out of time.".to_owned(),
        ]
    );
}

#[test]
fn titles_each_outcome() {
    // Arrange
    let outcomes = [
        Outcome::Submitted {
            scope: ContextScope::Repository,
        },
        Outcome::Failed(Failure::Github),
        Outcome::Skipped(Skip::Closed),
    ];

    // Act
    let titles = outcomes.map(Outcome::title);

    // Assert
    assert_eq!(
        titles,
        ["Review submitted", "Review failed", "Review skipped"]
    );
}

#[test]
fn says_why_each_failure_stopped_the_review() {
    // Arrange
    let failures = Failure::ALL;

    // Act
    let summaries = failures.map(|failure| failure_summary(failure, NAME));

    // Assert
    assert_eq!(
        summaries,
        [
            "A GitHub request failed, so Reviewer could not finish the review.",
            "Reviewer could not use its own storage.",
            "The model request failed.",
            "The model did not return a valid review.",
            "The review reached its cost limit before it finished.",
            "The review reached its limit of model turns before it finished.",
            "The review ran out of time.",
            "The review did not fit the model's context budget.",
        ]
    );
}

#[test]
fn says_why_a_pull_request_gets_no_review_and_that_no_code_was_sent() {
    // Arrange
    let skips = [
        Skip::BotAuthor,
        Skip::Draft,
        Skip::DiffTooLarge {
            bytes: 2_000_000,
            limit: 1_048_576,
        },
        Skip::Closed,
        Skip::Fork,
        Skip::DiffNotRendered,
    ];

    // Act
    let summaries = skips.map(|skip| Outcome::Skipped(skip).summary(NAME, Some(&notice())));

    // Assert
    assert_eq!(
        summaries,
        [
            "Reviewer does not review pull requests a bot opened. No code was sent to a model.",
            "Reviewer does not review draft pull requests. No code was sent to a model.",
            "The diff is 2000000 bytes, more than the 1048576 bytes Reviewer reviews. No code was \
             sent to a model.",
            "The pull request was closed before its review started. No code was sent to a model.",
            "Reviewer does not review pull requests from forks. No code was sent to a model.",
            "GitHub does not render a diff this large, so Reviewer does not review it. No code \
             was sent to a model.",
        ]
    );
}

#[test]
fn keeps_the_hosted_text_under_the_name_vision() {
    // Arrange
    let outcomes = [
        Outcome::Submitted {
            scope: ContextScope::DiffOnly,
        },
        Outcome::Failed(Failure::Github),
        Outcome::Failed(Failure::Storage),
        Outcome::Skipped(Skip::BotAuthor),
        Outcome::Skipped(Skip::DiffTooLarge {
            bytes: 2_000_000,
            limit: 1_048_576,
        }),
    ];

    // Act
    let summaries = outcomes.map(|outcome| outcome.summary("Vision", None));

    // Assert
    assert_eq!(
        summaries,
        [
            "Vision submitted its review. Vision could not read the repository's files, so the \
             review read the diff only.",
            "A GitHub request failed, so Vision could not finish the review.",
            "Vision could not use its own storage.",
            "Vision does not review pull requests a bot opened. No code was sent to a model.",
            "The diff is 2000000 bytes, more than the 1048576 bytes Vision reviews. No code was \
             sent to a model.",
        ]
    );
}
