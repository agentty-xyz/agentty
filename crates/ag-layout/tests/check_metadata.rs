//! Public contract of the layout check for callers that hold `cargo metadata`
//! output.

use std::path::Path;
use std::process::Command;
use std::{fs, io};

use ag_layout::check_metadata;
use tempfile::tempdir;

/// Writes one workspace member with a library and, when named, a binary.
fn member(root: &Path, directory: &str, name: &str, binary: bool) -> io::Result<()> {
    let path = root.join(directory).join(name);
    fs::create_dir_all(path.join("src"))?;
    fs::write(
        path.join("Cargo.toml"),
        format!("[package]\nname = \"{name}\"\nversion = \"0.1.0\"\nedition = \"2024\"\n"),
    )?;
    fs::write(path.join("src/lib.rs"), "")?;
    if binary {
        fs::write(path.join("src/main.rs"), "fn main() {}\n")?;
    }

    Ok(())
}

/// Returns `cargo metadata` output for a workspace holding one app and one
/// library, where the library builds a binary when `library_binary` is set.
fn metadata(library_binary: bool) -> io::Result<Vec<u8>> {
    let directory = tempdir()?;
    fs::write(
        directory.path().join("Cargo.toml"),
        "[workspace]\nmembers = [\"apps/*\", \"crates/*\"]\nresolver = \"2\"\n",
    )?;
    member(directory.path(), "apps", "tool", true)?;
    member(directory.path(), "crates", "shared", library_binary)?;
    let output = Command::new(env!("CARGO"))
        .args([
            "metadata",
            "--offline",
            "--no-deps",
            "--format-version",
            "1",
        ])
        .current_dir(directory.path())
        .output()?;
    assert!(output.status.success());

    Ok(output.stdout)
}

#[test]
fn cargo_metadata_output_is_accepted_or_reports_each_violation() {
    // Arrange
    let conforming = metadata(false).expect("conforming metadata");
    let misplaced = metadata(true).expect("misplaced metadata");

    // Act
    let accepted = check_metadata(&conforming);
    let rejected = check_metadata(&misplaced);

    // Assert
    assert_eq!(accepted, Ok(()));
    assert!(
        rejected
            .expect_err("library binary")
            .contains("crates/shared: builds binary `shared`; move the package to `apps/`")
    );
}
