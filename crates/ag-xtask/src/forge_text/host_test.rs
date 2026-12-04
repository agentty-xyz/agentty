//! Real-process tests of the host adapter.

#![cfg(unix)]

use std::io;

use crate::forge_text::host::{Host, ProcessHost, tolerate_closed_pipe};

fn arguments(values: &[&str]) -> Vec<String> {
    values.iter().map(ToString::to_string).collect()
}

#[test]
fn run_returns_the_output_and_feeds_standard_input() -> Result<(), String> {
    // Arrange
    let host = ProcessHost;

    // Act
    let output = host.run("cat", &[], "hello")?;

    // Assert
    assert!(output.success);
    assert_eq!(output.stdout, "hello");
    assert_eq!(output.stderr, "");

    Ok(())
}

#[test]
fn run_passes_each_argument_as_one_entry_without_a_shell() -> Result<(), String> {
    // Arrange
    let host = ProcessHost;

    // Act
    let output = host.run("echo", &arguments(&["a b; echo c", "$HOME"]), "")?;

    // Assert
    assert_eq!(output.stdout, "a b; echo c $HOME\n");

    Ok(())
}

#[test]
fn run_reports_a_failing_exit_and_its_standard_error() -> Result<(), String> {
    // Arrange
    let host = ProcessHost;

    // Act
    let output = host.run("sh", &arguments(&["-c", "echo oops >&2; exit 3"]), "")?;

    // Assert
    assert!(!output.success);
    assert_eq!(output.stderr, "oops\n");

    Ok(())
}

#[test]
fn run_fails_when_the_program_cannot_start() {
    // Arrange
    let host = ProcessHost;

    // Act
    let result = host.run("agentty-no-such-program", &[], "");

    // Assert
    assert!(result.is_err());
}

#[test]
fn run_keeps_the_output_of_a_program_that_closes_standard_input_early() -> Result<(), String> {
    // Arrange
    let host = ProcessHost;
    let large = "x".repeat(4 * 1024 * 1024);
    let script = arguments(&["-c", "echo explained >&2; exit 4"]);

    // Act
    let output = host.run("sh", &script, &large)?;

    // Assert
    assert!(!output.success);
    assert_eq!(output.stderr, "explained\n");

    Ok(())
}

#[test]
fn only_a_closed_pipe_is_tolerated() {
    // Assert
    assert!(tolerate_closed_pipe(io::Error::from(io::ErrorKind::BrokenPipe)).is_ok());
    assert!(tolerate_closed_pipe(io::Error::from(io::ErrorKind::PermissionDenied)).is_err());
}

#[test]
fn sleep_returns_after_a_zero_wait() {
    // Arrange
    let host = ProcessHost;

    // Act
    host.sleep(0);
}
