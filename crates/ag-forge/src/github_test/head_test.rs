//! `GitHub` pull requests of a branch in any state, and one pull request by
//! number, read for node pull requests: states, drafts, head commits, and
//! every answer that must not be trusted.

use std::sync::Arc;

use super::support_test::{failure_output, github_remote, success_output};
use crate::client::ReviewRequestAdapter;
use crate::command::MockForgeCommandRunner;
use crate::github::GitHubReviewRequestAdapter;
use crate::model::{ReviewRequestError, ReviewRequestHead, ReviewRequestState};

const HEAD: &str = "0123456789abcdef0123456789abcdef01234567";

/// One REST pull request as `GitHub` answers it.
fn pull_request(number: u64, state: &str, merged: bool, draft: bool) -> serde_json::Value {
    serde_json::json!({
        "base": { "ref": "main" },
        "draft": draft,
        "head": { "repo": { "full_name": "agentty-xyz/agentty" }, "sha": HEAD },
        "html_url": "https://example.com/elsewhere",
        "merged_at": merged.then_some("2026-11-29T10:00:00Z"),
        "number": number,
        "state": state,
        "title": "Add the parser",
    })
}

/// What the adapter reads from pull request `number`.
fn head(number: u64, state: ReviewRequestState, is_draft: bool) -> ReviewRequestHead {
    ReviewRequestHead {
        display_id: format!("#{number}"),
        head_commit: HEAD.to_string(),
        is_draft,
        state,
        target_branch: "main".to_string(),
        title: "Add the parser".to_string(),
        web_url: format!("https://github.com/agentty-xyz/agentty/pull/{number}"),
    }
}

/// An adapter whose one command, which must be the list of `wt/a1b2c3d4`
/// or the read of `#12`, answers `stdout` with `exit_code`.
fn adapter_answering(exit_code: i32, stdout: String) -> GitHubReviewRequestAdapter {
    let mut command_runner = MockForgeCommandRunner::new();
    command_runner
        .expect_run()
        .once()
        .withf(|command| {
            command
                == &GitHubReviewRequestAdapter::lookup_all_command(&github_remote(), "wt/a1b2c3d4")
                || command == &GitHubReviewRequestAdapter::head_command(&github_remote(), "12")
        })
        .return_once(move |_| {
            Box::pin(async move {
                Ok(if exit_code == 0 {
                    success_output(stdout)
                } else {
                    failure_output(stdout)
                })
            })
        });

    GitHubReviewRequestAdapter::new(Arc::new(command_runner))
}

#[test]
fn the_list_asks_for_the_newest_thirty_of_the_own_repository_in_any_state() {
    // Arrange
    let remote = github_remote();

    // Act
    let command = GitHubReviewRequestAdapter::lookup_all_command(&remote, "wt/a1b2c3d4");

    // Assert
    assert_eq!(command.executable, "gh");
    assert_eq!(
        command.arguments,
        [
            "api",
            "--hostname",
            "github.com",
            "--method",
            "GET",
            "repos/agentty-xyz/agentty/pulls",
            "-f",
            "head=agentty-xyz:wt/a1b2c3d4",
            "-f",
            "state=all",
            "-f",
            "sort=created",
            "-f",
            "direction=desc",
            "-f",
            "per_page=30",
        ]
    );
}

#[tokio::test]
async fn a_list_reads_open_closed_and_merged_pull_requests_with_host_made_addresses() {
    // Arrange: the forge's own `html_url` is never used.
    let answer = serde_json::json!([
        pull_request(14, "open", false, true),
        pull_request(13, "closed", false, false),
        pull_request(12, "closed", true, false),
    ]);
    let adapter = adapter_answering(0, answer.to_string());

    // Act
    let heads = adapter
        .find_all_authenticated_by_source_branch(github_remote(), "wt/a1b2c3d4".to_string())
        .await;

    // Assert
    assert_eq!(
        heads,
        Ok(vec![
            head(14, ReviewRequestState::Open, true),
            head(13, ReviewRequestState::Closed, false),
            head(12, ReviewRequestState::Merged, false),
        ])
    );
}

#[tokio::test]
async fn an_empty_list_is_no_pull_request() {
    // Arrange
    let adapter = adapter_answering(0, "[]".to_string());

    // Act
    let heads = adapter
        .find_all_authenticated_by_source_branch(github_remote(), "wt/a1b2c3d4".to_string())
        .await;

    // Assert
    assert_eq!(heads, Ok(Vec::new()));
}

#[tokio::test]
async fn an_answer_that_cannot_be_trusted_is_an_error() {
    // Arrange: malformed JSON, a short or uppercase head commit, and a
    // state GitHub does not use.
    let mut short = pull_request(12, "open", false, false);
    short["head"]["sha"] = serde_json::json!("0123abc");
    let mut uppercase = pull_request(12, "open", false, false);
    uppercase["head"]["sha"] = serde_json::json!(HEAD.to_ascii_uppercase());
    let unknown = pull_request(12, "locked", false, false);
    let answers = [
        "not json".to_string(),
        serde_json::json!([short]).to_string(),
        serde_json::json!([uppercase]).to_string(),
        serde_json::json!([unknown]).to_string(),
    ];

    for answer in answers {
        let adapter = adapter_answering(0, answer.clone());

        // Act
        let heads = adapter
            .find_all_authenticated_by_source_branch(github_remote(), "wt/a1b2c3d4".to_string())
            .await;

        // Assert
        assert!(
            matches!(heads, Err(ReviewRequestError::OperationFailed { .. })),
            "{answer}: {heads:?}"
        );
    }
}

#[tokio::test]
async fn a_failed_list_carries_the_forge_message() {
    // Arrange
    let adapter = adapter_answering(1, "HTTP 502: bad gateway".to_string());

    // Act
    let heads = adapter
        .find_all_authenticated_by_source_branch(github_remote(), "wt/a1b2c3d4".to_string())
        .await;

    // Assert
    assert!(
        matches!(
            &heads,
            Err(ReviewRequestError::OperationFailed { message, .. })
                if message.contains("list pull requests") && message.contains("bad gateway")
        ),
        "{heads:?}"
    );
}

#[tokio::test]
async fn one_pull_request_is_read_by_its_number_draft_or_merged() {
    // Arrange
    let cases = [
        (
            pull_request(12, "open", false, true),
            head(12, ReviewRequestState::Open, true),
        ),
        (
            pull_request(12, "closed", true, false),
            head(12, ReviewRequestState::Merged, false),
        ),
    ];

    for (answer, expected) in cases {
        let mut command_runner = MockForgeCommandRunner::new();
        command_runner
            .expect_run()
            .once()
            .withf(|command| {
                command == &GitHubReviewRequestAdapter::head_command(&github_remote(), "12")
            })
            .return_once(move |_| Box::pin(async move { Ok(success_output(answer.to_string())) }));
        let adapter = GitHubReviewRequestAdapter::new(Arc::new(command_runner));

        // Act
        let read = adapter
            .authenticated_review_request_head(github_remote(), "#12".to_string())
            .await;

        // Assert
        assert_eq!(read, Ok(expected));
    }
}

#[tokio::test]
async fn an_answer_about_another_pull_request_or_a_bad_number_is_an_error() {
    // Arrange
    let adapter = adapter_answering(0, pull_request(13, "open", false, false).to_string());
    let unasked = GitHubReviewRequestAdapter::new(Arc::new(MockForgeCommandRunner::new()));

    // Act
    let other = adapter
        .authenticated_review_request_head(github_remote(), "#12".to_string())
        .await;
    let malformed = unasked
        .authenticated_review_request_head(github_remote(), "#x".to_string())
        .await;

    // Assert
    assert!(
        matches!(
            &other,
            Err(ReviewRequestError::OperationFailed { message, .. }) if message.contains("instead of #12")
        ),
        "{other:?}"
    );
    assert!(
        matches!(malformed, Err(ReviewRequestError::OperationFailed { .. })),
        "{malformed:?}"
    );
}

#[tokio::test]
async fn a_failed_or_unreadable_read_is_an_error() {
    // Arrange
    let failed = adapter_answering(1, "HTTP 404: Not Found".to_string());
    let unreadable = adapter_answering(0, "{}".to_string());

    // Act
    let failed = failed
        .authenticated_review_request_head(github_remote(), "#12".to_string())
        .await;
    let unreadable = unreadable
        .authenticated_review_request_head(github_remote(), "#12".to_string())
        .await;

    // Assert
    assert!(
        matches!(
            &failed,
            Err(ReviewRequestError::OperationFailed { message, .. }) if message.contains("Not Found")
        ),
        "{failed:?}"
    );
    assert!(
        matches!(unreadable, Err(ReviewRequestError::OperationFailed { .. })),
        "{unreadable:?}"
    );
}

#[test]
fn the_read_asks_for_the_pull_request_by_its_rest_path() {
    // Arrange, Act
    let command = GitHubReviewRequestAdapter::head_command(&github_remote(), "12");

    // Assert
    assert_eq!(command.executable, "gh");
    assert_eq!(
        command.arguments,
        [
            "api",
            "--hostname",
            "github.com",
            "--method",
            "GET",
            "repos/agentty-xyz/agentty/pulls/12",
        ]
    );
}

#[tokio::test]
async fn only_pull_requests_from_the_remotes_own_repository_are_listed() {
    // Arrange: a fork under the same owner, a deleted fork, a SHA-256 head,
    // a missing `merged_at`, and the own repository in another letter case.
    let mut fork = pull_request(15, "open", false, false);
    fork["head"]["repo"]["full_name"] = serde_json::json!("agentty-xyz/agentty-lab");
    let mut deleted = pull_request(14, "open", false, false);
    deleted["head"]["repo"] = serde_json::Value::Null;
    let long_head = "a".repeat(64);
    let mut sha256 = pull_request(13, "open", false, false);
    sha256["head"]["sha"] = serde_json::json!(long_head);
    sha256["head"]["repo"]["full_name"] = serde_json::json!("Agentty-XYZ/Agentty");
    let mut no_merge_time = pull_request(12, "closed", false, false);
    no_merge_time
        .as_object_mut()
        .expect("object")
        .remove("merged_at");
    let answer = serde_json::json!([fork, deleted, sha256, no_merge_time]);
    let adapter = adapter_answering(0, answer.to_string());

    // Act
    let heads = adapter
        .find_all_authenticated_by_source_branch(github_remote(), "wt/a1b2c3d4".to_string())
        .await;

    // Assert
    assert_eq!(
        heads,
        Ok(vec![
            ReviewRequestHead {
                head_commit: long_head,
                ..head(13, ReviewRequestState::Open, false)
            },
            head(12, ReviewRequestState::Closed, false),
        ])
    );
}

#[tokio::test]
async fn a_pull_request_read_from_a_fork_is_an_error() {
    // Arrange
    let mut fork = pull_request(12, "open", false, false);
    fork["head"]["repo"]["full_name"] = serde_json::json!("agentty-xyz/agentty-lab");
    let adapter = adapter_answering(0, fork.to_string());

    // Act
    let read = adapter
        .authenticated_review_request_head(github_remote(), "#12".to_string())
        .await;

    // Assert
    assert!(
        matches!(
            &read,
            Err(ReviewRequestError::OperationFailed { message, .. })
                if message.contains("another repository")
        ),
        "{read:?}"
    );
}

#[tokio::test]
async fn a_target_branch_git_could_misread_and_a_missing_draft_flag_are_errors() {
    // Arrange: empty, a leading `-`, whitespace, a control character, and
    // an answer without `draft`.
    let mut answers = ["", "-x", "a b", "a\u{7}b"]
        .map(|name| {
            let mut answer = pull_request(12, "open", false, false);
            answer["base"]["ref"] = serde_json::json!(name);
            answer
        })
        .to_vec();
    let mut no_draft = pull_request(12, "open", false, false);
    no_draft.as_object_mut().expect("object").remove("draft");
    answers.push(no_draft);

    for answer in answers {
        let adapter = adapter_answering(0, answer.to_string());

        // Act
        let read = adapter
            .authenticated_review_request_head(github_remote(), "#12".to_string())
            .await;

        // Assert
        assert!(
            matches!(read, Err(ReviewRequestError::OperationFailed { .. })),
            "{answer}: {read:?}"
        );
    }
}
