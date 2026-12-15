//! What a collection covers, and when it stops before removing anything.

use std::fs;

use tempfile::tempdir;

use crate::collection::{Collection, collect, collect_with};
use crate::support::{Machine, Repo, build, commit, git};

#[test]
fn never_touches_the_main_checkout_or_a_worktree_elsewhere() {
    // Arrange
    let repo = Repo::new();
    let outside = repo.outside("outside");
    commit(&outside, "outside");
    git(&outside, &["push", "origin", "HEAD:main"]);
    build(&outside);
    build(&repo.main);
    let inside = repo.landed("inside");
    let mut collection = repo.collection();
    collection.build_output = true;

    // Act
    let report = collect_with(&collection, &Machine::idle()).expect("collect");

    // Assert
    assert!(!inside.exists());
    assert!(outside.join("outside").exists());
    assert!(outside.join("target/debug/artifact").exists());
    assert!(repo.main.join("target/debug/artifact").exists());
    assert_eq!(repo.branches(), vec!["main", "outside"]);
    assert!(!report.contains("outside"), "{report}");
    assert!(!report.contains(&repo.main.join("target").display().to_string()));
}

#[test]
fn keeps_the_worktree_it_runs_in() {
    // Arrange
    let repo = Repo::new();
    let current = repo.landed("current");
    build(&current);
    let mut collection = Collection::new(&current);
    collection.build_output = true;

    // Act
    let report = collect_with(&collection, &Machine::idle());

    // Assert
    assert_eq!(
        report.expect("collect"),
        "No worktree under .claude/worktrees/ to collect."
    );
    assert!(current.join("target/debug/artifact").exists());
}

#[test]
fn reports_every_other_entry_with_its_size_and_leaves_it() {
    // Arrange
    let repo = Repo::new();
    let landed = repo.landed("landed");
    let shared = repo.main.join(".claude/worktrees/_shared");
    build(&shared);
    let note = repo.main.join(".claude/worktrees/note.txt");
    fs::write(&note, "note").expect("note");
    let machine = Machine::idle()
        .sized(&landed, 2 * 1024 * 1024)
        .sized(&shared, 1536);
    let mut collection = repo.collection();
    collection.build_output = true;

    // Act
    let report = collect_with(&collection, &machine).expect("collect");

    // Assert
    assert!(!landed.exists());
    assert!(shared.join("target/debug/artifact").exists());
    assert!(note.exists());
    assert_eq!(
        report,
        format!(
            "Removed worktree {} and branch landed: 2.0 GiB.\nNot a worktree, left in place: {} \
             (1.5 MiB).\nNot a worktree, left in place: {} (0.0 MiB).\nFreed 2.0 GiB.",
            landed.display(),
            shared.display(),
            note.display()
        )
    );
    assert!(!machine.forced());
}

#[test]
fn reports_a_size_it_cannot_read_as_unknown_and_goes_on() {
    // Arrange
    let repo = Repo::new();
    let landed = repo.landed("landed");
    let stray = repo.main.join(".claude/worktrees/_shared");
    fs::create_dir_all(&stray).expect("stray directory");
    let silent = Machine::idle().script("du ", Ok("\n".to_owned()));
    let failing = Machine::idle().script("du ", Err("du: unreadable".to_owned()));
    let mut dry_run = repo.collection();
    dry_run.dry_run = true;

    // Act
    let listed = collect_with(&dry_run, &silent).expect("dry run");
    let report = collect_with(&repo.collection(), &failing).expect("collect");

    // Assert
    assert_eq!(
        listed,
        format!(
            "Would remove worktree {} and branch landed: size unknown.\nNot a worktree, left in \
             place: {} (size unknown).\nWould free 0.0 MiB.",
            landed.display(),
            stray.display()
        )
    );
    assert_eq!(
        report,
        format!(
            "Removed worktree {} and branch landed: size unknown.\nNot a worktree, left in place: \
             {} (size unknown).\nFreed 0.0 MiB.",
            landed.display(),
            stray.display()
        )
    );
    assert!(!landed.exists());
    assert_eq!(repo.branches(), vec!["main"]);
}

#[test]
fn reports_nothing_to_collect_on_the_real_machine_without_agent_worktrees() {
    // Arrange
    let repo = Repo::new();

    // Act
    let report = collect(&repo.collection());

    // Assert
    assert_eq!(
        report.expect("collect"),
        "No worktree under .claude/worktrees/ to collect."
    );
}

#[test]
fn fails_before_removing_anything_when_the_machine_is_unreadable() {
    // Arrange
    let repo = Repo::new();
    let landed = repo.landed("landed");
    let no_processes = Machine::idle().script("ps ", Err("ps failed".to_owned()));
    let no_directories = Machine::idle().script("lsof ", Err("lsof failed".to_owned()));

    // Act
    let processes = collect_with(&repo.collection(), &no_processes);
    let directories = collect_with(&repo.collection(), &no_directories);
    let elsewhere = collect_with(
        &Collection::new(repo.main.join("missing")),
        &Machine::idle(),
    );

    // Assert
    assert_eq!(processes.expect_err("ps"), "ps failed");
    assert_eq!(directories.expect_err("lsof"), "lsof failed");
    assert!(
        elsewhere
            .expect_err("no directory")
            .starts_with("Failed to run git: ")
    );
    assert!(landed.join("landed").exists());
    assert_eq!(repo.branches(), vec!["landed", "main"]);
}

#[test]
fn fails_without_a_repository_and_without_origin_main() {
    // Arrange
    let directory = tempdir().expect("temporary directory");
    let outside = collect_with(&Collection::new(directory.path()), &Machine::idle());
    git(directory.path(), &["init", "--initial-branch", "main"]);

    // Act
    let report = collect_with(&Collection::new(directory.path()), &Machine::idle());

    // Assert
    assert!(
        outside
            .expect_err("no repository")
            .starts_with("git rev-parse --show-toplevel failed: ")
    );
    assert_eq!(
        report.expect_err("no origin"),
        "origin/main does not exist; fetch it first."
    );
}

#[test]
fn fails_when_git_lists_no_worktree() {
    // Arrange
    let machine = Machine::idle()
        .script("git rev-parse", Ok("/repo\n".to_owned()))
        .script("git worktree list", Ok(String::new()));

    // Act
    let report = collect_with(&Collection::new("."), &machine);

    // Assert
    assert_eq!(report.expect_err("no worktree"), "git lists no worktree.");
}
