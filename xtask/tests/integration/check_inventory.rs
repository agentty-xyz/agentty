//! Public CLI coverage for the instruction inventory check.

use std::path::Path;
use std::process::{Command, Output};
use std::{fs, io};

fn git(root: &Path, arguments: &[&str]) -> io::Result<()> {
    let status = command("git", root).args(arguments).status()?;
    if status.success() {
        return Ok(());
    }

    Err(io::Error::other(format!("git {arguments:?}: {status}")))
}

fn command(program: &str, root: &Path) -> Command {
    let mut command = Command::new(program);
    command
        .current_dir(root)
        .env_remove("GIT_DIR")
        .env_remove("GIT_INDEX_FILE")
        .env_remove("GIT_WORK_TREE");

    command
}

fn check(root: &Path) -> io::Result<Output> {
    command(env!("CARGO_BIN_EXE_xtask"), root)
        .arg("check-inventory")
        .output()
}

#[test]
fn cli_passes_a_complete_inventory_and_fails_an_unlisted_guide() {
    // Arrange
    let root = tempfile::tempdir().expect("temporary directory");
    git(root.path(), &["init", "--quiet"]).expect("repository");
    fs::create_dir(root.path().join("evaluations")).expect("directory");
    fs::write(root.path().join("evaluations/inventory.toml"), "").expect("inventory");

    // Act
    let complete = check(root.path()).expect("inventory check");
    fs::write(root.path().join("AGENTS.md"), "# Guide\n").expect("guide");
    let unlisted = check(root.path()).expect("inventory check");

    // Assert
    assert!(complete.status.success(), "{complete:?}");
    assert!(
        String::from_utf8_lossy(&complete.stdout)
            .contains("Instruction inventory passed (0 instructions).")
    );
    assert!(!unlisted.status.success());
    assert!(
        String::from_utf8_lossy(&unlisted.stdout).contains("AGENTS.md"),
        "{unlisted:?}"
    );
}
