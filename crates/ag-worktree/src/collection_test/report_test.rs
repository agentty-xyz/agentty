//! The pure rules of a collection: sizes, own commits, and restorable
//! entries.

use crate::collection::{is_commit, is_restorable, size};

#[test]
fn formats_sizes_in_mebibytes_and_gibibytes_and_names_an_unknown_one() {
    // Arrange
    let sizes = [0, 1536, 1024 * 1024, 21 * 1024 * 1024 + 512 * 1024];

    // Act
    let formatted = sizes.map(|kibibytes| size(Some(kibibytes)));
    let unknown = size(None);

    // Assert
    assert_eq!(formatted, ["0.0 MiB", "1.5 MiB", "1.0 GiB", "21.5 GiB"]);
    assert_eq!(unknown, "size unknown");
}

#[test]
fn only_a_reflog_entry_that_leaves_a_commit_counts_as_one_of_the_branch() {
    // Arrange
    let commits = [
        "commit: Add the collector",
        "commit (amend): Add the collector",
        "commit (merge): Merge branch 'other'",
        "cherry-pick: Add the collector",
        "revert: Revert \"Add the collector\"",
        "am: Add the collector",
        "merge other: Merge made by the 'ort' strategy.",
        "pull origin other: Merge made by the 'ort' strategy.",
    ];
    let others = [
        "branch: Created from origin/main",
        "merge origin/main: Fast-forward",
        "pull: Fast-forward",
        "reset: moving to origin/main",
        "rebase (finish): refs/heads/work onto 695aeea6b",
        "amend",
        "",
    ];

    // Act
    let counted = commits.map(is_commit);
    let ignored = others.map(is_commit);

    // Assert
    assert_eq!(counted, [true; 8]);
    assert_eq!(ignored, [false; 7]);
}

#[test]
fn an_ignored_path_is_restorable_by_target_or_a_named_entry_as_whole_components() {
    // Arrange
    let names = ["node_modules", "docs/public/", "report.lcov", ""].map(str::to_owned);
    let restorable = [
        "target/",
        "crates/example/target/debug/",
        "packages/site/node_modules/",
        "docs/public/",
        "site/docs/public/index.html",
        "report.lcov",
    ];
    let others = [
        ".env",
        "notes/target.md",
        "targets/",
        "docs/",
        "public/",
        "docs/public-notes/",
        "other-report.lcov",
    ];

    // Act
    let restored = restorable.map(|path| is_restorable(path, &names));
    let kept = others.map(|path| is_restorable(path, &names));
    let unnamed = is_restorable("packages/site/node_modules/", &[]);

    // Assert
    assert_eq!(restored, [true; 6]);
    assert_eq!(kept, [false; 7]);
    assert!(!unnamed);
}
