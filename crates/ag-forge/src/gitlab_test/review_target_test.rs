//! `GitLab` tests for marking a merge request ready for review and changing
//! its target branch.

use std::sync::Arc;

use mockall::Sequence;

use super::support_test::{expect_command, gitlab_remote, gitlab_view_json};
use crate::command::{ForgeCommandOutput, MockForgeCommandRunner};
use crate::gitlab::GitLabReviewRequestAdapter;
use crate::model::{ForgeKind, ReviewRequestError};

#[test]
fn ready_for_review_command_builds_glab_mr_update_ready() {
    // Arrange
    let remote = gitlab_remote();

    // Act
    let command = GitLabReviewRequestAdapter::ready_for_review_command(&remote, "42");

    // Assert
    assert_eq!(command.executable, "glab");
    assert_eq!(
        command.arguments,
        [
            "mr",
            "update",
            "42",
            "--repo",
            "https://gitlab.com/agentty-xyz/agentty",
            "--ready",
            "--yes",
        ]
    );
}

#[test]
fn retarget_command_builds_glab_mr_update_target_branch() {
    // Arrange
    let remote = gitlab_remote();

    // Act
    let command = GitLabReviewRequestAdapter::retarget_command(&remote, "!42", "feature/base")
        .expect("a valid target branch builds a command");

    // Assert
    assert_eq!(command.executable, "glab");
    assert_eq!(
        command.arguments,
        [
            "mr",
            "update",
            "42",
            "--repo",
            "https://gitlab.com/agentty-xyz/agentty",
            "--target-branch",
            "feature/base",
            "--yes",
        ]
    );
}

#[test]
fn retarget_command_refuses_a_branch_read_as_an_option() {
    // Arrange
    let remote = gitlab_remote();

    for target_branch in ["--draft", "-b", "", "  "] {
        // Act
        let result = GitLabReviewRequestAdapter::retarget_command(&remote, "!42", target_branch);

        // Assert
        assert_eq!(
            result,
            Err(ReviewRequestError::OperationFailed {
                forge_kind: ForgeKind::GitLab,
                message: format!(
                    "invalid merge-request target branch: `{}`",
                    target_branch.escape_debug()
                ),
            })
        );
    }
}

#[test]
fn retarget_command_refuses_an_invalid_display_id() {
    // Arrange
    let remote = gitlab_remote();

    // Act
    let result = GitLabReviewRequestAdapter::retarget_command(&remote, "--web", "main");

    // Assert
    assert_eq!(
        result,
        Err(ReviewRequestError::OperationFailed {
            forge_kind: ForgeKind::GitLab,
            message: "invalid GitLab merge-request display id: `--web`".to_string(),
        })
    );
}

#[tokio::test]
async fn mark_authenticated_ready_for_review_updates_then_reads_the_merge_request() {
    // Arrange
    let remote = gitlab_remote();
    let mut sequence = Sequence::new();
    let mut command_runner = MockForgeCommandRunner::new();
    expect_command(
        &mut command_runner,
        &mut sequence,
        GitLabReviewRequestAdapter::ready_for_review_command(&remote, "42"),
        String::new(),
    );
    expect_command(
        &mut command_runner,
        &mut sequence,
        GitLabReviewRequestAdapter::view_command(&remote, "42"),
        view_json_with_draft(false),
    );
    let adapter = GitLabReviewRequestAdapter::new(Arc::new(command_runner));

    // Act
    let result = adapter
        .mark_authenticated_ready_for_review(remote, "42".to_string())
        .await;

    // Assert
    assert_eq!(result, Ok(()));
}

#[tokio::test]
async fn mark_authenticated_ready_for_review_fails_when_the_merge_request_is_still_a_draft() {
    // Arrange
    let remote = gitlab_remote();
    let mut sequence = Sequence::new();
    let mut command_runner = MockForgeCommandRunner::new();
    expect_command(
        &mut command_runner,
        &mut sequence,
        GitLabReviewRequestAdapter::ready_for_review_command(&remote, "42"),
        String::new(),
    );
    expect_command(
        &mut command_runner,
        &mut sequence,
        GitLabReviewRequestAdapter::view_command(&remote, "42"),
        gitlab_view_json(),
    );
    let adapter = GitLabReviewRequestAdapter::new(Arc::new(command_runner));

    // Act
    let result = adapter
        .mark_authenticated_ready_for_review(remote, "42".to_string())
        .await;

    // Assert
    assert_eq!(
        result,
        Err(ReviewRequestError::OperationFailed {
            forge_kind: ForgeKind::GitLab,
            message: "merge request !42 is still a draft after marking it ready for review"
                .to_string(),
        })
    );
}

#[tokio::test]
async fn mark_authenticated_ready_for_review_reports_a_failed_update_without_reading() {
    // Arrange
    let remote = gitlab_remote();
    let mut command_runner = MockForgeCommandRunner::new();
    command_runner.expect_run().once().returning(|_| {
        Box::pin(async {
            Ok(ForgeCommandOutput {
                exit_code: Some(1),
                stderr: "HTTP 502".to_string(),
                stdout: String::new(),
            })
        })
    });
    let adapter = GitLabReviewRequestAdapter::new(Arc::new(command_runner));

    // Act
    let result = adapter
        .mark_authenticated_ready_for_review(remote, "42".to_string())
        .await;

    // Assert
    assert_eq!(
        result,
        Err(ReviewRequestError::OperationFailed {
            forge_kind: ForgeKind::GitLab,
            message: "mark merge request ready for review: HTTP 502".to_string(),
        })
    );
}

#[tokio::test]
async fn mark_authenticated_ready_for_review_rejects_an_unreadable_merge_request() {
    // Arrange
    let remote = gitlab_remote();
    let mut sequence = Sequence::new();
    let mut command_runner = MockForgeCommandRunner::new();
    expect_command(
        &mut command_runner,
        &mut sequence,
        GitLabReviewRequestAdapter::ready_for_review_command(&remote, "42"),
        String::new(),
    );
    expect_command(
        &mut command_runner,
        &mut sequence,
        GitLabReviewRequestAdapter::view_command(&remote, "42"),
        "not json".to_string(),
    );
    let adapter = GitLabReviewRequestAdapter::new(Arc::new(command_runner));

    // Act
    let result = adapter
        .mark_authenticated_ready_for_review(remote, "42".to_string())
        .await;

    // Assert
    assert!(matches!(
        result,
        Err(ReviewRequestError::OperationFailed {
            forge_kind: ForgeKind::GitLab,
            ref message,
        }) if message.starts_with("invalid GitLab merge-request view response")
    ));
}

#[tokio::test]
async fn retarget_authenticated_review_request_runs_the_command() {
    // Arrange
    let remote = gitlab_remote();
    let command = GitLabReviewRequestAdapter::retarget_command(&remote, "42", "main")
        .expect("a valid target branch builds a command");
    let mut sequence = Sequence::new();
    let mut command_runner = MockForgeCommandRunner::new();
    expect_command(
        &mut command_runner,
        &mut sequence,
        command.clone(),
        String::new(),
    );
    let adapter = GitLabReviewRequestAdapter::new(Arc::new(command_runner));

    // Act
    let result = adapter
        .retarget_authenticated_review_request(remote, command)
        .await;

    // Assert
    assert_eq!(result, Ok(()));
}

#[tokio::test]
async fn retarget_authenticated_review_request_reports_a_failed_update() {
    // Arrange
    let remote = gitlab_remote();
    let command = GitLabReviewRequestAdapter::retarget_command(&remote, "42", "main")
        .expect("a valid target branch builds a command");
    let mut command_runner = MockForgeCommandRunner::new();
    command_runner.expect_run().once().returning(|_| {
        Box::pin(async {
            Ok(ForgeCommandOutput {
                exit_code: Some(1),
                stderr: "HTTP 422".to_string(),
                stdout: String::new(),
            })
        })
    });
    let adapter = GitLabReviewRequestAdapter::new(Arc::new(command_runner));

    // Act
    let result = adapter
        .retarget_authenticated_review_request(remote, command)
        .await;

    // Assert
    assert_eq!(
        result,
        Err(ReviewRequestError::OperationFailed {
            forge_kind: ForgeKind::GitLab,
            message: "change merge-request target branch: HTTP 422".to_string(),
        })
    );
}

/// Returns the representative merge-request response with `draft` set.
fn view_json_with_draft(draft: bool) -> String {
    let mut merge_request: serde_json::Value =
        serde_json::from_str(&gitlab_view_json()).expect("fixture is JSON");
    merge_request["draft"] = draft.into();

    merge_request.to_string()
}

#[tokio::test]
async fn mark_authenticated_ready_for_review_rejects_a_response_without_the_draft_flag() {
    // Arrange
    let remote = gitlab_remote();
    let mut sequence = Sequence::new();
    let mut command_runner = MockForgeCommandRunner::new();
    expect_command(
        &mut command_runner,
        &mut sequence,
        GitLabReviewRequestAdapter::ready_for_review_command(&remote, "42"),
        String::new(),
    );
    expect_command(
        &mut command_runner,
        &mut sequence,
        GitLabReviewRequestAdapter::view_command(&remote, "42"),
        r#"{"iid":42}"#.to_string(),
    );
    let adapter = GitLabReviewRequestAdapter::new(Arc::new(command_runner));

    // Act
    let result = adapter
        .mark_authenticated_ready_for_review(remote, "42".to_string())
        .await;

    // Assert
    assert!(matches!(
        result,
        Err(ReviewRequestError::OperationFailed {
            forge_kind: ForgeKind::GitLab,
            ref message,
        }) if message.contains("missing field `draft`")
    ));
}
