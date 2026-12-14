//! The run's report: the log line, the annotation, and the step summary of
//! each outcome, none of which carries what the review read or wrote.

use std::collections::BTreeMap;

use ag_vision::agent::Failure;
use ag_vision::github::PostedReview;
use ag_vision::report::{Notice, Skip};

use super::{annotation, line, step_summary};
use crate::review::{Ended, Figures};

fn figures() -> Figures {
    Figures {
        cost_micro_usd: Some(1_234),
        model_turns: 3,
        tool_calls: BTreeMap::from([
            ("list_directory".to_owned(), 1),
            ("read_file".to_owned(), 2),
        ]),
    }
}

fn review() -> PostedReview {
    PostedReview {
        id: 5,
        url: "https://github.com/acme/app/pull/7#pullrequestreview-5".to_owned(),
    }
}

fn notice() -> Notice {
    Notice::new("Notice", "Prompts may train the provider's models.")
}

#[test]
fn a_submitted_review_reports_its_address_and_figures_with_the_notice() {
    // Arrange
    let ended = Ended::Submitted {
        figures: figures(),
        review: review(),
    };

    // Act
    let section = step_summary(&ended, Some(&notice()));

    // Assert
    assert_eq!(
        section,
        "## Agentty Vision: Review submitted\n\nAgentty Vision submitted its review. Prompts may \
         train the provider's models.\n\n[The review](https://github.com/acme/app/pull/7#pullrequestreview-5)\n\n| \
         Model turns | Tool calls | Cost |\n| --- | --- | --- |\n| 3 | 3: `list_directory` 1, \
         `read_file` 2 | $0.001234 |\n"
    );
}

#[test]
fn each_outcome_has_its_line() {
    // Arrange
    let ended = [
        Ended::Printed {
            body: "## Review".to_owned(),
            figures: figures(),
        },
        Ended::AlreadyReviewed(review()),
        Ended::Moved,
        Ended::Skipped(Skip::Fork),
        Ended::Ignored {
            action: "edited".to_owned(),
        },
        Ended::Failed {
            detail: "GitHub answered 502".to_owned(),
            failure: Failure::TurnLimit,
            figures: None,
        },
    ];

    // Act
    let lines = ended.map(|ended| line(&ended, None));

    // Assert
    assert_eq!(
        lines,
        [
            "Agentty Vision: Review printed. Agentty Vision printed its review and posted nothing.",
            "Agentty Vision: Review already posted. Agentty Vision already reviewed this head \
             commit. No code was sent to a model.",
            "Agentty Vision: Review skipped. Agentty Vision reviews only the commit the job \
             checked out, and the pull request has a newer head commit. No code was sent to a \
             model.",
            "Agentty Vision: Review skipped. Agentty Vision does not review pull requests from \
             forks. No code was sent to a model.",
            "Agentty Vision: Review not requested. Agentty Vision does not review the event \
             action edited. No code was sent to a model.",
            "Agentty Vision: Review failed. The review reached its limit of model turns before it \
             finished.",
        ]
    );
}

#[test]
fn a_failure_is_an_error_annotation_and_the_rest_are_notices() {
    // Arrange
    let failed = Ended::Failed {
        detail: String::new(),
        failure: Failure::Github,
        figures: None,
    };
    let skipped = Ended::Skipped(Skip::Draft);

    // Act
    let error = annotation(&failed, None);
    let notice = annotation(&skipped, None);

    // Assert
    assert_eq!(
        error,
        "::error title=Agentty Vision::Review failed. A GitHub request failed, so Agentty Vision \
         could not finish the review."
    );
    assert_eq!(
        notice,
        "::notice title=Agentty Vision::Review skipped. Agentty Vision does not review draft pull \
         requests. No code was sent to a model."
    );
}

#[test]
fn an_annotation_escapes_what_would_end_its_message() {
    // Arrange
    let notice = Notice::new("Notice", "100% reviewed\r\nby a model");
    let ended = Ended::Failed {
        detail: String::new(),
        failure: Failure::Model,
        figures: None,
    };

    // Act
    let command = annotation(&ended, Some(&notice));

    // Assert
    assert!(
        command.ends_with("100%25 reviewed%0D%0Aby a model"),
        "{command}"
    );
}

#[test]
fn figures_appear_only_when_the_model_ran() {
    // Arrange
    let unpriced = Figures {
        cost_micro_usd: None,
        model_turns: 1,
        tool_calls: BTreeMap::new(),
    };
    let ended = [
        Ended::Failed {
            detail: String::new(),
            failure: Failure::CostLimit,
            figures: Some(unpriced),
        },
        Ended::Failed {
            detail: String::new(),
            failure: Failure::Github,
            figures: None,
        },
        Ended::Printed {
            body: "## Review".to_owned(),
            figures: figures(),
        },
        Ended::AlreadyReviewed(review()),
        Ended::Skipped(Skip::Closed),
        Ended::Ignored {
            action: "edited".to_owned(),
        },
        Ended::Moved,
    ];

    // Act
    let sections = ended.map(|ended| step_summary(&ended, None));

    // Assert
    assert!(
        sections[0].ends_with("| 1 | 0 | not priced |\n"),
        "{}",
        sections[0]
    );
    assert!(!sections[1].contains("| Model turns"), "{}", sections[1]);
    assert!(!sections[2].contains("## Review\n"), "{}", sections[2]);
    assert!(sections[2].contains("| 3 | 3: "), "{}", sections[2]);
    assert!(sections[3].contains("[The review]("), "{}", sections[3]);
    assert!(!sections[3].contains("| Model turns"), "{}", sections[3]);
    assert!(!sections[4].contains("| Model turns"), "{}", sections[4]);
    assert!(!sections[5].contains("| Model turns"), "{}", sections[5]);
    assert!(!sections[6].contains("| Model turns"), "{}", sections[6]);
}
