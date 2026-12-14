//! Public contract of the worktree collector for a workspace that calls it
//! from its own tooling and tests it on a machine of its own.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

use ag_worktree::{Collection, Host, collect, collect_with};
use tempfile::{TempDir, tempdir};

/// A caller's machine: no process runs in a worktree, GitHub knows no pull
/// request, and every other program is real.
struct QuietMachine;

impl Host for QuietMachine {
    fn output(
        &self,
        program: &str,
        arguments: &[&str],
        directory: &Path,
    ) -> Result<String, String> {
        match program {
            "ps" => Ok("1 0 /sbin/launchd\n".to_owned()),
            "lsof" => Ok("p1\nfcwd\nn/\n".to_owned()),
            "gh" => Ok("[]".to_owned()),
            _ => run(program, arguments, directory),
        }
    }
}

/// Runs `program` in `directory` and returns its output.
fn run(program: &str, arguments: &[&str], directory: &Path) -> Result<String, String> {
    let output = Command::new(program)
        .args(arguments)
        .current_dir(directory)
        .output()
        .map_err(|error| format!("{program}: {error}"))?;
    if !output.status.success() {
        return Err(format!(
            "{program} {arguments:?} failed: {}",
            String::from_utf8_lossy(&output.stderr)
        ));
    }

    Ok(String::from_utf8_lossy(&output.stdout).into_owned())
}

/// Returns a main checkout whose `origin` has `main`.
fn repository() -> Result<(TempDir, PathBuf), String> {
    let directory = tempdir().map_err(|error| error.to_string())?;
    let root = directory
        .path()
        .canonicalize()
        .map_err(|error| error.to_string())?;
    let main = root.join("main");
    let origin = root.join("origin.git").display().to_string();
    fs::create_dir_all(&main).map_err(|error| error.to_string())?;
    fs::write(main.join(".gitignore"), ".claude/worktrees/\ncache/\n")
        .map_err(|error| error.to_string())?;
    run(
        "git",
        &["init", "--bare", "--initial-branch", "main", &origin],
        &root,
    )?;
    for arguments in [
        ["init", "--initial-branch", "main"].as_slice(),
        &["config", "user.name", "Test"],
        &["config", "user.email", "test@example.com"],
        &["config", "commit.gpgsign", "false"],
        &["add", "."],
        &["commit", "--message", "Start"],
        &["remote", "add", "origin", origin.as_str()],
        &["push", "origin", "main"],
    ] {
        run("git", arguments, &main)?;
    }

    Ok((directory, main))
}

/// Adds a worktree `landed` whose one commit is on `origin/main`.
fn landed(main: &Path) -> Result<PathBuf, String> {
    let path = main.join(".claude/worktrees/landed");
    run(
        "git",
        &[
            "worktree",
            "add",
            "-b",
            "landed",
            ".claude/worktrees/landed",
            "origin/main",
        ],
        main,
    )?;
    fs::write(path.join("work"), "work").map_err(|error| error.to_string())?;
    for arguments in [
        ["add", "."].as_slice(),
        &["commit", "--message", "Work"],
        &["push", "origin", "HEAD:main"],
    ] {
        run("git", arguments, &path)?;
    }

    Ok(path)
}

#[test]
fn a_caller_collects_a_landed_worktree_on_its_own_machine() {
    // Arrange
    let (_directory, main) = repository().expect("repository");
    let landed = landed(&main).expect("landed worktree");
    fs::create_dir(landed.join("cache")).expect("cache");
    fs::write(landed.join("cache/entry"), "restored").expect("cache entry");
    let mut collection = Collection::new(&main);
    collection.idle = Duration::ZERO;
    collection.restorable = vec!["cache".to_owned()];
    let mut dry_run = collection.clone();
    dry_run.dry_run = true;

    // Act
    let listed = collect_with(&dry_run, &QuietMachine).expect("dry run");
    let stayed = landed.exists();
    let report = collect_with(&collection, &QuietMachine).expect("collect");

    // Assert
    assert!(stayed);
    assert!(
        listed.starts_with(&format!(
            "Would remove worktree {} and branch landed: ",
            landed.display()
        )),
        "{listed}"
    );
    assert!(
        report.starts_with(&format!(
            "Removed worktree {} and branch landed: ",
            landed.display()
        )),
        "{report}"
    );
    assert!(!landed.exists());
    assert_eq!(
        run("git", &["branch", "--list", "landed"], &main),
        Ok(String::new())
    );
}

#[test]
fn the_real_machine_reports_a_repository_without_agent_worktrees() {
    // Arrange
    let (_directory, main) = repository().expect("repository");

    // Act
    let report = collect(&Collection::new(&main));

    // Assert
    assert_eq!(
        report.expect("collect"),
        "No worktree under .claude/worktrees/ to collect."
    );
}
