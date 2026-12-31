//! Migration discovery, nested-directory, naming, duplicate-prefix, and
//! edit-history check unit tests.

use std::collections::BTreeMap;
use std::ffi::OsString;
#[cfg(unix)]
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::{fs, io};

use mockall::Sequence;
use mockall::predicate::eq;
use tempfile::tempdir;

use crate::check_migration::{
    Edit, Git, MigrationCheck, MockGit, MockRegistry, RealGit, RealRegistry, Registry, run,
};
use crate::file_system::MockFileSystem;

/// Fork point the history mocks report for `origin/main`.
const FORK: &str = "fork";

/// Returns the `git diff` arguments the history check sends for one side.
fn diff_arguments(is_staged: bool) -> Vec<String> {
    let mut arguments = vec![
        "diff",
        "--no-ext-diff",
        "--no-renames",
        "--name-status",
        "-z",
    ];
    if is_staged {
        arguments.push("--cached");
    }
    arguments.extend([FORK, "--", ":(top,glob)crates/*/migrations/**/*.sql"]);

    arguments.into_iter().map(ToString::to_string).collect()
}

/// Returns a Git mock whose fork point from `origin/main` is [`FORK`] and
/// whose working-tree and staged diffs return the given name-status output.
fn git_history(worktree: &str, staged: &str) -> MockGit {
    let mut git = MockGit::new();
    let mut sequence = Sequence::new();
    git.expect_output()
        .withf(|arguments| arguments == ["merge-base", "HEAD", "origin/main"])
        .once()
        .in_sequence(&mut sequence)
        .return_once(|_| Ok(format!("{FORK}\n")));
    for (is_staged, output) in [(false, worktree), (true, staged)] {
        let output = output.to_string();
        git.expect_output()
            .withf(move |arguments| arguments == diff_arguments(is_staged).as_slice())
            .once()
            .in_sequence(&mut sequence)
            .return_once(move |_| Ok(output));
    }

    git
}

/// Expects one listing of the files that the branch holds in
/// `crates/<directory>`, and answers `files`.
fn expect_crate_files(git: &mut MockGit, directory: &str, files: Result<&str, &str>) {
    let pathspec = format!(":(top,literal)crates/{directory}");
    let files = files.map(ToString::to_string).map_err(ToString::to_string);
    git.expect_output()
        .withf(move |arguments| {
            arguments
                == [
                    "ls-files",
                    "--cached",
                    "--others",
                    "--exclude-standard",
                    "-z",
                    "--",
                    pathspec.as_str(),
                ]
        })
        .once()
        .return_once(move |_| files);
}

/// Returns the history of a branch that deleted a migration of `crate-a` in
/// `crates/a`, holds `files` there, and, when the check gets that far, has
/// the staged `lock` and the `renames`.
fn git_with_deleted_crate(
    files: Result<&str, &str>,
    lock: Option<Result<&str, &str>>,
    renames: Option<Result<&str, &str>>,
) -> MockGit {
    let mut git = git_history("D\0crates/a/migrations/001_first.sql\0", "");
    git.expect_output()
        .withf(|arguments| arguments == ["show", "fork:crates/a/Cargo.toml"])
        .once()
        .return_once(|_| Ok("[package]\nname = \"crate-a\"\n".to_string()));
    expect_crate_files(&mut git, "a", files);
    if let Some(lock) = lock {
        let lock = lock.map(ToString::to_string).map_err(ToString::to_string);
        git.expect_output()
            .withf(|arguments| arguments == ["show", ":Cargo.lock"])
            .once()
            .return_once(move |_| lock);
    }
    if let Some(renames) = renames {
        let renames = renames
            .map(ToString::to_string)
            .map_err(ToString::to_string);
        git.expect_output()
            .withf(|arguments| {
                arguments
                    == [
                        "diff",
                        "--no-ext-diff",
                        "--cached",
                        "--find-renames",
                        "-l0",
                        "--diff-filter=R",
                        "--name-status",
                        "-z",
                        FORK,
                        "--",
                        ":(top,glob)**/Cargo.toml",
                        ":(top,glob)**/*.sql",
                    ]
            })
            .once()
            .return_once(move |_| renames);
    }

    git
}

/// Returns a Git mock like [`git_history`] that also serves `git show` of
/// each crate manifest at [`FORK`], once, and still holds a file of each
/// crate whose manifest names its package.
fn git_with_manifests(
    worktree: &str,
    staged: &str,
    manifests: &[(&str, Result<&str, &str>)],
) -> MockGit {
    let mut git = git_history(worktree, staged);
    for (directory, manifest) in manifests {
        let expected = format!("{FORK}:crates/{directory}/Cargo.toml");
        if manifest.is_ok_and(|text| text.contains("\nname = ")) {
            let remaining = format!("crates/{directory}/Cargo.toml\0");
            expect_crate_files(&mut git, directory, Ok(&remaining));
        }
        let manifest = manifest
            .map(ToString::to_string)
            .map_err(ToString::to_string);
        git.expect_output()
            .withf(move |arguments| arguments == ["show", expected.as_str()])
            .once()
            .return_once(move |_| manifest);
    }

    git
}

/// Returns a registry that answers once whether the package `name` was
/// released.
fn registry_for(name: &str, is_released: bool) -> MockRegistry {
    let mut registry = MockRegistry::new();
    registry
        .expect_is_released()
        .with(eq(name.to_string()))
        .once()
        .return_once(move |_| Ok(is_released));

    registry
}

fn directory_entries(names: &[&str]) -> Vec<PathBuf> {
    names.iter().map(PathBuf::from).collect()
}

fn prefix_file_system(names: &[&str]) -> MockFileSystem {
    let entries = directory_entries(names);
    let mut file_system = MockFileSystem::new();
    file_system
        .expect_read_dir()
        .with(eq(Path::new("migration")))
        .once()
        .return_once(move |_| Ok(entries));

    file_system
}

/// Returns a file system that holds each of `directories` with its entries,
/// named relative to it; every other path is a file.
fn tree_file_system(directories: &[(&str, &[&str])]) -> MockFileSystem {
    let tree: BTreeMap<PathBuf, Vec<PathBuf>> = directories
        .iter()
        .map(|(directory, names)| {
            let directory = PathBuf::from(directory);
            let entries = names.iter().map(|name| directory.join(name)).collect();

            (directory, entries)
        })
        .collect();
    let listed = tree.clone();
    let mut file_system = MockFileSystem::new();
    file_system
        .expect_read_dir()
        .returning(move |path| Ok(listed.get(path).cloned().unwrap_or_default()));
    file_system
        .expect_is_dir()
        .returning(move |path| Ok(tree.contains_key(path)));

    file_system
}

#[test]
fn unique_prefixes_ignore_non_sql_files_and_accept_empty_directories() {
    // Arrange
    for names in [
        vec![],
        vec!["002_second.sql", "001_first.sql", "001_note.md"],
    ] {
        let file_system = prefix_file_system(&names);
        let git = MockGit::new();
        let check = MigrationCheck {
            file_system: &file_system,
            git: &git,
            registry: &MockRegistry::new(),
        };

        // Act
        let result = check.check_names(Path::new("migration"));

        // Assert
        assert_eq!(result, Ok(()));
    }
}

#[test]
fn duplicate_prefix_errors_are_sorted_and_include_file_names() {
    // Arrange
    let file_system = prefix_file_system(&["001_z.sql", "001_a.sql", "002_other.sql"]);
    let git = MockGit::new();
    let check = MigrationCheck {
        file_system: &file_system,
        git: &git,
        registry: &MockRegistry::new(),
    };

    // Act
    let result = check.check_names(Path::new("migration"));

    // Assert
    assert_eq!(
        result,
        Err("Duplicate migration prefix `001` in migration: 001_a.sql, 001_z.sql".to_string())
    );
}

#[test]
fn misnamed_migrations_are_reported_before_duplicate_prefixes() {
    // Arrange
    let file_system = prefix_file_system(&[
        "001_First.sql",
        "001_.sql",
        "abc_name.sql",
        "01_short.sql",
        "002.sql",
        "003_valid_name_2.sql",
    ]);
    let git = MockGit::new();
    let check = MigrationCheck {
        file_system: &file_system,
        git: &git,
        registry: &MockRegistry::new(),
    };

    // Act
    let result = check.check_names(Path::new("migration"));

    // Assert
    assert_eq!(
        result,
        Err(
            "Rename migrations in migration to `NNN_description.sql`, with a three-digit number \
             and a lowercase `snake_case` description: 001_.sql, 001_First.sql, 002.sql, \
             01_short.sql, abc_name.sql"
                .to_string()
        )
    );
}

#[test]
fn discovery_sorts_migration_directories_with_nested_ones_and_skips_missing_ones() {
    // Arrange
    let file_system = tree_file_system(&[
        ("crates", &["z", "empty", "a"]),
        ("crates/z/migrations", &[]),
        ("crates/a/migrations", &["sqlite", "001_first.sql"]),
        ("crates/a/migrations/sqlite", &["engine", "001_first.sql"]),
        ("crates/a/migrations/sqlite/engine", &[]),
    ]);
    let git = MockGit::new();
    let check = MigrationCheck {
        file_system: &file_system,
        git: &git,
        registry: &MockRegistry::new(),
    };

    // Act
    let result = check.find_migration_dirs(Path::new("crates"));

    // Assert
    assert_eq!(
        result,
        Ok(directory_entries(&[
            "crates/a/migrations",
            "crates/a/migrations/sqlite",
            "crates/a/migrations/sqlite/engine",
            "crates/z/migrations",
        ]))
    );
}

#[test]
fn workflow_numbers_a_nested_directory_separately_from_its_parent() {
    // Arrange
    let file_system = tree_file_system(&[
        ("crates", &["a"]),
        ("crates/a/migrations", &["sqlite", "001_first.sql"]),
        ("crates/a/migrations/sqlite", &["001_first.sql"]),
    ]);
    let git = git_history("A\0crates/a/migrations/sqlite/002_new.sql\0", "");
    let check = MigrationCheck {
        file_system: &file_system,
        git: &git,
        registry: &MockRegistry::new(),
    };

    // Act
    let result = check.run(Path::new("crates"), "origin/main");

    // Assert
    assert_eq!(result, Ok(()));
}

#[test]
fn workflow_rejects_misnamed_and_duplicate_migrations_in_a_nested_directory() {
    // Arrange
    let cases: [(&[&str], &str); 2] = [
        (
            &["001_first.sql", "2_Second.sql"],
            "Rename migrations in crates/ag-sync/migrations/sqlite to `NNN_description.sql`, with \
             a three-digit number and a lowercase `snake_case` description: 2_Second.sql",
        ),
        (
            &["001_first.sql", "001_again.sql"],
            "Duplicate migration prefix `001` in crates/ag-sync/migrations/sqlite: 001_again.sql, \
             001_first.sql",
        ),
    ];

    for (nested, expected) in cases {
        let file_system = tree_file_system(&[
            ("crates", &["ag-sync"]),
            ("crates/ag-sync/migrations", &["sqlite", "001_baseline.sql"]),
            ("crates/ag-sync/migrations/sqlite", nested),
        ]);
        let git = MockGit::new();
        let check = MigrationCheck {
            file_system: &file_system,
            git: &git,
            registry: &MockRegistry::new(),
        };

        // Act
        let result = check.run(Path::new("crates"), "origin/main");

        // Assert
        assert_eq!(result, Err(expected.to_string()));
    }
}

#[test]
fn edited_and_deleted_migrations_in_a_nested_directory_are_rejected() {
    // Arrange
    let git = git_with_manifests(
        "M\0crates/ag-sync/migrations/sqlite/001_create_sync.sql\0",
        "D\0crates/ag-sync/migrations/sqlite/002_roster.sql\0",
        &[("ag-sync", Ok("[package]\nname = \"ag-sync\"\n"))],
    );
    let file_system = MockFileSystem::new();
    let registry = registry_for("ag-sync", true);
    let check = MigrationCheck {
        file_system: &file_system,
        git: &git,
        registry: &registry,
    };

    // Act
    let result = check.check_history("origin/main");

    // Assert
    let message = result.expect_err("nested edits");
    assert!(message.contains("crates/ag-sync/migrations/sqlite/001_create_sync.sql (modified)"));
    assert!(
        message.contains("crates/ag-sync/migrations/sqlite/002_roster.sql (deleted or renamed)")
    );
}

#[test]
fn edited_existing_migrations_are_reported_once_with_their_change() {
    // Arrange
    let git = git_with_manifests(
        "M\0crates/a/migrations/001_first.sql\0A\0crates/a/migrations/003_new.sql\0",
        "D\0crates/a/migrations/002_second.sql\0T\0crates/a/migrations/004_link.sql\0M\0crates/a/\
         migrations/001_first.sql\0",
        &[("a", Ok("[package]\nname = \"crate-a\"\n"))],
    );
    let file_system = MockFileSystem::new();
    let registry = registry_for("crate-a", true);
    let check = MigrationCheck {
        file_system: &file_system,
        git: &git,
        registry: &registry,
    };

    // Act
    let result = check.check_history("origin/main");

    // Assert
    assert_eq!(
        result,
        Err(
            "Existing migrations must not change, because databases that already applied them \
             reject a changed checksum. Restore them and add a new numbered migration instead:\n  \
             crates/a/migrations/001_first.sql (modified)\n  crates/a/migrations/002_second.sql \
             (deleted or renamed)\n  crates/a/migrations/004_link.sql (changed)"
                .to_string()
        )
    );
}

#[test]
fn history_check_reports_a_missing_base_and_diff_failures() {
    // Arrange
    let mut missing_base = MockGit::new();
    missing_base
        .expect_output()
        .once()
        .return_once(|_| Err("git merge-base failed: Not a valid object name".to_string()));
    let mut failing_diff = MockGit::new();
    let mut sequence = Sequence::new();
    failing_diff
        .expect_output()
        .once()
        .in_sequence(&mut sequence)
        .return_once(|_| Ok(format!("{FORK}\n")));
    failing_diff
        .expect_output()
        .once()
        .in_sequence(&mut sequence)
        .return_once(|_| Err("git diff failed: bad revision".to_string()));
    let file_system = MockFileSystem::new();

    // Act
    let missing_result = MigrationCheck {
        file_system: &file_system,
        git: &missing_base,
        registry: &MockRegistry::new(),
    }
    .check_history("origin/main");
    let diff_result = MigrationCheck {
        file_system: &file_system,
        git: &failing_diff,
        registry: &MockRegistry::new(),
    }
    .check_history("origin/main");

    // Assert
    assert_eq!(
        missing_result,
        Err(
            "Cannot find the fork point from `origin/main` to check migration edits: git \
             merge-base failed: Not a valid object name\nFetch it with `git fetch origin main`, \
             or set AGENTTY_MIGRATION_BASE to the base revision."
                .to_string()
        )
    );
    assert_eq!(
        diff_result,
        Err("git diff failed: bad revision".to_string())
    );
}

#[test]
fn deleting_migrations_of_a_crate_that_was_never_released_is_accepted() {
    // Arrange
    let git = git_with_manifests(
        "D\0crates/a/migrations/002_second.sql\0D\0crates/a/migrations/001_first.sql\0",
        "D\0crates/a/migrations/003_third.sql\0",
        &[("a", Ok("[package]\nname = \"crate-a\"\n"))],
    );
    let file_system = MockFileSystem::new();
    let registry = registry_for("crate-a", false);
    let check = MigrationCheck {
        file_system: &file_system,
        git: &git,
        registry: &registry,
    };

    // Act
    let result = check.check_history("origin/main");

    // Assert: one lookup serves every deletion in the crate.
    assert_eq!(result, Ok(()));
}

#[test]
fn modifying_migrations_of_a_crate_that_was_never_released_is_still_rejected() {
    // Arrange
    let git = git_history(
        "M\0crates/a/migrations/001_first.sql\0",
        "T\0crates/a/migrations/002_second.sql\0",
    );
    let file_system = MockFileSystem::new();
    let check = MigrationCheck {
        file_system: &file_system,
        git: &git,
        registry: &MockRegistry::new(),
    };

    // Act
    let result = check.check_history("origin/main");

    // Assert: neither change consults the registry.
    let message = result.expect_err("modified migrations");
    assert!(message.contains("crates/a/migrations/001_first.sql (modified)"));
    assert!(message.contains("crates/a/migrations/002_second.sql (changed)"));
}

#[test]
fn a_deletion_is_rejected_in_a_released_crate_and_accepted_in_an_unreleased_one() {
    // Arrange
    let git = git_with_manifests(
        "D\0crates/old/migrations/001_first.sql\0D\0crates/new/migrations/001_first.sql\0",
        "",
        &[
            (
                "old",
                Ok("[package]\nname = \"crate-old\"\nversion = \"1.0.0\"\n"),
            ),
            (
                "new",
                Ok("[package]\nname = \"crate-new\"\nversion = \"1.0.0\"\n"),
            ),
        ],
    );
    let mut registry = MockRegistry::new();
    registry
        .expect_is_released()
        .with(eq("crate-old".to_string()))
        .once()
        .return_once(|_| Ok(true));
    registry
        .expect_is_released()
        .with(eq("crate-new".to_string()))
        .once()
        .return_once(|_| Ok(false));
    let file_system = MockFileSystem::new();
    let check = MigrationCheck {
        file_system: &file_system,
        git: &git,
        registry: &registry,
    };

    // Act
    let result = check.check_history("origin/main");

    // Assert
    let message = result.expect_err("released crate");
    assert!(message.contains("crates/old/migrations/001_first.sql (deleted or renamed)"));
    assert!(!message.contains("crates/new/"));
}

#[test]
fn a_crate_that_cannot_reach_crates_io_keeps_the_full_check_without_a_registry_lookup() {
    // Arrange
    for manifest in [
        "[package]\nname = \"crate-a\"\npublish = false\n",
        "[package]\nname = \"crate-a\"\npublish = []\n",
        "[package]\nname = \"crate-a\"\npublish = [\"private\"]\n",
        "[package]\nname = \"crate-a\"\npublish.workspace = true\n",
    ] {
        let git = git_with_manifests(
            "D\0crates/a/migrations/001_first.sql\0",
            "",
            &[("a", Ok(manifest))],
        );
        let file_system = MockFileSystem::new();
        let check = MigrationCheck {
            file_system: &file_system,
            git: &git,
            registry: &MockRegistry::new(),
        };

        // Act
        let result = check.check_history("origin/main");

        // Assert
        assert!(
            result
                .expect_err("unpublishable crate")
                .contains("crates/a/migrations/001_first.sql (deleted or renamed)")
        );
    }
}

#[test]
fn a_crate_that_may_publish_to_crates_io_is_looked_up() {
    // Arrange
    for manifest in [
        "[package]\nname = \"crate-a\"\npublish = true\n",
        "[package]\nname = \"crate-a\"\npublish = [\"private\", \"crates-io\"]\n",
    ] {
        let git = git_with_manifests(
            "D\0crates/a/migrations/001_first.sql\0",
            "",
            &[("a", Ok(manifest))],
        );
        let file_system = MockFileSystem::new();
        let registry = registry_for("crate-a", false);
        let check = MigrationCheck {
            file_system: &file_system,
            git: &git,
            registry: &registry,
        };

        // Act
        let result = check.check_history("origin/main");

        // Assert
        assert_eq!(result, Ok(()));
    }
}

#[test]
fn deleting_the_migrations_of_a_crate_that_is_removed_whole_is_accepted() {
    // Arrange: a registry package may still have the removed crate's name,
    // and another crate, even one whose name starts the same, may move.
    for (lock, renames) in [
        ("[[package]]\nname = \"crate-b\"\n", ""),
        (
            "[[package]]\nname = \"crate-a\"\nsource = \"registry+https://example.com\"\n",
            "R100\0crates/ab/Cargo.toml\0crates/a/Cargo.toml\0",
        ),
    ] {
        let git = git_with_deleted_crate(Ok(""), Some(Ok(lock)), Some(Ok(renames)));
        let file_system = MockFileSystem::new();
        let check = MigrationCheck {
            file_system: &file_system,
            git: &git,
            registry: &MockRegistry::new(),
        };

        // Act
        let result = check.check_history("origin/main");

        // Assert: no lookup is needed, whether or not it was released.
        assert_eq!(result, Ok(()));
    }
}

#[test]
fn deleting_the_migrations_of_a_released_crate_that_remains_is_rejected() {
    // Arrange: a file is left in its directory, the crate moved to another, or
    // it moved and changed its package name.
    let renamed = "[[package]]\nname = \"crate-b\"\n";
    let cases = [
        (Ok("crates/a/README.md\0"), None, None),
        (Ok(""), Some(Ok("[[package]]\nname = \"crate-a\"\n")), None),
        (
            Ok(""),
            Some(Ok(renamed)),
            Some(Ok(concat!(
                "R100\0crates/c/Cargo.toml\0crates/d/Cargo.toml\0",
                "R090\0crates/a/Cargo.toml\0crates/b/Cargo.toml\0",
            ))),
        ),
    ];

    for (files, lock, renames) in cases {
        let git = git_with_deleted_crate(files, lock, renames);
        let file_system = MockFileSystem::new();
        let registry = registry_for("crate-a", true);
        let check = MigrationCheck {
            file_system: &file_system,
            git: &git,
            registry: &registry,
        };

        // Act
        let result = check.check_history("origin/main");

        // Assert
        assert!(
            result
                .expect_err("released crate that remains")
                .contains("crates/a/migrations/001_first.sql (deleted or renamed)")
        );
    }
}

#[test]
fn a_removed_crate_that_cannot_be_confirmed_keeps_the_check_failing() {
    // Arrange
    let cases = [
        (
            Err("git ls-files failed: bad index"),
            None,
            None,
            "git ls-files failed: bad index",
        ),
        (
            Ok(""),
            Some(Err("git show failed: no such path")),
            None,
            "git show failed: no such path",
        ),
        (
            Ok(""),
            Some(Ok("[[package")),
            None,
            "Failed to parse the staged Cargo.lock:",
        ),
        (
            Ok(""),
            Some(Ok("version = 4\n")),
            None,
            "The staged Cargo.lock lists no packages",
        ),
        (
            Ok(""),
            Some(Ok("[[package]]\nname = \"crate-b\"\n")),
            Some(Err("git diff failed: bad index")),
            "git diff failed: bad index",
        ),
    ];

    for (files, lock, renames, expected) in cases {
        let git = git_with_deleted_crate(files, lock, renames);
        let file_system = MockFileSystem::new();
        let check = MigrationCheck {
            file_system: &file_system,
            git: &git,
            registry: &MockRegistry::new(),
        };

        // Act
        let result = check.check_history("origin/main");

        // Assert
        assert!(
            result
                .expect_err("unconfirmed removal")
                .starts_with(expected)
        );
    }
}

#[test]
fn a_deletion_outside_a_crate_directory_is_rejected_without_a_lookup() {
    // Arrange
    let git = git_history("D\0tools/migrations/001_first.sql\0", "");
    let file_system = MockFileSystem::new();
    let check = MigrationCheck {
        file_system: &file_system,
        git: &git,
        registry: &MockRegistry::new(),
    };

    // Act
    let result = check.check_history("origin/main");

    // Assert
    assert!(
        result
            .expect_err("unknown location")
            .contains("tools/migrations/001_first.sql (deleted or renamed)")
    );
}

#[test]
fn a_manifest_that_is_missing_at_the_fork_or_incomplete_keeps_the_check_failing() {
    // Arrange
    let cases = [
        (
            Err("git show failed: bad object"),
            "Failed to read crates/a/Cargo.toml at the fork point: git show failed: bad object",
        ),
        (Ok("[package"), "Failed to parse crates/a/Cargo.toml:"),
        (
            Ok("[workspace]\n"),
            "crates/a/Cargo.toml has no `[package]` table",
        ),
        (
            Ok("[package]\nversion = \"1.0.0\"\n"),
            "crates/a/Cargo.toml names no package",
        ),
    ];

    for (manifest, expected) in cases {
        let git = git_with_manifests(
            "D\0crates/a/migrations/001_first.sql\0",
            "",
            &[("a", manifest)],
        );
        let file_system = MockFileSystem::new();
        let check = MigrationCheck {
            file_system: &file_system,
            git: &git,
            registry: &MockRegistry::new(),
        };

        // Act
        let result = check.check_history("origin/main");

        // Assert
        assert!(result.expect_err("manifest failure").starts_with(expected));
    }
}

#[test]
fn a_failed_registry_lookup_keeps_the_check_failing() {
    // Arrange
    let git = git_with_manifests(
        "D\0crates/a/migrations/001_first.sql\0",
        "",
        &[("a", Ok("[package]\nname = \"crate-a\"\n"))],
    );
    let file_system = MockFileSystem::new();
    let mut registry = MockRegistry::new();
    registry
        .expect_is_released()
        .once()
        .return_once(|_| Err("Could not look up crate-a on crates.io: offline".to_string()));
    let check = MigrationCheck {
        file_system: &file_system,
        git: &git,
        registry: &registry,
    };

    // Act
    let result = check.check_history("origin/main");

    // Assert
    assert_eq!(
        result,
        Err("Could not look up crate-a on crates.io: offline".to_string())
    );
}

#[cfg(unix)]
#[test]
fn real_registry_tells_a_listed_crate_from_an_unlisted_one_and_reports_other_failures() {
    // Arrange
    let directory = tempdir().expect("Cargo stub directory");
    let stub = directory.path().join("cargo");
    let missing = RealRegistry {
        cargo: OsString::from("xtask-missing-cargo"),
    };
    let mut results = Vec::new();

    // Act
    for script in [
        "#!/bin/sh\nexit 0\n",
        "#!/bin/sh\necho 'error: could not find `crate-a` in registry `crates-io`' >&2\nexit 101\n",
        "#!/bin/sh\necho 'network down' >&2\nexit 101\n",
    ] {
        fs::write(&stub, script).expect("Cargo stub");
        fs::set_permissions(&stub, fs::Permissions::from_mode(0o755)).expect("executable stub");
        let registry = RealRegistry {
            cargo: stub.clone().into_os_string(),
        };
        results.push(registry.is_released("crate-a"));
    }
    let unavailable = missing.is_released("crate-a");

    // Assert
    assert_eq!(results[0], Ok(true));
    assert_eq!(results[1], Ok(false));
    assert_eq!(
        results[2],
        Err("Could not look up crate-a on crates.io: network down".to_string())
    );
    assert!(
        unavailable
            .expect_err("missing cargo")
            .starts_with("Failed to run cargo:")
    );
}

#[test]
fn name_status_parsing_ignores_additions_and_an_incomplete_entry() {
    // Act
    let edits = MigrationCheck::edits("A\0added.sql\0M\0edited.sql\0D");

    // Assert
    assert_eq!(
        edits,
        vec![Edit {
            path: "edited.sql".to_string(),
            status: 'M',
        }]
    );
}

#[test]
fn discovery_and_validation_report_read_failures() {
    // Arrange
    for is_root in [true, false] {
        let mut file_system = MockFileSystem::new();
        file_system
            .expect_read_dir()
            .once()
            .return_once(|_| Err(io::Error::other("read failed")));
        let git = MockGit::new();
        let check = MigrationCheck {
            file_system: &file_system,
            git: &git,
            registry: &MockRegistry::new(),
        };

        // Act
        let result = if is_root {
            check.run(Path::new("crates"), "origin/main")
        } else {
            check.check_names(Path::new("crates"))
        };

        // Assert
        assert_eq!(
            result,
            Err("Failed to read crates: read failed".to_string())
        );
    }
}

#[test]
fn discovery_reports_metadata_failures() {
    // Arrange
    let mut file_system = MockFileSystem::new();
    file_system
        .expect_read_dir()
        .once()
        .return_once(|_| Ok(directory_entries(&["crates/a"])));
    file_system
        .expect_is_dir()
        .once()
        .return_once(|_| Err(io::Error::other("metadata failed")));
    let git = MockGit::new();
    let check = MigrationCheck {
        file_system: &file_system,
        git: &git,
        registry: &MockRegistry::new(),
    };

    // Act
    let result = check.run(Path::new("crates"), "origin/main");

    // Assert
    assert_eq!(
        result,
        Err("Failed to inspect crates/a/migrations: metadata failed".to_string())
    );
}

#[test]
fn workflow_propagates_duplicate_prefixes() {
    // Arrange
    let file_system = tree_file_system(&[
        ("crates", &["a"]),
        ("crates/a/migrations", &["001_first.sql", "001_second.sql"]),
    ]);
    let git = MockGit::new();
    let check = MigrationCheck {
        file_system: &file_system,
        git: &git,
        registry: &MockRegistry::new(),
    };

    // Act
    let result = check.run(Path::new("crates"), "origin/main");

    // Assert
    assert!(
        result
            .expect_err("duplicate migration")
            .contains("001_first.sql, 001_second.sql")
    );
}

#[test]
fn real_git_returns_output_and_reports_failures() {
    // Arrange
    let git = RealGit {
        git: OsString::from("git"),
    };
    let missing = RealGit {
        git: OsString::from("xtask-missing-git"),
    };
    let arguments = |values: &[&str]| values.iter().map(ToString::to_string).collect::<Vec<_>>();

    // Act
    let inside = git.output(&arguments(&["rev-parse", "--is-inside-work-tree"]));
    let unknown = git.output(&arguments(&[
        "rev-parse",
        "--verify",
        "--quiet",
        "no/such/ref",
    ]));
    let unavailable = missing.output(&arguments(&["status"]));

    // Assert
    assert_eq!(inside, Ok("true\n".to_string()));
    assert_eq!(unknown, Err("git rev-parse failed: ".to_string()));
    assert!(
        unavailable
            .expect_err("missing git")
            .starts_with("Failed to run git:")
    );
}

#[cfg(unix)]
#[test]
fn real_git_rejects_failed_runs_without_arguments_and_non_utf8_output() {
    // Arrange
    let directory = tempdir().expect("Git stub directory");
    let stub = directory.path().join("git");
    for (script, expected) in [
        ("#!/bin/sh\nprintf '\\377'\n", "Invalid UTF-8 from git:"),
        (
            "#!/bin/sh\necho 'no repository' >&2\nexit 128\n",
            "git  failed: no repository",
        ),
    ] {
        fs::write(&stub, script).expect("Git stub");
        fs::set_permissions(&stub, fs::Permissions::from_mode(0o755)).expect("executable stub");
        let git = RealGit {
            git: stub.clone().into_os_string(),
        };

        // Act
        let result = git.output(&[]);

        // Assert
        assert!(
            result
                .expect_err("invalid Git output")
                .starts_with(expected)
        );
    }
}

#[test]
fn production_composition_reports_a_missing_workspace_root() {
    // Arrange
    // Cargo runs unit tests in the package directory, outside the workspace
    // root.
    assert!(!Path::new("crates").exists());

    // Act
    let result = run();

    // Assert
    assert!(
        result
            .expect_err("missing workspace root")
            .starts_with("Failed to read crates:")
    );
}
