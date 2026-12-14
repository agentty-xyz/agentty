//! Which worktrees stay whole: in use, changed lately, or unreadable.

use std::fs;
use std::time::{Duration, SystemTime};

use crate::collection::collect_with;
use crate::support::{Machine, Repo, build, directory_changed_at, processes};

#[test]
fn keeps_a_worktree_a_running_process_uses_whole() {
    // Arrange
    let repo = Repo::new();
    let named = repo.landed("named");
    let working = repo.landed("working");
    let ending = repo.landed("ending");
    let mounted = repo.landed("mounted");
    let quoted = repo.landed("quoted");
    let prefix = repo.landed("prefix");
    let unrelated = repo.landed("prefix-longer");
    for path in [
        &named, &working, &ending, &mounted, &quoted, &prefix, &unrelated,
    ] {
        build(path);
    }
    let machine = Machine::idle()
        .script(
            "ps ",
            Ok(processes(&format!(
                "  500     1 cargo build --manifest-path {}/Cargo.toml\n  501     1 rustc {}\n  \
                 502     1 rustc -C extra={}-x\n  503     1 podman run -v {}:/work\n  504     1 \
                 sh -c cd \"{}\";make\n  505     1 tail -f {}",
                named.display(),
                unrelated
                    .display()
                    .to_string()
                    .replace("prefix-longer", "prefix-x"),
                prefix.display(),
                mounted.display(),
                quoted.display(),
                ending.display(),
            ))),
        )
        .script(
            "lsof ",
            Ok(format!(
                "p1\nfcwd\nn/\np2\nfcwd\nn{}/crates/example\n",
                working.display()
            )),
        );
    let mut collection = repo.collection();
    collection.build_output = true;

    // Act
    let report = collect_with(&collection, &machine).expect("collect");

    // Assert
    for path in [&named, &working, &ending, &mounted, &quoted] {
        assert!(path.join("target/debug/artifact").exists());
        assert!(
            report.contains(&format!(
                "Kept {}: a running process uses it.",
                path.display()
            )),
            "{report}"
        );
    }
    assert!(!prefix.exists() && !unrelated.exists());
}

#[test]
fn keeps_a_worktree_changed_within_the_idle_window_whole() {
    // Arrange
    let repo = Repo::new();
    let landed = repo.landed("landed");
    build(&landed);
    let machine = Machine::ahead(Duration::ZERO);
    let mut collection = repo.collection();
    collection.build_output = true;

    // Act
    let report = collect_with(&collection, &machine).expect("collect");

    // Assert
    assert_eq!(
        report,
        format!(
            "Kept {}: it changed within the last 60 minutes.\nFreed 0.0 MiB.",
            landed.display()
        )
    );
    assert!(landed.join("target/debug/artifact").exists());
    assert_eq!(repo.branches(), vec!["landed", "main"]);
}

#[test]
fn a_build_directory_counts_as_a_change_down_to_three_levels() {
    // Arrange
    let repo = Repo::new();
    let building = repo.landed("building");
    let deeper = repo.landed("deeper");
    let now = SystemTime::now() + Duration::from_hours(2);
    directory_changed_at(&building.join("target/debug/deps/crate"), now);
    directory_changed_at(&deeper.join("target/debug/deps/crate/part"), now);

    // Act
    let report = collect_with(&repo.collection(), &Machine::idle()).expect("collect");

    // Assert
    assert!(
        report.contains(&format!(
            "Kept {}: it changed within the last 60 minutes.",
            building.display()
        )),
        "{report}"
    );
    assert!(building.exists());
    assert!(!deeper.exists());
}

#[test]
fn keeps_a_checkout_whole_that_git_does_not_read_as_a_worktree() {
    // Arrange
    let repo = Repo::new();
    let broken = repo.landed("broken");
    build(&broken);
    fs::remove_file(broken.join(".git")).expect("remove the link to Git's directory");
    let mut collection = repo.collection();
    collection.build_output = true;

    // Act
    let report = collect_with(&collection, &Machine::idle()).expect("collect");

    // Assert
    assert_eq!(
        report,
        format!(
            "Kept {}: Git does not read it as a worktree.\nFreed 0.0 MiB.",
            broken.display()
        )
    );
    assert!(broken.join("target/debug/artifact").exists());
    assert_eq!(repo.branches(), vec!["broken", "main"]);
}
