//! Check that this repository's instruction files reference existing paths,
//! local links, and hooks, that each `AGENTS.md` has a `CLAUDE.md` symlink
//! alias, and that `AGENTS.md` files use no parent-directory-relative paths.
//!
//! The policy lives in `ag-instruction`; this module holds the repository's
//! configuration and gathers its inputs.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use ag_instruction::Policy;
use tracing::info;

use crate::repository;

/// Validates instructions using read-only Git inventory and filesystem
/// operations.
///
/// # Errors
/// Returns an error for unreadable inputs or broken instruction references.
pub(crate) fn run() -> Result<(), String> {
    let count = check(Path::new("git"), Path::new("."))?;
    info!("Instruction integrity passed ({count} files).");

    Ok(())
}

/// Checks the instruction files of the checkout at `root`, listed by the Git
/// executable `git`, and returns how many it checked.
fn check(git: &Path, root: &Path) -> Result<usize, String> {
    let catalog = root.join(".pre-commit-config.yaml");
    let catalog = std::fs::read_to_string(&catalog)
        .map_err(|error| format!("Failed to read {}: {error}", catalog.display()))?;
    let policy = policy(repository::hook_ids(&catalog)?);

    ag_instruction::check(root, &repository::git_files(git, root)?, &policy)
}

/// This repository's verified paths, Markdown file set, and hook catalog.
fn policy(hooks: BTreeSet<String>) -> Policy {
    let owned = |names: &[&str]| names.iter().map(|name| (*name).to_owned()).collect();

    Policy {
        documents: vec![PathBuf::from("CONTRIBUTING.md")],
        files: owned(&[
            "AGENTS.md",
            "CLAUDE.md",
            "README.md",
            "CONTRIBUTING.md",
            "Cargo.toml",
            "Cargo.lock",
            "rust-toolchain.toml",
            ".pre-commit-config.yaml",
        ]),
        hooks,
        markdown_directories: vec![PathBuf::from("skills")],
        prefixes: owned(&[
            "apps/",
            "crates/",
            "design/",
            "docs/",
            "evaluations/",
            "skills/",
            ".github/",
            "container/",
            "xtask/",
        ]),
        second_root: None,
    }
}

#[cfg(test)]
#[path = "check_instruction_test.rs"]
mod tests;
