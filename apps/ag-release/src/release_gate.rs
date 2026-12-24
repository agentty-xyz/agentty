//! Decides whether a change needs the published-crate release checks.

use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::Command;

use clap::Args;
use tracing::info;

/// Files whose change can break the published-crate checks themselves, so a
/// toolchain or tooling update fails on its own pull request instead of on
/// the next release.
const CHECK_INPUTS: &[&str] = &[
    ".github/actions/setup-rust-prek/action.yml",
    ".github/actions/setup-rust-prek/prepare-hooks.sh",
    ".github/workflows/published-crates.yml",
    ".pre-commit-config.yaml",
    "apps/ag-release/src/release_gate.rs",
    "apps/ag-release/src/semver_check.rs",
    "mise.lock",
    "mise.toml",
    "rust-toolchain.toml",
];

/// Arguments for the release-check decision.
#[derive(Args)]
pub(crate) struct Options {
    /// Base revision whose fork point bounds the change.
    #[arg(long, default_value = "origin/main")]
    base: String,
    /// File that receives the `run`, `package`, and `release-type` outputs,
    /// such as `$GITHUB_OUTPUT`.
    #[arg(long)]
    output: PathBuf,
}

/// Appends `run=true` to the output file when the change moves
/// `[workspace.package].version` or edits a check input, else `run=false`,
/// followed by whether to package the crates and the `release-type` the
/// semver check should assume.
///
/// A version change packages the crates and leaves `release-type` empty, so
/// the check enforces the bump the new version implies. A check-input change
/// only has to prove the semver tooling still runs, so it assumes `major`:
/// an unreleased break already on the target branch is the next release's
/// decision, not this change's. It also skips packaging: at an unchanged
/// version, Cargo verifies each tarball against the sibling crates already
/// on crates.io instead of the workspace's, which fails for API added since
/// that release.
///
/// # Errors
///
/// Returns an error when Git fails, when either manifest has no
/// `[workspace.package].version`, or when the output cannot be written.
pub(crate) fn run(options: &Options) -> Result<(), String> {
    let fork = git(&[
        "merge-base",
        "HEAD",
        &format!("{}^{{commit}}", options.base),
    ])?;
    let base_manifest = git(&["show", &format!("{}:Cargo.toml", fork.trim())])?;
    let root = PathBuf::from(git(&["rev-parse", "--show-toplevel"])?.trim_end_matches('\n'));
    let files = changed_files(fork.trim())?;
    let head_manifest = fs::read_to_string(root.join("Cargo.toml"))
        .map_err(|error| format!("Could not read the workspace Cargo.toml: {error}"))?;
    let decision = Decision::new(
        &workspace_version(&base_manifest)?,
        &workspace_version(&head_manifest)?,
        &files,
    );
    info!("{}", decision.reason());

    OpenOptions::new()
        .create(true)
        .append(true)
        .open(&options.output)
        .and_then(|mut output| {
            writeln!(
                output,
                "run={}\npackage={}\nrelease-type={}",
                decision.runs(),
                decision.packages(),
                decision.release_type()
            )
        })
        .map_err(|error| format!("Could not write {}: {error}", options.output.display()))
}

/// Why the release checks run or are skipped.
#[derive(Debug, PartialEq)]
enum Decision {
    /// The change edits files the checks depend on.
    InputsChanged(Vec<PathBuf>),
    /// Neither the version nor a check input changed.
    Unchanged,
    /// The change moves the workspace version, as release preparation does.
    VersionChanged { from: String, to: String },
}

impl Decision {
    /// Classifies a change by its workspace versions and changed files.
    fn new(base_version: &str, head_version: &str, files: &[PathBuf]) -> Self {
        if base_version != head_version {
            return Self::VersionChanged {
                from: base_version.to_string(),
                to: head_version.to_string(),
            };
        }
        let inputs = files
            .iter()
            .filter(|path| CHECK_INPUTS.iter().any(|input| Path::new(input) == *path))
            .cloned()
            .collect::<Vec<_>>();
        if inputs.is_empty() {
            return Self::Unchanged;
        }

        Self::InputsChanged(inputs)
    }

    /// Returns whether the release checks run.
    fn runs(&self) -> bool {
        !matches!(self, Self::Unchanged)
    }

    /// Returns whether to package and verify the crates, which needs a
    /// version crates.io does not hold yet.
    fn packages(&self) -> bool {
        matches!(self, Self::VersionChanged { .. })
    }

    /// Returns the release type the semver check assumes, or an empty string
    /// to derive it from the workspace version.
    fn release_type(&self) -> &'static str {
        match self {
            Self::InputsChanged(_) => "major",
            Self::Unchanged | Self::VersionChanged { .. } => "",
        }
    }

    /// Describes the decision for the job log.
    fn reason(&self) -> String {
        match self {
            Self::InputsChanged(paths) => format!(
                "Release checks run: their inputs changed: {}",
                paths
                    .iter()
                    .map(|path| path.display().to_string())
                    .collect::<Vec<_>>()
                    .join(", ")
            ),
            Self::Unchanged => "Release checks skipped: the workspace version and their inputs \
                                are unchanged"
                .to_string(),
            Self::VersionChanged { from, to } => {
                format!("Release checks run: the workspace version moves from {from} to {to}")
            }
        }
    }
}

/// Returns the paths, relative to the repository root, that differ from the
/// fork point `fork` in the working tree, including staged and deleted paths,
/// plus the untracked files that are not ignored. It is the net difference, so
/// a path changed and then restored does not count.
fn changed_files(fork: &str) -> Result<Vec<PathBuf>, String> {
    let changed = git(&[
        "diff",
        "--no-ext-diff",
        "--no-renames",
        "--name-only",
        "-z",
        fork,
        "--",
    ])?;
    let untracked = git(&[
        "ls-files",
        "--others",
        "--exclude-standard",
        "--full-name",
        "-z",
        "--",
        ":/",
    ])?;

    Ok(changed
        .split('\0')
        .chain(untracked.split('\0'))
        .filter(|path| !path.is_empty())
        .map(PathBuf::from)
        .collect())
}

/// Reads `[workspace.package].version` from a workspace manifest.
fn workspace_version(manifest: &str) -> Result<String, String> {
    let manifest = manifest
        .parse::<toml::Table>()
        .map_err(|error| format!("Could not parse the workspace Cargo.toml: {error}"))?;

    manifest
        .get("workspace")
        .and_then(|workspace| workspace.get("package"))
        .and_then(|package| package.get("version"))
        .and_then(toml::Value::as_str)
        .map(str::to_string)
        .ok_or_else(|| "The workspace Cargo.toml has no [workspace.package].version".to_string())
}

/// Runs Git and returns its standard output.
fn git(arguments: &[&str]) -> Result<String, String> {
    let output = Command::new("git")
        .args(arguments)
        .output()
        .map_err(|error| format!("Could not execute git: {error}"))?;
    if !output.status.success() {
        return Err(format!(
            "git {} failed: {}",
            arguments.join(" "),
            String::from_utf8_lossy(&output.stderr).trim()
        ));
    }

    Ok(String::from_utf8_lossy(&output.stdout).into_owned())
}

#[cfg(test)]
#[path = "release_gate_test.rs"]
mod tests;
