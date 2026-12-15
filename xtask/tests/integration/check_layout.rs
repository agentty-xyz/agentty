//! Public CLI coverage for the repository layout check.

use std::path::Path;
use std::process::Command;
use std::{fs, io};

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

#[test]
fn cli_accepts_this_workspace_and_rejects_a_library_that_builds_a_binary() {
    // Arrange
    let directory = tempdir().expect("workspace");
    fs::write(
        directory.path().join("Cargo.toml"),
        "[workspace]\nmembers = [\"apps/*\", \"crates/*\"]\nresolver = \"2\"\n",
    )
    .expect("workspace manifest");
    member(directory.path(), "apps", "tool", true).expect("app member");
    member(directory.path(), "crates", "shared", true).expect("library member");
    let lockfile = Command::new(env!("CARGO"))
        .args(["generate-lockfile", "--offline"])
        .current_dir(directory.path())
        .status()
        .expect("cargo generate-lockfile");
    assert!(lockfile.success());
    // Run without `CARGO`, as when invoked outside Cargo, so the checker
    // falls back to `cargo` on `PATH`.
    let run = |current_dir: &Path| {
        Command::new(env!("CARGO_BIN_EXE_xtask"))
            .current_dir(current_dir)
            .arg("check-layout")
            .env_remove("CARGO")
            .output()
            .expect("layout checker")
    };

    // Act
    let workspace = run(Path::new(env!("CARGO_MANIFEST_DIR")));
    let misplaced = run(directory.path());

    // Assert
    assert!(
        workspace.status.success(),
        "{}",
        String::from_utf8_lossy(&workspace.stdout)
    );
    assert!(!misplaced.status.success());
    assert!(
        String::from_utf8_lossy(&misplaced.stdout)
            .contains("crates/shared: builds binary `shared`; move the package to `apps/`")
    );
}
