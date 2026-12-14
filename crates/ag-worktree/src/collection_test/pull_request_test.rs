//! What a branch's pull request decides, with a scripted `gh`.

use std::fs;
use std::path::PathBuf;
use std::time::Duration;

use crate::collection::collect_with;
use crate::support::{Machine, Repo, build, commit, git};

/// Reason of a worktree that GitHub was not asked about.
const UNLANDED: &str = "it holds commits that are not on origin/main";

/// Adds a clean worktree `name` with build output and one commit that is not
/// on `origin/main`, and returns it with that commit.
fn proposed(repo: &Repo, name: &str) -> (PathBuf, String) {
    let path = repo.worktree(name);
    commit(&path, name);
    build(&path);
    let head = git(&path, &["rev-parse", "HEAD"]).trim().to_owned();

    (path, head)
}

/// Returns the start of the command that asks about `branch`.
fn asking(branch: &str) -> String {
    format!("gh pr list --head {branch} ")
}

/// Returns GitHub's answer for one pull request in `state` from `head`.
fn answer(state: &str, head: &str) -> String {
    format!(r#"[{{"headRefOid":"{head}","state":"{state}"}}]"#)
}

#[test]
fn a_merged_pull_request_from_the_head_removes_the_worktree_at_once() {
    // Arrange
    let repo = Repo::new();
    let (squashed, head) = proposed(&repo, "squashed");
    let ahead = git(
        &squashed,
        &["rev-list", "--count", "HEAD", "--not", "origin/main"],
    );
    let machine = Machine::ahead(Duration::ZERO).script("gh ", Ok(answer("MERGED", &head)));

    // Act
    let report = collect_with(&repo.collection(), &machine).expect("collect");

    // Assert
    assert_eq!(ahead.trim(), "1");
    assert!(!squashed.exists());
    assert_eq!(repo.branches(), vec!["main"]);
    assert!(
        report.starts_with(&format!(
            "Removed worktree {} and branch squashed: ",
            squashed.display()
        )),
        "{report}"
    );
    assert!(
        machine
            .recorded()
            .contains(&"gh pr list --head squashed --state all --json state,headRefOid".to_owned())
    );
    assert!(!machine.forced());
}

#[test]
fn a_dry_run_asks_github_and_removes_nothing() {
    // Arrange
    let repo = Repo::new();
    let (squashed, head) = proposed(&repo, "squashed");
    let machine = Machine::idle().script("gh ", Ok(answer("MERGED", &head)));
    let mut collection = repo.collection();
    collection.dry_run = true;

    // Act
    let report = collect_with(&collection, &machine).expect("dry run");

    // Assert
    assert!(
        report.starts_with(&format!(
            "Would remove worktree {} and branch squashed: ",
            squashed.display()
        )),
        "{report}"
    );
    assert!(squashed.join("squashed").exists());
    assert_eq!(repo.branches(), vec!["main", "squashed"]);
}

#[test]
fn a_merged_worktree_stays_while_it_holds_an_ignored_file() {
    // Arrange
    let repo = Repo::new();
    let (secret, head) = proposed(&repo, "secret");
    fs::write(secret.join(".env"), "TOKEN=1").expect("environment file");
    let machine = Machine::idle().script("gh ", Ok(answer("MERGED", &head)));

    // Act
    let report = collect_with(&repo.collection(), &machine).expect("collect");

    // Assert
    assert!(
        report.starts_with(&format!(
            "Kept {}: it holds ignored files that are not build output: .env.\nIts build output ",
            secret.display()
        )),
        "{report}"
    );
    assert!(secret.join(".env").exists());
    assert_eq!(repo.branches(), vec!["main", "secret"]);
}

#[test]
fn a_merged_worktree_stays_while_work_reset_away_after_the_merge_is_not_in_it() {
    // Arrange
    let repo = Repo::new();
    let (later, head) = proposed(&repo, "later");
    commit(&later, "after the merge");
    git(&later, &["reset", "--hard", &head]);
    let machine = Machine::idle().script("gh ", Ok(answer("MERGED", &head)));

    // Act
    let report = collect_with(&repo.collection(), &machine).expect("collect");

    // Assert
    assert!(
        report.starts_with(&format!(
            "Kept {}: its last work is not in its merged pull request.",
            later.display()
        )),
        "{report}"
    );
    assert!(!machine.ran("git worktree remove"));
    assert_eq!(repo.branches(), vec!["later", "main"]);
}

#[test]
fn a_merged_worktree_that_redid_its_work_before_the_merge_goes() {
    // Arrange
    let repo = Repo::new();
    let (rebased, _) = proposed(&repo, "rebased");
    git(&rebased, &["reset", "--hard", "origin/main"]);
    commit(&rebased, "rebased");
    let head = git(&rebased, &["rev-parse", "HEAD"]).trim().to_owned();
    let machine = Machine::idle().script("gh ", Ok(answer("MERGED", &head)));

    // Act
    let report = collect_with(&repo.collection(), &machine).expect("collect");

    // Assert
    assert!(!rebased.exists(), "{report}");
    assert_eq!(repo.branches(), vec!["main"]);
}

#[test]
fn every_other_answer_keeps_the_worktree_with_its_own_reason() {
    // Arrange
    let repo = Repo::new();
    let answers = [
        (
            "moved",
            answer("MERGED", "0000000000000000000000000000000000000000"),
            "its HEAD differs from its merged pull request's head",
        ),
        ("open", answer("OPEN", "head"), "its pull request is open"),
        (
            "closed",
            answer("CLOSED", "head"),
            "its pull request was closed unmerged",
        ),
        (
            "unproposed",
            "[]".to_owned(),
            "it holds commits that are not on origin/main and has no pull request",
        ),
        (
            "unread",
            "no pull requests found".to_owned(),
            "it holds commits that are not on origin/main, and GitHub could not be asked",
        ),
    ];
    let mut machine = Machine::idle();
    let mut worktrees = Vec::new();
    for (name, answer, reason) in answers {
        machine = machine.script(&asking(name), Ok(answer));
        worktrees.push((proposed(&repo, name).0, reason));
    }

    // Act
    let report = collect_with(&repo.collection(), &machine).expect("collect");

    // Assert
    for (path, reason) in worktrees {
        assert!(path.join("target/debug/artifact").exists());
        assert!(
            report.contains(&format!(
                "Kept {}: {reason}.\nIts build output {}: 0.0 MiB.",
                path.display(),
                path.join("target").display()
            )),
            "{report}"
        );
    }
    assert_eq!(
        repo.branches(),
        vec!["closed", "main", "moved", "open", "unproposed", "unread"]
    );
}

#[test]
fn a_gh_that_fails_keeps_the_worktree_and_collection_continues() {
    // Arrange
    let repo = Repo::new();
    let (unasked, _) = proposed(&repo, "a-unasked");
    let landed = repo.landed("landed");
    let machine = Machine::idle().script("gh ", Err("Failed to run gh: not found".to_owned()));
    let mut collection = repo.collection();
    collection.build_output = true;

    // Act
    let report = collect_with(&collection, &machine).expect("collect");

    // Assert
    assert!(
        report.starts_with(&format!(
            "Kept {}: it holds commits that are not on origin/main, and GitHub could not be \
             asked.\nRemoved the build output {}: ",
            unasked.display(),
            unasked.join("target").display()
        )),
        "{report}"
    );
    assert!(unasked.join("a-unasked").exists());
    assert!(!landed.exists());
    assert_eq!(repo.branches(), vec!["a-unasked", "main"]);
}

#[test]
fn an_unmerged_pull_request_leaves_the_idle_window_in_force() {
    // Arrange
    let repo = Repo::new();
    let (open, head) = proposed(&repo, "open");
    let machine = Machine::ahead(Duration::ZERO).script("gh ", Ok(answer("OPEN", &head)));
    let mut collection = repo.collection();
    collection.build_output = true;

    // Act
    let report = collect_with(&collection, &machine).expect("collect");

    // Assert
    assert_eq!(
        report,
        format!(
            "Kept {}: it changed within the last 60 minutes.\nFreed 0.0 MiB.",
            open.display()
        )
    );
    assert!(open.join("target/debug/artifact").exists());
}

#[test]
fn offline_starts_no_gh() {
    // Arrange
    let repo = Repo::new();
    let (squashed, head) = proposed(&repo, "squashed");
    let machine = Machine::idle().script("gh ", Ok(answer("MERGED", &head)));
    let mut collection = repo.collection();
    collection.offline = true;

    // Act
    let report = collect_with(&collection, &machine).expect("collect");

    // Assert
    assert!(
        report.starts_with(&format!("Kept {}: {UNLANDED}.\n", squashed.display())),
        "{report}"
    );
    assert!(squashed.exists());
    assert!(!machine.ran("gh "));
}

#[test]
fn a_dirty_or_detached_worktree_never_asks_github() {
    // Arrange
    let repo = Repo::new();
    let (dirty, head) = proposed(&repo, "dirty");
    fs::write(dirty.join("untracked"), "changed").expect("untracked file");
    let (detached, _) = proposed(&repo, "detached");
    git(&detached, &["checkout", "--detach"]);
    let machine = Machine::idle().script("gh ", Ok(answer("MERGED", &head)));

    // Act
    let report = collect_with(&repo.collection(), &machine).expect("collect");

    // Assert
    for (path, reason) in [
        (&detached, UNLANDED),
        (&dirty, "it has uncommitted changes"),
    ] {
        assert!(
            report.contains(&format!("Kept {}: {reason}.\n", path.display())),
            "{report}"
        );
        assert!(path.exists());
    }
    assert!(!machine.ran("gh "));
}
