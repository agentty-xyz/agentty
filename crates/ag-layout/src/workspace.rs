//! Reads the workspace's `cargo metadata` and runs the layout check on it.

use std::env;
use std::ffi::OsString;
use std::process::Command;

use crate::layout;

/// Validates the layout of the Cargo workspace in the current directory.
///
/// The check reads `cargo metadata --offline --locked --no-deps`, using the
/// `CARGO` executable when set and `cargo` from `PATH` otherwise.
///
/// # Errors
/// Returns an error when workspace metadata is unreadable, when an `apps/`
/// package builds no binary, when a `crates/` package builds no library,
/// builds an undeclared binary, is released, or depends on an `apps/` package.
pub fn check_workspace() -> Result<(), String> {
    check(&RealWorkspace {
        cargo: env::var_os("CARGO").unwrap_or_else(|| OsString::from("cargo")),
    })
}

/// Workspace inputs inspected by the layout check.
#[cfg_attr(test, mockall::automock)]
trait Workspace {
    /// Returns `cargo metadata --no-deps` output for the workspace.
    fn metadata(&self) -> Result<Vec<u8>, String>;
}

/// Runs the layout policy on the metadata `workspace` provides.
fn check(workspace: &dyn Workspace) -> Result<(), String> {
    layout::check_metadata(&workspace.metadata()?)
}

/// Host adapter; layout decisions remain in [`layout`].
struct RealWorkspace {
    cargo: OsString,
}

impl Workspace for RealWorkspace {
    fn metadata(&self) -> Result<Vec<u8>, String> {
        let output = Command::new(&self.cargo)
            .args([
                "metadata",
                "--offline",
                "--locked",
                "--no-deps",
                "--format-version",
                "1",
            ])
            .output()
            .map_err(|error| format!("Failed to run cargo metadata: {error}"))?;
        if !output.status.success() {
            return Err(format!(
                "cargo metadata failed: {}",
                String::from_utf8_lossy(&output.stderr).trim()
            ));
        }

        Ok(output.stdout)
    }
}

#[cfg(test)]
#[path = "workspace_test.rs"]
mod tests;
