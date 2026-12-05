//! Review-request client tests covering authentication ordering and routing
//! of operations to the `GitHub` and `GitLab` adapters.

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use mockall::Sequence;
use opentelemetry::Value;

use crate::client::{RealReviewRequestClient, ReviewRequestClient};
use crate::command::{ForgeCommand, ForgeCommandError, ForgeCommandOutput, MockForgeCommandRunner};
use crate::model::{
    CreateReviewRequestInput, ForgeComponent, ForgeKind, ForgeRemote, MergeReviewRequestInput,
    ReviewRequestAttention, ReviewRequestError, ReviewRequestMergeMode, ReviewRequestMergeOutcome,
    ReviewRequestMetadata, ReviewRequestState, ReviewRequestSummary, UpdateReviewRequestInput,
};
use crate::telemetry_support::{SpanCapture, attribute, attribute_keys};

#[test]
fn detect_remote_delegates_to_remote_parser() {
    // Arrange
    let client = RealReviewRequestClient::in_scratch_root(PathBuf::from("/dev/null/tmp/forge"));

    // Act
    let remote = client
        .detect_remote("https://github.com/agentty-xyz/agentty.git".to_string())
        .expect("GitHub remote should be detected");

    // Assert
    assert_eq!(remote, github_remote());
}

#[tokio::test]
async fn authenticated_operations_run_github_adapter_after_authentication() {
    // Arrange
    let remote = github_remote();
    let mut command_runner = MockForgeCommandRunner::new();
    command_runner
        .expect_run()
        .times(3)
        .withf(|command| command.arguments[..2] == ["auth", "status"])
        .returning(|_| Box::pin(async { Ok(success_output(String::new())) }));
    command_runner
        .expect_run()
        .times(3)
        .withf(|command| command.arguments[..2] != ["auth", "status"])
        .returning(|_| Box::pin(async { Ok(failure_output("HTTP 500".to_string())) }));
    let client = RealReviewRequestClient::new(Arc::new(command_runner));
    let create_input = CreateReviewRequestInput {
        body: None,
        source_branch: "feature/forge".to_string(),
        target_branch: "main".to_string(),
        title: "Add forge boundary".to_string(),
        for_graph_node: false,
    };
    let update_input = UpdateReviewRequestInput {
        body: None,
        title: None,
    };

    // Act
    let create_error = client
        .create_review_request(remote.clone(), create_input)
        .await
        .expect_err("create command failure should be reported");
    let sync_error = client
        .sync_review_request_metadata(remote.clone(), "#42".to_string(), update_input)
        .await
        .expect_err("metadata view failure should be reported");
    let snapshot_error = client
        .fetch_review_comment_snapshot(remote, "#42".to_string())
        .await
        .expect_err("review-thread fetch failure should be reported");

    // Assert
    assert_eq!(
        [create_error, sync_error, snapshot_error],
        [
            "create pull request: HTTP 500",
            "view pull-request metadata: HTTP 500",
            "fetch pull-request review threads: HTTP 500",
        ]
        .map(|message| ReviewRequestError::OperationFailed {
            forge_kind: ForgeKind::GitHub,
            message: message.to_string(),
        })
    );
}

#[test]
fn review_request_web_url_returns_error_when_summary_is_missing_url() {
    // Arrange
    let client = RealReviewRequestClient::new(Arc::new(MockForgeCommandRunner::new()));
    let review_request = ReviewRequestSummary {
        display_id: "#42".to_string(),
        forge_kind: ForgeKind::GitHub,
        source_branch: "feature/forge".to_string(),
        state: ReviewRequestState::Open,
        status_summary: Some("Mergeable".to_string()),
        target_branch: "main".to_string(),
        title: "Add forge boundary".to_string(),
        web_url: String::new(),
    };

    // Act
    let error = client
        .review_request_web_url(&review_request)
        .expect_err("missing URL should be rejected");

    // Assert
    assert_eq!(
        error,
        ReviewRequestError::OperationFailed {
            forge_kind: ForgeKind::GitHub,
            message: "review request summary is missing a web URL".to_string(),
        }
    );
}

#[test]
fn review_request_web_url_returns_gitlab_url_without_provider_routing() {
    // Arrange
    let client = RealReviewRequestClient::new(Arc::new(MockForgeCommandRunner::new()));
    let review_request = ReviewRequestSummary {
        display_id: "!42".to_string(),
        forge_kind: ForgeKind::GitLab,
        source_branch: "feature/forge".to_string(),
        state: ReviewRequestState::Open,
        status_summary: Some("Draft".to_string()),
        target_branch: "main".to_string(),
        title: "Add forge boundary".to_string(),
        web_url: "https://gitlab.com/agentty-xyz/agentty/-/merge_requests/42".to_string(),
    };

    // Act
    let web_url = client
        .review_request_web_url(&review_request)
        .expect("gitlab review-request URL should be returned directly");

    // Assert
    assert_eq!(
        web_url,
        "https://gitlab.com/agentty-xyz/agentty/-/merge_requests/42"
    );
}

#[tokio::test]
async fn find_by_source_branch_authenticates_once_before_github_lookup() {
    // Arrange
    let remote = github_remote();
    let mut sequence = Sequence::new();
    let mut command_runner = MockForgeCommandRunner::new();
    command_runner
        .expect_run()
        .once()
        .in_sequence(&mut sequence)
        .withf(|command| {
            command_arguments_are(
                command,
                "gh",
                &["auth", "status", "--hostname", "github.com"],
            )
        })
        .returning(|_| Box::pin(async { Ok(success_output(String::new())) }));
    command_runner
        .expect_run()
        .once()
        .in_sequence(&mut sequence)
        .withf(|command| {
            command_arguments_are(
                command,
                "gh",
                &[
                    "api",
                    "--hostname",
                    "github.com",
                    "--method",
                    "GET",
                    "repos/agentty-xyz/agentty/pulls",
                    "-f",
                    "head=agentty-xyz:feature/forge",
                    "-f",
                    "state=open",
                    "-f",
                    "sort=created",
                    "-f",
                    "direction=desc",
                    "-f",
                    "per_page=1",
                ],
            )
        })
        .returning(|_| Box::pin(async { Ok(success_output(r#"[{"number":42}]"#.to_string())) }));
    command_runner
        .expect_run()
        .once()
        .in_sequence(&mut sequence)
        .withf(|command| {
            command.executable == "gh"
                && command.arguments[..4] == ["api", "--hostname", "github.com", "graphql"]
                && command
                    .arguments
                    .iter()
                    .any(|argument| argument == "owner=agentty-xyz")
                && command
                    .arguments
                    .iter()
                    .any(|argument| argument == "repo=agentty")
                && command
                    .arguments
                    .iter()
                    .any(|argument| argument == "number=42")
                && command
                    .arguments
                    .iter()
                    .any(|argument| argument.contains("mergeStateStatus"))
        })
        .returning(|_| Box::pin(async { Ok(success_output(github_view_json())) }));
    let client = RealReviewRequestClient::new(Arc::new(command_runner));

    // Act
    let review_request = client
        .find_by_source_branch(remote, "feature/forge".to_string())
        .await
        .expect("GitHub lookup should succeed");

    // Assert
    assert_eq!(
        review_request,
        Some(ReviewRequestSummary {
            display_id: "#42".to_string(),
            forge_kind: ForgeKind::GitHub,
            source_branch: "feature/forge".to_string(),
            state: ReviewRequestState::Open,
            status_summary: Some("Approved, Mergeable, PR ready".to_string()),
            target_branch: "main".to_string(),
            title: "Add forge review support".to_string(),
            web_url: "https://github.com/agentty-xyz/agentty/pull/42".to_string(),
        })
    );
}

#[tokio::test]
async fn review_request_metadata_authenticates_before_github_lookup() {
    // Arrange
    let remote = github_remote();
    let mut sequence = Sequence::new();
    let mut command_runner = MockForgeCommandRunner::new();
    command_runner
        .expect_run()
        .once()
        .in_sequence(&mut sequence)
        .withf(|command| {
            command_arguments_are(
                command,
                "gh",
                &["auth", "status", "--hostname", "github.com"],
            )
        })
        .returning(|_| Box::pin(async { Ok(success_output(String::new())) }));
    command_runner
        .expect_run()
        .once()
        .in_sequence(&mut sequence)
        .withf(|command| {
            command_arguments_are(
                command,
                "gh",
                &[
                    "pr",
                    "view",
                    "42",
                    "--repo",
                    "github.com/agentty-xyz/agentty",
                    "--json",
                    "title,body",
                ],
            )
        })
        .returning(|_| {
            Box::pin(async {
                Ok(success_output(
                    r#"{"title":"Current title","body":"Current body"}"#.to_string(),
                ))
            })
        });
    let client = RealReviewRequestClient::new(Arc::new(command_runner));

    // Act
    let metadata = client
        .review_request_metadata(remote, "#42".to_string())
        .await
        .expect("GitHub metadata lookup should succeed");

    // Assert
    assert_eq!(
        metadata,
        ReviewRequestMetadata {
            body: "Current body".to_string(),
            title: "Current title".to_string(),
        }
    );
}

#[tokio::test]
async fn traced_operations_record_auth_check_and_command_spans_without_content() {
    // Arrange
    let capture = SpanCapture::install().await;
    let mut command_runner = MockForgeCommandRunner::new();
    command_runner.expect_run().times(4).returning(|command| {
        Box::pin(async move {
            if command.arguments[..2] == ["auth", "status"] {
                return Ok(success_output(String::new()));
            }

            Ok(success_output(
                r#"{"title":"Private title","body":"Private body"}"#.to_string(),
            ))
        })
    });
    let client = RealReviewRequestClient::new(Arc::new(command_runner));
    client
        .review_request_metadata(github_remote(), "#42".to_string())
        .await
        .expect("untraced metadata lookup should succeed");

    // Act
    let (metadata, trace) = capture
        .trace(client.review_request_metadata(github_remote(), "#42".to_string()))
        .await;

    // Assert
    assert_eq!(metadata.expect("metadata").title, "Private title");
    assert_eq!(capture.finished_spans().len(), trace.spans.len());
    let auth_checks = trace.named("forge.auth_check");
    let commands = trace.named("forge.command");
    assert_eq!(auth_checks.len(), 1);
    assert_eq!(commands.len(), 2);
    let auth_check = auth_checks[0];
    assert_eq!(auth_check.parent_span_id, trace.root_id);
    assert_eq!(
        attribute_keys(auth_check),
        ["agentty.forge.kind", "agentty.outcome"]
    );
    assert_eq!(
        attribute(auth_check, "agentty.outcome"),
        Some(&Value::from("completed"))
    );
    assert_eq!(
        commands[0].parent_span_id,
        auth_check.span_context.span_id()
    );
    assert_eq!(commands[1].parent_span_id, trace.root_id);
    for command in commands {
        assert_eq!(
            attribute_keys(command),
            [
                "agentty.forge.kind",
                "agentty.forge.operation",
                "agentty.outcome",
                "agentty.timed_out",
                "process.exit.code",
            ]
        );
        assert_eq!(
            attribute(command, "agentty.forge.kind"),
            Some(&Value::from("GitHub"))
        );
        assert_eq!(
            attribute(command, "agentty.forge.operation"),
            Some(&Value::from("review_request_metadata"))
        );
        assert_eq!(
            attribute(command, "process.exit.code"),
            Some(&Value::I64(0))
        );
    }
    let exported = format!("{:?}", trace.spans);
    for private_text in ["Private", "agentty-xyz", "#42", "github.com"] {
        assert!(!exported.contains(private_text), "{private_text}");
    }
}

#[tokio::test]
async fn traced_authentication_timeout_fails_auth_check_and_command_spans() {
    // Arrange
    let capture = SpanCapture::install().await;
    let mut command_runner = MockForgeCommandRunner::new();
    command_runner.expect_run().once().returning(|_| {
        Box::pin(async {
            Err(ForgeCommandError::TimedOut {
                executable: "glab".to_string(),
                timeout: Duration::from_secs(30),
            })
        })
    });
    let client = RealReviewRequestClient::new(Arc::new(command_runner));

    // Act
    let (result, trace) = capture
        .trace(client.refresh_review_request(gitlab_remote(), "!42".to_string()))
        .await;

    // Assert
    assert!(result.is_err());
    let auth_check = trace.named("forge.auth_check")[0];
    let command = trace.named("forge.command")[0];
    assert_eq!(
        attribute(auth_check, "error.type"),
        Some(&Value::from("execution"))
    );
    assert_eq!(command.parent_span_id, auth_check.span_context.span_id());
    assert_eq!(
        (
            attribute(command, "agentty.forge.kind"),
            attribute(command, "agentty.forge.operation"),
            attribute(command, "agentty.timed_out"),
            attribute(command, "agentty.outcome"),
            attribute(command, "error.type"),
        ),
        (
            Some(&Value::from("GitLab")),
            Some(&Value::from("refresh_review_request")),
            Some(&Value::Bool(true)),
            Some(&Value::from("failed")),
            Some(&Value::from("timeout")),
        )
    );
}

#[tokio::test]
async fn refresh_review_request_stops_on_github_authentication_error() {
    // Arrange
    let remote = github_remote();
    let mut command_runner = MockForgeCommandRunner::new();
    command_runner
        .expect_run()
        .once()
        .withf(|command| {
            command_arguments_are(
                command,
                "gh",
                &["auth", "status", "--hostname", "github.com"],
            )
        })
        .returning(|_| {
            Box::pin(async {
                Ok(failure_output(
                    "You are not logged into any GitHub hosts. Run `gh auth login`.".to_string(),
                ))
            })
        });
    let client = RealReviewRequestClient::new(Arc::new(command_runner));

    // Act
    let error = client
        .refresh_review_request(remote, "#42".to_string())
        .await
        .expect_err("missing auth should stop before refresh");

    // Assert
    assert_eq!(
        error,
        ReviewRequestError::AuthenticationRequired {
            detail: Some(
                "You are not logged into any GitHub hosts. Run `gh auth login`.".to_string()
            ),
            forge_kind: ForgeKind::GitHub,
            host: "github.com".to_string(),
        }
    );
}

#[tokio::test]
async fn review_thread_mutations_authenticate_and_route_to_github_adapter() {
    // Arrange
    let remote = github_remote();
    let mut sequence = Sequence::new();
    let mut command_runner = MockForgeCommandRunner::new();
    for expected_mutation in ["addPullRequestReviewThreadReply", "resolveReviewThread"] {
        command_runner
            .expect_run()
            .once()
            .in_sequence(&mut sequence)
            .withf(|command| {
                command_arguments_are(
                    command,
                    "gh",
                    &["auth", "status", "--hostname", "github.com"],
                )
            })
            .returning(|_| Box::pin(async { Ok(success_output(String::new())) }));
        command_runner
            .expect_run()
            .once()
            .in_sequence(&mut sequence)
            .withf(move |command| {
                command.executable == "gh"
                    && command
                        .arguments
                        .iter()
                        .any(|argument| argument.contains(expected_mutation))
            })
            .returning(|_| Box::pin(async { Ok(success_output(String::new())) }));
    }
    let client = RealReviewRequestClient::new(Arc::new(command_runner));

    // Act
    let reply_result = client
        .reply_to_thread(
            remote.clone(),
            "#42".to_string(),
            "thread-1".to_string(),
            "Addressed.".to_string(),
        )
        .await;
    let resolution_result = client
        .resolve_thread(remote, "#42".to_string(), "thread-1".to_string())
        .await;

    // Assert
    assert_eq!(reply_result, Ok(()));
    assert_eq!(resolution_result, Ok(()));
}

#[tokio::test]
async fn fetch_review_request_attention_authenticates_and_routes_to_github_adapter() {
    // Arrange
    let remote = github_remote();
    let mut sequence = Sequence::new();
    let mut command_runner = MockForgeCommandRunner::new();
    command_runner
        .expect_run()
        .once()
        .in_sequence(&mut sequence)
        .withf(|command| {
            command_arguments_are(
                command,
                "gh",
                &["auth", "status", "--hostname", "github.com"],
            )
        })
        .returning(|_| Box::pin(async { Ok(success_output(String::new())) }));
    command_runner
        .expect_run()
        .once()
        .in_sequence(&mut sequence)
        .withf(|command| {
            command.executable == "gh"
                && command
                    .arguments
                    .iter()
                    .any(|argument| argument.contains("headRefOid mergeable"))
        })
        .returning(|_| {
            Box::pin(async {
                Ok(success_output(
                    r#"[{"data":{"repository":{"pullRequest":{"headRefOid":"abc123","mergeable":"CONFLICTING","statusCheckRollup":null}}}}]"#
                        .to_string(),
                ))
            })
        });
    command_runner
        .expect_run()
        .once()
        .in_sequence(&mut sequence)
        .withf(|command| {
            command.executable == "gh"
                && command
                    .arguments
                    .iter()
                    .any(|argument| argument.contains("reviewThreads(first: 100"))
        })
        .returning(|_| {
            Box::pin(async {
                Ok(success_output(
                    r#"[{"data":{"repository":{"pullRequest":{"reviewThreads":{"nodes":[]}}}}}]"#
                        .to_string(),
                ))
            })
        });
    let client = RealReviewRequestClient::new(Arc::new(command_runner));

    // Act
    let attention = client
        .fetch_review_request_attention(remote, "#42".to_string(), Vec::new())
        .await;

    // Assert
    assert_eq!(
        attention,
        Ok(ReviewRequestAttention {
            has_merge_conflict: true,
            head_commit: "abc123".to_string(),
            ..ReviewRequestAttention::default()
        })
    );
}

#[tokio::test]
async fn fetch_review_request_checks_authenticates_and_reads_no_review_threads() {
    // Arrange
    let remote = github_remote();
    let mut sequence = Sequence::new();
    let mut command_runner = MockForgeCommandRunner::new();
    command_runner
        .expect_run()
        .once()
        .in_sequence(&mut sequence)
        .withf(|command| {
            command_arguments_are(
                command,
                "gh",
                &["auth", "status", "--hostname", "github.com"],
            )
        })
        .returning(|_| Box::pin(async { Ok(success_output(String::new())) }));
    command_runner
        .expect_run()
        .once()
        .in_sequence(&mut sequence)
        .withf(|command| {
            command.executable == "gh"
                && command
                    .arguments
                    .iter()
                    .any(|argument| argument.contains("headRefOid mergeable"))
        })
        .returning(|_| {
            Box::pin(async {
                Ok(success_output(
                    r#"[{"data":{"repository":{"pullRequest":{"headRefOid":"abc123","mergeable":"CONFLICTING","statusCheckRollup":null}}}}]"#
                        .to_string(),
                ))
            })
        });
    let client = RealReviewRequestClient::new(Arc::new(command_runner));

    // Act
    let checks = client
        .fetch_review_request_checks(remote, "#42".to_string())
        .await;

    // Assert
    assert_eq!(
        checks,
        Ok(ReviewRequestAttention {
            has_merge_conflict: true,
            head_commit: "abc123".to_string(),
            ..ReviewRequestAttention::default()
        })
    );
}

#[tokio::test]
async fn rerun_failed_checks_authenticates_and_reruns_each_distinct_workflow_run_once() {
    // Arrange
    let remote = github_remote();
    let mut sequence = Sequence::new();
    let mut command_runner = MockForgeCommandRunner::new();
    command_runner
        .expect_run()
        .once()
        .in_sequence(&mut sequence)
        .withf(|command| {
            command_arguments_are(
                command,
                "gh",
                &["auth", "status", "--hostname", "github.com"],
            )
        })
        .returning(|_| Box::pin(async { Ok(success_output(String::new())) }));
    for workflow_run_id in ["101", "202"] {
        let expected_endpoint =
            format!("repos/agentty-xyz/agentty/actions/runs/{workflow_run_id}/rerun-failed-jobs");
        command_runner
            .expect_run()
            .once()
            .in_sequence(&mut sequence)
            .withf(move |command| {
                command.executable == "gh" && command.arguments.last() == Some(&expected_endpoint)
            })
            .returning(|_| Box::pin(async { Ok(success_output(String::new())) }));
    }
    let client = RealReviewRequestClient::new(Arc::new(command_runner));

    // Act
    let result = client
        .rerun_failed_checks(
            remote,
            vec!["101".to_string(), "202".to_string(), "101".to_string()],
        )
        .await;

    // Assert
    assert_eq!(result, Ok(()));
}

#[tokio::test]
async fn refresh_review_request_authenticates_before_gitlab_refresh() {
    // Arrange
    let remote = gitlab_remote();
    let mut sequence = Sequence::new();
    let mut command_runner = MockForgeCommandRunner::new();
    command_runner
        .expect_run()
        .once()
        .in_sequence(&mut sequence)
        .withf(|command| {
            command_arguments_are(
                command,
                "glab",
                &["auth", "status", "--hostname", "gitlab.com"],
            )
        })
        .returning(|_| Box::pin(async { Ok(success_output(String::new())) }));
    command_runner
        .expect_run()
        .once()
        .in_sequence(&mut sequence)
        .withf(|command| {
            command_arguments_are(
                command,
                "glab",
                &[
                    "mr",
                    "view",
                    "42",
                    "--repo",
                    "https://gitlab.com/agentty-xyz/agentty",
                    "--output",
                    "json",
                ],
            )
        })
        .returning(|_| Box::pin(async { Ok(success_output(gitlab_view_json())) }));
    let client = RealReviewRequestClient::new(Arc::new(command_runner));

    // Act
    let review_request = client
        .refresh_review_request(remote, "!42".to_string())
        .await
        .expect("GitLab refresh should succeed");

    // Assert
    assert_eq!(review_request.display_id, "!42");
    assert_eq!(review_request.forge_kind, ForgeKind::GitLab);
}

#[tokio::test]
async fn merge_review_request_authenticates_before_the_github_recheck() {
    // Arrange
    let mut sequence = Sequence::new();
    let mut command_runner = MockForgeCommandRunner::new();
    command_runner
        .expect_run()
        .once()
        .in_sequence(&mut sequence)
        .withf(|command| command.arguments[..2] == ["auth", "status"])
        .returning(|_| Box::pin(async { Ok(success_output(String::new())) }));
    command_runner
        .expect_run()
        .once()
        .in_sequence(&mut sequence)
        .withf(|command| {
            command.arguments.iter().any(|argument| {
                argument.starts_with("query=") && argument.contains("isMergeQueueEnabled")
            })
        })
        .returning(|_| Box::pin(async { Ok(failure_output("HTTP 502".to_string())) }));
    let client = RealReviewRequestClient::new(Arc::new(command_runner));

    // Act
    let error = client
        .merge_review_request(github_remote(), merge_input())
        .await
        .expect_err("recheck failure should be reported");

    // Assert
    assert_eq!(
        error,
        ReviewRequestError::OperationFailed {
            forge_kind: ForgeKind::GitHub,
            message: "read pull request before merging: HTTP 502".to_string(),
        }
    );
}

#[tokio::test]
async fn merge_review_request_refuses_gitlab_merge_requests() {
    // Arrange
    let mut command_runner = MockForgeCommandRunner::new();
    command_runner
        .expect_run()
        .once()
        .withf(|command| command.arguments[..2] == ["auth", "status"])
        .returning(|_| Box::pin(async { Ok(success_output(String::new())) }));
    let client = RealReviewRequestClient::new(Arc::new(command_runner));

    // Act
    let outcome = client
        .merge_review_request(gitlab_remote(), merge_input())
        .await;

    // Assert
    assert_eq!(
        outcome,
        Ok(ReviewRequestMergeOutcome::Refused {
            reason: "Agentty merges only GitHub pull requests".to_string(),
        })
    );
}

#[tokio::test]
async fn mark_ready_for_review_runs_gh_pr_ready_after_authentication() {
    // Arrange
    let mut sequence = Sequence::new();
    let mut command_runner = MockForgeCommandRunner::new();
    command_runner
        .expect_run()
        .once()
        .in_sequence(&mut sequence)
        .withf(|command| command.arguments[..2] == ["auth", "status"])
        .returning(|_| Box::pin(async { Ok(success_output(String::new())) }));
    command_runner
        .expect_run()
        .once()
        .in_sequence(&mut sequence)
        .withf(|command| {
            command_arguments_are(
                command,
                "gh",
                &[
                    "pr",
                    "ready",
                    "42",
                    "--repo",
                    "github.com/agentty-xyz/agentty",
                ],
            )
        })
        .returning(|_| Box::pin(async { Ok(success_output(String::new())) }));
    let client = RealReviewRequestClient::new(Arc::new(command_runner));

    // Act
    let result = client
        .mark_ready_for_review(github_remote(), "#42".to_string())
        .await;

    // Assert
    assert_eq!(result, Ok(()));
}

#[tokio::test]
async fn mark_ready_for_review_reports_a_failed_gh_pr_ready() {
    // Arrange
    let mut command_runner = MockForgeCommandRunner::new();
    command_runner
        .expect_run()
        .once()
        .withf(|command| command.arguments[..2] == ["auth", "status"])
        .returning(|_| Box::pin(async { Ok(success_output(String::new())) }));
    command_runner
        .expect_run()
        .once()
        .withf(|command| command.arguments[..2] == ["pr", "ready"])
        .returning(|_| Box::pin(async { Ok(failure_output("HTTP 502".to_string())) }));
    let client = RealReviewRequestClient::new(Arc::new(command_runner));

    // Act
    let result = client
        .mark_ready_for_review(github_remote(), "#42".to_string())
        .await;

    // Assert
    assert_eq!(
        result,
        Err(ReviewRequestError::OperationFailed {
            forge_kind: ForgeKind::GitHub,
            message: "mark pull request ready for review: HTTP 502".to_string(),
        })
    );
}

#[tokio::test]
async fn retarget_review_request_runs_gh_pr_edit_base_after_authentication() {
    // Arrange
    let mut sequence = Sequence::new();
    let mut command_runner = MockForgeCommandRunner::new();
    command_runner
        .expect_run()
        .once()
        .in_sequence(&mut sequence)
        .withf(|command| command.arguments[..2] == ["auth", "status"])
        .returning(|_| Box::pin(async { Ok(success_output(String::new())) }));
    command_runner
        .expect_run()
        .once()
        .in_sequence(&mut sequence)
        .withf(|command| {
            command_arguments_are(
                command,
                "gh",
                &[
                    "pr",
                    "edit",
                    "42",
                    "--repo",
                    "github.com/agentty-xyz/agentty",
                    "--base",
                    "feature/base",
                ],
            )
        })
        .returning(|_| Box::pin(async { Ok(success_output(String::new())) }));
    let client = RealReviewRequestClient::new(Arc::new(command_runner));

    // Act
    let result = client
        .retarget_review_request(
            github_remote(),
            "#42".to_string(),
            "feature/base".to_string(),
        )
        .await;

    // Assert
    assert_eq!(result, Ok(()));
}

#[tokio::test]
async fn retarget_review_request_reports_a_failed_gh_pr_edit() {
    // Arrange
    let mut command_runner = MockForgeCommandRunner::new();
    command_runner
        .expect_run()
        .once()
        .withf(|command| command.arguments[..2] == ["auth", "status"])
        .returning(|_| Box::pin(async { Ok(success_output(String::new())) }));
    command_runner
        .expect_run()
        .once()
        .withf(|command| command.arguments[..2] == ["pr", "edit"])
        .returning(|_| Box::pin(async { Ok(failure_output("HTTP 422".to_string())) }));
    let client = RealReviewRequestClient::new(Arc::new(command_runner));

    // Act
    let result = client
        .retarget_review_request(github_remote(), "#42".to_string(), "main".to_string())
        .await;

    // Assert
    assert_eq!(
        result,
        Err(ReviewRequestError::OperationFailed {
            forge_kind: ForgeKind::GitHub,
            message: "change pull-request base branch: HTTP 422".to_string(),
        })
    );
}

#[tokio::test]
async fn retarget_review_request_refuses_a_branch_read_as_an_option_before_any_command() {
    // Arrange
    let client = RealReviewRequestClient::new(Arc::new(MockForgeCommandRunner::new()));

    for target_branch in ["--draft", "-b", "", "  "] {
        // Act
        let result = client
            .retarget_review_request(
                github_remote(),
                "#42".to_string(),
                target_branch.to_string(),
            )
            .await;

        // Assert
        assert_eq!(
            result,
            Err(ReviewRequestError::OperationFailed {
                forge_kind: ForgeKind::GitHub,
                message: format!(
                    "invalid pull-request base branch: `{}`",
                    target_branch.escape_debug()
                ),
            })
        );
    }
}

#[tokio::test]
async fn mark_ready_and_retarget_refuse_a_malformed_display_id_before_any_command() {
    // Arrange
    let client = RealReviewRequestClient::new(Arc::new(MockForgeCommandRunner::new()));

    // Act
    let mark_ready = client
        .mark_ready_for_review(github_remote(), "--web".to_string())
        .await;
    let retarget = client
        .retarget_review_request(github_remote(), "!42".to_string(), "main".to_string())
        .await;

    // Assert
    assert!(matches!(
        mark_ready,
        Err(ReviewRequestError::OperationFailed {
            forge_kind: ForgeKind::GitHub,
            ..
        })
    ));
    assert!(matches!(
        retarget,
        Err(ReviewRequestError::OperationFailed {
            forge_kind: ForgeKind::GitHub,
            ..
        })
    ));
}

#[tokio::test]
async fn mark_ready_for_review_runs_glab_mr_update_after_authentication() {
    // Arrange
    let mut sequence = Sequence::new();
    let mut command_runner = MockForgeCommandRunner::new();
    command_runner
        .expect_run()
        .once()
        .in_sequence(&mut sequence)
        .withf(|command| command_arguments_start_with(command, &["auth", "status"]))
        .returning(|_| Box::pin(async { Ok(success_output(String::new())) }));
    expect_gitlab_version_checks(&mut command_runner, &mut sequence);
    command_runner
        .expect_run()
        .once()
        .in_sequence(&mut sequence)
        .withf(|command| {
            command_arguments_are(
                command,
                "glab",
                &[
                    "mr",
                    "update",
                    "42",
                    "--repo",
                    "https://gitlab.com/agentty-xyz/agentty",
                    "--ready",
                    "--yes",
                ],
            )
        })
        .returning(|_| Box::pin(async { Ok(success_output(String::new())) }));
    command_runner
        .expect_run()
        .once()
        .in_sequence(&mut sequence)
        .withf(|command| command.arguments[..2] == ["mr", "view"])
        .returning(|_| {
            Box::pin(async { Ok(success_output(r#"{"draft":false,"iid":42,"source_branch":"a","state":"opened","target_branch":"main","title":"t","web_url":"u"}"#.to_string())) })
        });
    let client = RealReviewRequestClient::new(Arc::new(command_runner));

    // Act
    let result = client
        .mark_ready_for_review(gitlab_remote(), "!42".to_string())
        .await;

    // Assert
    assert_eq!(result, Ok(()));
}

#[tokio::test]
async fn retarget_review_request_runs_glab_mr_update_target_branch_after_authentication() {
    // Arrange
    let mut sequence = Sequence::new();
    let mut command_runner = MockForgeCommandRunner::new();
    command_runner
        .expect_run()
        .once()
        .in_sequence(&mut sequence)
        .withf(|command| command_arguments_start_with(command, &["auth", "status"]))
        .returning(|_| Box::pin(async { Ok(success_output(String::new())) }));
    expect_gitlab_version_checks(&mut command_runner, &mut sequence);
    command_runner
        .expect_run()
        .once()
        .in_sequence(&mut sequence)
        .withf(|command| {
            command_arguments_are(
                command,
                "glab",
                &[
                    "mr",
                    "update",
                    "42",
                    "--repo",
                    "https://gitlab.com/agentty-xyz/agentty",
                    "--target-branch",
                    "feature/base",
                    "--yes",
                ],
            )
        })
        .returning(|_| Box::pin(async { Ok(success_output(String::new())) }));
    let client = RealReviewRequestClient::new(Arc::new(command_runner));

    // Act
    let result = client
        .retarget_review_request(
            gitlab_remote(),
            "!42".to_string(),
            "feature/base".to_string(),
        )
        .await;

    // Assert
    assert_eq!(result, Ok(()));
}

#[tokio::test]
async fn mark_ready_and_retarget_refuse_invalid_gitlab_input_before_any_command() {
    // Arrange
    let client = RealReviewRequestClient::new(Arc::new(MockForgeCommandRunner::new()));

    // Act
    let mark_ready = client
        .mark_ready_for_review(gitlab_remote(), "--web".to_string())
        .await;
    let bad_id = client
        .retarget_review_request(gitlab_remote(), "--web".to_string(), "main".to_string())
        .await;
    let bad_branch = client
        .retarget_review_request(gitlab_remote(), "!42".to_string(), "--draft".to_string())
        .await;

    // Assert
    for result in [mark_ready, bad_id, bad_branch] {
        assert!(matches!(
            result,
            Err(ReviewRequestError::OperationFailed {
                forge_kind: ForgeKind::GitLab,
                ..
            })
        ));
    }
}

/// Returns a merge input for a ready review request `#42`.
fn merge_input() -> MergeReviewRequestInput {
    MergeReviewRequestInput {
        display_id: "#42".to_string(),
        expected_head_commit: None,
        mode: ReviewRequestMergeMode::Ready,
    }
}

/// Returns whether the arguments of `command` begin with `prefix`, which a
/// command with fewer arguments never does.
fn command_arguments_start_with(command: &ForgeCommand, prefix: &[&str]) -> bool {
    command
        .arguments
        .iter()
        .map(String::as_str)
        .take(prefix.len())
        .eq(prefix.iter().copied())
        && command.arguments.len() >= prefix.len()
}

/// Returns whether `command` exactly matches one expected CLI invocation.
fn command_arguments_are(
    command: &ForgeCommand,
    executable: &'static str,
    arguments: &[&str],
) -> bool {
    let expected_arguments = arguments
        .iter()
        .map(|argument| (*argument).to_string())
        .collect::<Vec<_>>();

    command.executable == executable && command.arguments == expected_arguments
}

/// Expects, next in `sequence`, the two version commands of the first graph
/// node call for a GitLab host, both answering a supported version.
fn expect_gitlab_version_checks(
    command_runner: &mut MockForgeCommandRunner,
    sequence: &mut Sequence,
) {
    command_runner
        .expect_run()
        .once()
        .in_sequence(sequence)
        .withf(|command| command_arguments_are(command, "glab", &["version"]))
        .returning(|_| Box::pin(async { Ok(success_output("glab 1.133.0 (abc)\n".to_string())) }));
    command_runner
        .expect_run()
        .once()
        .in_sequence(sequence)
        .withf(|command| {
            command_arguments_are(
                command,
                "glab",
                &["api", "--hostname", "gitlab.com", "/version"],
            )
        })
        .returning(|_| {
            Box::pin(async { Ok(success_output(r#"{"version":"18.1.1-ee"}"#.to_string())) })
        });
}

/// Builds one normalized GitHub remote for client routing tests.
fn github_remote() -> ForgeRemote {
    ForgeRemote {
        forge_kind: ForgeKind::GitHub,
        host: "github.com".to_string(),
        namespace: "agentty-xyz".to_string(),
        project: "agentty".to_string(),
        repo_url: "https://github.com/agentty-xyz/agentty.git".to_string(),
        web_url: "https://github.com/agentty-xyz/agentty".to_string(),
    }
}

/// Builds one normalized GitLab remote for client routing tests.
fn gitlab_remote() -> ForgeRemote {
    ForgeRemote {
        forge_kind: ForgeKind::GitLab,
        host: "gitlab.com".to_string(),
        namespace: "agentty-xyz".to_string(),
        project: "agentty".to_string(),
        repo_url: "https://gitlab.com/agentty-xyz/agentty.git".to_string(),
        web_url: "https://gitlab.com/agentty-xyz/agentty".to_string(),
    }
}

/// Builds one successful command output with `stdout`.
fn success_output(stdout: String) -> ForgeCommandOutput {
    ForgeCommandOutput {
        exit_code: Some(0),
        stderr: String::new(),
        stdout,
    }
}

/// Builds one failed command output with `stderr`.
fn failure_output(stderr: String) -> ForgeCommandOutput {
    ForgeCommandOutput {
        exit_code: Some(1),
        stderr,
        stdout: String::new(),
    }
}

/// Returns one representative GitHub pull-request JSON response.
fn github_view_json() -> String {
    r#"{
        "data": {"repository": {"pullRequest": {
            "number": 42,
            "title": "Add forge review support",
            "state": "OPEN",
            "url": "https://github.com/agentty-xyz/agentty/pull/42",
            "baseRefName": "main",
            "headRefName": "feature/forge",
            "isDraft": false,
            "mergeStateStatus": "CLEAN",
            "reviewDecision": "APPROVED",
            "mergedAt": null
        }}}
    }"#
    .to_string()
}

/// Returns one representative GitLab merge-request JSON response.
fn gitlab_view_json() -> String {
    r#"{
        "draft": true,
        "detailed_merge_status": "can_be_merged",
        "iid": 42,
        "merge_status": "can_be_merged",
        "merged_at": null,
        "source_branch": "feature/forge",
        "state": "opened",
        "target_branch": "main",
        "title": "Add forge review support",
        "description": "Current description.",
        "web_url": "https://gitlab.com/agentty-xyz/agentty/-/merge_requests/42"
    }"#
    .to_string()
}

#[tokio::test]
async fn reading_pull_requests_in_any_state_authenticates_first_and_stops_on_failure() {
    // Arrange: `gh auth status` fails, so no API command may run.
    let mut command_runner = MockForgeCommandRunner::new();
    command_runner
        .expect_run()
        .times(2)
        .withf(|command| {
            command_arguments_are(
                command,
                "gh",
                &["auth", "status", "--hostname", "github.com"],
            )
        })
        .returning(|_| {
            Box::pin(async {
                Ok(failure_output(
                    "You are not logged into any GitHub hosts. Run `gh auth login`.".to_string(),
                ))
            })
        });
    let client = RealReviewRequestClient::new(Arc::new(command_runner));

    // Act
    let listed = client
        .find_all_by_source_branch(github_remote(), "wt/a1b2c3d4".to_string())
        .await;
    let read = client
        .review_request_head(github_remote(), "#12".to_string())
        .await;

    // Assert
    assert!(
        matches!(
            listed,
            Err(ReviewRequestError::AuthenticationRequired { .. })
        ),
        "{listed:?}"
    );
    assert!(
        matches!(read, Err(ReviewRequestError::AuthenticationRequired { .. })),
        "{read:?}"
    );
}

#[tokio::test]
async fn reading_pull_requests_in_any_state_routes_to_github_after_authentication() {
    // Arrange
    let mut sequence = Sequence::new();
    let mut command_runner = MockForgeCommandRunner::new();
    let list: &[&str] = &[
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
    ];
    let read: &[&str] = &[
        "api",
        "--hostname",
        "github.com",
        "--method",
        "GET",
        "repos/agentty-xyz/agentty/pulls/12",
    ];
    for (arguments, answer) in [(list, "[]"), (read, "not json")] {
        command_runner
            .expect_run()
            .once()
            .in_sequence(&mut sequence)
            .withf(|command| command.arguments[..2] == ["auth", "status"])
            .returning(|_| Box::pin(async { Ok(success_output(String::new())) }));
        command_runner
            .expect_run()
            .once()
            .in_sequence(&mut sequence)
            .withf(move |command| command_arguments_are(command, "gh", arguments))
            .return_once(move |_| Box::pin(async move { Ok(success_output(answer.to_string())) }));
    }
    let client = RealReviewRequestClient::new(Arc::new(command_runner));

    // Act
    let listed = client
        .find_all_by_source_branch(github_remote(), "wt/a1b2c3d4".to_string())
        .await;
    let read = client
        .review_request_head(github_remote(), "#12".to_string())
        .await;

    // Assert
    assert_eq!(listed, Ok(Vec::new()));
    assert!(
        matches!(read, Err(ReviewRequestError::OperationFailed { .. })),
        "{read:?}"
    );
}

#[tokio::test]
async fn gitlab_reads_merge_requests_in_any_state_after_authentication() {
    // Arrange: both reads authenticate, then run their exact `glab api`
    // commands.
    let mut sequence = Sequence::new();
    let mut command_runner = MockForgeCommandRunner::new();
    let list: &[&str] = &[
        "api",
        "--hostname",
        "gitlab.com",
        "/projects/agentty-xyz%2Fagentty/merge_requests?source_branch=wt%2Fa1b2c3d4&state=all&\
         order_by=created_at&sort=desc&per_page=100",
    ];
    let read: &[&str] = &[
        "api",
        "--hostname",
        "gitlab.com",
        "/projects/agentty-xyz%2Fagentty/merge_requests/12",
    ];
    let merge_request = serde_json::json!({
        "draft": true, "id": 1012, "iid": 12, "merged_at": null,
        "sha": "0123456789abcdef0123456789abcdef01234567", "source_project_id": 7,
        "state": "opened", "target_branch": "main", "target_project_id": 7, "title": "Add the parser",
    })
    .to_string();
    for (index, (arguments, answer)) in [(list, "[]".to_string()), (read, merge_request)]
        .into_iter()
        .enumerate()
    {
        command_runner
            .expect_run()
            .once()
            .in_sequence(&mut sequence)
            .withf(|command| {
                command_arguments_are(
                    command,
                    "glab",
                    &["auth", "status", "--hostname", "gitlab.com"],
                )
            })
            .returning(|_| Box::pin(async { Ok(success_output(String::new())) }));
        // Only the first node call for the host checks the versions.
        if index == 0 {
            expect_gitlab_version_checks(&mut command_runner, &mut sequence);
        }
        command_runner
            .expect_run()
            .once()
            .in_sequence(&mut sequence)
            .withf(move |command| command_arguments_are(command, "glab", arguments))
            .return_once(move |_| Box::pin(async move { Ok(success_output(answer)) }));
    }
    let client = RealReviewRequestClient::new(Arc::new(command_runner));

    // Act
    let listed = client
        .find_all_by_source_branch(gitlab_remote(), "wt/a1b2c3d4".to_string())
        .await;
    let read = client
        .review_request_head(gitlab_remote(), "!12".to_string())
        .await;

    // Assert
    assert_eq!(listed, Ok(Vec::new()));
    assert_eq!(
        read.map(|head| (head.display_id, head.is_draft, head.web_url)),
        Ok((
            "!12".to_string(),
            true,
            "https://gitlab.com/agentty-xyz/agentty/-/merge_requests/12".to_string()
        ))
    );
}

/// A runner that answers every command a GitLab create runs, counting the
/// commands that read a version.
fn gitlab_runner_counting_version_commands(counter: &Arc<AtomicUsize>) -> MockForgeCommandRunner {
    let counter = Arc::clone(counter);
    let mut command_runner = MockForgeCommandRunner::new();
    command_runner.expect_run().returning(move |command| {
        let is_version = command.arguments == ["version"]
            || command
                .arguments
                .last()
                .is_some_and(|last| last == "/version");
        if is_version {
            counter.fetch_add(1, Ordering::SeqCst);
        }
        let stdout = match command.arguments.as_slice() {
            [first, ..] if first == "version" => "glab 1.133.0 (abc)\n".to_string(),
            [.., last] if last == "/version" => r#"{"version":"18.1.1-ee"}"#.to_string(),
            [first, second, ..] if first == "mr" && second == "create" => {
                "https://gitlab.com/agentty-xyz/agentty/-/merge_requests/42\n".to_string()
            }
            [first, second, ..] if first == "mr" && second == "view" => gitlab_view_json(),
            [first, second, ..] if first == "mr" && second == "list" => "[]".to_string(),
            _ => String::new(),
        };

        Box::pin(async move { Ok(success_output(stdout)) })
    });

    command_runner
}

#[tokio::test]
async fn only_a_node_request_checks_gitlab_versions_before_it_is_created() {
    // Arrange
    let cases = [(false, 0), (true, 2)];

    for (for_graph_node, expected_version_commands) in cases {
        let counter = Arc::new(AtomicUsize::new(0));
        let client = RealReviewRequestClient::new(Arc::new(
            gitlab_runner_counting_version_commands(&counter),
        ));
        let input = CreateReviewRequestInput {
            body: None,
            source_branch: "feature/forge".to_string(),
            target_branch: "main".to_string(),
            title: "Add forge boundary".to_string(),
            for_graph_node,
        };

        // Act
        let created = client.create_review_request(gitlab_remote(), input).await;

        // Assert
        assert!(created.is_ok(), "{for_graph_node}: {created:?}");
        assert_eq!(
            counter.load(Ordering::SeqCst),
            expected_version_commands,
            "{for_graph_node}"
        );
    }
}

#[tokio::test]
async fn session_calls_on_gitlab_run_no_version_command() {
    // Arrange
    let counter = Arc::new(AtomicUsize::new(0));
    let client =
        RealReviewRequestClient::new(Arc::new(gitlab_runner_counting_version_commands(&counter)));

    // Act
    let refreshed = client
        .refresh_review_request(gitlab_remote(), "!42".to_string())
        .await;
    let found = client
        .find_by_source_branch(gitlab_remote(), "feature/forge".to_string())
        .await;

    // Assert
    assert!(refreshed.is_ok());
    assert!(found.is_ok());
    assert_eq!(counter.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn a_node_call_on_an_older_glab_is_refused_before_it_runs() {
    // Arrange: only the authentication and `glab version` commands may run.
    let mut sequence = Sequence::new();
    let mut command_runner = MockForgeCommandRunner::new();
    command_runner
        .expect_run()
        .once()
        .in_sequence(&mut sequence)
        .withf(|command| command_arguments_start_with(command, &["auth", "status"]))
        .returning(|_| Box::pin(async { Ok(success_output(String::new())) }));
    command_runner
        .expect_run()
        .once()
        .in_sequence(&mut sequence)
        .withf(|command| command_arguments_are(command, "glab", &["version"]))
        .returning(|_| Box::pin(async { Ok(success_output("glab 1.100.0 (abc)\n".to_string())) }));
    let client = RealReviewRequestClient::new(Arc::new(command_runner));

    // Act
    let result = client
        .retarget_review_request(gitlab_remote(), "!42".to_string(), "main".to_string())
        .await;

    // Assert
    assert_eq!(
        result,
        Err(ReviewRequestError::UnsupportedVersion {
            forge_kind: ForgeKind::GitLab,
            component: ForgeComponent::Cli,
            found: Some("1.100.0".to_string()),
            needed: "1.133.0".to_string(),
        })
    );
}

#[tokio::test]
async fn every_node_call_on_gitlab_reads_both_versions_before_it_runs() {
    // Arrange: one fresh client per call, so each is the first for the host.
    let calls: [&str; 5] = [
        "find_all_by_source_branch",
        "review_request_head",
        "mark_ready_for_review",
        "retarget_review_request",
        "fetch_review_request_checks",
    ];

    for call in calls {
        let counter = Arc::new(AtomicUsize::new(0));
        let client = RealReviewRequestClient::new(Arc::new(
            gitlab_runner_counting_version_commands(&counter),
        ));

        // Act: whether the call itself succeeds on the canned answers does
        // not matter here, only that it asked for the versions first.
        match call {
            "find_all_by_source_branch" => {
                let _ = client
                    .find_all_by_source_branch(gitlab_remote(), "wt/a".to_string())
                    .await;
            }
            "review_request_head" => {
                let _ = client
                    .review_request_head(gitlab_remote(), "!42".to_string())
                    .await;
            }
            "mark_ready_for_review" => {
                let _ = client
                    .mark_ready_for_review(gitlab_remote(), "!42".to_string())
                    .await;
            }
            "retarget_review_request" => {
                let _ = client
                    .retarget_review_request(gitlab_remote(), "!42".to_string(), "main".to_string())
                    .await;
            }
            _ => {
                let _ = client
                    .fetch_review_request_checks(gitlab_remote(), "!42".to_string())
                    .await;
            }
        }

        // Assert
        assert_eq!(counter.load(Ordering::SeqCst), 2, "{call}");
    }
}
