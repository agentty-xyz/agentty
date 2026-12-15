//! The build output of the worktrees that stay.

use std::fs;
use std::path::PathBuf;

use crate::collection::collect_with;
use crate::support::{Machine, Repo, build, commit, git};

/// Adds a dirty, a detached, and an unlanded worktree, each with build
/// output, and returns them with the reason each stays.
fn unfinished(repo: &Repo) -> [(PathBuf, &'static str); 3] {
    let dirty = repo.landed("dirty");
    fs::write(dirty.join("dirty"), "changed").expect("dirty");
    let detached = repo.worktree("detached");
    git(&detached, &["checkout", "--detach"]);
    commit(&detached, "detached work");
    let unlanded = repo.worktree("unlanded");
    commit(&unlanded, "work");
    for path in [&dirty, &detached, &unlanded] {
        build(path);
    }

    [
        (dirty, "it has uncommitted changes"),
        (detached, "it holds commits that are not on origin/main"),
        (
            unlanded,
            "it holds commits that are not on origin/main and has no pull request",
        ),
    ]
}

#[test]
fn dirty_detached_and_unlanded_worktrees_stay_and_report_their_build_output() {
    // Arrange
    let repo = Repo::new();
    let worktrees = unfinished(&repo);
    let machine = Machine::idle();

    // Act
    let report = collect_with(&repo.collection(), &machine).expect("collect");

    // Assert
    for (path, reason) in &worktrees {
        assert!(path.join("target/debug/artifact").exists());
        assert!(
            report.contains(&format!(
                "Kept {}: {reason}.\nIts build output {}: 0.",
                path.display(),
                path.join("target").display()
            )),
            "{report}"
        );
    }
    assert!(report.ends_with("\nFreed 0.0 MiB."), "{report}");
    assert!(!machine.ran("rm "));
    assert_eq!(
        repo.branches(),
        vec!["detached", "dirty", "main", "unlanded"]
    );
}

#[test]
fn build_output_removes_only_the_target_of_a_worktree_that_stays() {
    // Arrange
    let repo = Repo::new();
    let worktrees = unfinished(&repo);
    let bare = repo.worktree("bare");
    commit(&bare, "work");
    let machine = Machine::idle();
    let mut collection = repo.collection();
    collection.build_output = true;

    // Act
    let report = collect_with(&collection, &machine).expect("collect");

    // Assert
    for (path, reason) in &worktrees {
        assert!(path.exists());
        assert!(!path.join("target").exists());
        assert!(
            report.contains(&format!(
                "Kept {}: {reason}.\nRemoved the build output {}: 0.",
                path.display(),
                path.join("target").display()
            )),
            "{report}"
        );
    }
    assert!(bare.join("work").exists());
    assert!(!report.ends_with("\nFreed 0.0 MiB."), "{report}");
    let removals: Vec<String> = machine
        .recorded()
        .into_iter()
        .filter(|command| command.starts_with("rm "))
        .collect();
    assert_eq!(removals.len(), 3);
    assert!(
        removals
            .iter()
            .all(|command| command.starts_with("rm -rf ") && command.ends_with("/target"))
    );
    assert!(!machine.forced());
}

#[test]
fn a_target_that_git_does_not_ignore_as_a_whole_stays() {
    // Arrange
    let repo = Repo::new();
    let tracked = repo.worktree("tracked");
    let target = tracked.join("target");
    fs::create_dir_all(&target).expect("target");
    fs::write(target.join("source.rs"), "").expect("source");
    git(&tracked, &["add", "--force", "target/source.rs"]);
    git(&tracked, &["commit", "--message", "Track a source"]);
    build(&tracked);
    let machine = Machine::idle();
    let mut collection = repo.collection();
    collection.build_output = true;

    // Act
    let report = collect_with(&collection, &machine).expect("collect");

    // Assert
    assert_eq!(
        report,
        format!(
            "Kept {}: it holds commits that are not on origin/main and has no pull request.\nIts \
             {} is not build output: Git does not ignore all of it.\nFreed 0.0 MiB.",
            tracked.display(),
            target.display()
        )
    );
    assert!(target.join("source.rs").exists());
    assert!(target.join("debug/artifact").exists());
    assert!(!machine.ran("rm "));
}
