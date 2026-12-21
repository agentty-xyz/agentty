//! Spike worktrees: pushed work is kept on the remote branch, so the worktree
//! goes and the remote branch stays.

use std::fs;

use crate::collection::collect_with;
use crate::support::{Machine, Repo, commit, git};

/// Returns the remote branches of `repo`'s origin.
fn remote_branches(repo: &Repo) -> String {
    git(&repo.main, &["ls-remote", "--heads", "origin"])
}

#[test]
fn a_pushed_clean_spike_goes_with_its_local_branch_and_the_remote_branch_stays() {
    // Arrange
    let repo = Repo::new();
    let spike = repo.spike("cache");
    git(&spike, &["push", "-u", "origin", "spike/cache"]);
    let machine = Machine::idle();

    // Act
    let report = collect_with(&repo.collection(), &machine).expect("collect");

    // Assert
    assert!(!spike.exists());
    assert_eq!(repo.branches(), vec!["main"]);
    assert!(remote_branches(&repo).contains("refs/heads/spike/cache"));
    assert!(
        report.contains(&format!(
            "Removed worktree {} and branch spike/cache: ",
            spike.display()
        )),
        "{report}"
    );
    assert!(!machine.ran("git push"));
    assert!(!machine.forced());
}

#[test]
fn a_pushed_spike_with_restorable_build_output_goes() {
    // Arrange
    let repo = Repo::new();
    let spike = repo.spike("build");
    git(&spike, &["push", "origin", "spike/build"]);
    crate::support::build(&spike);

    // Act
    collect_with(&repo.collection(), &Machine::idle()).expect("collect");

    // Assert
    assert!(!spike.exists());
}

#[test]
fn a_spike_that_was_never_pushed_stays() {
    // Arrange
    let repo = Repo::new();
    let spike = repo.spike("local");

    // Act
    let report = collect_with(&repo.collection(), &Machine::idle()).expect("collect");

    // Assert
    assert!(spike.exists());
    assert_eq!(repo.branches(), vec!["main", "spike/local"]);
    assert!(
        report.contains(&format!(
            "Kept {}: it holds commits that are not on origin/main and has no pull request.",
            spike.display()
        )),
        "{report}"
    );
}

#[test]
fn a_spike_with_a_commit_the_remote_branch_lacks_stays() {
    // Arrange
    let repo = Repo::new();
    let spike = repo.spike("ahead");
    git(&spike, &["push", "origin", "spike/ahead"]);
    commit(&spike, "later");

    // Act
    let report = collect_with(&repo.collection(), &Machine::idle()).expect("collect");

    // Assert
    assert!(spike.exists());
    assert!(
        report.contains(&format!(
            "Kept {}: it holds commits that are not on origin/main and has no pull request.",
            spike.display()
        )),
        "{report}"
    );
}

#[test]
fn a_dirty_pushed_spike_stays() {
    // Arrange
    let repo = Repo::new();
    let spike = repo.spike("dirty");
    git(&spike, &["push", "origin", "spike/dirty"]);
    fs::write(spike.join("scratch"), "notes").expect("untracked file");

    // Act
    let report = collect_with(&repo.collection(), &Machine::idle()).expect("collect");

    // Assert
    assert!(spike.exists());
    assert!(
        report.contains(&format!(
            "Kept {}: it has uncommitted changes.",
            spike.display()
        )),
        "{report}"
    );
}

#[test]
fn a_pushed_spike_with_ignored_files_to_keep_stays() {
    // Arrange
    let repo = Repo::new();
    let spike = repo.spike("secret");
    git(&spike, &["push", "origin", "spike/secret"]);
    fs::write(spike.join(".env"), "TOKEN=1").expect("ignored file");

    // Act
    let report = collect_with(&repo.collection(), &Machine::idle()).expect("collect");

    // Assert
    assert!(spike.exists());
    assert!(
        report.contains("it holds ignored files that are not build output: .env"),
        "{report}"
    );
}

#[test]
fn a_pushed_spike_that_reset_away_unpushed_work_stays() {
    // Arrange
    let repo = Repo::new();
    let spike = repo.spike("reset");
    git(&spike, &["push", "origin", "spike/reset"]);
    commit(&spike, "dropped");
    git(&spike, &["reset", "--hard", "HEAD~1"]);

    // Act
    let report = collect_with(&repo.collection(), &Machine::idle()).expect("collect");

    // Assert
    assert!(spike.exists());
    assert!(
        report.contains(&format!(
            "Kept {}: its last work is not on its remote branch.",
            spike.display()
        )),
        "{report}"
    );
}

#[test]
fn a_spike_stays_while_it_changed_within_the_idle_window() {
    // Arrange
    let repo = Repo::new();
    let spike = repo.spike("fresh");
    git(&spike, &["push", "origin", "spike/fresh"]);

    // Act
    let report = collect_with(
        &repo.collection(),
        &Machine::ahead(std::time::Duration::ZERO),
    )
    .expect("collect");

    // Assert
    assert!(spike.exists());
    assert!(
        report.contains("it changed within the last 60 minutes"),
        "{report}"
    );
}

#[test]
fn a_branch_that_only_starts_like_a_spike_is_no_spike() {
    // Arrange
    let repo = Repo::new();
    let other = repo.worktree("spikes");
    commit(&other, "spikes");
    git(&other, &["push", "origin", "spikes"]);

    // Act
    collect_with(&repo.collection(), &Machine::idle()).expect("collect");

    // Assert
    assert!(other.exists());
}
