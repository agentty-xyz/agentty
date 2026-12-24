//! Process-level contracts of the CI step that prepares the hooks.

#![cfg(unix)]

use std::error::Error;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::process::Command;

/// Records its arguments and fails until it ran `$SUCCEEDS_AT` times.
const PREK_STUB: &str = r#"#!/bin/sh
echo "prek $*" >> "$CALLS"
[ "$(grep -c '^prek' "$CALLS")" -ge "$SUCCEEDS_AT" ] || exit 2
"#;

/// Records how long the script would have waited.
const SLEEP_STUB: &str = r#"#!/bin/sh
echo "sleep $*" >> "$CALLS"
"#;

/// Runs the script for the hook `clippy` with a `prek` that succeeds at its
/// `succeeds_at`-th run, and returns the exit code and the calls it made.
fn prepare(succeeds_at: &str) -> Result<(Option<i32>, Vec<String>), Box<dyn Error>> {
    let directory = tempfile::tempdir()?;
    let calls = directory.path().join("calls");
    for (name, stub) in [("prek", PREK_STUB), ("sleep", SLEEP_STUB)] {
        let program = directory.path().join(name);
        fs::write(&program, stub)?;
        fs::set_permissions(&program, fs::Permissions::from_mode(0o755))?;
    }
    let script = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../.github/actions/setup-rust-prek/prepare-hooks.sh");
    let output = Command::new(script)
        .arg("clippy")
        .env_clear()
        .env(
            "PATH",
            format!("{}:/usr/bin:/bin", directory.path().display()),
        )
        .env("CALLS", &calls)
        .env("SUCCEEDS_AT", succeeds_at)
        .output()?;
    let calls = fs::read_to_string(calls)?;

    Ok((
        output.status.code(),
        calls.lines().map(str::to_owned).collect(),
    ))
}

#[test]
fn a_failed_preparation_is_tried_again_until_it_succeeds() -> Result<(), Box<dyn Error>> {
    // Arrange, Act
    let at_once = prepare("1")?;
    let after_one_failure = prepare("2")?;

    // Assert
    assert_eq!(
        at_once,
        (Some(0), vec!["prek prepare-hooks clippy".to_owned()])
    );
    assert_eq!(
        after_one_failure,
        (
            Some(0),
            vec![
                "prek prepare-hooks clippy".to_owned(),
                "sleep 15".to_owned(),
                "prek prepare-hooks clippy".to_owned(),
            ]
        )
    );

    Ok(())
}

#[test]
fn the_preparation_gives_up_with_the_failure_of_its_fourth_attempt() -> Result<(), Box<dyn Error>> {
    // Arrange, Act
    let (code, calls) = prepare("5")?;

    // Assert
    assert_eq!(code, Some(2));
    assert_eq!(
        calls,
        [
            "prek prepare-hooks clippy",
            "sleep 15",
            "prek prepare-hooks clippy",
            "sleep 30",
            "prek prepare-hooks clippy",
            "sleep 60",
            "prek prepare-hooks clippy",
        ]
    );

    Ok(())
}
