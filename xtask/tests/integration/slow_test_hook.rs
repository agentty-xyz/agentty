//! Process-level contract of the cataloged `check-slow-tests` hook: the rerun
//! that times a slow test again must reuse the build of the `coverage` hook.

#![cfg(unix)]

use std::error::Error;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::process::{Command, Output};

use tempfile::TempDir;

use crate::support::hook_catalog;

/// Runs the real `xtask` for `cargo run`, and stands in for the coverage run:
/// it records what selects the build and writes the reports asked for.
const CARGO_STUB: &str = r#"#!/bin/sh
case "$1" in
run)
  while [ "$1" != -- ]; do shift; done
  shift
  if [ "$1" = check-coverage ]; then exit 0; fi
  exec "$XTASK" "$@";;
llvm-cov)
  printf '%s\n' "$@" > arguments
  env | grep -E '^(CARGO_(LLVM|UNSTABLE|PROFILE)|LLVM_PROFILE|RUSTFLAGS)' | sort > environment
  mkdir -p target/llvm-cov-target target/nextest/ci-rerun
  : > target/llvm-cov-target/run.profraw
  printf 'SF:fresh\n' > coverage.lcov
  printf '%s' "$RERUN_JUNIT" > target/nextest/ci-rerun/junit.xml;;
esac
"#;

/// Flags of either hook that only report on or run the tests, not select what
/// Cargo builds.
const RUN_FLAGS: [&str; 4] = [
    "--timings",
    "--lcov",
    "--no-default-ignore-filename-regex",
    "--no-report",
];

/// Options of either hook with the same limits as [`RUN_FLAGS`], each followed
/// by its value.
const RUN_OPTIONS: [&str; 5] = [
    "--profile",
    "--ignore-filename-regex",
    "--output-path",
    "--test-threads",
    "-E",
];

/// Returns the recorded arguments that are not known to leave the build alone,
/// so an argument that only one hook gains makes the two differ.
fn build_arguments(recorded: &str) -> Vec<&str> {
    let mut arguments = recorded.lines();
    let mut selected = Vec::new();
    while let Some(argument) = arguments.next() {
        if RUN_OPTIONS.contains(&argument) {
            arguments.next();
        } else if !RUN_FLAGS.contains(&argument) {
            selected.push(argument);
        }
    }

    selected
}

fn junit(seconds: &str) -> String {
    format!(
        r#"<testsuites tests="1" failures="0" errors="0" time="7"><testsuite>
<testcase name="app::tests::slow" classname="agentty" time="{seconds}"/>
</testsuite></testsuites>"#
    )
}

/// Prepares a checkout whose coverage run timed one unlisted test over 5 s.
fn fixture() -> Result<TempDir, Box<dyn Error>> {
    let directory = tempfile::tempdir()?;
    let root = directory.path();
    fs::create_dir_all(root.join("bin"))?;
    fs::create_dir_all(root.join(".config"))?;
    fs::create_dir_all(root.join("target/nextest/ci"))?;
    fs::write(root.join("bin/cargo"), CARGO_STUB)?;
    fs::set_permissions(root.join("bin/cargo"), fs::Permissions::from_mode(0o755))?;
    fs::write(root.join(".config/slow-tests.yaml"), "[]")?;
    fs::write(root.join("target/nextest/ci/junit.xml"), junit("7"))?;

    Ok(directory)
}

fn run(hook: &str, root: &Path, second_run: &str) -> Result<Output, Box<dyn Error>> {
    Ok(Command::new("sh")
        .args(["-c", &hook_catalog::entry(hook)?])
        .current_dir(root)
        .env(
            "PATH",
            format!("{}:/usr/bin:/bin", root.join("bin").display()),
        )
        .env("XTASK", env!("CARGO_BIN_EXE_xtask"))
        .env("RERUN_JUNIT", junit(second_run))
        .env("RUSTFLAGS", "-C ambient")
        .env_remove("CARGO_LLVM_COV_TARGET_DIR")
        .output()?)
}

#[test]
fn an_offender_is_timed_again_and_fails_only_when_slow_twice() -> Result<(), Box<dyn Error>> {
    for (second_run, passes) in [("0.6", true), ("5.4", false)] {
        // Arrange
        let directory = fixture()?;
        let root = directory.path();

        // Act
        let output = run("check-slow-tests", root, second_run)?;

        // Assert
        let text = String::from_utf8_lossy(&output.stdout);
        assert_eq!(output.status.success(), passes, "{second_run}: {text}");
        assert_eq!(
            fs::read_to_string(root.join("target/nextest/ci/junit.xml"))?,
            junit("7"),
            "the report of the whole run stays"
        );
        assert!(!root.join("target/llvm-cov-target/run.profraw").exists());
    }

    Ok(())
}

#[test]
fn the_rerun_selects_the_build_of_the_coverage_hook() -> Result<(), Box<dyn Error>> {
    // Arrange
    let mut environments = Vec::new();
    let mut arguments = Vec::new();

    // Act
    for hook in ["coverage", "check-slow-tests"] {
        let directory = fixture()?;
        let output = run(hook, directory.path(), "0.6")?;
        assert!(
            output.status.success(),
            "{hook}: {}",
            String::from_utf8_lossy(&output.stdout)
        );
        environments.push(fs::read_to_string(directory.path().join("environment"))?);
        arguments.push(fs::read_to_string(directory.path().join("arguments"))?);
    }

    // Assert
    assert!(environments[0].contains("RUSTFLAGS=-C ambient -C llvm-args="));
    assert_eq!(environments[0], environments[1]);
    let selected = build_arguments(&arguments[0]);
    assert!(selected.contains(&"--workspace"), "{selected:?}");
    assert_eq!(selected, build_arguments(&arguments[1]));
    assert!(arguments[1].contains("--no-report\n"));
    assert!(arguments[1].contains("--profile\nci-rerun\n--test-threads\n1\n-E\n"));

    Ok(())
}
