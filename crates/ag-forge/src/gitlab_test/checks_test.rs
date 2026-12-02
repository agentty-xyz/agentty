//! `GitLab` merge request check tests covering the read without discussions
//! and which head pipelines report on the head commit.

use std::sync::Arc;

use mockall::Sequence;

use super::support_test::{HEAD_COMMIT, expect_command, gitlab_current_user_json, gitlab_remote};
use crate::client::ReviewRequestAdapter;
use crate::command::MockForgeCommandRunner;
use crate::gitlab::GitLabReviewRequestAdapter;
use crate::model::{ForgeKind, ReviewCheckFailure, ReviewRequestAttention, ReviewRequestError};

/// Commit of an earlier push, which the merge request no longer points at.
const EARLIER_COMMIT: &str = "fedcba9876543210fedcba9876543210fedcba98";

#[tokio::test]
async fn fetch_authenticated_review_request_checks_reads_no_discussions_or_authors() {
    // Arrange
    let remote = gitlab_remote();
    let mut sequence = Sequence::new();
    let mut command_runner = MockForgeCommandRunner::new();
    expect_command(
        &mut command_runner,
        &mut sequence,
        GitLabReviewRequestAdapter::view_command(&remote, "42"),
        checks_json(
            true,
            Some(&pipeline_json("failed", Some(HEAD_COMMIT), None)),
        ),
    );
    expect_command(
        &mut command_runner,
        &mut sequence,
        GitLabReviewRequestAdapter::failed_pipeline_jobs_command(&remote, 7),
        serde_json::json!([{"name": "test", "web_url": "https://gitlab.com/jobs/1"}]).to_string(),
    );
    let adapter = GitLabReviewRequestAdapter::new(Arc::new(command_runner));

    // Act
    let checks = adapter
        .fetch_authenticated_review_request_checks(remote, "!42".to_string())
        .await;

    // Assert
    assert_eq!(
        checks,
        Ok(ReviewRequestAttention {
            failed_checks: vec![ReviewCheckFailure {
                name: "test".to_string(),
                outcome: "Failed".to_string(),
                rerun_id: Some("7".to_string()),
                web_url: Some("https://gitlab.com/jobs/1".to_string()),
            }],
            has_merge_conflict: true,
            has_pending_checks: false,
            head_commit: HEAD_COMMIT.to_string(),
            ..ReviewRequestAttention::default()
        })
    );
}

#[tokio::test]
async fn fetch_authenticated_review_request_checks_ignores_pipelines_of_an_earlier_commit() {
    // Arrange
    let remote = gitlab_remote();
    let stale_pipelines = [
        pipeline_json("failed", Some(EARLIER_COMMIT), Some("feature")),
        pipeline_json("running", Some(EARLIER_COMMIT), Some("feature")),
        pipeline_json(
            "failed",
            Some(EARLIER_COMMIT),
            Some("refs/merge-requests/42/head"),
        ),
        pipeline_json("canceling", Some(EARLIER_COMMIT), None),
        pipeline_json("failed", Some(EARLIER_COMMIT), Some("feature/train")),
        pipeline_json("failed", Some(EARLIER_COMMIT), Some("release/merge")),
    ];

    for pipeline in stale_pipelines {
        let mut sequence = Sequence::new();
        let mut command_runner = MockForgeCommandRunner::new();
        expect_command(
            &mut command_runner,
            &mut sequence,
            GitLabReviewRequestAdapter::view_command(&remote, "42"),
            checks_json(false, Some(&pipeline)),
        );
        let adapter = GitLabReviewRequestAdapter::new(Arc::new(command_runner));

        // Act
        let checks = adapter
            .fetch_authenticated_review_request_checks(remote.clone(), "42".to_string())
            .await;

        // Assert
        assert_eq!(checks, Ok(head_commit_only()));
    }
}

#[tokio::test]
async fn fetch_authenticated_review_request_checks_reports_merge_and_train_pipelines() {
    // Arrange
    let remote = gitlab_remote();
    let reporting_pipelines = [
        pipeline_json(
            "failed",
            Some(EARLIER_COMMIT),
            Some("refs/merge-requests/42/merge"),
        ),
        pipeline_json(
            "failed",
            Some(EARLIER_COMMIT),
            Some("refs/merge-requests/42/train"),
        ),
        pipeline_json("failed", Some(HEAD_COMMIT), Some("feature")),
        pipeline_json("failed", None, Some("feature")),
    ];

    for pipeline in reporting_pipelines {
        let mut sequence = Sequence::new();
        let mut command_runner = MockForgeCommandRunner::new();
        expect_command(
            &mut command_runner,
            &mut sequence,
            GitLabReviewRequestAdapter::view_command(&remote, "42"),
            checks_json(false, Some(&pipeline)),
        );
        expect_command(
            &mut command_runner,
            &mut sequence,
            GitLabReviewRequestAdapter::failed_pipeline_jobs_command(&remote, 7),
            serde_json::json!([{"name": "test"}]).to_string(),
        );
        let adapter = GitLabReviewRequestAdapter::new(Arc::new(command_runner));

        // Act
        let checks = adapter
            .fetch_authenticated_review_request_checks(remote.clone(), "42".to_string())
            .await;

        // Assert
        assert_eq!(
            checks,
            Ok(ReviewRequestAttention {
                failed_checks: vec![ReviewCheckFailure {
                    name: "test".to_string(),
                    outcome: "Failed".to_string(),
                    rerun_id: Some("7".to_string()),
                    web_url: None,
                }],
                ..head_commit_only()
            })
        );
    }
}

#[tokio::test]
async fn fetch_authenticated_review_request_checks_counts_a_canceling_pipeline_as_pending() {
    // Arrange
    let remote = gitlab_remote();
    let mut sequence = Sequence::new();
    let mut command_runner = MockForgeCommandRunner::new();
    expect_command(
        &mut command_runner,
        &mut sequence,
        GitLabReviewRequestAdapter::view_command(&remote, "42"),
        checks_json(
            false,
            Some(&pipeline_json("canceling", Some(HEAD_COMMIT), None)),
        ),
    );
    let adapter = GitLabReviewRequestAdapter::new(Arc::new(command_runner));

    // Act
    let checks = adapter
        .fetch_authenticated_review_request_checks(remote, "42".to_string())
        .await;

    // Assert
    assert_eq!(
        checks,
        Ok(ReviewRequestAttention {
            has_pending_checks: true,
            ..head_commit_only()
        })
    );
}

#[tokio::test]
async fn fetch_authenticated_review_request_attention_ignores_a_pipeline_of_an_earlier_commit() {
    // Arrange
    let remote = gitlab_remote();
    let mut sequence = Sequence::new();
    let mut command_runner = MockForgeCommandRunner::new();
    let responses = [
        (
            GitLabReviewRequestAdapter::view_command(&remote, "42"),
            checks_json(
                false,
                Some(&pipeline_json(
                    "failed",
                    Some(EARLIER_COMMIT),
                    Some("feature"),
                )),
            ),
        ),
        (
            GitLabReviewRequestAdapter::current_user_command(&remote),
            gitlab_current_user_json(),
        ),
        (
            GitLabReviewRequestAdapter::discussions_command(&remote, "42"),
            "[]".to_string(),
        ),
    ];
    for (expected_command, stdout) in responses {
        expect_command(&mut command_runner, &mut sequence, expected_command, stdout);
    }
    let adapter = GitLabReviewRequestAdapter::new(Arc::new(command_runner));

    // Act
    let attention = adapter
        .fetch_authenticated_review_request_attention(remote, "42".to_string(), Vec::new())
        .await;

    // Assert
    assert_eq!(attention, Ok(head_commit_only()));
}

#[tokio::test]
async fn fetch_authenticated_review_request_checks_rejects_invalid_display_id() {
    // Arrange
    let mut command_runner = MockForgeCommandRunner::new();
    command_runner.expect_run().never();
    let adapter = GitLabReviewRequestAdapter::new(Arc::new(command_runner));

    // Act
    let error = adapter
        .fetch_authenticated_review_request_checks(gitlab_remote(), "!abc".to_string())
        .await;

    // Assert
    assert_eq!(
        error,
        Err(ReviewRequestError::OperationFailed {
            forge_kind: ForgeKind::GitLab,
            message: "invalid GitLab merge-request display id: `!abc`".to_string(),
        })
    );
}

/// Returns the checks of a merge request whose head pipeline reports nothing.
fn head_commit_only() -> ReviewRequestAttention {
    ReviewRequestAttention {
        head_commit: HEAD_COMMIT.to_string(),
        ..ReviewRequestAttention::default()
    }
}

/// Builds one merge-request response on [`HEAD_COMMIT`] with conflict and
/// head-pipeline facts.
fn checks_json(has_conflicts: bool, head_pipeline: Option<&serde_json::Value>) -> String {
    serde_json::json!({
        "has_conflicts": has_conflicts,
        "head_pipeline": head_pipeline,
        "iid": 42,
        "sha": HEAD_COMMIT
    })
    .to_string()
}

/// Builds head pipeline 7 with `status`, and with `sha` and `ref` only when
/// given.
fn pipeline_json(status: &str, sha: Option<&str>, git_ref: Option<&str>) -> serde_json::Value {
    let mut pipeline = serde_json::json!({"id": 7, "status": status});
    if let Some(sha) = sha {
        pipeline["sha"] = sha.into();
    }
    if let Some(git_ref) = git_ref {
        pipeline["ref"] = git_ref.into();
    }

    pipeline
}
