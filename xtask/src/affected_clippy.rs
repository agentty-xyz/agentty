//! Strict Clippy, or a compile-only check, limited to the packages that
//! changed files can affect.

use std::path::PathBuf;

use clap::Args;

use crate::cargo_environment;
use crate::validation::{self, Metadata};

/// Explicit package selection supplied only to a coordinated Clippy hook.
pub(crate) const PACKAGES_ENV: &str = "AGENTTY_CLIPPY_PACKAGES";

/// Arguments for affected-package Clippy and compile checks.
#[derive(Args)]
pub(crate) struct Options {
    /// Run `cargo check` instead of Clippy to report compile errors quickly.
    #[arg(long)]
    check: bool,
    /// Changed files, relative to the workspace root.
    files: Vec<PathBuf>,
}

/// Lints, or with `--check` compile-checks, affected packages. Shared files
/// select the workspace. Coordinated validation supplies an authoritative
/// package selection through [`PACKAGES_ENV`].
pub(crate) fn run(options: &Options) -> Result<(), String> {
    let packages = selection(&Metadata::load()?, &options.files)?;
    let status = cargo_environment::command("cargo")
        .args(cargo_arguments(packages.as_deref(), options.check))
        .status()
        .map_err(|error| format!("Could not execute cargo: {error}"))?;
    if !status.success() {
        let tool = if options.check {
            "cargo check"
        } else {
            "Clippy"
        };

        return Err(format!("{tool} reported failures"));
    }

    Ok(())
}

/// Returns the packages that `files` can affect, or `None` for the whole
/// workspace. A coordinated selection in [`PACKAGES_ENV`] replaces `files`.
pub(crate) fn selection(
    metadata: &Metadata,
    files: &[PathBuf],
) -> Result<Option<Vec<String>>, String> {
    if let Ok(packages) = std::env::var(PACKAGES_ENV) {
        let packages = packages
            .split_whitespace()
            .map(str::to_string)
            .collect::<Vec<_>>();
        if packages.is_empty() {
            return Err(format!("{PACKAGES_ENV} must contain package names"));
        }

        return metadata.affected(&packages).map(Some);
    }
    // `cargo metadata` already succeeded from this directory.
    let root = std::env::current_dir().map_err(validation::error_text)?;

    metadata
        .owners(files, &root)
        .map(|owners| metadata.affected(&owners))
        .transpose()
}

/// Builds strict Clippy arguments, or compile-check arguments when `check` is
/// set, retaining workspace-wide fallback when no package is selected.
fn cargo_arguments(packages: Option<&[String]>, check: bool) -> Vec<String> {
    let subcommand = if check { "check" } else { "clippy" };
    let mut arguments = [
        subcommand,
        "-q",
        "--locked",
        "--all-targets",
        "--all-features",
    ]
    .map(String::from)
    .to_vec();
    match packages {
        Some(packages) if !packages.is_empty() => {
            for package in packages {
                arguments.extend(["-p".to_string(), package.clone()]);
            }
        }
        _ => arguments.push("--workspace".into()),
    }
    // Clippy enforces warnings; failing compile checks on them would only
    // duplicate that gate.
    if !check {
        arguments.extend(["--", "-D", "warnings"].map(String::from));
    }

    arguments
}

#[cfg(test)]
#[path = "affected_clippy_test.rs"]
mod tests;
