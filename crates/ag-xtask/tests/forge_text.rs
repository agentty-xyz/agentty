//! Public CLI coverage for the live forge text check: arguments are validated
//! before any process starts or any file is read.

use std::io;
use std::process::{Command, Output};

fn run(arguments: &[&str]) -> io::Result<Output> {
    Command::new(env!("CARGO_BIN_EXE_ag-xtask"))
        .arg("forge-text")
        .args(arguments)
        .output()
}

fn failure_text(output: &Output) -> String {
    assert!(!output.status.success());

    format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    )
}

#[test]
fn classify_rejects_a_repository_that_is_not_owner_and_name() -> io::Result<()> {
    // Act
    let output = run(&[
        "classify",
        "--date",
        "2026-01-02",
        "--dir",
        ".",
        "--repo",
        "x;y",
        "--slots",
        "one",
    ])?;

    // Assert
    assert!(failure_text(&output).contains("Repository `x;y` must be `owner/name`"));

    Ok(())
}

#[test]
fn collect_rejects_a_slot_that_would_leave_the_run_directory() -> io::Result<()> {
    // Act
    let output = run(&[
        "collect",
        "--dir",
        ".",
        "--repo",
        "me/check",
        "--slot",
        "../escape",
    ])?;

    // Assert
    assert!(failure_text(&output).contains("The slot `../escape` is not a plain name"));

    Ok(())
}

#[test]
fn both_steps_are_listed() -> io::Result<()> {
    // Act
    let output = run(&["--help"])?;

    // Assert
    let text = String::from_utf8_lossy(&output.stdout).into_owned();
    assert!(output.status.success());
    assert!(text.contains("collect"));
    assert!(text.contains("classify"));

    Ok(())
}
