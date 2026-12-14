//! The Agentty Vision action's own steps, run the way GitHub Actions runs a
//! `shell: bash` step: the gate refuses any event but `pull_request` and
//! skips a fork's or a bot's pull request, the checkout keeps no
//! credentials, and the review step passes the API and a dry run to the
//! program and ends as it ends.

#![cfg(unix)]

use std::error::Error;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::process::{Command, Output};

use serde_yaml_ng::Value;
use tempfile::TempDir;

/// Result type for these tests.
type TestResult<Value = ()> = Result<Value, Box<dyn Error>>;

/// The action.
const ACTION: &str = include_str!("../../../actions/vision/action.yml");
/// The repository the job runs in.
const REPOSITORY: &str = "acme/app";
/// The API the review step passes to the program.
const API_URL: &str = "https://github.example.com/api/v3";

/// Stands in for `agentty-vision`: records its arguments, one per line, and
/// exits with `STUB_STATUS`.
const PROGRAM_STUB: &str = r#"#!/bin/sh
printf '%s\n' "$@" > "$STUB_ARGUMENTS"
exit "${STUB_STATUS:-0}"
"#;

/// The step of the action whose `id` is `id`.
fn step(id: &str) -> TestResult<Value> {
    let action: Value = serde_yaml_ng::from_str(ACTION)?;
    let step = action["runs"]["steps"]
        .as_sequence()
        .ok_or("steps")?
        .iter()
        .find(|step| step["id"].as_str() == Some(id))
        .ok_or("the step")?
        .clone();

    Ok(step)
}

/// Runs the script of step `id` under bash in `directory` with only
/// `environment` and a `PATH` set.
fn run_step(id: &str, directory: &Path, environment: &[(&str, &str)]) -> TestResult<Output> {
    let step = step(id)?;
    let script = step["run"].as_str().ok_or("a script")?;
    let output = Command::new("bash")
        .args([
            "--noprofile",
            "--norc",
            "-e",
            "-o",
            "pipefail",
            "-c",
            script,
        ])
        .current_dir(directory)
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .envs(environment.iter().copied())
        .output()?;

    Ok(output)
}

/// Runs the gate for a pull request from `head_repository` that an account
/// of `author_type` opened, on `event_name`, and returns its output, what it
/// wrote to `GITHUB_OUTPUT`, and its standard output.
fn run_gate(
    event_name: &str,
    head_repository: &str,
    author_type: &str,
) -> TestResult<(Output, String, String)> {
    let directory = TempDir::new()?;
    let github_output = directory.path().join("github-output");
    fs::write(&github_output, "")?;
    let output = run_step(
        "gate",
        directory.path(),
        &[
            ("AUTHOR_TYPE", author_type),
            ("EVENT_NAME", event_name),
            ("GITHUB_OUTPUT", path_text(&github_output)?),
            ("HEAD_REPOSITORY", head_repository),
            ("REPOSITORY", REPOSITORY),
        ],
    )?;
    let written = fs::read_to_string(&github_output)?;
    let out = String::from_utf8(output.stdout.clone())?;

    Ok((output, written, out))
}

/// Runs the review step against the stub program, with `dry_run` as the
/// action's `dry-run` input and the stub ending with `status`, and returns
/// its output and the arguments the program got.
fn run_review(dry_run: &str, status: &str) -> TestResult<(Output, Vec<String>)> {
    let directory = TempDir::new()?;
    let program = directory.path().join("agentty-vision");
    fs::write(&program, PROGRAM_STUB)?;
    fs::set_permissions(&program, fs::Permissions::from_mode(0o755))?;
    let arguments = directory.path().join("arguments");
    let output = run_step(
        "review",
        directory.path(),
        &[
            ("API_URL", API_URL),
            ("DRY_RUN", dry_run),
            ("STUB_ARGUMENTS", path_text(&arguments)?),
            ("STUB_STATUS", status),
            ("VISION", path_text(&program)?),
        ],
    )?;
    let arguments = fs::read_to_string(&arguments)?
        .lines()
        .map(str::to_owned)
        .collect();

    Ok((output, arguments))
}

fn path_text(path: &Path) -> TestResult<&str> {
    Ok(path.to_str().ok_or("a UTF-8 path")?)
}

#[test]
fn the_gate_refuses_any_event_but_pull_request() -> TestResult {
    // Act
    let (output, written, out) = run_gate("pull_request_target", REPOSITORY, "User")?;

    // Assert
    assert_eq!(output.status.code(), Some(1));
    assert!(
        out.contains("::error title=Agentty Vision::Agentty Vision runs only on pull_request"),
        "{out}"
    );
    assert_eq!(written, "");

    Ok(())
}

#[test]
fn the_gate_skips_a_fork_and_a_bot_with_a_notice() -> TestResult {
    for (head_repository, author_type, reason) in [
        ("someone/app", "User", "comes from a fork"),
        (REPOSITORY, "Bot", "a bot opened"),
    ] {
        // Act
        let (output, written, out) = run_gate("pull_request", head_repository, author_type)?;

        // Assert
        assert_eq!(output.status.code(), Some(0), "{reason}");
        assert_eq!(written, "review=false\n", "{reason}");
        assert!(
            out.contains("::notice title=Agentty Vision::No review: ") && out.contains(reason),
            "{out}"
        );
    }

    Ok(())
}

#[test]
fn the_gate_lets_a_person_s_pull_request_of_the_repository_through() -> TestResult {
    // Act
    let (output, written, out) = run_gate("pull_request", REPOSITORY, "User")?;

    // Assert
    assert_eq!(output.status.code(), Some(0));
    assert_eq!(written, "review=true\n");
    assert_eq!(out, "");

    Ok(())
}

#[test]
fn the_head_is_checked_out_shallow_without_credentials_where_the_review_reads_it() -> TestResult {
    // Arrange
    let checkout = step("checkout")?;
    let review = step("review")?;

    // Act
    let with = &checkout["with"];
    let path = with["path"].as_str().ok_or("a path")?;

    // Assert
    assert_eq!(with["persist-credentials"].as_bool(), Some(false));
    assert_eq!(with["fetch-depth"].as_u64(), Some(1));
    assert_eq!(
        with["ref"].as_str(),
        Some("${{ github.event.pull_request.head.sha }}")
    );
    assert_eq!(review["env"]["VISION_HEAD_SHA"], with["ref"]);
    assert_eq!(
        review["env"]["VISION_TREE"].as_str(),
        Some(format!("${{{{ github.workspace }}}}/{path}").as_str())
    );

    Ok(())
}

#[test]
fn the_review_step_passes_the_api_and_a_dry_run_only_when_asked() -> TestResult {
    for (dry_run, expected) in [
        (
            "true",
            vec!["review", "--github-api-url", API_URL, "--dry-run"],
        ),
        ("false", vec!["review", "--github-api-url", API_URL]),
    ] {
        // Act
        let (output, arguments) = run_review(dry_run, "0")?;

        // Assert
        assert_eq!(output.status.code(), Some(0), "{dry_run}");
        assert_eq!(arguments, expected, "{dry_run}");
    }

    Ok(())
}

#[test]
fn the_review_step_ends_as_the_program_ends() -> TestResult {
    // Act
    let (output, _) = run_review("false", "1")?;

    // Assert
    assert_eq!(output.status.code(), Some(1));

    Ok(())
}
