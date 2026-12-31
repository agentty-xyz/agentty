//! Check that SQL migration files in each crate's `migrations` directory and
//! every directory below it follow the `NNN_description.sql` pattern with
//! prefixes unique within their directory, and that migrations existing at the
//! branch fork point stay unchanged. A crate that has never been released has
//! no database that applied its migrations, so it may delete or replace them
//! before its first release. A crate that leaves the workspace takes its
//! migrations with it.

use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::Command;

use crate::cargo_environment;
use crate::file_system::{FileSystem, RealFileSystem};

/// Revision whose fork point bounds migration edits by default.
const DEFAULT_BASE: &str = "origin/main";

/// Environment variable that names another base revision, such as `HEAD^1`
/// in a shallow CI checkout of a pull-request merge commit.
const BASE_ENVIRONMENT: &str = "AGENTTY_MIGRATION_BASE";

/// Root-anchored pathspec selecting every crate migration, at any depth below
/// the crate's `migrations` directory.
const MIGRATION_PATHSPEC: &str = ":(top,glob)crates/*/migrations/**/*.sql";

/// Root-anchored pathspecs selecting the files that show where a crate with
/// migrations went: every manifest and every SQL file.
const RENAME_PATHSPECS: [&str; 2] = [":(top,glob)**/Cargo.toml", ":(top,glob)**/*.sql"];

/// Validates workspace migration numbering and history using the host
/// filesystem, Git, and crates.io adapters.
///
/// # Errors
/// Returns an error for unreadable directories, misnamed migrations, duplicate
/// migration prefixes, an unresolvable base revision, an unreadable crate
/// manifest or failed registry lookup for a crate with a deleted migration, an
/// unreadable `Cargo.lock` when a crate directory is gone, or an edited
/// existing migration.
pub(crate) fn run() -> Result<(), String> {
    let base = std::env::var(BASE_ENVIRONMENT).unwrap_or_else(|_| DEFAULT_BASE.to_string());

    MigrationCheck {
        file_system: &RealFileSystem,
        git: &RealGit {
            git: OsString::from("git"),
        },
        registry: &RealRegistry {
            cargo: OsString::from("cargo"),
        },
    }
    .run(Path::new("crates"), &base)
}

/// Read-only Git queries used to find edited migrations.
#[cfg_attr(test, mockall::automock)]
trait Git {
    /// Runs one Git command and returns its standard output.
    fn output(&self, arguments: &[String]) -> Result<String, String>;
}

/// Registry query that tells whether a crate has ever been released.
#[cfg_attr(test, mockall::automock)]
trait Registry {
    /// Returns whether crates.io lists a release of the package `name`.
    fn is_released(&self, name: &str) -> Result<bool, String>;
}

/// One migration that differs from the fork point.
#[derive(Debug, PartialEq, Eq, PartialOrd, Ord)]
struct Edit {
    /// Root-relative path of the migration; edits sort by it.
    path: String,
    /// How Git reports the change: `D`, `M`, `T`, and so on, never `A`.
    status: char,
}

impl Edit {
    /// Returns the crate directory under `crates/` that holds the migration.
    fn crate_directory(&self) -> Option<&str> {
        self.path.strip_prefix("crates/")?.split('/').next()
    }

    /// Returns the report line for this edit.
    fn describe(&self) -> String {
        let change = match self.status {
            'D' => "deleted or renamed",
            'M' => "modified",
            _ => "changed",
        };

        format!("  {} ({change})", self.path)
    }
}

/// Migration validation policy, independent of the host filesystem, Git, and
/// registry.
struct MigrationCheck<'host> {
    file_system: &'host dyn FileSystem,
    git: &'host dyn Git,
    registry: &'host dyn Registry,
}

impl MigrationCheck<'_> {
    fn run(&self, root: &Path, base: &str) -> Result<(), String> {
        for directory in self.find_migration_dirs(root)? {
            self.check_names(&directory)?;
        }

        self.check_history(base)
    }

    /// Rejects migrations that exist at the fork point from `base` and are
    /// modified, deleted, or renamed in the index or working tree. A deletion
    /// or rename in a crate that has never been released is accepted, because
    /// no database has applied its migrations; any other change in such a
    /// crate is still rejected. The deletions of a crate that the branch
    /// removes whole are accepted too, because no code is left to apply them.
    fn check_history(&self, base: &str) -> Result<(), String> {
        let fork = self
            .git_output(&["merge-base", "HEAD", base])
            .map_err(|error| {
                format!(
                    "Cannot find the fork point from `{base}` to check migration edits: \
                     {error}\nFetch it with `git fetch origin main`, or set {BASE_ENVIRONMENT} to \
                     the base revision."
                )
            })?;
        let fork = fork.trim();
        let mut edited: BTreeSet<Edit> = BTreeSet::new();
        for staged in [false, true] {
            let mut arguments = vec![
                "diff",
                "--no-ext-diff",
                "--no-renames",
                "--name-status",
                "-z",
            ];
            if staged {
                arguments.push("--cached");
            }
            arguments.extend([fork, "--", MIGRATION_PATHSPEC]);
            edited.extend(Self::edits(&self.git_output(&arguments)?));
        }
        let edited = self.without_accepted_deletions(edited, fork)?;

        if edited.is_empty() {
            return Ok(());
        }

        Err(format!(
            "Existing migrations must not change, because databases that already applied them \
             reject a changed checksum. Restore them and add a new numbered migration instead:\n{}",
            edited
                .iter()
                .map(Edit::describe)
                .collect::<Vec<_>>()
                .join("\n")
        ))
    }

    /// Drops the deletions of crates that the branch removes whole or that
    /// have never been released.
    fn without_accepted_deletions(
        &self,
        edited: BTreeSet<Edit>,
        fork: &str,
    ) -> Result<BTreeSet<Edit>, String> {
        let mut accepted: BTreeMap<String, bool> = BTreeMap::new();
        let mut kept = BTreeSet::new();
        for edit in edited {
            let Some(directory) = edit.crate_directory().filter(|_| edit.status == 'D') else {
                kept.insert(edit);

                continue;
            };
            let is_accepted = if let Some(is_accepted) = accepted.get(directory) {
                *is_accepted
            } else {
                let is_accepted = self.accepts_deletions(directory, fork)?;
                accepted.insert(directory.to_string(), is_accepted);

                is_accepted
            };
            if !is_accepted {
                kept.insert(edit);
            }
        }

        Ok(kept)
    }

    /// Returns whether the crate in `crates/<directory>` may delete its
    /// migrations: the branch removes the whole crate, or it has never been
    /// released. The manifest at the fork point names and describes the
    /// crate, so that a change of the manifest in the same branch cannot
    /// loosen the check.
    fn accepts_deletions(&self, directory: &str, fork: &str) -> Result<bool, String> {
        let manifest = format!("crates/{directory}/Cargo.toml");
        let text = self
            .git_output(&["show", &format!("{fork}:{manifest}")])
            .map_err(|error| format!("Failed to read {manifest} at the fork point: {error}"))?;
        let value = text
            .parse::<toml::Table>()
            .map_err(|error| format!("Failed to parse {manifest}: {error}"))?;
        let package = value
            .get("package")
            .and_then(toml::Value::as_table)
            .ok_or_else(|| format!("{manifest} has no `[package]` table"))?;
        let name = package
            .get("name")
            .and_then(toml::Value::as_str)
            .ok_or_else(|| format!("{manifest} names no package"))?;

        let is_removed =
            self.is_absent(directory, name)? && !self.is_renamed_elsewhere(directory, fork)?;

        Ok(is_removed || !self.is_released(name, package)?)
    }

    /// Returns whether the branch holds nothing of the crate `name` that was
    /// in `crates/<directory>`: neither the index nor the working tree has a
    /// file there, apart from ignored ones, and the staged `Cargo.lock` lists
    /// no workspace package of that name, which a crate moved to another
    /// directory would still be.
    fn is_absent(&self, directory: &str, name: &str) -> Result<bool, String> {
        let remaining = self.git_output(&[
            "ls-files",
            "--cached",
            "--others",
            "--exclude-standard",
            "-z",
            "--",
            &format!(":(top,literal)crates/{directory}"),
        ])?;
        if !remaining.is_empty() {
            return Ok(false);
        }
        let lock = self
            .git_output(&["show", ":Cargo.lock"])?
            .parse::<toml::Table>()
            .map_err(|error| format!("Failed to parse the staged Cargo.lock: {error}"))?;
        let packages = lock
            .get("package")
            .and_then(toml::Value::as_array)
            .ok_or("The staged Cargo.lock lists no packages")?;

        // Only a package from a registry or Git repository has a source.
        Ok(!packages.iter().any(|package| {
            package.get("name").and_then(toml::Value::as_str) == Some(name)
                && package.get("source").is_none()
        }))
    }

    /// Returns whether Git finds the manifest or a migration of
    /// `crates/<directory>` at `fork` renamed to another path in the index, as
    /// for a crate that moved and changed its package name as well.
    fn is_renamed_elsewhere(&self, directory: &str, fork: &str) -> Result<bool, String> {
        let mut arguments = vec![
            "diff",
            "--no-ext-diff",
            "--cached",
            "--find-renames",
            "-l0",
            "--diff-filter=R",
            "--name-status",
            "-z",
            fork,
            "--",
        ];
        arguments.extend(RENAME_PATHSPECS);
        let renames = self.git_output(&arguments)?;
        let prefix = format!("crates/{directory}/");

        // Each rename is its status, its old path, and its new path.
        Ok(renames
            .split('\0')
            .skip(1)
            .step_by(3)
            .any(|old_path| old_path.starts_with(&prefix)))
    }

    /// Returns whether the crate `name` with the `[package]` table `package`
    /// may have been released: crates.io lists it, or its manifest rules
    /// publishing there out.
    ///
    /// A crate that cannot reach crates.io, with `publish = false`, another
    /// registry only, or a `publish` value this check does not understand,
    /// could still have been released elsewhere, so the check applies fully.
    fn is_released(&self, name: &str, package: &toml::Table) -> Result<bool, String> {
        let is_publishable = match package.get("publish") {
            None => true,
            Some(toml::Value::Boolean(allowed)) => *allowed,
            Some(toml::Value::Array(registries)) => registries
                .iter()
                .any(|registry| registry.as_str() == Some("crates-io")),
            Some(_) => false,
        };

        if !is_publishable {
            return Ok(true);
        }

        self.registry.is_released(name)
    }

    fn git_output(&self, arguments: &[&str]) -> Result<String, String> {
        let arguments = arguments
            .iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>();

        self.git.output(&arguments)
    }

    /// Returns each non-added path in NUL-separated `--name-status` output,
    /// with how it changed.
    fn edits(name_status: &str) -> Vec<Edit> {
        let fields = name_status
            .split('\0')
            .filter(|field| !field.is_empty())
            .collect::<Vec<_>>();

        fields
            .chunks(2)
            .filter_map(|entry| match entry {
                [status, path] if !status.starts_with('A') => Some(Edit {
                    status: status.chars().next().unwrap_or('?'),
                    path: (*path).to_string(),
                }),
                _ => None,
            })
            .collect()
    }

    /// Returns each crate's `migrations` directory and every directory below
    /// it, sorted. A nested directory, such as one per database engine, is a
    /// numbered sequence of its own.
    fn find_migration_dirs(&self, root: &Path) -> Result<Vec<PathBuf>, String> {
        let mut pending = Vec::new();
        for entry in self.read_dir(root)? {
            let migrations_path = entry.join("migrations");
            if self.is_dir(&migrations_path)? {
                pending.push(migrations_path);
            }
        }
        let mut directories = Vec::new();
        while let Some(directory) = pending.pop() {
            for entry in self.read_dir(&directory)? {
                if self.is_dir(&entry)? {
                    pending.push(entry);
                }
            }
            directories.push(directory);
        }
        directories.sort();

        Ok(directories)
    }

    fn is_dir(&self, path: &Path) -> Result<bool, String> {
        self.file_system
            .is_dir(path)
            .map_err(|error| format!("Failed to inspect {}: {error}", path.display()))
    }

    fn read_dir(&self, directory: &Path) -> Result<Vec<PathBuf>, String> {
        self.file_system
            .read_dir(directory)
            .map_err(|error| format!("Failed to read {}: {error}", directory.display()))
    }

    /// Rejects migration file names outside the `NNN_description.sql` pattern
    /// and numeric prefixes shared by more than one migration.
    fn check_names(&self, directory: &Path) -> Result<(), String> {
        let mut prefix_map: BTreeMap<String, Vec<String>> = BTreeMap::new();
        let mut misnamed = Vec::new();
        for path in self.read_dir(directory)? {
            if path.extension().is_some_and(|extension| extension == "sql") {
                let file_name = path.file_name().unwrap_or_default().to_string_lossy();
                if !Self::is_valid_name(&file_name) {
                    misnamed.push(file_name.to_string());
                }
                let prefix = file_name.split('_').next().unwrap_or_default();
                prefix_map
                    .entry(prefix.to_string())
                    .or_default()
                    .push(file_name.into_owned());
            }
        }

        if !misnamed.is_empty() {
            misnamed.sort();

            return Err(format!(
                "Rename migrations in {} to `NNN_description.sql`, with a three-digit number and \
                 a lowercase `snake_case` description: {}",
                directory.display(),
                misnamed.join(", ")
            ));
        }

        for (prefix, files) in &mut prefix_map {
            files.sort();
            if files.len() > 1 {
                return Err(format!(
                    "Duplicate migration prefix `{prefix}` in {}: {}",
                    directory.display(),
                    files.join(", ")
                ));
            }
        }

        Ok(())
    }

    /// Returns whether `file_name` is a three-digit number, an underscore, and
    /// a nonempty lowercase `snake_case` description with the `.sql` suffix.
    fn is_valid_name(file_name: &str) -> bool {
        let Some((number, description)) = file_name
            .strip_suffix(".sql")
            .and_then(|stem| stem.split_once('_'))
        else {
            return false;
        };

        number.len() == 3
            && number.bytes().all(|byte| byte.is_ascii_digit())
            && !description.is_empty()
            && description
                .bytes()
                .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'_')
    }
}

/// Host Git adapter; migration decisions remain in `MigrationCheck`.
struct RealGit {
    git: OsString,
}

impl Git for RealGit {
    fn output(&self, arguments: &[String]) -> Result<String, String> {
        let output = Command::new(&self.git)
            .env("GIT_OPTIONAL_LOCKS", "0")
            .args(arguments)
            .output()
            .map_err(|error| format!("Failed to run git: {error}"))?;
        if !output.status.success() {
            return Err(format!(
                "git {} failed: {}",
                arguments.first().map_or("", String::as_str),
                String::from_utf8_lossy(&output.stderr).trim()
            ));
        }

        String::from_utf8(output.stdout).map_err(|error| format!("Invalid UTF-8 from git: {error}"))
    }
}

/// Host crates.io adapter, which asks Cargo; the policy stays in
/// `MigrationCheck`.
struct RealRegistry {
    cargo: OsString,
}

impl Registry for RealRegistry {
    fn is_released(&self, name: &str) -> Result<bool, String> {
        let lookup = cargo_environment::command(&self.cargo.to_string_lossy())
            .args(["info", "--registry", "crates-io", name])
            .output()
            .map_err(|error| format!("Failed to run cargo: {error}"))?;

        if lookup.status.success() {
            return Ok(true);
        }
        let stderr = String::from_utf8_lossy(&lookup.stderr);
        // Only Cargo's not-found error means unreleased, so network and index
        // failures stay failures.
        if stderr.contains(&format!("could not find `{name}` in registry")) {
            return Ok(false);
        }

        Err(format!(
            "Could not look up {name} on crates.io: {}",
            stderr.trim()
        ))
    }
}

#[cfg(test)]
#[path = "check_migration_test.rs"]
mod tests;
