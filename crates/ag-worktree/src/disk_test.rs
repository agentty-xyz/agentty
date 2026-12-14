//! Filesystem probe unit tests.

use std::os::unix::fs::symlink;
use std::path::PathBuf;
use std::time::{Duration, SystemTime};
use std::{fs, slice};

use tempfile::tempdir;

use crate::disk::{entries, is_directory, newest_change};
use crate::support::directory_changed_at;

#[test]
fn only_a_real_directory_is_a_directory() {
    // Arrange
    let root = tempdir().expect("temporary directory");
    let directory = root.path().join("directory");
    let file = root.path().join("file");
    let link = root.path().join("link");
    fs::create_dir(&directory).expect("directory");
    fs::write(&file, "").expect("file");
    symlink(&directory, &link).expect("link");

    // Act
    let answers =
        [&directory, &file, &link, &root.path().join("missing")].map(|path| is_directory(path));

    // Assert
    assert_eq!(answers, [true, false, false, false]);
}

#[test]
fn lists_entries_in_order_and_none_of_a_missing_directory() {
    // Arrange
    let root = tempdir().expect("temporary directory");
    for name in ["b", "a", "c"] {
        fs::write(root.path().join(name), "").expect("file");
    }

    // Act
    let listed = entries(root.path());
    let missing = entries(&root.path().join("missing"));

    // Assert
    assert_eq!(listed, ["a", "b", "c"].map(|name| root.path().join(name)));
    assert_eq!(missing, Vec::<PathBuf>::new());
}

#[test]
fn finds_the_newest_change_among_files_and_upper_directories() {
    // Arrange
    let root = tempdir().expect("temporary directory");
    let file = root.path().join("HEAD");
    fs::write(&file, "").expect("file");
    let target = root.path().join("target");
    let later = SystemTime::now() + Duration::from_mins(1);
    let latest = later + Duration::from_mins(1);
    directory_changed_at(&target.join("debug/deps/crate"), latest);
    directory_changed_at(&target.join("debug"), later);

    // Act
    let shallow = newest_change(slice::from_ref(&file), &target, 1);
    let deep = newest_change(&[file, root.path().join("missing")], &target, 3);
    let nothing = newest_change(&[], &root.path().join("missing"), 3);

    // Assert
    assert_eq!(shallow, Some(later));
    assert_eq!(deep, Some(latest));
    assert_eq!(nothing, None);
}
