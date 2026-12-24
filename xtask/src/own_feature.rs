//! Type checks of each affected package's tests with only the features its
//! own manifest selects.

use std::path::PathBuf;

use clap::Args;

use crate::validation::{Metadata, Package};
use crate::{affected_clippy, cargo_environment};

/// Cargo setting that overrides the workspace-wide feature unification of
/// `.cargo/config.toml`.
const UNIFICATION_ENV: &str = "CARGO_RESOLVER_FEATURE_UNIFICATION";

/// Arguments for the check of packages with their own features.
#[derive(Args)]
pub(crate) struct Options {
    /// Changed files, relative to the workspace root.
    files: Vec<PathBuf>,
}

/// Type-checks the tests of each package that the changed files can affect,
/// without running them. Shared files select the workspace, and a coordinated
/// selection in [`affected_clippy::PACKAGES_ENV`] replaces the files. A run
/// that selects no package fails, so that it cannot pass without a check.
///
/// Each package builds alone, since Cargo unifies the features of all packages
/// that one command selects. A failure does not stop the remaining packages.
pub(crate) fn run(options: &Options) -> Result<(), String> {
    let metadata = Metadata::load()?;
    let selection = affected_clippy::selection(&metadata, &options.files)?;
    if selection.as_ref().is_some_and(Vec::is_empty) {
        return Err(format!(
            "No package to check: pass changed files or set {}",
            affected_clippy::PACKAGES_ENV
        ));
    }
    let mut failed = Vec::new();
    for package in metadata.members().filter(|package| {
        selection
            .as_ref()
            .is_none_or(|selection| selection.contains(&package.name))
    }) {
        let mut succeeded = true;
        for arguments in cargo_arguments(package) {
            succeeded &= cargo_environment::command("cargo")
                .args(arguments)
                .env(UNIFICATION_ENV, "selected")
                .status()
                .map_err(|error| format!("Could not execute cargo: {error}"))?
                .success();
        }
        if !succeeded {
            failed.push(package.name.as_str());
        }
    }
    if failed.is_empty() {
        return Ok(());
    }

    Err(format!(
        "The tests of these packages do not compile with only the features their own manifests \
         select: {}",
        failed.join(", ")
    ))
}

/// Builds the arguments of each check `package` needs: its default features;
/// all its features when it declares any, which adds the targets that require
/// one; and the test targets Cargo checks only by name.
fn cargo_arguments(package: &Package) -> Vec<Vec<String>> {
    let check = |arguments: &[&str]| {
        ["check", "-q", "--locked", "-p", &package.name]
            .iter()
            .chain(arguments)
            .map(ToString::to_string)
            .collect::<Vec<_>>()
    };
    let mut commands = vec![check(&["--tests"])];
    if !package.features.is_empty() {
        commands.push(check(&["--tests", "--all-features"]));
    }
    let explicit = package
        .explicit_tests()
        .flat_map(|name| ["--test", name])
        .collect::<Vec<_>>();
    if !explicit.is_empty() {
        commands.push(check(&[&["--all-features"], explicit.as_slice()].concat()));
    }

    commands
}
