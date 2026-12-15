//! Public CLI coverage for the worktree collector.

use std::path::Path;
use std::process::{Command, Output};
use std::{fs, io};

use tempfile::tempdir;

/// Runs Git in `directory` and returns whether it succeeded.
fn git(directory: &Path, arguments: &[&str]) -> io::Result<bool> {
    let status = Command::new("git")
        .args(arguments)
        .current_dir(directory)
        .status()?;

    Ok(status.success())
}

/// Runs `xtask worktree-gc` with `arguments` in `directory`.
fn collect(directory: &Path, arguments: &[&str]) -> io::Result<Output> {
    Command::new(env!("CARGO_BIN_EXE_xtask"))
        .current_dir(directory)
        .arg("worktree-gc")
        .args(arguments)
        .output()
}

#[test]
fn cli_lists_a_dry_run_and_fails_without_origin_main() {
    // Arrange
    let directory = tempdir().expect("repository");
    let repository = directory.path().canonicalize().expect("real path");
    let stray = repository.join(".claude/worktrees/_shared");
    fs::create_dir_all(&stray).expect("stray directory");
    let commit = [
        "-c",
        "user.name=Test",
        "-c",
        "user.email=test@example.com",
        "-c",
        "commit.gpgsign=false",
        "commit",
        "--allow-empty",
        "--message",
        "Start",
    ];
    let prepared = git(&repository, &["init", "--initial-branch", "main"]).expect("git init")
        && git(&repository, &commit).expect("git commit");
    let unfetched = collect(&repository, &["--dry-run"]).expect("collector");
    let fetched = git(
        &repository,
        &["update-ref", "refs/remotes/origin/main", "HEAD"],
    );

    // Act
    let listed =
        collect(&repository, &["--dry-run", "--build-output", "--offline"]).expect("collector");
    let collected = collect(&repository, &[]).expect("collector");
    let unknown = collect(&repository, &["--force"]).expect("collector");

    // Assert
    assert!(prepared && fetched.expect("git update-ref"));
    assert!(listed.status.success() && collected.status.success());
    assert_eq!(
        String::from_utf8_lossy(&listed.stdout),
        format!(
            "Not a worktree, left in place: {} (0.0 MiB).\nWould free 0.0 MiB.\n",
            stray.display()
        )
    );
    assert_eq!(
        String::from_utf8_lossy(&collected.stdout),
        format!(
            "Not a worktree, left in place: {} (0.0 MiB).\nFreed 0.0 MiB.\n",
            stray.display()
        )
    );
    assert!(stray.exists());
    assert!(!unfetched.status.success());
    assert!(
        String::from_utf8_lossy(&unfetched.stdout)
            .contains("origin/main does not exist; fetch it first.")
    );
    assert!(!unknown.status.success());
}
