//! Which locks the collector releases and which keep a worktree whole.

use std::fs;

use crate::collection::collect_with;
use crate::support::{COLLECTOR, EXITED, HARNESS, Machine, Repo, STRANGER, build, git};

#[test]
fn releases_the_lock_of_an_exited_process_and_of_its_own_harness() {
    // Arrange
    let repo = Repo::new();
    let exited = repo.landed("exited");
    let harness = repo.landed("harness");
    let own = repo.landed("own");
    repo.lock(&exited, &format!("agent exited (pid {EXITED} start 1)"));
    repo.lock(&harness, &format!("agent harness (pid {HARNESS} start 1)"));
    repo.lock(&own, &format!("pid {COLLECTOR}"));
    let machine = Machine::idle();

    // Act
    let report = collect_with(&repo.collection(), &machine).expect("collect");

    // Assert
    for path in [&exited, &harness, &own] {
        assert!(!path.exists(), "{report}");
        let commands = machine.recorded();
        let unlock = commands
            .iter()
            .position(|command| *command == format!("git worktree unlock {}", path.display()))
            .expect("unlock");
        let remove = commands
            .iter()
            .position(|command| *command == format!("git worktree remove {}", path.display()))
            .expect("remove");
        assert!(unlock < remove);
    }
    assert_eq!(repo.branches(), vec!["main"]);
    assert!(!machine.forced());
}

#[test]
fn any_other_lock_keeps_the_worktree_whole_even_when_its_directory_is_gone() {
    // Arrange
    let repo = Repo::new();
    let stranger = repo.landed("stranger");
    let unnamed = repo.landed("unnamed");
    let silent = repo.landed("silent");
    let gone = repo.landed("gone");
    let foreign = format!("agent other (pid {STRANGER} start 1)");
    repo.lock(&stranger, &foreign);
    repo.lock(&unnamed, "kept by hand");
    git(&repo.main, &["worktree", "lock", &silent.to_string_lossy()]);
    repo.lock(&gone, &foreign);
    for path in [&stranger, &unnamed, &silent] {
        build(path);
    }
    fs::remove_dir_all(&gone).expect("remove directory");
    let machine = Machine::idle();
    let mut collection = repo.collection();
    collection.build_output = true;

    // Act
    let report = collect_with(&collection, &machine).expect("collect");

    // Assert
    for (path, reason) in [
        (&stranger, format!("it is locked: {foreign}")),
        (&unnamed, "it is locked: kept by hand".to_owned()),
        (&silent, "it is locked".to_owned()),
        (&gone, format!("it is locked: {foreign}")),
    ] {
        assert!(
            report.contains(&format!("Kept {}: {reason}.", path.display())),
            "{report}"
        );
        assert!(repo.listing().contains(&path.display().to_string()));
    }
    for path in [&stranger, &unnamed, &silent] {
        assert!(path.join("target/debug/artifact").exists());
    }
    assert!(report.ends_with("\nFreed 0.0 MiB."), "{report}");
    assert!(!machine.ran("git worktree unlock"));
    assert_eq!(
        repo.branches(),
        vec!["gone", "main", "silent", "stranger", "unnamed"]
    );
}
