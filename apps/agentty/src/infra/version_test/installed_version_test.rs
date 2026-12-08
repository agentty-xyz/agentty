//! Installed-binary version probe tests.

use std::os::unix::fs::PermissionsExt as _;
use std::path::Path;

use crate::infra::version::{
    MockVersionCommandRunner, VERSION_LOOKUP_COMMAND_TIMEOUT, VersionCommandOutput,
    installed_version_tag, installed_version_tag_with_runner,
};

/// Returns a runner whose `--version` run of `/bin/agentty` prints `stdout`
/// and succeeds when `success`.
fn runner_printing(stdout: &'static str, success: bool) -> MockVersionCommandRunner {
    let mut runner = MockVersionCommandRunner::new();
    runner
        .expect_run_command()
        .withf(|program, args, envs, timeout| {
            program == "/bin/agentty"
                && *args == ["--version"]
                && envs.is_empty()
                && *timeout == VERSION_LOOKUP_COMMAND_TIMEOUT
        })
        .returning(move |_, _, _, _| {
            Ok(VersionCommandOutput {
                status: "exit status: 0".to_string(),
                stderr: String::new(),
                stdout: stdout.to_string(),
                success,
            })
        });

    runner
}

#[tokio::test]
async fn installed_version_reads_the_binary_version_output() {
    // Arrange
    let runner = runner_printing("agentty 1.2.3\n", true);

    // Act
    let version = installed_version_tag_with_runner(Path::new("/bin/agentty"), &runner).await;

    // Assert
    assert_eq!(version.as_deref(), Some("v1.2.3"));
}

#[tokio::test]
async fn installed_version_is_unknown_for_failed_or_unparsable_output() {
    // Arrange
    let failed = runner_printing("agentty 1.2.3\n", false);
    let unparsable = runner_printing("agentty unknown\n", true);
    let empty = runner_printing("", true);
    let mut unlaunchable = MockVersionCommandRunner::new();
    unlaunchable
        .expect_run_command()
        .returning(|program, _, _, _| {
            Err(crate::infra::version::VersionError::CommandSpawn {
                command: program.to_string(),
                message: "missing".to_string(),
            })
        });

    // Act, Assert
    let binary = Path::new("/bin/agentty");
    assert_eq!(
        installed_version_tag_with_runner(binary, &failed).await,
        None
    );
    assert_eq!(
        installed_version_tag_with_runner(binary, &unparsable).await,
        None
    );
    assert_eq!(
        installed_version_tag_with_runner(binary, &empty).await,
        None
    );
    assert_eq!(
        installed_version_tag_with_runner(binary, &unlaunchable).await,
        None
    );
}

#[tokio::test]
async fn installed_version_runs_the_real_binary() {
    // Arrange
    let directory = tempfile::tempdir().expect("directory");
    let binary = directory.path().join("agentty");
    std::fs::write(
        &binary,
        "#!/bin/sh\n[ \"$1\" = --version ] && echo 'agentty 9.8.7'\n",
    )
    .expect("binary");
    std::fs::set_permissions(&binary, std::fs::Permissions::from_mode(0o700)).expect("execute bit");

    // Act
    let version = installed_version_tag(&binary).await;
    let missing = installed_version_tag(&directory.path().join("missing")).await;

    // Assert
    assert_eq!(version.as_deref(), Some("v9.8.7"));
    assert_eq!(missing, None);
}
