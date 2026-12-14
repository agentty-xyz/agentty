//! Which worktrees go, and how.

use std::fs;
use std::time::Duration;

use crate::collection::collect_with;
use crate::support::{EXITED, Machine, Repo, build, commit, git};

#[test]
fn removes_a_landed_worktree_with_its_branch_without_forcing() {
    // Arrange
    let repo = Repo::new();
    let landed = repo.landed("landed");
    build(&landed);
    let machine = Machine::idle();

    // Act
    let report = collect_with(&repo.collection(), &machine).expect("collect");

    // Assert
    assert!(!landed.exists());
    assert_eq!(repo.branches(), vec!["main"]);
    assert!(
        report.contains(&format!(
            "Removed worktree {} and branch landed: 0.",
            landed.display()
        )),
        "{report}"
    );
    assert!(report.contains("\nFreed 0."), "{report}");
    assert!(report.ends_with(" MiB."), "{report}");
    assert!(
        machine
            .recorded()
            .contains(&format!("git worktree remove {}", landed.display()))
    );
    assert!(machine.ran("git branch -D landed"));
    assert!(!machine.forced());
}

#[test]
fn dry_run_lists_what_it_would_do_and_removes_nothing() {
    // Arrange
    let repo = Repo::new();
    let landed = repo.landed("landed");
    build(&landed);
    let unlanded = repo.worktree("unlanded");
    commit(&unlanded, "work");
    build(&unlanded);
    let gone = repo.worktree("gone");
    fs::remove_dir_all(&gone).expect("remove directory");
    let machine = Machine::idle();
    let mut collection = repo.collection();
    collection.dry_run = true;
    collection.build_output = true;

    // Act
    let report = collect_with(&collection, &machine).expect("dry run");

    // Assert
    assert!(landed.join("landed").exists());
    assert!(landed.join("target/debug/artifact").exists());
    assert!(unlanded.join("target/debug/artifact").exists());
    assert_eq!(repo.branches(), vec!["gone", "landed", "main", "unlanded"]);
    assert!(repo.listing().contains(&gone.display().to_string()));
    for line in [
        format!(
            "Would remove worktree {} and branch landed: ",
            landed.display()
        ),
        format!(
            "Would remove the build output {}: ",
            unlanded.join("target").display()
        ),
        format!(
            "Would drop the record of {}: its directory is gone.",
            gone.display()
        ),
        "\nWould free 0.".to_owned(),
    ] {
        assert!(report.contains(&line), "{report}");
    }
    for change in [
        "git worktree remove",
        "git worktree unlock",
        "git branch",
        "rm ",
    ] {
        assert!(!machine.ran(change), "{change}");
    }
}

#[test]
fn a_worktree_without_a_commit_stays_for_a_day_and_then_goes() {
    // Arrange
    let repo = Repo::new();
    let created = repo.worktree("created");
    let forwarded = repo.worktree("forwarded");
    let reset = repo.worktree("reset");
    let landed = repo.landed("landed");
    git(&forwarded, &["merge", "--ff-only", "origin/main"]);
    git(&reset, &["reset", "--hard", "origin/main"]);
    let without_work = [&created, &forwarded, &reset];

    // Act
    let early = collect_with(&repo.collection(), &Machine::idle()).expect("after two hours");
    let stayed = without_work.map(|path| path.exists());
    let late = collect_with(
        &repo.collection(),
        &Machine::ahead(Duration::from_hours(25)),
    )
    .expect("after a day");

    // Assert
    assert!(!landed.exists());
    assert_eq!(stayed, [true; 3]);
    for path in without_work {
        assert!(
            early.contains(&format!(
                "Kept {}: its branch holds no commit yet.",
                path.display()
            )),
            "{early}"
        );
        assert!(!path.exists());
    }
    assert!(
        late.contains(&format!(
            "Removed worktree {} and branch forwarded: ",
            forwarded.display()
        )),
        "{late}"
    );
    assert_eq!(repo.branches(), vec!["main"]);
}

#[test]
fn a_clean_detached_worktree_stays_for_a_day_and_then_goes() {
    // Arrange
    let repo = Repo::new();
    let detached = repo.worktree("detached");
    git(&detached, &["checkout", "--detach"]);
    let late_machine = Machine::ahead(Duration::from_hours(25));

    // Act
    let early = collect_with(&repo.collection(), &Machine::idle()).expect("after two hours");
    let stayed = detached.exists();
    let late = collect_with(&repo.collection(), &late_machine).expect("after a day");

    // Assert
    assert!(stayed);
    assert!(
        early.contains(&format!(
            "Kept {}: its detached HEAD holds no commit yet.",
            detached.display()
        )),
        "{early}"
    );
    assert!(!detached.exists());
    assert!(
        late.contains(&format!("Removed worktree {}: ", detached.display())),
        "{late}"
    );
    assert!(!late_machine.ran("git branch"));
    assert_eq!(repo.branches(), vec!["detached", "main"]);
}

#[test]
fn drops_the_record_of_a_worktree_whose_directory_is_gone() {
    // Arrange
    let repo = Repo::new();
    let gone = repo.worktree("gone");
    commit(&gone, "work");
    repo.lock(&gone, &format!("agent gone (pid {EXITED} start 1)"));
    fs::remove_dir_all(&gone).expect("remove directory");
    let machine = Machine::idle();

    // Act
    let report = collect_with(&repo.collection(), &machine).expect("collect");

    // Assert
    assert_eq!(
        report,
        format!(
            "Dropped the record of {}: its directory is gone.\nFreed 0.0 MiB.",
            gone.display()
        )
    );
    assert!(!repo.listing().contains(&gone.display().to_string()));
    assert_eq!(repo.branches(), vec!["gone", "main"]);
    assert!(!machine.forced());
}

#[test]
fn a_refused_removal_restores_the_lock_and_collection_continues() {
    // Arrange
    let repo = Repo::new();
    let refused = repo.landed("refused");
    let lock = format!("agent refused (pid {EXITED} start 1)");
    repo.lock(&refused, &lock);
    let vanished = repo.worktree("vanished");
    fs::remove_dir_all(&vanished).expect("remove directory");
    let next = repo.landed("next");
    let machine = Machine::idle()
        .script(
            &format!("git worktree remove {}", refused.display()),
            Err("fatal: it holds untracked files".to_owned()),
        )
        .script(
            &format!("git worktree remove {}", vanished.display()),
            Err("fatal: no such worktree".to_owned()),
        );

    // Act
    let report = collect_with(&repo.collection(), &machine).expect("collect");

    // Assert
    for path in [&refused, &vanished] {
        assert!(
            report.contains(&format!(
                "Kept {}: Git refused to remove it.",
                path.display()
            )),
            "{report}"
        );
    }
    assert!(refused.join("refused").exists());
    assert!(repo.listing().contains(&format!("locked {lock}\n")));
    assert!(!next.exists());
    assert_eq!(repo.branches(), vec!["main", "refused", "vanished"]);
}

#[test]
fn a_worktree_goes_with_restorable_ignored_entries_and_stays_with_other_ignored_files() {
    // Arrange
    let repo = Repo::new();
    let modules = repo.landed("modules");
    fs::create_dir_all(modules.join("node_modules/package")).expect("modules");
    fs::write(modules.join("node_modules/package/index.js"), "").expect("module");
    build(&modules);
    let secret = repo.landed("secret");
    fs::write(secret.join(".env"), "TOKEN=1").expect("environment file");
    build(&secret);
    let mut named = repo.collection();
    named.restorable = vec!["node_modules".to_owned()];

    // Act
    let unnamed = collect_with(&repo.collection(), &Machine::idle()).expect("collect");
    let stayed = modules.exists();
    let report = collect_with(&named, &Machine::idle()).expect("collect");

    // Assert
    assert!(stayed);
    assert!(
        unnamed.contains(&format!(
            "Kept {}: it holds ignored files that are not build output: node_modules/.",
            modules.display()
        )),
        "{unnamed}"
    );
    assert!(!modules.exists());
    assert!(secret.join(".env").exists());
    assert!(
        report.contains(&format!(
            "Kept {}: it holds ignored files that are not build output: .env.",
            secret.display()
        )),
        "{report}"
    );
    assert_eq!(repo.branches(), vec!["main", "secret"]);
}

#[test]
fn reports_each_size_and_frees_their_sum() {
    // Arrange
    let repo = Repo::new();
    let landed = repo.landed("landed");
    let unlanded = repo.worktree("unlanded");
    commit(&unlanded, "work");
    build(&unlanded);
    let target = unlanded.join("target");
    let stray = repo.main.join(".claude/worktrees/_shared");
    fs::create_dir_all(&stray).expect("stray directory");
    let machine = || {
        Machine::idle()
            .sized(&landed, 2 * 1024 * 1024)
            .sized(&target, 512 * 1024)
            .sized(&stray, 1536)
    };
    let mut collection = repo.collection();
    collection.build_output = true;
    let mut dry_run = collection.clone();
    dry_run.dry_run = true;
    let kept = format!(
        "Kept {}: it holds commits that are not on origin/main and has no pull request.",
        unlanded.display()
    );
    let left = format!(
        "Not a worktree, left in place: {} (1.5 MiB).",
        stray.display()
    );

    // Act
    let listed = collect_with(&dry_run, &machine()).expect("dry run");
    let report = collect_with(&collection, &machine()).expect("collect");

    // Assert
    assert_eq!(
        listed,
        format!(
            "Would remove worktree {} and branch landed: 2.0 GiB.\n{kept}\nWould remove the build \
             output {}: 512.0 MiB.\n{left}\nWould free 2.5 GiB.",
            landed.display(),
            target.display()
        )
    );
    assert_eq!(
        report,
        format!(
            "Removed worktree {} and branch landed: 2.0 GiB.\n{kept}\nRemoved the build output \
             {}: 512.0 MiB.\n{left}\nFreed 2.5 GiB.",
            landed.display(),
            target.display()
        )
    );
}

#[test]
fn a_worktree_on_main_goes_and_main_stays() {
    // Arrange
    let repo = Repo::new();
    git(&repo.main, &["switch", "--create", "feature"]);
    let on_main = repo.main.join(".claude/worktrees/on-main");
    git(
        &repo.main,
        &["worktree", "add", &on_main.to_string_lossy(), "main"],
    );
    let machine = Machine::idle();
    let mut dry_run = repo.collection();
    dry_run.dry_run = true;

    // Act
    let listed = collect_with(&dry_run, &machine).expect("dry run");
    let report = collect_with(&repo.collection(), &machine).expect("collect");

    // Assert
    assert!(
        listed.starts_with(&format!("Would remove worktree {}: ", on_main.display())),
        "{listed}"
    );
    assert!(
        report.starts_with(&format!("Removed worktree {}: ", on_main.display())),
        "{report}"
    );
    assert!(!on_main.exists());
    assert!(!machine.ran("git branch"));
    assert_eq!(repo.branches(), vec!["feature", "main"]);
}

#[test]
fn a_fresh_branch_holds_no_commit_though_its_worktree_committed_on_another() {
    // Arrange
    let repo = Repo::new();
    let switched = repo.landed("switched");
    git(&switched, &["switch", "--create", "fresh", "origin/main"]);

    // Act
    let report = collect_with(&repo.collection(), &Machine::idle()).expect("collect");

    // Assert
    assert!(switched.exists());
    assert_eq!(
        report,
        format!(
            "Kept {}: its branch holds no commit yet.\nFreed 0.0 MiB.",
            switched.display()
        )
    );
    assert_eq!(repo.branches(), vec!["fresh", "main", "switched"]);
}

#[test]
fn a_worktree_whose_last_work_was_reset_away_stays() {
    // Arrange
    let repo = Repo::new();
    let reset = repo.worktree("reset");
    commit(&reset, "unpushed");
    git(&reset, &["reset", "--hard", "origin/main"]);
    let detached = repo.worktree("detached");
    git(&detached, &["checkout", "--detach"]);
    commit(&detached, "loose");
    git(&detached, &["checkout", "--detach", "origin/main"]);
    let machine = Machine::ahead(Duration::from_hours(25));

    // Act
    let report = collect_with(&repo.collection(), &machine).expect("collect");

    // Assert
    for path in [&reset, &detached] {
        assert!(path.exists());
        assert!(
            report.contains(&format!(
                "Kept {}: its last work is not on origin/main.",
                path.display()
            )),
            "{report}"
        );
    }
    assert!(!machine.ran("git worktree remove"));
    assert_eq!(repo.branches(), vec!["detached", "main", "reset"]);
}

#[test]
fn a_worktree_that_reset_work_away_before_later_work_landed_stays() {
    // Arrange
    let repo = Repo::new();
    let reset = repo.worktree("reset");
    commit(&reset, "unpushed");
    git(&reset, &["reset", "--hard", "origin/main"]);
    commit(&reset, "landed");
    git(&reset, &["push", "origin", "HEAD:main"]);
    git(&reset, &["fetch", "origin"]);
    let machine = Machine::idle();

    // Act
    let report = collect_with(&repo.collection(), &machine).expect("collect");

    // Assert
    assert!(reset.exists());
    assert!(
        report.contains(&format!(
            "Kept {}: it moved away from work that is not on origin/main.",
            reset.display()
        )),
        "{report}"
    );
    assert!(!machine.ran("git worktree remove"));
    assert_eq!(repo.branches(), vec!["main", "reset"]);
}

#[test]
fn a_worktree_rebased_onto_origin_main_before_landing_goes() {
    // Arrange
    let repo = Repo::new();
    let rebased = repo.worktree("rebased");
    commit(&rebased, "work");
    repo.landed("other");
    git(&rebased, &["fetch", "origin"]);
    git(&rebased, &["rebase", "origin/main"]);
    git(&rebased, &["push", "origin", "HEAD:main"]);
    let machine = Machine::idle();

    // Act
    let report = collect_with(&repo.collection(), &machine).expect("collect");

    // Assert
    assert!(!rebased.exists());
    assert!(
        report.contains(&format!(
            "Removed worktree {} and branch rebased: ",
            rebased.display()
        )),
        "{report}"
    );
    assert_eq!(repo.branches(), vec!["main"]);
}

#[test]
fn a_worktree_amended_or_squashed_before_landing_goes() {
    // Arrange
    let repo = Repo::new();
    let amended = repo.worktree("amended");
    commit(&amended, "draft");
    fs::write(amended.join("draft"), "final").expect("write file");
    git(
        &amended,
        &["commit", "--all", "--amend", "--message", "final"],
    );
    git(&amended, &["push", "origin", "HEAD:main"]);
    let squashed = repo.worktree("squashed");
    commit(&squashed, "one");
    commit(&squashed, "two");
    git(
        &squashed,
        &[
            "-c",
            "sequence.editor=sed -i.bak 2s/^pick/fixup/",
            "rebase",
            "--interactive",
            "origin/main",
        ],
    );
    git(&squashed, &["push", "origin", "HEAD:main"]);
    let machine = Machine::idle();

    // Act
    let report = collect_with(&repo.collection(), &machine).expect("collect");

    // Assert
    for (path, branch) in [(&amended, "amended"), (&squashed, "squashed")] {
        assert!(!path.exists());
        assert!(
            report.contains(&format!(
                "Removed worktree {} and branch {branch}: ",
                path.display()
            )),
            "{report}"
        );
    }
    assert_eq!(repo.branches(), vec!["main"]);
}

#[test]
fn a_clean_detached_worktree_with_landed_commits_stays_for_a_day_and_then_goes() {
    // Arrange
    let repo = Repo::new();
    let detached = repo.worktree("detached");
    git(&detached, &["checkout", "--detach"]);
    commit(&detached, "loose");
    git(&detached, &["push", "origin", "HEAD:main"]);
    let late_machine = Machine::ahead(Duration::from_hours(25));

    // Act
    let early = collect_with(&repo.collection(), &Machine::idle()).expect("after two hours");
    let stayed = detached.exists();
    let late = collect_with(&repo.collection(), &late_machine).expect("after a day");

    // Assert
    assert!(stayed);
    assert!(
        early.contains(&format!(
            "Kept {}: its detached HEAD holds only landed commits.",
            detached.display()
        )),
        "{early}"
    );
    assert!(!detached.exists());
    assert!(
        late.contains(&format!("Removed worktree {}: ", detached.display())),
        "{late}"
    );
    assert_eq!(repo.branches(), vec!["detached", "main"]);
}
