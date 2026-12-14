//! A run's start and report without GitHub: each refusal before anything is
//! sent, the event action that asks for no review, and what each outcome
//! writes and exits with. The tests of the built binary cover a run against
//! a fake GitHub server and the scripted model.

use std::collections::BTreeMap;
use std::fs;

use ag_vision::agent::Failure;
use ag_vision::github::PostedReview;
use ag_vision::report::Skip;
use serde_json::json;
use tempfile::TempDir;

use super::{INVALID, REVIEW_FAILED, SUCCESS, report, review};
use crate::config::Review;
use crate::review::{Ended, Figures};
use crate::test_support::{self, KEY};

/// Runs the review of `flags` and returns its exit status, output, and log.
async fn run(flags: Review) -> (u8, String, String) {
    let mut out = Vec::new();
    let mut err = Vec::new();

    let status = review(flags, &mut out, &mut err).await;

    (
        status,
        String::from_utf8(out).expect("UTF-8 output"),
        String::from_utf8(err).expect("UTF-8 log"),
    )
}

/// A directory holding a `pull_request` event with `action`.
fn event(action: &str) -> TempDir {
    let directory = TempDir::new().expect("a temporary directory");
    let event = json!({
        "action": action,
        "pull_request": { "number": 7, "head": { "sha": "0123456789abcdef0123456789abcdef01234567" } },
        "repository": { "name": "app", "owner": { "login": "acme" } }
    });
    fs::write(directory.path().join("event.json"), event.to_string()).expect("the event file");

    directory
}

#[tokio::test]
async fn invalid_settings_exit_before_anything_is_sent() {
    // Arrange
    let tree = TempDir::new().expect("a temporary directory");
    let mut flags = test_support::review(tree.path());
    flags.model = None;

    // Act
    let (status, out, err) = run(flags).await;

    // Assert
    assert_eq!(status, INVALID);
    assert_eq!(out, "");
    assert_eq!(
        err,
        "agentty-vision: VISION_MODEL is not set: set it to the provider/model that reviews\n"
    );
}

#[tokio::test]
async fn an_event_that_is_not_a_pull_request_or_an_invalid_api_url_is_refused() {
    // Arrange
    let tree = event("opened");
    let mut target = test_support::review(tree.path());
    target.event = Some(tree.path().join("event.json"));
    target.event_name = Some("pull_request_target".to_owned());
    let mut flagged_target = test_support::review(tree.path());
    flagged_target.repository = Some("acme/app".to_owned());
    flagged_target.pull_request = std::num::NonZeroU64::new(7);
    flagged_target.event_name = Some("pull_request_target".to_owned());
    let mut api = test_support::review(tree.path());
    api.event = Some(tree.path().join("event.json"));
    api.github_api_url = "not a url".to_owned();
    let mut flagged_api = test_support::review(tree.path());
    flagged_api.repository = Some("acme/app".to_owned());
    flagged_api.pull_request = std::num::NonZeroU64::new(7);
    flagged_api.github_api_url = "not a url".to_owned();

    // Act
    let (target_status, _, target_err) = run(target).await;
    let (flagged_target_status, _, flagged_target_err) = run(flagged_target).await;
    let (api_status, _, api_err) = run(api).await;
    let (flagged_api_status, _, flagged_api_err) = run(flagged_api).await;

    // Assert
    assert_eq!(target_status, INVALID);
    assert!(
        target_err.contains("only pull_request events"),
        "{target_err}"
    );
    assert_eq!(flagged_target_status, INVALID);
    assert!(
        flagged_target_err.contains("only pull_request events"),
        "{flagged_target_err}"
    );
    assert_eq!(flagged_api_status, INVALID);
    assert!(
        flagged_api_err.contains("is not an http or https URL"),
        "{flagged_api_err}"
    );
    assert_eq!(api_status, INVALID);
    assert!(api_err.contains("is not an http or https URL"), "{api_err}");
    assert!(!api_err.contains(KEY), "{api_err}");
}

#[tokio::test]
async fn an_action_the_run_does_not_review_exits_without_a_review() {
    // Arrange
    let tree = event("synchronize");
    let summary = tree.path().join("summary.md");
    let mut flags = test_support::review(tree.path());
    flags.event = Some(tree.path().join("event.json"));
    flags.annotate = true;
    flags.step_summary = Some(summary.clone());

    // Act
    let (status, out, err) = run(flags).await;

    // Assert
    assert_eq!(status, SUCCESS);
    assert_eq!(
        out,
        "::notice title=Agentty Vision::Review not requested. Agentty Vision does not review the \
         event action synchronize. No code was sent to a model.\n"
    );
    assert!(
        err.starts_with("Agentty Vision: Review not requested."),
        "{err}"
    );
    let section = fs::read_to_string(summary).expect("the step summary");
    assert!(
        section.starts_with("## Agentty Vision: Review not requested\n"),
        "{section}"
    );
}

#[test]
fn a_printed_review_goes_to_the_output() {
    // Arrange
    let tree = TempDir::new().expect("a temporary directory");
    let settings = test_support::review(tree.path())
        .settings()
        .expect("valid settings");
    let ended = Ended::Printed {
        body: "## Review\n\n- None".to_owned(),
        figures: Figures {
            cost_micro_usd: None,
            model_turns: 1,
            tool_calls: BTreeMap::new(),
        },
    };
    let mut out = Vec::new();
    let mut err = Vec::new();

    // Act
    let status = report(&settings, &ended, &mut out, &mut err);

    // Assert
    assert_eq!(status, SUCCESS);
    assert_eq!(String::from_utf8_lossy(&out), "## Review\n\n- None\n");
    assert_eq!(
        String::from_utf8_lossy(&err),
        "Agentty Vision: Review printed. Agentty Vision printed its review and posted nothing.\n"
    );
}

#[test]
fn a_failure_logs_its_detail_and_exits_with_a_failure() {
    // Arrange
    let tree = TempDir::new().expect("a temporary directory");
    let settings = test_support::review(tree.path())
        .settings()
        .expect("valid settings");
    let ended = Ended::Failed {
        detail: "GitHub answered 502 to post the review".to_owned(),
        failure: Failure::Github,
        figures: None,
    };
    let mut out = Vec::new();
    let mut err = Vec::new();

    // Act
    let status = report(&settings, &ended, &mut out, &mut err);

    // Assert
    assert_eq!(status, REVIEW_FAILED);
    assert_eq!(String::from_utf8_lossy(&out), "");
    assert!(
        String::from_utf8_lossy(&err)
            .ends_with("Agentty Vision: GitHub answered 502 to post the review\n")
    );
}

#[test]
fn each_report_is_appended_to_the_step_summary() {
    // Arrange
    let tree = TempDir::new().expect("a temporary directory");
    let summary = tree.path().join("summary.md");
    let mut flags = test_support::review(tree.path());
    flags.step_summary = Some(summary.clone());
    let settings = flags.settings().expect("valid settings");
    let submitted = Ended::Submitted {
        figures: Figures {
            cost_micro_usd: Some(10),
            model_turns: 1,
            tool_calls: BTreeMap::new(),
        },
        review: PostedReview {
            id: 1,
            url: "https://github.com/acme/app/pull/7#pullrequestreview-1".to_owned(),
        },
    };
    let skipped = Ended::Skipped(Skip::Draft);

    // Act
    let first = report(&settings, &submitted, &mut Vec::new(), &mut Vec::new());
    let second = report(&settings, &skipped, &mut Vec::new(), &mut Vec::new());

    // Assert
    assert_eq!((first, second), (SUCCESS, SUCCESS));
    let text = fs::read_to_string(summary).expect("the step summary");
    assert!(
        text.starts_with("## Agentty Vision: Review submitted\n"),
        "{text}"
    );
    assert!(
        text.contains("\n## Agentty Vision: Review skipped\n"),
        "{text}"
    );
}

#[test]
fn a_step_summary_that_cannot_be_written_fails_the_run() {
    // Arrange
    let tree = TempDir::new().expect("a temporary directory");
    let mut flags = test_support::review(tree.path());
    flags.step_summary = Some(tree.path().to_path_buf());
    let settings = flags.settings().expect("valid settings");
    let mut err = Vec::new();

    // Act
    let status = report(
        &settings,
        &Ended::Skipped(Skip::Closed),
        &mut Vec::new(),
        &mut err,
    );

    // Assert
    assert_eq!(status, REVIEW_FAILED);
    assert!(String::from_utf8_lossy(&err).contains("the step summary could not be written"));
}
