//! Instruction check composition tests: this repository's configuration and
//! its inputs. The policy itself is tested in `ag-instruction`.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use tempfile::{TempDir, tempdir};

use crate::check_instruction::{check, policy, run};

const CATALOG: &str = "repos:\n- repo: local\n  hooks:\n  - id: check\n";

fn checkout() -> TempDir {
    let directory = tempdir().expect("instruction fixture");
    let status = Command::new("git")
        .arg("init")
        .arg("--quiet")
        .arg(directory.path())
        .status()
        .expect("git init");
    assert!(status.success());
    write(directory.path(), ".pre-commit-config.yaml", CATALOG);
    write(directory.path(), "AGENTS.md", "# Instructions\n");
    write(directory.path(), "docs/guide.md", "# Guide\n");

    directory
}

fn write(root: &Path, name: &str, text: &str) {
    let path = root.join(name);
    fs::create_dir_all(path.parent().expect("parent")).expect("fixture directory");
    fs::write(path, text).expect("fixture file");
}

fn alias(root: &Path, directory: &str) {
    #[cfg(unix)]
    std::os::unix::fs::symlink("AGENTS.md", root.join(directory).join("CLAUDE.md"))
        .expect("instruction alias");
    #[cfg(windows)]
    std::os::windows::fs::symlink_file("AGENTS.md", root.join(directory).join("CLAUDE.md"))
        .expect("instruction alias");
}

#[test]
fn the_checkout_inventory_and_catalog_feed_the_shared_check() {
    // Arrange
    let directory = checkout();
    let root = directory.path();
    alias(root, "");
    write(root, "CONTRIBUTING.md", "[Guide](docs/guide.md)\n");
    write(
        root,
        "skills/example/SKILL.md",
        "`docs/guide.md` and `prek run check --all-files`\n",
    );
    let valid = check(Path::new("git"), root);
    write(
        root,
        "skills/example/SKILL.md",
        "`docs/removed.md` and `prek run removed --all-files`\n",
    );

    // Act
    let broken = check(Path::new("git"), root);

    // Assert
    assert_eq!(valid, Ok(3));
    assert_eq!(
        broken,
        Err(
            "skills/example/SKILL.md:1: missing path docs/removed.md\nskills/example/SKILL.md:1: \
             unknown hook removed"
                .to_owned()
        )
    );
}

#[test]
fn design_and_evaluation_paths_must_exist() {
    // Arrange
    let directory = checkout();
    let root = directory.path();
    alias(root, "");
    write(root, "design/DESIGN.md", "# Design\n");
    write(root, "evaluations/inventory.toml", "");
    write(
        root,
        "AGENTS.md",
        "# Instructions\n\nRead `design/DESIGN.md` and `evaluations/inventory.toml`.\n",
    );
    let valid = check(Path::new("git"), root);
    write(
        root,
        "AGENTS.md",
        "# Instructions\n\nRead `design/removed.css`.\nList it in `evaluations/removed.toml`.\n",
    );

    // Act
    let missing = check(Path::new("git"), root);

    // Assert
    assert_eq!(valid, Ok(1));
    assert_eq!(
        missing,
        Err(
            "AGENTS.md:3: missing path design/removed.css\nAGENTS.md:4: missing path \
             evaluations/removed.toml"
                .to_owned()
        )
    );
}

#[test]
fn the_policy_names_this_repositorys_root_files_and_documents() {
    // Arrange
    let hooks = ["check".to_owned()].into();

    // Act
    let policy = policy(hooks);

    // Assert
    assert_eq!(policy.documents, [PathBuf::from("CONTRIBUTING.md")]);
    assert_eq!(policy.markdown_directories, [PathBuf::from("skills")]);
    assert_eq!(
        policy.files,
        [
            "AGENTS.md",
            "CLAUDE.md",
            "README.md",
            "CONTRIBUTING.md",
            "Cargo.toml",
            "Cargo.lock",
            "rust-toolchain.toml",
            ".pre-commit-config.yaml",
        ]
    );
    assert_eq!(
        policy.prefixes,
        [
            "apps/",
            "crates/",
            "design/",
            "docs/",
            "evaluations/",
            "skills/",
            ".github/",
            "container/",
            "xtask/",
        ]
    );
    assert!(policy.hooks.contains("check"));
    assert!(policy.second_root.is_none());
}

#[test]
fn malformed_and_unreadable_catalogs_fail() {
    // Arrange
    let directory = checkout();
    let root = directory.path();
    write(root, ".pre-commit-config.yaml", "[unterminated");
    let missing = tempdir().expect("empty checkout");

    // Act
    let malformed = check(Path::new("git"), root);
    let unreadable = check(Path::new("git"), missing.path());

    // Assert
    assert!(
        malformed
            .expect_err("invalid catalog")
            .starts_with("Invalid hook catalog:")
    );
    assert!(
        unreadable
            .expect_err("missing catalog")
            .starts_with(&format!(
                "Failed to read {}:",
                missing.path().join(".pre-commit-config.yaml").display()
            ))
    );
}

#[test]
fn git_failure_does_not_become_an_empty_success() {
    // Arrange
    let directory = checkout();

    // Act
    let result = check(Path::new("no-such-git-executable"), directory.path());

    // Assert
    assert!(
        result
            .expect_err("missing git")
            .starts_with("Failed to run git ls-files:")
    );
}

#[test]
fn production_composition_requires_the_workspace_root() {
    // Arrange
    assert!(!Path::new(".pre-commit-config.yaml").exists());

    // Act
    let result = run();

    // Assert
    assert!(
        result
            .expect_err("missing catalog")
            .starts_with("Failed to read ./.pre-commit-config.yaml:")
    );
}
