//! Tests of the `agentty self update` flow over a faked version runner.

use std::fmt::Write as _;
use std::time::Duration;

use super::{
    EXIT_LOOKUP_FAILED, EXIT_UNSUPPORTED, EXIT_UPDATE_FAILED, INSTALLER_OUTPUT_LINES, update_with,
};
use crate::app::task::MockVersionTaskRunner;
use crate::infra::version::{UpdateOutcome, VersionError};

/// Version the tests run as.
const CURRENT: &str = "1.2.3";

/// Runs the command against `runner` and returns its exit code, standard
/// output, and standard error.
async fn run(runner: MockVersionTaskRunner) -> (u8, String, String) {
    let mut out = Vec::new();
    let mut err = Vec::new();
    let code = update_with(&runner, CURRENT, &mut out, &mut err).await;

    (
        code,
        String::from_utf8(out).expect("standard output is UTF-8"),
        String::from_utf8(err).expect("standard error is UTF-8"),
    )
}

/// Returns a runner whose latest release is `latest` and that expects no
/// update.
fn runner_with_latest(latest: Option<&str>) -> MockVersionTaskRunner {
    let latest = latest.map(str::to_string);
    let mut runner = MockVersionTaskRunner::new();
    runner
        .expect_latest_version_tag()
        .once()
        .returning(move || latest.clone());

    runner
}

#[tokio::test]
/// A release that is the running version needs no update.
async fn update_reports_the_running_version_as_latest() {
    // Arrange
    let mut runner = runner_with_latest(Some("v1.2.3"));
    runner.expect_run_update().times(0);

    // Act
    let (code, out, err) = run(runner).await;

    // Assert
    assert_eq!(code, 0);
    assert_eq!(out, "Agentty v1.2.3 is already the latest version.\n");
    assert_eq!(err, "");
}

#[tokio::test]
/// A build newer than the latest release, such as a prerelease, is left
/// alone.
async fn update_keeps_a_build_newer_than_the_latest_release() {
    // Arrange
    let mut runner = runner_with_latest(Some("v1.0.0"));
    runner.expect_run_update().times(0);

    // Act
    let (code, out, _) = run(runner).await;

    // Assert
    assert_eq!(code, 0);
    assert_eq!(out, "Agentty v1.2.3 is already the latest version.\n");
}

#[tokio::test]
/// A latest release that cannot be looked up is a failure of its own.
async fn update_fails_when_the_latest_release_is_unknown() {
    // Arrange
    let mut runner = runner_with_latest(None);
    runner.expect_run_update().times(0);

    // Act
    let (code, out, err) = run(runner).await;

    // Assert
    assert_eq!(code, EXIT_LOOKUP_FAILED);
    assert_eq!(out, "");
    assert!(
        err.starts_with("Could not look up the latest Agentty version: "),
        "{err}"
    );
}

#[tokio::test]
/// An installed release is reported with the old and new versions.
async fn update_reports_the_installed_release() {
    // Arrange
    let mut runner = runner_with_latest(Some("v1.3.0"));
    runner
        .expect_run_update()
        .once()
        .returning(|| Ok(UpdateOutcome::Installed));

    // Act
    let (code, out, err) = run(runner).await;

    // Assert
    assert_eq!(code, 0);
    assert_eq!(
        out,
        "Updating Agentty from v1.2.3 to v1.3.0...\nUpdated Agentty from v1.2.3 to v1.3.0. \
         Restart Agentty to use it.\n"
    );
    assert_eq!(err, "");
}

#[tokio::test]
/// An `npx` run installs nothing and still succeeds.
async fn update_succeeds_for_an_npx_run() {
    // Arrange
    let mut runner = runner_with_latest(Some("v1.3.0"));
    runner
        .expect_run_update()
        .once()
        .returning(|| Ok(UpdateOutcome::AlwaysLatest));

    // Act
    let (code, out, _) = run(runner).await;

    // Assert
    assert_eq!(code, 0);
    assert!(out.contains("`npx`"), "{out}");
    assert!(!out.contains("Updated Agentty"), "{out}");
}

#[tokio::test]
/// An installation no installer owns is left for a manual update.
async fn update_rejects_an_installation_it_cannot_update() {
    // Arrange
    let mut runner = runner_with_latest(Some("v1.3.0"));
    runner
        .expect_run_update()
        .once()
        .returning(|| Err(VersionError::UnknownInstallation));

    // Act
    let (code, out, err) = run(runner).await;

    // Assert
    assert_eq!(code, EXIT_UNSUPPORTED);
    assert_eq!(out, "Updating Agentty from v1.2.3 to v1.3.0...\n");
    assert!(
        err.ends_with("update it manually with the method that installed it.\n"),
        "{err}"
    );
}

#[tokio::test]
/// A failing installer shows the end of its error output.
async fn update_shows_the_end_of_a_failed_installers_output() {
    // Arrange
    let stderr = (0..INSTALLER_OUTPUT_LINES + 5).fold(String::new(), |mut text, line| {
        let _ = writeln!(text, "line {line}");

        text
    });
    let mut runner = runner_with_latest(Some("v1.3.0"));
    runner.expect_run_update().once().returning(move || {
        Err(VersionError::NonZeroExit {
            command: "npm".to_string(),
            status: "exit status: 1".to_string(),
            stderr: stderr.clone(),
        })
    });

    // Act
    let (code, _, err) = run(runner).await;

    // Assert
    assert_eq!(code, EXIT_UPDATE_FAILED);
    assert!(
        err.starts_with("`npm` exited with status exit status: 1.\n"),
        "{err}"
    );
    assert!(!err.contains("line 4\n"), "{err}");
    assert!(err.contains("line 5\n"), "{err}");
    assert!(err.ends_with("line 24\n"), "{err}");
}

#[tokio::test]
/// An installer that did not run or finish is a failed update.
async fn update_fails_when_the_installer_did_not_finish() {
    // Arrange
    let mut runner = runner_with_latest(Some("v1.3.0"));
    runner.expect_run_update().once().returning(|| {
        Err(VersionError::CommandTimedOut {
            command: "npm".to_string(),
            timeout: Duration::from_mins(5),
        })
    });

    // Act
    let (code, _, err) = run(runner).await;

    // Assert
    assert_eq!(code, EXIT_UPDATE_FAILED);
    assert_eq!(err, "`npm` timed out after 300s.\n");
}
