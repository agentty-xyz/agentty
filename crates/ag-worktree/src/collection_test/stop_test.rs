//! What a collection returns when a command fails after it began.

use crate::collection::collect_with;
use crate::support::{EXITED, Machine, Repo, build, commit};

#[test]
fn stops_at_a_failing_worktree_and_returns_the_report_of_those_before_it() {
    // Arrange
    let repo = Repo::new();
    let first = repo.landed("first");
    let second = repo.landed("second");
    let third = repo.landed("third");
    let machine = Machine::idle().sized(&first, 2 * 1024 * 1024).script(
        "git reflog show --format=%H %gs refs/heads/second",
        Err("fatal: unreadable reflog".to_owned()),
    );

    // Act
    let report = collect_with(&repo.collection(), &machine);

    // Assert
    assert_eq!(
        report.expect_err("second worktree"),
        format!(
            "Removed worktree {} and branch first: 2.0 GiB.\nStopped at {}: fatal: unreadable \
             reflog",
            first.display(),
            second.display()
        )
    );
    assert!(!first.exists());
    assert!(second.exists() && third.exists());
    assert_eq!(repo.branches(), vec!["main", "second", "third"]);
}

#[test]
fn reports_a_removed_worktree_whose_branch_git_does_not_delete() {
    // Arrange
    let repo = Repo::new();
    let landed = repo.landed("landed");
    let machine = Machine::idle().sized(&landed, 1536).script(
        "git branch -D landed",
        Err("error: branch not deleted".to_owned()),
    );

    // Act
    let report = collect_with(&repo.collection(), &machine);

    // Assert
    assert_eq!(
        report.expect_err("branch"),
        format!(
            "Removed worktree {}: 1.5 MiB.\nStopped at {}: error: branch not deleted",
            landed.display(),
            landed.display()
        )
    );
    assert!(!landed.exists());
    assert_eq!(repo.branches(), vec!["landed", "main"]);
}

#[test]
fn names_a_lock_it_released_and_could_not_restore() {
    // Arrange
    let repo = Repo::new();
    let refused = repo.landed("refused");
    let lock = format!("agent refused (pid {EXITED} start 1)");
    repo.lock(&refused, &lock);
    let machine = Machine::idle()
        .script(
            &format!("git worktree remove {}", refused.display()),
            Err("fatal: it holds untracked files".to_owned()),
        )
        .script("git worktree lock", Err("fatal: cannot lock".to_owned()));

    // Act
    let report = collect_with(&repo.collection(), &machine);

    // Assert
    assert_eq!(
        report.expect_err("lock"),
        format!(
            "Stopped at {}: its lock {lock:?} is released: fatal: cannot lock",
            refused.display()
        )
    );
    assert!(refused.join("refused").exists());
    assert!(!repo.listing().contains("locked"));
    assert_eq!(repo.branches(), vec!["main", "refused"]);
}

#[test]
fn stops_when_build_output_cannot_be_removed() {
    // Arrange
    let repo = Repo::new();
    let unlanded = repo.worktree("unlanded");
    commit(&unlanded, "work");
    build(&unlanded);
    let machine = Machine::idle().script("rm ", Err("rm: not permitted".to_owned()));
    let mut collection = repo.collection();
    collection.build_output = true;

    // Act
    let report = collect_with(&collection, &machine);

    // Assert
    assert_eq!(
        report.expect_err("build output"),
        format!(
            "Kept {}: it holds commits that are not on origin/main and has no pull \
             request.\nStopped at {}: rm: not permitted",
            unlanded.display(),
            unlanded.display()
        )
    );
    assert!(unlanded.join("target/debug/artifact").exists());
}
