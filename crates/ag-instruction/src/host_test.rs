//! Filesystem adapter unit tests.

use std::fs;
#[cfg(unix)]
use std::os::unix::fs::symlink;
#[cfg(windows)]
use std::os::windows::fs::symlink_file as symlink;
use std::path::PathBuf;

use tempfile::tempdir;

use crate::host::{Entry, FsHost, Host};

#[test]
fn real_adapter_distinguishes_entries_and_reports_io_failures() {
    // Arrange
    let directory = tempdir().expect("fixture directory");
    let root = directory.path();
    fs::write(root.join("AGENTS.md"), "# Instructions\n").expect("fixture guide");
    symlink("AGENTS.md", root.join("CLAUDE.md")).expect("fixture alias");

    // Act
    let contents = FsHost.read(&root.join("AGENTS.md"));
    let file = FsHost.inspect(&root.join("AGENTS.md"));
    let directory_entry = FsHost.inspect(root);
    let alias = FsHost.inspect(&root.join("CLAUDE.md"));
    let missing = FsHost.inspect(&root.join("absent"));
    let not_directory = FsHost.inspect(&root.join("AGENTS.md/child"));
    let invalid = FsHost.inspect(&root.join("x".repeat(300)));
    let resolved = FsHost.canonicalize(root);
    let missing_read = FsHost.read(&root.join("absent"));

    // Assert
    assert_eq!(contents.expect("guide"), "# Instructions\n");
    assert_eq!(file.expect("file metadata"), Some(Entry::File));
    assert_eq!(
        directory_entry.expect("directory metadata"),
        Some(Entry::Other)
    );
    assert_eq!(
        alias.expect("alias metadata"),
        Some(Entry::Symlink(PathBuf::from("AGENTS.md")))
    );
    assert_eq!(missing.expect("missing metadata"), None);
    assert_eq!(not_directory.expect("file child metadata"), None);
    assert!(invalid.is_err());
    assert!(resolved.is_ok());
    assert!(missing_read.is_err());
}
