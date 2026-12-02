//! Pull requests linked into a `GitHub` stack through `gh stack link`: the
//! exact command, inputs refused before any command, every reason a stack is
//! not linked, and forges without stacks.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use super::support_test::{failure_output, github_remote, success_output};
use crate::client::{RealReviewRequestClient, ReviewRequestClient};
use crate::command::{ForgeCommand, ForgeCommandError, ForgeCommandOutput, MockForgeCommandRunner};
use crate::github::GitHubReviewRequestAdapter;
use crate::model::{
    ForgeKind, ForgeRemote, LinkStackInput, ReviewRequestError, StackLinkOutcome, StackUnavailable,
};

/// Success line `gh stack link` prints when it creates a stack, without a
/// terminal.
const CREATED_STDERR: &str = "Checking existing stacks...\nLooking up PRs for 3 branches...\n✓ \
                              Created stack with 3 PRs (stack #17 \
                              (https://github.com/agentty-xyz/agentty/stacks/17))\n";

/// Success line `gh stack link` prints when the stack already matches.
const UP_TO_DATE_STDERR: &str =
    "✓ Linked to the existing stack on GitHub (3 PRs, already up to date)\n";

/// The `GitHub` remote of a session worktree.
fn worktree_remote() -> ForgeRemote {
    ForgeRemote {
        command_working_directory: Some(PathBuf::from("/tmp/agentty/wt/a1b2c3d4")),
        ..github_remote()
    }
}

/// Three pull requests, bottom to top, based on `main`.
fn three_pull_requests() -> LinkStackInput {
    LinkStackInput {
        base_branch: "main".to_string(),
        display_ids: vec!["#41".to_string(), "#42".to_string(), "43".to_string()],
    }
}

/// The exact `gh stack link` command for [`three_pull_requests`].
fn expected_link_command() -> ForgeCommand {
    ForgeCommand {
        arguments: [
            "stack",
            "link",
            "--base",
            "main",
            "https://github.com/agentty-xyz/agentty/pull/41",
            "https://github.com/agentty-xyz/agentty/pull/42",
            "https://github.com/agentty-xyz/agentty/pull/43",
        ]
        .map(str::to_string)
        .to_vec(),
        environment: vec![
            ("CLICOLOR".to_string(), "0".to_string()),
            ("NO_COLOR".to_string(), "1".to_string()),
            (
                "GH_REPO".to_string(),
                "github.com/agentty-xyz/agentty".to_string(),
            ),
        ],
        executable: "gh",
        working_directory: Some(PathBuf::from("/tmp/agentty/wt/a1b2c3d4")),
    }
}

/// A client whose `gh` passes authentication and then answers the link
/// command with `link_result`.
fn client_linking(
    link_result: Result<ForgeCommandOutput, ForgeCommandError>,
) -> RealReviewRequestClient {
    let mut command_runner = MockForgeCommandRunner::new();
    command_runner
        .expect_run()
        .once()
        .withf(|command| command.arguments.starts_with(&["auth".to_string()]))
        .returning(|_| Box::pin(async { Ok(success_output(String::new())) }));
    command_runner
        .expect_run()
        .once()
        .withf(|command| command == &expected_link_command())
        .return_once(move |_| Box::pin(async move { link_result }));

    RealReviewRequestClient::new(Arc::new(command_runner))
}

/// A client whose `gh` must never run.
fn client_running_nothing() -> RealReviewRequestClient {
    RealReviewRequestClient::new(Arc::new(MockForgeCommandRunner::new()))
}

/// A `gh stack link` run that exits with `exit_code` and prints `stderr`.
fn exited(exit_code: i32, stderr: &str) -> ForgeCommandOutput {
    ForgeCommandOutput {
        exit_code: Some(exit_code),
        stderr: stderr.to_string(),
        stdout: String::new(),
    }
}

#[tokio::test]
async fn link_stack_runs_gh_stack_link_with_urls_and_reads_the_stack_number() {
    // Arrange
    let client = client_linking(Ok(exited(0, CREATED_STDERR)));

    // Act
    let outcome = client
        .link_stack(worktree_remote(), three_pull_requests())
        .await;

    // Assert
    assert_eq!(
        outcome,
        Ok(StackLinkOutcome::Linked {
            stack_number: Some(17)
        })
    );
}

#[tokio::test]
async fn link_stack_reads_the_stack_number_from_standard_output() {
    // Arrange
    let client = client_linking(Ok(success_output(
        "✓ Updated stack to 3 PRs (stack #8)\n".to_string(),
    )));

    // Act
    let outcome = client
        .link_stack(worktree_remote(), three_pull_requests())
        .await;

    // Assert
    assert_eq!(
        outcome,
        Ok(StackLinkOutcome::Linked {
            stack_number: Some(8)
        })
    );
}

#[tokio::test]
async fn link_stack_answers_linked_without_a_number_the_output_does_not_name() {
    // Arrange
    let client = client_linking(Ok(exited(0, UP_TO_DATE_STDERR)));

    // Act
    let outcome = client
        .link_stack(worktree_remote(), three_pull_requests())
        .await;

    // Assert
    assert_eq!(outcome, Ok(StackLinkOutcome::Linked { stack_number: None }));
}

#[tokio::test]
async fn link_stack_answers_linked_without_a_number_for_an_up_to_date_stack_of_prs() {
    // Arrange
    let client = client_linking(Ok(exited(0, "✓ Stack with 3 PRs is already up to date\n")));

    // Act
    let outcome = client
        .link_stack(worktree_remote(), three_pull_requests())
        .await;

    // Assert
    assert_eq!(outcome, Ok(StackLinkOutcome::Linked { stack_number: None }));
}

#[tokio::test]
async fn link_stack_reads_the_number_of_an_up_to_date_stack_with_its_link() {
    // Arrange
    let client = client_linking(Ok(exited(
        0,
        "✓ Stack #12 (https://github.com/agentty-xyz/agentty/stacks/12) is already up to date\n",
    )));

    // Act
    let outcome = client
        .link_stack(worktree_remote(), three_pull_requests())
        .await;

    // Assert
    assert_eq!(
        outcome,
        Ok(StackLinkOutcome::Linked {
            stack_number: Some(12)
        })
    );
}

#[tokio::test]
async fn link_stack_reads_the_number_of_a_created_stack_with_its_link() {
    // Arrange
    let client = client_linking(Ok(exited(
        0,
        "✓ Created stack with 2 PRs (stack #12 \
         (https://github.com/agentty-xyz/agentty/stacks/12))\n",
    )));

    // Act
    let outcome = client
        .link_stack(worktree_remote(), three_pull_requests())
        .await;

    // Assert
    assert_eq!(
        outcome,
        Ok(StackLinkOutcome::Linked {
            stack_number: Some(12)
        })
    );
}

#[tokio::test]
async fn link_stack_answers_linked_without_a_number_after_an_empty_stack_mark() {
    // Arrange
    let client = client_linking(Ok(exited(0, "✓ Created stack with 3 PRs (stack #)\n")));

    // Act
    let outcome = client
        .link_stack(worktree_remote(), three_pull_requests())
        .await;

    // Assert
    assert_eq!(outcome, Ok(StackLinkOutcome::Linked { stack_number: None }));
}

#[tokio::test]
async fn link_stack_answers_extension_missing_when_gh_has_no_stack_command() {
    // Arrange
    let client = client_linking(Ok(failure_output(
        "unknown command \"stack\" for \"gh\"\n\nUsage:  gh <command> <subcommand> [flags]\n"
            .to_string(),
    )));

    // Act
    let outcome = client
        .link_stack(worktree_remote(), three_pull_requests())
        .await;

    // Assert
    assert_eq!(
        outcome,
        Ok(StackLinkOutcome::Unavailable(
            StackUnavailable::ExtensionMissing
        ))
    );
}

#[tokio::test]
async fn link_stack_answers_not_enabled_from_the_extension_exit_status() {
    // Arrange
    let client = client_linking(Ok(exited(9, "")));

    // Act
    let outcome = client
        .link_stack(worktree_remote(), three_pull_requests())
        .await;

    // Assert
    assert_eq!(
        outcome,
        Ok(StackLinkOutcome::Unavailable(StackUnavailable::NotEnabled))
    );
}

#[tokio::test]
async fn link_stack_answers_not_enabled_from_the_extension_warning() {
    // Arrange
    let client = client_linking(Ok(failure_output(
        "Checking existing stacks...\n⚠ Stacked PRs are not enabled for this repository\n"
            .to_string(),
    )));

    // Act
    let outcome = client
        .link_stack(worktree_remote(), three_pull_requests())
        .await;

    // Assert
    assert_eq!(
        outcome,
        Ok(StackLinkOutcome::Unavailable(StackUnavailable::NotEnabled))
    );
}

#[tokio::test]
async fn link_stack_answers_refused_with_the_reason_of_another_failure() {
    // Arrange
    let client = client_linking(Ok(exited(
        4,
        "✗ Failed to create stack (HTTP 422): pull request 42 is already in another stack\n",
    )));

    // Act
    let outcome = client
        .link_stack(worktree_remote(), three_pull_requests())
        .await;

    // Assert
    assert_eq!(
        outcome,
        Ok(StackLinkOutcome::Unavailable(StackUnavailable::Refused {
            reason: "✗ Failed to create stack (HTTP 422): pull request 42 is already in another \
                     stack"
                .to_string(),
        }))
    );
}

#[tokio::test]
async fn link_stack_keeps_only_the_error_line_without_escapes_or_controls() {
    // Arrange
    let client = client_linking(Ok(exited(
        4,
        "Checking existing stacks...\nLooking up PRs for 3 branches...\n\u{1b}7\u{1b}[31m✗\u{1b}[0m \
         Failed to add to stack (HTTP 422): \u{1b}]8;;https://example.com\u{7}denied\u{1b}]8;;\
         \u{1b}\\\u{7}\u{0}\nTrailing progress line\n",
    )));

    // Act
    let outcome = client
        .link_stack(worktree_remote(), three_pull_requests())
        .await;

    // Assert
    assert_eq!(
        outcome,
        Ok(StackLinkOutcome::Unavailable(StackUnavailable::Refused {
            reason: "✗ Failed to add to stack (HTTP 422): denied".to_string(),
        }))
    );
}

#[tokio::test]
async fn link_stack_keeps_the_last_line_cut_to_two_hundred_characters() {
    // Arrange
    let long_line = "x".repeat(300);
    let client = client_linking(Ok(exited(
        1,
        &format!("Checking existing stacks...\n\u{1b}[1m{long_line}\u{1b}[0m\n\n"),
    )));

    // Act
    let outcome = client
        .link_stack(worktree_remote(), three_pull_requests())
        .await;

    // Assert
    assert_eq!(
        outcome,
        Ok(StackLinkOutcome::Unavailable(StackUnavailable::Refused {
            reason: format!("{}…", "x".repeat(199)),
        }))
    );
}

#[tokio::test]
async fn link_stack_names_the_failure_when_the_output_is_only_escapes() {
    // Arrange
    let client = client_linking(Ok(exited(1, "\u{1b}[0m\n\u{1b}[2K\n")));

    // Act
    let outcome = client
        .link_stack(worktree_remote(), three_pull_requests())
        .await;

    // Assert
    assert_eq!(
        outcome,
        Ok(StackLinkOutcome::Unavailable(StackUnavailable::Refused {
            reason: "gh stack link failed".to_string(),
        }))
    );
}

#[tokio::test]
async fn link_stack_answers_refused_when_the_command_times_out() {
    // Arrange
    let client = client_linking(Err(ForgeCommandError::TimedOut {
        executable: "gh".to_string(),
        timeout: Duration::from_secs(120),
    }));

    // Act
    let outcome = client
        .link_stack(worktree_remote(), three_pull_requests())
        .await;

    // Assert
    let reason = ReviewRequestError::OperationFailed {
        forge_kind: ForgeKind::GitHub,
        message: "`gh` timed out after 120 seconds while contacting github.com".to_string(),
    }
    .detail_message();
    assert_eq!(
        outcome,
        Ok(StackLinkOutcome::Unavailable(StackUnavailable::Refused {
            reason
        }))
    );
}

#[tokio::test]
async fn link_stack_answers_refused_when_the_command_cannot_run() {
    // Arrange
    let client = client_linking(Err(ForgeCommandError::SpawnFailed {
        executable: "gh".to_string(),
        message: "permission denied".to_string(),
    }));

    // Act
    let outcome = client
        .link_stack(worktree_remote(), three_pull_requests())
        .await;

    // Assert
    let reason = ReviewRequestError::OperationFailed {
        forge_kind: ForgeKind::GitHub,
        message: "failed to execute `gh`: permission denied".to_string(),
    }
    .detail_message();
    assert_eq!(
        outcome,
        Ok(StackLinkOutcome::Unavailable(StackUnavailable::Refused {
            reason
        }))
    );
}

#[tokio::test]
async fn link_stack_fails_when_authentication_fails_and_runs_no_link() {
    // Arrange
    let mut command_runner = MockForgeCommandRunner::new();
    command_runner
        .expect_run()
        .once()
        .withf(|command| command.arguments.starts_with(&["auth".to_string()]))
        .returning(|_| {
            Box::pin(async {
                Ok(failure_output(
                    "You are not logged into any GitHub hosts.".to_string(),
                ))
            })
        });
    let client = RealReviewRequestClient::new(Arc::new(command_runner));

    // Act
    let outcome = client
        .link_stack(worktree_remote(), three_pull_requests())
        .await;

    // Assert
    assert!(
        matches!(
            outcome,
            Err(ReviewRequestError::AuthenticationRequired {
                forge_kind: ForgeKind::GitHub,
                ..
            })
        ),
        "{outcome:?}"
    );
}

#[tokio::test]
async fn link_stack_refuses_fewer_than_two_pull_requests_before_any_command() {
    // Arrange
    let client = client_running_nothing();
    let input = LinkStackInput {
        display_ids: vec!["#41".to_string()],
        ..three_pull_requests()
    };

    // Act
    let outcome = client.link_stack(worktree_remote(), input).await;

    // Assert
    assert_eq!(
        outcome,
        Err(ReviewRequestError::OperationFailed {
            forge_kind: ForgeKind::GitHub,
            message: "a stack needs at least 2 pull requests, got 1".to_string(),
        })
    );
}

#[tokio::test]
async fn link_stack_refuses_a_display_id_that_is_not_a_number_before_any_command() {
    // Arrange
    let client = client_running_nothing();
    let input = LinkStackInput {
        display_ids: vec!["#41".to_string(), "wt/a1b2c3d4".to_string()],
        ..three_pull_requests()
    };

    // Act
    let outcome = client.link_stack(worktree_remote(), input).await;

    // Assert
    assert_eq!(
        outcome,
        Err(ReviewRequestError::OperationFailed {
            forge_kind: ForgeKind::GitHub,
            message: "invalid GitHub pull-request display id: `wt/a1b2c3d4`".to_string(),
        })
    );
}

#[tokio::test]
async fn link_stack_refuses_a_blank_base_branch_before_any_command() {
    // Arrange
    let client = client_running_nothing();
    let input = LinkStackInput {
        base_branch: "  ".to_string(),
        ..three_pull_requests()
    };

    // Act
    let outcome = client.link_stack(worktree_remote(), input).await;

    // Assert
    assert_eq!(
        outcome,
        Err(ReviewRequestError::OperationFailed {
            forge_kind: ForgeKind::GitHub,
            message: "invalid stack base branch: `  `".to_string(),
        })
    );
}

#[tokio::test]
async fn link_stack_refuses_a_base_branch_read_as_a_flag_before_any_command() {
    // Arrange
    let client = client_running_nothing();
    let input = LinkStackInput {
        base_branch: "--open".to_string(),
        ..three_pull_requests()
    };

    // Act
    let outcome = client.link_stack(worktree_remote(), input).await;

    // Assert
    assert_eq!(
        outcome,
        Err(ReviewRequestError::OperationFailed {
            forge_kind: ForgeKind::GitHub,
            message: "invalid stack base branch: `--open`".to_string(),
        })
    );
}

#[tokio::test]
async fn link_stack_refuses_a_remote_without_a_worktree_before_any_command() {
    // Arrange
    let client = client_running_nothing();

    // Act
    let outcome = client
        .link_stack(github_remote(), three_pull_requests())
        .await;

    // Assert
    assert_eq!(
        outcome,
        Err(ReviewRequestError::OperationFailed {
            forge_kind: ForgeKind::GitHub,
            message: "linking a stack needs the repository worktree".to_string(),
        })
    );
}

#[tokio::test]
async fn link_stack_answers_forge_not_supported_on_gitlab_without_any_command() {
    // Arrange
    let client = client_running_nothing();
    let remote = ForgeRemote {
        forge_kind: ForgeKind::GitLab,
        host: "gitlab.com".to_string(),
        repo_url: "https://gitlab.com/agentty-xyz/agentty.git".to_string(),
        web_url: "https://gitlab.com/agentty-xyz/agentty".to_string(),
        ..worktree_remote()
    };

    // Act
    let outcome = client.link_stack(remote, three_pull_requests()).await;

    // Assert
    assert_eq!(
        outcome,
        Ok(StackLinkOutcome::Unavailable(
            StackUnavailable::ForgeNotSupported
        ))
    );
}

#[test]
fn link_stack_command_names_pull_requests_by_url_only() {
    // Arrange
    let input = three_pull_requests();

    // Act
    let command = GitHubReviewRequestAdapter::link_stack_command(&worktree_remote(), &input);

    // Assert
    assert_eq!(command, Ok(expected_link_command()));
}
