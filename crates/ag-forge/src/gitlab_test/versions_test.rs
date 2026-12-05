//! `GitLab` version gate of node calls: which versions pass, which are
//! refused with what wording, and that one check runs per host per process.

use std::sync::Arc;

use super::support_test::gitlab_remote;
use crate::command::{ForgeCommand, ForgeCommandError, ForgeCommandOutput, MockForgeCommandRunner};
use crate::gitlab::{GitLabReviewRequestAdapter, VerifiedHosts};
use crate::model::{ForgeComponent, ForgeKind, ReviewRequestError};

/// A passing `glab version` answer.
const CLI: &str = "glab 1.133.0 (093bdd1b8)\n";
/// A passing server answer.
const SERVER: &str = r#"{"version":"18.1.1-ee","revision":"abc"}"#;

fn output(stdout: &str) -> ForgeCommandOutput {
    ForgeCommandOutput {
        exit_code: Some(0),
        stderr: String::new(),
        stdout: stdout.to_string(),
    }
}

/// A runner that answers the `glab version` command with `cli` and the
/// server's with `server`, each as many times as `calls` says.
fn runner(
    cli: ForgeCommandOutput,
    server: ForgeCommandOutput,
    calls: usize,
) -> MockForgeCommandRunner {
    let remote = gitlab_remote();
    let cli_command = GitLabReviewRequestAdapter::cli_version_command(&remote);
    let server_command = GitLabReviewRequestAdapter::server_version_command(&remote);
    let mut command_runner = MockForgeCommandRunner::new();
    command_runner
        .expect_run()
        .times(calls)
        .withf(move |command| *command == cli_command)
        .returning(move |_| {
            let cli = cli.clone();

            Box::pin(async move { Ok(cli) })
        });
    command_runner
        .expect_run()
        .times(calls)
        .withf(move |command| *command == server_command)
        .returning(move |_| {
            let server = server.clone();

            Box::pin(async move { Ok(server) })
        });

    command_runner
}

fn adapter(command_runner: MockForgeCommandRunner) -> GitLabReviewRequestAdapter {
    GitLabReviewRequestAdapter::new(Arc::new(command_runner))
}

fn refused(
    component: ForgeComponent,
    found: Option<&str>,
    needed: &str,
) -> Result<(), ReviewRequestError> {
    Err(ReviewRequestError::UnsupportedVersion {
        forge_kind: ForgeKind::GitLab,
        component,
        found: found.map(str::to_string),
        needed: needed.to_string(),
    })
}

#[test]
fn the_commands_read_glab_and_the_servers_version_for_the_host() {
    // Arrange
    let mut remote = gitlab_remote();
    remote.host = "gitlab.example.com:8443".to_string();

    // Act
    let cli = GitLabReviewRequestAdapter::cli_version_command(&remote);
    let server = GitLabReviewRequestAdapter::server_version_command(&remote);

    // Assert
    assert_eq!(cli.executable, "glab");
    assert_eq!(cli.arguments, ["version"]);
    assert_eq!(
        server.arguments,
        ["api", "--hostname", "gitlab.example.com:8443", "/version"]
    );
    assert!(server.environment.contains(&(
        "GITLAB_HOST".to_string(),
        "gitlab.example.com:8443".to_string()
    )));
}

#[tokio::test]
async fn supported_server_versions_pass() {
    // Arrange
    let cases = [
        r#"{"version":"18.1.1-ee"}"#,
        r#"{"version":"17.0.0-pre"}"#,
        r#"{"version":"15.6.0"}"#,
        r#"{"version":" 19.7.0-pre \n"}"#,
    ];

    for server in cases {
        let adapter = adapter(runner(output(CLI), output(server), 1));

        // Act
        let result = adapter.ensure_supported_versions(&gitlab_remote()).await;

        // Assert
        assert_eq!(result, Ok(()), "{server}");
    }
}

#[tokio::test]
async fn an_older_server_is_refused_with_what_it_reported_and_what_is_needed() {
    // Arrange
    let adapter = adapter(runner(output(CLI), output(r#"{"version":"15.5.9"}"#), 1));

    // Act
    let result = adapter.ensure_supported_versions(&gitlab_remote()).await;

    // Assert
    assert_eq!(
        result,
        refused(ForgeComponent::Server, Some("15.5.9"), "15.6.0")
    );
    assert_eq!(
        result.expect_err("refused").detail_message(),
        "Graph node merge requests need GitLab server 15.6.0 or newer, but found 15.5.9.\nUpgrade \
         it and retry."
    );
}

#[tokio::test]
async fn an_older_glab_is_refused_before_the_server_is_asked() {
    // Arrange
    let remote = gitlab_remote();
    let cli_command = GitLabReviewRequestAdapter::cli_version_command(&remote);
    let mut command_runner = MockForgeCommandRunner::new();
    command_runner
        .expect_run()
        .once()
        .withf(move |command| *command == cli_command)
        .returning(|_| Box::pin(async { Ok(output("glab 1.132.9 (abc)\n")) }));
    let adapter = adapter(command_runner);

    // Act
    let result = adapter.ensure_supported_versions(&remote).await;

    // Assert
    assert_eq!(
        result,
        refused(ForgeComponent::Cli, Some("1.132.9"), "1.133.0")
    );
    assert_eq!(
        result.expect_err("refused").detail_message(),
        "Graph node merge requests need `glab` 1.133.0 or newer, but found 1.132.9.\nUpgrade it \
         and retry."
    );
}

#[tokio::test]
async fn glab_versions_are_read_from_either_stream() {
    // Arrange
    let stderr_only = ForgeCommandOutput {
        exit_code: Some(0),
        stderr: CLI.to_string(),
        stdout: String::new(),
    };
    let adapter = adapter(runner(stderr_only, output(SERVER), 1));

    // Act
    let result = adapter.ensure_supported_versions(&gitlab_remote()).await;

    // Assert
    assert_eq!(result, Ok(()));
}

#[tokio::test]
async fn an_unreadable_glab_version_is_refused_not_assumed() {
    // Arrange
    let cases = ["", "glab (devel)\n", "not a version"];

    for cli in cases {
        let remote = gitlab_remote();
        let cli_command = GitLabReviewRequestAdapter::cli_version_command(&remote);
        let mut command_runner = MockForgeCommandRunner::new();
        command_runner
            .expect_run()
            .once()
            .withf(move |command| *command == cli_command)
            .returning(move |_| Box::pin(async move { Ok(output(cli)) }));

        // Act
        let result = adapter(command_runner)
            .ensure_supported_versions(&remote)
            .await;

        // Assert
        assert_eq!(
            result,
            refused(ForgeComponent::Cli, None, "1.133.0"),
            "{cli:?}"
        );
        assert_eq!(
            result.expect_err("refused").detail_message(),
            "Graph node merge requests need `glab` 1.133.0 or newer, but its version could not be \
             read.\nUpgrade it and retry."
        );
    }
}

#[tokio::test]
async fn an_unreadable_server_version_is_refused_not_assumed() {
    // Arrange
    let cases = [
        "",
        "not json",
        "{}",
        r#"{"version":"enterprise"}"#,
        r#"{"version":"15.6"}"#,
        r#"{"version":null}"#,
    ];

    for server in cases {
        let adapter = adapter(runner(output(CLI), output(server), 1));

        // Act
        let result = adapter.ensure_supported_versions(&gitlab_remote()).await;

        // Assert
        assert_eq!(
            result,
            refused(ForgeComponent::Server, None, "15.6.0"),
            "{server:?}"
        );
    }
}

#[tokio::test]
async fn a_failed_version_command_is_reported_as_the_forge_call_that_failed() {
    // Arrange
    let remote = gitlab_remote();
    let cli_command = GitLabReviewRequestAdapter::cli_version_command(&remote);
    let mut command_runner = MockForgeCommandRunner::new();
    command_runner
        .expect_run()
        .once()
        .withf(move |command| *command == cli_command)
        .returning(|_| {
            Box::pin(async {
                Ok(ForgeCommandOutput {
                    exit_code: Some(1),
                    stderr: "boom".to_string(),
                    stdout: String::new(),
                })
            })
        });

    // Act
    let result = adapter(command_runner)
        .ensure_supported_versions(&remote)
        .await;

    // Assert
    assert!(matches!(
        result,
        Err(ReviewRequestError::OperationFailed {
            forge_kind: ForgeKind::GitLab,
            ..
        })
    ));
}

#[tokio::test]
async fn glab_missing_from_the_machine_is_reported_as_not_installed() {
    // Arrange
    let mut command_runner = MockForgeCommandRunner::new();
    command_runner.expect_run().once().returning(|_| {
        Box::pin(async {
            Err(ForgeCommandError::ExecutableNotFound {
                executable: "glab".to_string(),
            })
        })
    });

    // Act
    let result = adapter(command_runner)
        .ensure_supported_versions(&gitlab_remote())
        .await;

    // Assert
    assert_eq!(
        result,
        Err(ReviewRequestError::CliNotInstalled {
            forge_kind: ForgeKind::GitLab
        })
    );
}

#[tokio::test]
async fn a_supported_host_is_checked_once_for_every_adapter_sharing_the_hosts() {
    // Arrange: the second adapter's runner has no expectation, so any
    // command it ran would fail the test.
    let verified = VerifiedHosts::default();
    let first = GitLabReviewRequestAdapter::new(Arc::new(runner(output(CLI), output(SERVER), 1)))
        .with_verified_hosts(verified.clone());
    let second = GitLabReviewRequestAdapter::new(Arc::new(MockForgeCommandRunner::new()))
        .with_verified_hosts(verified);

    // Act
    let first_call = first.ensure_supported_versions(&gitlab_remote()).await;
    let repeat = first.ensure_supported_versions(&gitlab_remote()).await;
    let from_other_adapter = second.ensure_supported_versions(&gitlab_remote()).await;

    // Assert
    assert_eq!(first_call, Ok(()));
    assert_eq!(repeat, Ok(()));
    assert_eq!(from_other_adapter, Ok(()));
}

#[tokio::test]
async fn each_host_is_checked_once() {
    // Arrange
    let verified = VerifiedHosts::default();
    let mut other_host = gitlab_remote();
    other_host.host = "gitlab.example.com".to_string();
    let mut command_runner = MockForgeCommandRunner::new();
    command_runner
        .expect_run()
        .times(4)
        .returning(|command: ForgeCommand| {
            let stdout = if command.arguments == ["version"] {
                CLI
            } else {
                SERVER
            };

            Box::pin(async move { Ok(output(stdout)) })
        });
    let adapter =
        GitLabReviewRequestAdapter::new(Arc::new(command_runner)).with_verified_hosts(verified);

    // Act
    let results = [
        adapter.ensure_supported_versions(&gitlab_remote()).await,
        adapter.ensure_supported_versions(&other_host).await,
        adapter.ensure_supported_versions(&gitlab_remote()).await,
        adapter.ensure_supported_versions(&other_host).await,
    ];

    // Assert
    assert_eq!(results, [Ok(()), Ok(()), Ok(()), Ok(())]);
}

#[tokio::test]
async fn a_refusal_is_not_remembered_so_an_upgrade_is_seen_without_a_restart() {
    // Arrange
    let remote = gitlab_remote();
    let mut command_runner = MockForgeCommandRunner::new();
    let mut calls = 0;
    command_runner
        .expect_run()
        .times(3)
        .returning(move |command: ForgeCommand| {
            let stdout = if command.arguments == ["version"] {
                calls += 1;
                if calls == 1 { "glab 1.0.0\n" } else { CLI }
            } else {
                SERVER
            };

            Box::pin(async move { Ok(output(stdout)) })
        });
    let adapter = adapter(command_runner);

    // Act
    let first = adapter.ensure_supported_versions(&remote).await;
    let second = adapter.ensure_supported_versions(&remote).await;

    // Assert
    assert_eq!(
        first,
        refused(ForgeComponent::Cli, Some("1.0.0"), "1.133.0")
    );
    assert_eq!(second, Ok(()));
}

#[tokio::test]
async fn concurrent_first_calls_for_a_host_share_one_check() {
    // Arrange
    let adapter = adapter(runner(output(CLI), output(SERVER), 1));
    let remote = gitlab_remote();

    // Act
    let (first, second, third) = tokio::join!(
        adapter.ensure_supported_versions(&remote),
        adapter.ensure_supported_versions(&remote),
        adapter.ensure_supported_versions(&remote),
    );

    // Assert
    assert_eq!((first, second, third), (Ok(()), Ok(()), Ok(())));
}
