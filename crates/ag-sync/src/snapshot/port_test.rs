use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use super::{Snapshot, Unavailable};

/// Sets a flag when it is dropped.
struct DropFlag(Arc<AtomicBool>);

impl Drop for DropFlag {
    fn drop(&mut self) {
        self.0.store(true, Ordering::SeqCst);
    }
}

#[test]
fn a_snapshot_reports_its_root_and_its_commit() {
    // Arrange
    let snapshot = Snapshot::new("/srv/checkouts/widgets", "abc123");

    // Act
    let (root, commit) = (snapshot.root(), snapshot.commit());

    // Assert
    assert_eq!(root.to_str(), Some("/srv/checkouts/widgets"));
    assert_eq!(commit, "abc123");
}

#[test]
fn a_snapshot_drops_its_guard_with_itself() {
    // Arrange
    let dropped = Arc::new(AtomicBool::new(false));
    let snapshot = Snapshot::new("/srv/tree", "abc123").keeping(DropFlag(Arc::clone(&dropped)));

    // Act
    let before = dropped.load(Ordering::SeqCst);
    drop(snapshot);

    // Assert
    assert!(!before);
    assert!(dropped.load(Ordering::SeqCst));
}

#[test]
fn a_snapshot_debugs_without_its_guard() {
    // Arrange
    let plain = Snapshot::new("/srv/tree", "abc123");
    let guarded = Snapshot::new("/srv/tree", "abc123").keeping(5_u8);

    // Act
    let (plain, guarded) = (format!("{plain:?}"), format!("{guarded:?}"));

    // Assert
    assert_eq!(
        plain,
        "Snapshot { commit: \"abc123\", root: \"/srv/tree\", keeps_a_guard: false }"
    );
    assert!(guarded.contains("keeps_a_guard: true"), "{guarded}");
}

#[test]
fn each_reason_is_one_fixed_line() {
    // Arrange
    let cases = [
        (
            Unavailable::NotServed,
            "the repository is not available for reading",
        ),
        (
            Unavailable::Unreadable,
            "the repository's files could not be read",
        ),
    ];

    for (reason, expected) in cases {
        // Act
        let text = reason.to_string();

        // Assert
        assert_eq!(text, expected);
    }
}
