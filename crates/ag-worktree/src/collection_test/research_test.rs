//! Research worktrees: pushed work is kept on the remote branch, so the
//! worktree goes and the remote branch stays.

use std::fs;

use crate::collection::collect_with;
use crate::support::{Machine, Repo, commit, git};

/// Returns the remote branches of `repo`'s origin.
fn remote_branches(repo: &Repo) -> String {
    git(&repo.main, &["ls-remote", "--heads", "origin"])
}

#[test]
fn a_pushed_clean_research_task_goes_with_its_local_branch_and_the_remote_branch_stays() {
    // Arrange
    let repo = Repo::new();
    let research = repo.research("cache");
    git(&research, &["push", "-u", "origin", "research/cache"]);
    let machine = Machine::idle();

    // Act
    let report = collect_with(&repo.collection(), &machine).expect("collect");

    // Assert
    assert!(!research.exists());
    assert_eq!(repo.branches(), vec!["main"]);
    assert!(remote_branches(&repo).contains("refs/heads/research/cache"));
    assert!(
        report.contains(&format!(
            "Removed worktree {} and branch research/cache: ",
            research.display()
        )),
        "{report}"
    );
    assert!(!machine.ran("git push"));
    assert!(!machine.forced());
}

#[test]
fn a_pushed_research_task_with_restorable_build_output_goes() {
    // Arrange
    let repo = Repo::new();
    let research = repo.research("build");
    git(&research, &["push", "origin", "research/build"]);
    crate::support::build(&research);

    // Act
    collect_with(&repo.collection(), &Machine::idle()).expect("collect");

    // Assert
    assert!(!research.exists());
}

#[test]
fn a_research_task_that_was_never_pushed_stays() {
    // Arrange
    let repo = Repo::new();
    let research = repo.research("local");

    // Act
    let report = collect_with(&repo.collection(), &Machine::idle()).expect("collect");

    // Assert
    assert!(research.exists());
    assert_eq!(repo.branches(), vec!["main", "research/local"]);
    assert!(
        report.contains(&format!(
            "Kept {}: it holds commits that are not on origin/main and has no pull request.",
            research.display()
        )),
        "{report}"
    );
}

#[test]
fn a_research_task_with_a_commit_the_remote_branch_lacks_stays() {
    // Arrange
    let repo = Repo::new();
    let research = repo.research("ahead");
    git(&research, &["push", "origin", "research/ahead"]);
    commit(&research, "later");

    // Act
    let report = collect_with(&repo.collection(), &Machine::idle()).expect("collect");

    // Assert
    assert!(research.exists());
    assert!(
        report.contains(&format!(
            "Kept {}: it holds commits that are not on origin/main and has no pull request.",
            research.display()
        )),
        "{report}"
    );
}

#[test]
fn a_dirty_pushed_research_task_stays() {
    // Arrange
    let repo = Repo::new();
    let research = repo.research("dirty");
    git(&research, &["push", "origin", "research/dirty"]);
    fs::write(research.join("scratch"), "notes").expect("untracked file");

    // Act
    let report = collect_with(&repo.collection(), &Machine::idle()).expect("collect");

    // Assert
    assert!(research.exists());
    assert!(
        report.contains(&format!(
            "Kept {}: it has uncommitted changes.",
            research.display()
        )),
        "{report}"
    );
}

#[test]
fn a_pushed_research_task_with_ignored_files_to_keep_stays() {
    // Arrange
    let repo = Repo::new();
    let research = repo.research("secret");
    git(&research, &["push", "origin", "research/secret"]);
    fs::write(research.join(".env"), "TOKEN=1").expect("ignored file");

    // Act
    let report = collect_with(&repo.collection(), &Machine::idle()).expect("collect");

    // Assert
    assert!(research.exists());
    assert!(
        report.contains("it holds ignored files that are not build output: .env"),
        "{report}"
    );
}

#[test]
fn a_pushed_research_task_that_reset_away_unpushed_work_stays() {
    // Arrange
    let repo = Repo::new();
    let research = repo.research("reset");
    git(&research, &["push", "origin", "research/reset"]);
    commit(&research, "dropped");
    git(&research, &["reset", "--hard", "HEAD~1"]);

    // Act
    let report = collect_with(&repo.collection(), &Machine::idle()).expect("collect");

    // Assert
    assert!(research.exists());
    assert!(
        report.contains(&format!(
            "Kept {}: its last work is not on its remote branch.",
            research.display()
        )),
        "{report}"
    );
}

#[test]
fn a_research_task_stays_while_it_changed_within_the_idle_window() {
    // Arrange
    let repo = Repo::new();
    let research = repo.research("fresh");
    git(&research, &["push", "origin", "research/fresh"]);

    // Act
    let report = collect_with(
        &repo.collection(),
        &Machine::ahead(std::time::Duration::ZERO),
    )
    .expect("collect");

    // Assert
    assert!(research.exists());
    assert!(
        report.contains("it changed within the last 60 minutes"),
        "{report}"
    );
}

#[test]
fn a_branch_that_only_starts_like_a_research_task_is_no_research() {
    // Arrange
    let repo = Repo::new();
    let other = repo.worktree("researching");
    commit(&other, "researching");
    git(&other, &["push", "origin", "researching"]);

    // Act
    collect_with(&repo.collection(), &Machine::idle()).expect("collect");

    // Assert
    assert!(other.exists());
}

#[test]
fn a_branch_from_before_research_had_its_name_is_kept_and_collected_like_one() {
    // Arrange
    let repo = Repo::new();
    let local = repo.experiment("spike", "local");
    let pushed = repo.experiment("spike", "pushed");
    git(&pushed, &["push", "origin", "spike/pushed"]);

    // Act
    collect_with(&repo.collection(), &Machine::idle()).expect("collect");

    // Assert
    assert!(local.exists());
    assert!(!pushed.exists());
    assert_eq!(repo.branches(), vec!["main", "spike/local"]);
    assert!(remote_branches(&repo).contains("refs/heads/spike/pushed"));
}
