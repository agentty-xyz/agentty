//! Tests for where a session's provider exchanges may be recorded, and for
//! the notices that tell the user nothing is recorded.

use std::collections::BTreeMap;
use std::os::unix::fs::PermissionsExt as _;
use std::path::Path;

use ag_contracts::TurnNotice;
use ag_harness::provider::EXCHANGE_DIRECTORY_ENV;

use super::{directory, report, take_notices, vet};

/// Returns an environment asking exchanges to be recorded to `directory`.
fn recording_to(directory: &Path) -> BTreeMap<String, String> {
    BTreeMap::from([
        (
            EXCHANGE_DIRECTORY_ENV.to_string(),
            directory.display().to_string(),
        ),
        ("PATH".to_string(), "/usr/bin".to_string()),
    ])
}

#[test]
fn directory_is_the_absolute_path_the_environment_names() {
    // Arrange
    let absolute = recording_to(Path::new("/var/exchanges"));
    let relative = recording_to(Path::new("exchanges"));

    // Act
    let named = directory(&absolute);
    let ignored = directory(&relative);
    let unset = directory(&BTreeMap::new());

    // Assert
    assert_eq!(named.as_deref(), Some(Path::new("/var/exchanges")));
    assert_eq!(ignored, None);
    assert_eq!(unset, None);
}

#[tokio::test]
async fn vet_refuses_a_directory_overlapping_a_reserved_one_and_reports_it_once() {
    // Arrange
    let worktree = tempfile::tempdir().expect("worktree");
    let data_root = tempfile::tempdir().expect("data root");
    let elsewhere = tempfile::tempdir().expect("another directory");
    let link = elsewhere.path().join("link");
    std::os::unix::fs::symlink(worktree.path(), &link).expect("link");
    let reserved = [worktree.path(), data_root.path()];
    let mut inside = recording_to(&worktree.path().join("target").join("exchanges"));
    let mut through_link = recording_to(&link.join("exchanges"));
    let mut around = recording_to(
        data_root
            .path()
            .parent()
            .expect("a temporary directory has a parent"),
    );

    // Act
    vet(&mut inside, &reserved).await;
    vet(&mut through_link, &reserved).await;
    vet(&mut around, &reserved).await;
    let notices = take_notices();
    let later = take_notices();

    // Assert
    for environment in [inside, through_link, around] {
        assert_eq!(environment.keys().collect::<Vec<_>>(), ["PATH"]);
    }
    let reasons = notices
        .iter()
        .filter_map(|notice| match notice {
            TurnNotice::ExchangeRecordingOff { reason } => Some(reason),
            _ => None,
        })
        .collect::<Vec<_>>();
    assert_eq!(reasons.len(), 1, "{reasons:?}");
    assert!(
        reasons[0].starts_with("Provider exchanges are not recorded: `"),
        "{reasons:?}"
    );
    assert!(reasons[0].contains("target/exchanges"), "{reasons:?}");
    assert_eq!(later, []);
    assert!(!worktree.path().join("target").exists());
    assert!(!link.join("exchanges").exists());
}

#[tokio::test]
async fn vet_keeps_a_directory_outside_the_reserved_ones_and_creates_it_for_the_user_alone() {
    // Arrange
    let worktree = tempfile::tempdir().expect("worktree");
    let elsewhere = tempfile::tempdir().expect("another directory");
    let exchanges = elsewhere.path().join("nested").join("exchanges");
    let occupied = elsewhere.path().join("occupied");
    std::fs::write(&occupied, "a file").expect("file");
    // An empty path names no directory to overlap.
    let reserved = [worktree.path(), Path::new("")];
    let mut kept = recording_to(&exchanges);
    let mut uncreated = recording_to(&occupied.join("exchanges"));
    let mut unasked = BTreeMap::from([("PATH".to_string(), "/usr/bin".to_string())]);

    // Act
    vet(&mut kept, &reserved).await;
    vet(&mut uncreated, &reserved).await;
    vet(&mut unasked, &reserved).await;

    // Assert
    assert_eq!(directory(&kept), Some(exchanges.clone()));
    assert_eq!(directory(&uncreated), Some(occupied.join("exchanges")));
    assert_eq!(unasked.len(), 1);
    for created in [&exchanges, &elsewhere.path().join("nested")] {
        let mode = std::fs::metadata(created)
            .expect("the directory should be created")
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, 0o700, "{}", created.display());
    }
    assert_eq!(take_notices(), []);
}

#[test]
fn reported_reasons_become_notices_once() {
    // Arrange
    report("Recording stopped: the disk is full");
    report("Recording stopped: writing fell behind");

    // Act
    let notices = take_notices();
    let later = take_notices();

    // Assert
    assert_eq!(
        notices,
        [
            TurnNotice::ExchangeRecordingOff {
                reason: "Recording stopped: the disk is full".to_string()
            },
            TurnNotice::ExchangeRecordingOff {
                reason: "Recording stopped: writing fell behind".to_string()
            },
        ]
    );
    assert_eq!(later, []);
}
