//! Real-machine adapter unit tests.

use std::path::Path;
use std::process;
use std::time::SystemTime;

use crate::host::{Host, SystemHost};

#[test]
fn runs_a_program_and_returns_its_output() {
    // Arrange
    let directory = Path::new(".");

    // Act
    let version = SystemHost.output("git", &["--version"], directory);

    // Assert
    assert!(version.expect("git").starts_with("git version "));
}

#[test]
fn reports_a_program_that_fails_or_cannot_start() {
    // Arrange
    let directory = Path::new(".");

    // Act
    let failing = SystemHost.output("git", &["no-such-command"], directory);
    let missing = SystemHost.output("ag-worktree-missing-program", &[], directory);

    // Assert
    assert!(
        failing
            .expect_err("failing program")
            .starts_with("git no-such-command failed: ")
    );
    assert!(
        missing
            .expect_err("missing program")
            .starts_with("Failed to run ag-worktree-missing-program: ")
    );
}

#[test]
fn reads_the_clock_and_the_pid_of_this_process() {
    // Arrange
    let before = SystemTime::now();

    // Act
    let now = SystemHost.now();
    let pid = SystemHost.pid();

    // Assert
    assert!(now >= before);
    assert_eq!(pid, process::id());
}
