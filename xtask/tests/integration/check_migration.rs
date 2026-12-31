//! Public CLI coverage for workspace migration validation.

use std::error::Error;
use std::path::Path;
use std::process::{Command, Output};
use std::{fs, io};

use tempfile::tempdir;

/// Runs Git in `directory` without user or system configuration.
fn git(directory: &Path, arguments: &[&str]) -> io::Result<()> {
    let status = Command::new("git")
        .args(["-c", "user.name=Agentty"])
        .args(["-c", "user.email=agentty@example.com"])
        .args(["-c", "commit.gpgsign=false"])
        .args(["-c", "init.defaultBranch=main"])
        .args(arguments)
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .current_dir(directory)
        .status()?;
    if !status.success() {
        return Err(io::Error::other(format!("git {arguments:?} failed")));
    }

    Ok(())
}

/// Runs `xtask check-migrations` in `directory` against `origin/main`.
fn check_migrations(directory: &Path) -> io::Result<Output> {
    Command::new(env!("CARGO_BIN_EXE_xtask"))
        .current_dir(directory)
        .arg("check-migrations")
        .env_remove("AGENTTY_MIGRATION_BASE")
        .output()
}

#[test]
fn cli_validates_migrations_and_reports_duplicate_misnamed_edited_and_unreadable_roots()
-> Result<(), Box<dyn Error>> {
    // Arrange
    let directory = tempdir()?;
    let root = directory.path();
    let migrations = root.join("crates/example/migrations");
    fs::create_dir_all(&migrations)?;
    fs::write(root.join("crates/README.md"), "Workspace documentation")?;
    fs::write(
        migrations.join("001_first.sql"),
        "CREATE TABLE first (id INTEGER);",
    )?;
    git(root, &["init", "-q"])?;
    let missing_base = check_migrations(root)?;
    git(root, &["add", "."])?;
    git(root, &["commit", "-q", "-m", "Add first migration"])?;
    git(root, &["update-ref", "refs/remotes/origin/main", "HEAD"])?;

    // Act
    fs::write(migrations.join("002_second.sql"), "")?;
    let valid = check_migrations(root)?;
    fs::write(migrations.join("002_duplicate.sql"), "")?;
    let duplicate = check_migrations(root)?;
    fs::remove_file(migrations.join("002_duplicate.sql"))?;
    fs::write(migrations.join("3_Misnamed.sql"), "")?;
    let misnamed = check_migrations(root)?;
    fs::remove_file(migrations.join("3_Misnamed.sql"))?;
    fs::write(
        migrations.join("001_first.sql"),
        "CREATE TABLE first (id TEXT);",
    )?;
    let edited = check_migrations(root)?;
    fs::remove_dir_all(root.join("crates"))?;
    let missing_root = check_migrations(root)?;

    // Assert
    assert!(!missing_base.status.success());
    assert!(String::from_utf8_lossy(&missing_base.stdout).contains("Cannot find the fork point"));
    assert!(valid.status.success());
    assert!(!duplicate.status.success());
    assert!(String::from_utf8_lossy(&duplicate.stdout).contains("Duplicate migration prefix"));
    assert!(!misnamed.status.success());
    assert!(String::from_utf8_lossy(&misnamed.stdout).contains("NNN_description.sql"));
    assert!(!edited.status.success());
    assert!(
        String::from_utf8_lossy(&edited.stdout)
            .contains("crates/example/migrations/001_first.sql (modified)")
    );
    assert!(!missing_root.status.success());
    assert!(String::from_utf8_lossy(&missing_root.stdout).contains("Failed to read crates"));

    Ok(())
}

#[test]
fn cli_checks_the_names_and_history_of_migrations_in_a_nested_directory()
-> Result<(), Box<dyn Error>> {
    // Arrange
    let directory = tempdir()?;
    let root = directory.path();
    let nested = root.join("crates/ag-sync/migrations/sqlite");
    fs::create_dir_all(&nested)?;
    fs::write(
        root.join("crates/ag-sync/migrations/001_baseline.sql"),
        "CREATE TABLE first (id BIGINT);",
    )?;
    fs::write(
        nested.join("001_create_sync.sql"),
        "CREATE TABLE first (id INTEGER);",
    )?;
    git(root, &["init", "-q"])?;
    git(root, &["add", "."])?;
    git(root, &["commit", "-q", "-m", "Add first migrations"])?;
    git(root, &["update-ref", "refs/remotes/origin/main", "HEAD"])?;

    // Act
    fs::write(nested.join("002_roster.sql"), "")?;
    let valid = check_migrations(root)?;
    fs::write(nested.join("3_Misnamed.sql"), "")?;
    let misnamed = check_migrations(root)?;
    fs::remove_file(nested.join("3_Misnamed.sql"))?;
    fs::write(
        nested.join("001_create_sync.sql"),
        "CREATE TABLE first (id TEXT);",
    )?;
    let edited = check_migrations(root)?;

    // Assert
    assert!(valid.status.success(), "{valid:?}");
    assert!(!misnamed.status.success());
    assert!(
        String::from_utf8_lossy(&misnamed.stdout)
            .contains("Rename migrations in crates/ag-sync/migrations/sqlite")
    );
    assert!(!edited.status.success());
    assert!(
        String::from_utf8_lossy(&edited.stdout)
            .contains("crates/ag-sync/migrations/sqlite/001_create_sync.sql (modified)")
    );

    Ok(())
}

#[test]
fn cli_rejects_a_deleted_migration_of_a_crate_that_cannot_be_published()
-> Result<(), Box<dyn Error>> {
    // Arrange
    let directory = tempdir()?;
    let root = directory.path();
    let migrations = root.join("crates/example/migrations");
    fs::create_dir_all(&migrations)?;
    fs::write(
        root.join("crates/example/Cargo.toml"),
        "[package]\nname = \"example\"\npublish = false\n",
    )?;
    fs::write(
        migrations.join("001_first.sql"),
        "CREATE TABLE first (id INTEGER);",
    )?;
    git(root, &["init", "-q"])?;
    git(root, &["add", "."])?;
    git(root, &["commit", "-q", "-m", "Add first migration"])?;
    git(root, &["update-ref", "refs/remotes/origin/main", "HEAD"])?;

    // Act
    fs::remove_file(migrations.join("001_first.sql"))?;
    fs::write(
        migrations.join("001_baseline.sql"),
        "CREATE TABLE first (id INTEGER);",
    )?;
    let deleted = check_migrations(root)?;

    // Assert
    assert!(!deleted.status.success());
    assert!(
        String::from_utf8_lossy(&deleted.stdout)
            .contains("crates/example/migrations/001_first.sql (deleted or renamed)")
    );

    Ok(())
}

#[test]
fn cli_accepts_deleted_migrations_only_once_their_whole_crate_is_gone() -> Result<(), Box<dyn Error>>
{
    // Arrange
    let directory = tempdir()?;
    let root = directory.path();
    let removed = root.join("crates/removed");
    fs::create_dir_all(removed.join("migrations"))?;
    fs::create_dir_all(root.join("crates/kept"))?;
    fs::write(root.join("crates/kept/README.md"), "Kept crate")?;
    // Unpublishable, so the check never asks the registry.
    fs::write(
        removed.join("Cargo.toml"),
        "[package]\nname = \"removed\"\npublish = false\n",
    )?;
    fs::write(removed.join("migrations/001_first.sql"), "SELECT 1;")?;
    fs::write(root.join(".gitignore"), "target/\n")?;
    let kept_package = "[[package]]\nname = \"kept\"\n";
    let removed_package = "[[package]]\nname = \"removed\"\n";
    fs::write(
        root.join("Cargo.lock"),
        format!("{kept_package}\n{removed_package}"),
    )?;
    git(root, &["init", "-q"])?;
    git(root, &["add", "."])?;
    git(root, &["commit", "-q", "-m", "Add crates"])?;
    git(root, &["update-ref", "refs/remotes/origin/main", "HEAD"])?;

    // Act
    git(root, &["rm", "-q", "-r", "crates/removed/migrations"])?;
    let remaining = check_migrations(root)?;
    git(root, &["mv", "crates/removed", "crates/moved"])?;
    let moved = check_migrations(root)?;
    // A new package name hides the move from `Cargo.lock`, not from Git.
    fs::write(
        root.join("crates/moved/Cargo.toml"),
        "[package]\nname = \"moved\"\npublish = false\n",
    )?;
    fs::write(root.join("Cargo.lock"), kept_package)?;
    git(root, &["add", "."])?;
    let renamed = check_migrations(root)?;
    git(root, &["rm", "-q", "-r", "-f", "crates/moved"])?;
    fs::create_dir_all(removed.join("target"))?;
    fs::write(removed.join("target/output"), "")?;
    let staged = check_migrations(root)?;
    git(root, &["commit", "-q", "-m", "Remove the crate"])?;
    let committed = check_migrations(root)?;
    fs::write(removed.join("notes.md"), "Untracked")?;
    let untracked = check_migrations(root)?;

    // Assert
    for refused in [remaining, moved, renamed, untracked] {
        assert!(!refused.status.success());
        assert!(
            String::from_utf8_lossy(&refused.stdout)
                .contains("crates/removed/migrations/001_first.sql (deleted or renamed)"),
            "{refused:?}"
        );
    }
    assert!(staged.status.success(), "{staged:?}");
    assert!(committed.status.success(), "{committed:?}");

    Ok(())
}
