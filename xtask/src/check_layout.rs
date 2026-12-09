//! Check that `apps/` holds the binaries the repository ships and `crates/`
//! holds libraries.

use std::collections::BTreeSet;
use std::env;
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::Command;

use serde::Deserialize;
use serde_json::Value;

/// Validates the repository layout using `cargo metadata`.
///
/// # Errors
/// Returns an error when workspace metadata is unreadable, when an `apps/`
/// package builds no binary, when a `crates/` package builds no library,
/// builds an undeclared binary, is released, or depends on an `apps/` package.
pub(crate) fn run() -> Result<(), String> {
    LayoutCheck {
        workspace: &RealWorkspace {
            cargo: env::var_os("CARGO").unwrap_or_else(|| OsString::from("cargo")),
        },
    }
    .run()
}

/// Workspace inputs inspected by the layout check.
#[cfg_attr(test, mockall::automock)]
trait Workspace {
    /// Returns `cargo metadata --no-deps` output for the workspace.
    fn metadata(&self) -> Result<Vec<u8>, String>;
}

/// The two directories whose packages the layout rule governs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Home {
    /// `apps/`: packages that build binaries.
    Apps,
    /// `crates/`: libraries.
    Crates,
}

impl Home {
    /// Returns the home of the package whose manifest sits at `manifest`
    /// inside `root`, or `None` for tooling and other members.
    fn of(manifest: &Path, root: &Path) -> Option<Self> {
        match manifest.strip_prefix(root).ok()?.iter().next()?.to_str()? {
            "apps" => Some(Self::Apps),
            "crates" => Some(Self::Crates),
            _ => None,
        }
    }
}

/// Layout policy, independent of Cargo and the host filesystem.
struct LayoutCheck<'workspace> {
    workspace: &'workspace dyn Workspace,
}

impl LayoutCheck<'_> {
    fn run(&self) -> Result<(), String> {
        let metadata = self.workspace.metadata()?;
        let Metadata {
            packages,
            release,
            root,
        } = Metadata::parse(&metadata)?;
        let app_names = packages
            .iter()
            .filter(|package| Home::of(&package.manifest_path, &root) == Some(Home::Apps))
            .map(|package| package.name.as_str())
            .collect::<BTreeSet<_>>();

        let mut violations = Vec::new();
        for package in &packages {
            let Some(home) = Home::of(&package.manifest_path, &root) else {
                continue;
            };
            match home {
                Home::Apps => violations.extend(Self::app_violations(package)),
                Home::Crates => {
                    violations.extend(Self::library_violations(package, &app_names, &release));
                }
            }
        }

        if violations.is_empty() {
            return Ok(());
        }

        Err(format!("Layout violations:\n{}", violations.join("\n")))
    }

    /// Reports an `apps/` package that builds no binary.
    fn app_violations(package: &Package) -> Option<String> {
        package.binaries().is_empty().then(|| {
            format!(
                "apps/{}: builds no binary; a package without one is a library and belongs in \
                 `crates/`",
                package.name
            )
        })
    }

    /// Reports a `crates/` package that builds no library, builds an
    /// undeclared or released binary, declares a binary it does not build, or
    /// depends on an app.
    fn library_violations(
        package: &Package,
        app_names: &BTreeSet<&str>,
        release: &BTreeSet<String>,
    ) -> Vec<String> {
        let name = &package.name;
        let binaries = package.binaries();
        let helpers = package.helpers();
        let mut violations = Vec::new();

        if !package.builds_library() {
            violations.push(format!(
                "crates/{name}: builds no library; a package that only builds binaries belongs in \
                 `apps/`"
            ));
        }
        for binary in binaries.difference(&helpers) {
            violations.push(format!(
                "crates/{name}: builds binary `{binary}`; move the package to `apps/`, or list \
                 `{binary}` under `[package.metadata.layout] helpers` when only the library \
                 launches it"
            ));
        }
        for helper in helpers.difference(&binaries) {
            violations.push(format!(
                "crates/{name}: `[package.metadata.layout] helpers` lists `{helper}`, which the \
                 package does not build"
            ));
        }
        if release.contains(name) {
            violations.push(format!(
                "crates/{name}: is released under `[workspace.metadata.release.apps]`; move it to \
                 `apps/`"
            ));
        }
        for dependency in &package.dependencies {
            if dependency.path.is_some() && app_names.contains(dependency.name.as_str()) {
                violations.push(format!(
                    "crates/{name}: depends on `apps/` package `{}`; logic that a library reuses \
                     belongs in `crates/`",
                    dependency.name
                ));
            }
        }

        violations
    }
}

/// Host adapter; layout decisions remain in `LayoutCheck`.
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

/// What the check reads from `cargo metadata --format-version 1`.
struct Metadata {
    packages: Vec<Package>,
    /// Names under `[workspace.metadata.release.apps]`.
    release: BTreeSet<String>,
    root: PathBuf,
}

impl Metadata {
    fn parse(output: &[u8]) -> Result<Self, String> {
        let Raw {
            metadata,
            packages,
            workspace_root,
        } = serde_json::from_slice(output)
            .map_err(|error| format!("Failed to parse cargo metadata: {error}"))?;
        let release = metadata
            .as_ref()
            .and_then(|metadata| metadata.pointer("/release/apps"))
            .and_then(Value::as_object)
            .map_or_default(|apps| apps.keys().cloned().collect());

        Ok(Self {
            packages,
            release,
            root: workspace_root,
        })
    }
}

/// Subset of `cargo metadata --format-version 1` used by the check.
#[derive(Deserialize)]
struct Raw {
    /// The `[workspace.metadata]` table, or `null` when it is absent.
    metadata: Option<Value>,
    packages: Vec<Package>,
    workspace_root: PathBuf,
}

/// Subset of one `cargo metadata` package.
#[derive(Deserialize)]
struct Package {
    dependencies: Vec<Dependency>,
    manifest_path: PathBuf,
    /// The `[package.metadata]` table, or `null` when it is absent.
    metadata: Option<Value>,
    name: String,
    targets: Vec<Target>,
}

impl Package {
    /// Returns the names of the package's binary targets.
    fn binaries(&self) -> BTreeSet<String> {
        self.targets
            .iter()
            .filter(|target| target.kind.iter().any(|kind| kind == "bin"))
            .map(|target| target.name.clone())
            .collect()
    }

    /// Whether the package builds a library target of any crate type.
    fn builds_library(&self) -> bool {
        self.targets.iter().any(|target| {
            target.kind.iter().any(|kind| {
                matches!(
                    kind.as_str(),
                    "lib" | "rlib" | "dylib" | "cdylib" | "staticlib" | "proc-macro"
                )
            })
        })
    }

    /// Returns the binaries `[package.metadata.layout] helpers` declares.
    fn helpers(&self) -> BTreeSet<String> {
        self.metadata
            .as_ref()
            .and_then(|metadata| metadata.pointer("/layout/helpers"))
            .and_then(Value::as_array)
            .map_or_default(|helpers| {
                helpers
                    .iter()
                    .filter_map(Value::as_str)
                    .map(str::to_string)
                    .collect()
            })
    }
}

/// One declared dependency; `path` is set for workspace path dependencies.
#[derive(Deserialize)]
struct Dependency {
    name: String,
    path: Option<PathBuf>,
}

/// One `cargo metadata` build target.
#[derive(Deserialize)]
struct Target {
    kind: Vec<String>,
    name: String,
}

#[cfg(test)]
#[path = "check_layout_test.rs"]
mod tests;
