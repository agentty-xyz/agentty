//! The `ag-usage` binary as a process: where it looks for records, what it
//! takes from the environment, and its exit status.

use std::error::Error;
use std::fs;
use std::path::Path;

use assert_cmd::Command;
use serde_json::json;
use tempfile::tempdir;

/// The result of a test.
type TestResult = Result<(), Box<dyn Error>>;

/// Writes the records of a run on the task 7 under `folder`. Its times are
/// fixed, so the tests report more days than have passed since.
fn write_run(folder: &Path) -> TestResult {
    fs::create_dir_all(folder.join("projects"))?;
    let records = [
        json!({
            "message": { "content": "Sync task: #7" },
            "timestamp": "2026-01-01T00:00:00Z",
            "type": "user",
        }),
        json!({
            "message": {
                "content": [],
                "id": "r1",
                "model": "model-a",
                "usage": {
                    "cache_creation_input_tokens": 20,
                    "cache_read_input_tokens": 70,
                    "input_tokens": 10,
                    "output_tokens": 5,
                },
            },
            "timestamp": "2026-01-01T00:00:30Z",
            "type": "assistant",
        }),
    ];
    fs::write(
        folder.join("projects/agent-a1.jsonl"),
        format!("{}\n{}\n", records[0], records[1]),
    )?;

    Ok(())
}

/// Returns the program without the settings of the machine it runs on, and
/// with `variables`.
fn program(variables: &[(&str, &Path)]) -> Result<Command, Box<dyn Error>> {
    let mut command = Command::cargo_bin("ag-usage")?;
    command
        .env_remove("AGENTTY_SYNC_PROJECT")
        .env_remove("AGENTTY_SYNC_TOKEN")
        .env_remove("AGENTTY_SYNC_URL")
        .env_remove("CLAUDE_CONFIG_DIR");
    for (name, value) in variables {
        command.env(name, value);
    }

    Ok(command)
}

#[test]
fn a_dry_run_reads_the_folder_claude_code_writes_to() -> TestResult {
    // Arrange
    let home = tempdir()?;
    write_run(&home.path().join(".claude"))?;
    let moved = tempdir()?;
    write_run(moved.path())?;
    let empty = tempdir()?;

    // Act and assert
    for variables in [
        vec![("HOME", home.path())],
        vec![("CLAUDE_CONFIG_DIR", moved.path()), ("HOME", empty.path())],
    ] {
        let output = program(&variables)?
            .args(["--dry-run", "--project", "acme", "--days", "100000"])
            .output()?;
        let out = String::from_utf8(output.stdout)?;

        assert!(output.status.success(), "{out}");
        assert!(out.contains("- #7: 1 source, input_tokens 100,"), "{out}");
    }

    Ok(())
}

#[test]
fn a_catch_up_needs_a_server_and_the_token_of_a_member() -> TestResult {
    // Arrange
    let home = tempdir()?;

    // Act
    let serverless = program(&[("HOME", home.path())])?
        .args(["--project", "acme"])
        .output()?;
    let tokenless = program(&[("HOME", home.path())])?
        .env("AGENTTY_SYNC_PROJECT", "acme")
        .env("AGENTTY_SYNC_URL", "http://127.0.0.1:1/mcp/acme")
        .output()?;

    // Assert
    assert_eq!(serverless.status.code(), Some(2));
    assert!(String::from_utf8(serverless.stderr)?.contains("--server"));
    assert_eq!(tokenless.status.code(), Some(1));
    assert!(String::from_utf8(tokenless.stderr)?.contains("set AGENTTY_SYNC_TOKEN"));

    Ok(())
}
