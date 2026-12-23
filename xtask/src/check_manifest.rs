//! Check that workspace members inherit every dependency from the root
//! manifest, that no dependency enables Tokio's `full` feature, that a member
//! whose sources use Tokio's paused clock enables `test-util` itself, and that
//! no member declares a dependency banned for it.

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::{env, fs};

use serde::Deserialize;

use crate::file_system::{FileSystem, RealFileSystem};
use crate::paused_clock;

/// Member manifest tables that declare dependencies, at the top level or under
/// a `[target.<cfg>]` table.
const DEPENDENCY_TABLES: [&str; 3] = ["dependencies", "dev-dependencies", "build-dependencies"];

/// Fix shared by the `ag-clipboard` Wayland bans.
const WAYLAND_FIX: &str =
    "read the Wayland clipboard through the audited `wl-paste` subprocess backend instead";

/// Dependencies that a workspace member must not declare, each with the fix
/// that replaces it.
const BANNED_DEPENDENCIES: [BannedDependency; 5] = [
    BannedDependency {
        dependency: "smithay-clipboard",
        fix: WAYLAND_FIX,
        package: "ag-clipboard",
    },
    BannedDependency {
        dependency: "wayland-backend",
        fix: WAYLAND_FIX,
        package: "ag-clipboard",
    },
    BannedDependency {
        dependency: "wayland-client",
        fix: WAYLAND_FIX,
        package: "ag-clipboard",
    },
    BannedDependency {
        dependency: "wayland-protocols",
        fix: WAYLAND_FIX,
        package: "ag-clipboard",
    },
    BannedDependency {
        dependency: "wl-clipboard-rs",
        fix: WAYLAND_FIX,
        package: "ag-clipboard",
    },
];

/// Validates workspace member manifests using `cargo metadata`.
///
/// # Errors
/// Returns an error when workspace metadata, a manifest, or a source file is
/// unreadable, when a member dependency bypasses `[workspace.dependencies]`,
/// enables Tokio's `full` feature, or appears in [`BANNED_DEPENDENCIES`], or
/// when a member uses Tokio's paused clock without enabling `test-util`.
pub(crate) fn run() -> Result<(), String> {
    ManifestCheck {
        workspace: &RealWorkspace {
            cargo: env::var_os("CARGO").unwrap_or_else(|| OsString::from("cargo")),
        },
    }
    .run()
}

/// Workspace inputs inspected by the manifest check.
#[cfg_attr(test, mockall::automock)]
trait Workspace {
    /// Returns every workspace member with its manifest text.
    fn packages(&self) -> Result<Vec<Package>, String>;

    /// Returns every Rust source file of `package`, tests, examples, and
    /// benches included, sorted by path.
    fn sources(&self, package: &Package) -> Result<Vec<SourceFile>, String>;
}

/// One workspace member and the dependencies Cargo resolved for it.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Package {
    dependencies: Vec<Dependency>,
    directory: PathBuf,
    manifest: String,
    manifest_path: PathBuf,
    name: String,
}

/// One Rust source file, with its path relative to its package directory.
#[derive(Clone, Debug, PartialEq, Eq)]
struct SourceFile {
    path: PathBuf,
    text: String,
}

/// One dependency banned for one workspace member.
struct BannedDependency {
    dependency: &'static str,
    fix: &'static str,
    package: &'static str,
}

/// One declared dependency with the features Cargo enables for it, including
/// features inherited from `[workspace.dependencies]`.
#[derive(Clone, Debug, Deserialize, PartialEq, Eq)]
struct Dependency {
    features: Vec<String>,
    /// Manifest table of the entry: `dev`, `build`, or none for a normal
    /// dependency.
    kind: Option<String>,
    name: String,
    optional: bool,
    /// Platform the entry is limited to, from its `[target.<cfg>]` table.
    target: Option<String>,
}

impl Dependency {
    fn enables(&self, name: &str, feature: &str) -> bool {
        self.name == name && self.features.iter().any(|enabled| enabled == feature)
    }

    /// Returns whether every build of the package's tests has this dependency,
    /// on each platform and with any package features.
    fn is_always_in_tests(&self) -> bool {
        self.kind.as_deref() != Some("build") && !self.optional && self.target.is_none()
    }
}

/// Manifest policy, independent of Cargo and the host filesystem.
struct ManifestCheck<'workspace> {
    workspace: &'workspace dyn Workspace,
}

impl ManifestCheck<'_> {
    fn run(&self) -> Result<(), String> {
        let mut violations = Vec::new();
        for package in self.workspace.packages()? {
            violations.extend(Self::uninherited_dependencies(&package)?);
            violations.extend(Self::full_tokio(&package));
            violations.extend(self.undeclared_test_clock(&package)?);
            violations.extend(Self::banned_dependencies(&package));
        }

        if violations.is_empty() {
            return Ok(());
        }

        Err(format!("Manifest violations:\n{}", violations.join("\n")))
    }

    /// Reports each dependency entry that does not set `workspace = true`.
    fn uninherited_dependencies(package: &Package) -> Result<Vec<String>, String> {
        let path = package.manifest_path.display();
        let manifest = package
            .manifest
            .parse::<toml::Table>()
            .map_err(|error| format!("Failed to parse {path}: {error}"))?;
        let mut tables = DEPENDENCY_TABLES
            .into_iter()
            .filter_map(|name| Some((name.to_string(), manifest.get(name)?)))
            .collect::<Vec<_>>();
        if let Some(targets) = manifest.get("target").and_then(toml::Value::as_table) {
            for (platform, target) in targets {
                tables.extend(DEPENDENCY_TABLES.into_iter().filter_map(|name| {
                    Some((format!("target.{platform}.{name}"), target.get(name)?))
                }));
            }
        }

        let mut violations = Vec::new();
        for (table_name, table) in tables {
            let Some(entries) = table.as_table() else {
                violations.push(format!("{path}: [{table_name}] must be a table"));
                continue;
            };
            for (dependency, entry) in entries {
                if entry.get("workspace").and_then(toml::Value::as_bool) != Some(true) {
                    violations.push(format!(
                        "{path}: [{table_name}] `{dependency}` must use `workspace = true`; \
                         declare it under `[workspace.dependencies]` in the root `Cargo.toml`"
                    ));
                }
            }
        }

        Ok(violations)
    }

    /// Reports each Tokio dependency that enables the `full` feature.
    fn full_tokio(package: &Package) -> Vec<String> {
        package
            .dependencies
            .iter()
            .filter(|dependency| dependency.enables("tokio", "full"))
            .map(|_| {
                format!(
                    "{}: `tokio` enables `full`; enable only the Tokio features the crate uses",
                    package.manifest_path.display()
                )
            })
            .collect()
    }

    /// Reports a package that uses Tokio's paused clock while none of its own
    /// Tokio dependencies enables `test-util` for all its tests: a build,
    /// optional, or platform-specific entry does not count. Workspace-wide
    /// feature unification hides this until the package is built alone.
    fn undeclared_test_clock(&self, package: &Package) -> Result<Option<String>, String> {
        let is_declared = package.dependencies.iter().any(|dependency| {
            dependency.enables("tokio", "test-util") && dependency.is_always_in_tests()
        });
        if is_declared {
            return Ok(None);
        }

        for source in self.workspace.sources(package)? {
            let path = package.manifest_path.with_file_name(&source.path);
            let is_used = paused_clock::is_used(&source.text)
                .map_err(|error| format!("Failed to parse {}: {error}", path.display()))?;
            if is_used {
                return Ok(Some(format!(
                    "{}: `{}` uses Tokio's paused clock in {} without the `test-util` feature; \
                     declare `tokio = {{ workspace = true, features = [\"test-util\"] }}` under \
                     `[dev-dependencies]`, or add the feature to the entry there",
                    package.manifest_path.display(),
                    package.name,
                    path.display()
                )));
            }
        }

        Ok(None)
    }

    /// Reports each dependency that [`BANNED_DEPENDENCIES`] bans for the
    /// package.
    fn banned_dependencies(package: &Package) -> Vec<String> {
        package
            .dependencies
            .iter()
            .filter_map(|dependency| {
                let banned = BANNED_DEPENDENCIES.iter().find(|banned| {
                    banned.package == package.name && banned.dependency == dependency.name
                })?;

                Some(format!(
                    "{}: `{}` must not depend on `{}`; {}",
                    package.manifest_path.display(),
                    package.name,
                    dependency.name,
                    banned.fix
                ))
            })
            .collect()
    }
}

/// Host adapter; manifest decisions remain in `ManifestCheck`.
struct RealWorkspace {
    cargo: OsString,
}

impl RealWorkspace {
    /// Parses `cargo metadata` output and reads each member manifest, keeping
    /// manifest paths relative to the workspace root.
    fn parse_packages(metadata: &[u8]) -> Result<Vec<Package>, String> {
        let Metadata {
            packages,
            workspace_root,
        } = serde_json::from_slice(metadata)
            .map_err(|error| format!("Failed to parse cargo metadata: {error}"))?;

        packages
            .into_iter()
            .map(|package| {
                let manifest = fs::read_to_string(&package.manifest_path).map_err(|error| {
                    format!(
                        "Failed to read {}: {error}",
                        package.manifest_path.display()
                    )
                })?;

                Ok(Package {
                    dependencies: package.dependencies,
                    directory: package.manifest_path.with_file_name(""),
                    manifest,
                    manifest_path: Self::relative(&package.manifest_path, &workspace_root),
                    name: package.name,
                })
            })
            .collect()
    }

    fn relative(path: &Path, root: &Path) -> PathBuf {
        path.strip_prefix(root).unwrap_or(path).to_path_buf()
    }

    /// Returns whether `directory` inside `package` holds no sources of it: a
    /// hidden directory, the package's build output, or another package.
    fn is_foreign(directory: &Path, package: &Path) -> bool {
        let is_hidden = directory
            .file_name()
            .is_some_and(|name| name.to_string_lossy().starts_with('.'));

        is_hidden || directory == package.join("target") || directory.join("Cargo.toml").exists()
    }
}

impl Workspace for RealWorkspace {
    fn packages(&self) -> Result<Vec<Package>, String> {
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

        Self::parse_packages(&output.stdout)
    }

    fn sources(&self, package: &Package) -> Result<Vec<SourceFile>, String> {
        let mut sources = Vec::new();
        let mut pending = vec![package.directory.clone()];
        while let Some(directory) = pending.pop() {
            let entries = RealFileSystem
                .read_dir(&directory)
                .map_err(|error| format!("Failed to read {}: {error}", directory.display()))?;
            for path in entries {
                if path.is_dir() {
                    if !Self::is_foreign(&path, &package.directory) {
                        pending.push(path);
                    }
                } else if path.extension().is_some_and(|extension| extension == "rs") {
                    let text = RealFileSystem
                        .read_to_string(&path)
                        .map_err(|error| format!("Failed to read {}: {error}", path.display()))?;
                    sources.push(SourceFile {
                        path: Self::relative(&path, &package.directory),
                        text,
                    });
                }
            }
        }
        sources.sort_by(|left, right| left.path.cmp(&right.path));

        Ok(sources)
    }
}

/// Subset of `cargo metadata --format-version 1` used by the check.
#[derive(Deserialize)]
struct Metadata {
    packages: Vec<MetadataPackage>,
    workspace_root: PathBuf,
}

#[derive(Deserialize)]
struct MetadataPackage {
    dependencies: Vec<Dependency>,
    manifest_path: PathBuf,
    name: String,
}

#[cfg(test)]
#[path = "check_manifest_test.rs"]
mod tests;
