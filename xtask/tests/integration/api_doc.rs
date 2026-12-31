//! Public CLI coverage for the bound numbers of API reference pages,
//! over the committed fixture tree in `tests/fixtures/api_doc/`.
//!
//! The fixture page is committed exactly as `api-docs` writes it, and the
//! repository's `mdformat` hook formats every committed Markdown file, so
//! the hook and these tests together prove that `mdformat` leaves what
//! `api-docs` writes untouched.

use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::{fs, io};

use tempfile::{TempDir, tempdir};

/// The fixture page, relative to the fixture root.
const PAGE: &str = "docs/site/content/reference.md";

/// Returns the committed fixture tree.
fn fixture_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/api_doc")
}

/// Copies the committed fixture tree into a temporary directory.
fn fixture() -> io::Result<TempDir> {
    let directory = tempdir()?;
    let mut pending = vec![PathBuf::new()];
    while let Some(relative) = pending.pop() {
        for entry in fs::read_dir(fixture_root().join(&relative))? {
            let entry = entry?;
            let relative = relative.join(entry.file_name());
            if entry.file_type()?.is_dir() {
                fs::create_dir_all(directory.path().join(&relative))?;
                pending.push(relative);
            } else {
                fs::copy(entry.path(), directory.path().join(&relative))?;
            }
        }
    }

    Ok(directory)
}

/// Runs `xtask api-docs` with `arguments` in `directory`.
fn api_docs(directory: &Path, arguments: &[&str]) -> io::Result<Output> {
    Command::new(env!("CARGO_BIN_EXE_xtask"))
        .current_dir(directory)
        .arg("api-docs")
        .args(arguments)
        .output()
}

#[test]
fn committed_fixture_is_current_and_writing_it_changes_no_byte() {
    // Arrange
    let directory = fixture().expect("fixture");
    let committed = fs::read_to_string(fixture_root().join(PAGE)).expect("committed page");

    // Act
    let checked = api_docs(directory.path(), &["--check"]).expect("check runs");
    let written = api_docs(directory.path(), &[]).expect("write runs");

    // Assert
    assert!(
        checked.status.success(),
        "{}",
        String::from_utf8_lossy(&checked.stdout)
    );
    assert!(
        written.status.success(),
        "{}",
        String::from_utf8_lossy(&written.stdout)
    );
    let page = fs::read_to_string(directory.path().join(PAGE)).expect("page");
    assert_eq!(page, committed);
}

#[test]
fn check_fails_on_a_stale_number_and_write_restores_it() {
    // Arrange
    let directory = fixture().expect("fixture");
    let committed = fs::read_to_string(fixture_root().join(PAGE)).expect("committed page");
    let edited = committed.replacen(
        "8<!--=Limits::MAX_PROBES-->",
        "6<!--=Limits::MAX_PROBES-->",
        1,
    );
    fs::write(directory.path().join(PAGE), &edited).expect("edited page");

    // Act
    let checked = api_docs(directory.path(), &["--check"]).expect("check runs");
    let written = api_docs(directory.path(), &[]).expect("write runs");

    // Assert
    assert_ne!(edited, committed);
    assert!(!checked.status.success());
    let stdout = String::from_utf8_lossy(&checked.stdout);
    assert!(
        stdout.contains(
            "docs/site/content/reference.md:9: 6 should be 8, the value of `Limits::MAX_PROBES`; \
             run `cargo run -q --locked -p xtask -- api-docs`"
        ),
        "{stdout}"
    );
    assert!(
        written.status.success(),
        "{}",
        String::from_utf8_lossy(&written.stdout)
    );
    let page = fs::read_to_string(directory.path().join(PAGE)).expect("page");
    assert_eq!(page, committed);
}

#[test]
fn this_workspace_is_current_and_a_tree_without_pages_fails() {
    // Arrange
    let workspace = Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .expect("workspace root");
    let empty = tempdir().expect("empty directory");

    // Act
    let checked = api_docs(workspace, &["--check"]).expect("check runs");
    let missing = api_docs(empty.path(), &["--check"]).expect("check runs");

    // Assert
    assert!(
        checked.status.success(),
        "{}",
        String::from_utf8_lossy(&checked.stdout)
    );
    assert!(!missing.status.success());
    assert!(
        String::from_utf8_lossy(&missing.stdout).contains("Failed to list ./docs/site/content")
    );
}
