//! Interpretation of Cargo's install record and cargo-binstall's manifest for
//! the background updater.

use std::path::{Path, PathBuf};

use semver::Version;
use serde_json::Value;

/// Crate and executable name Cargo records for Agentty.
const APP_NAME: &str = "agentty";

/// Registry sources of the crates.io index that Cargo records, as the
/// git-based and the sparse protocol write them.
const CRATES_IO_SOURCES: [&str; 2] = [
    "registry+https://github.com/rust-lang/crates.io-index",
    "sparse+https://index.crates.io/",
];

/// Cargo's record of installed binaries below an install root.
const CARGO_RECORD: &str = ".crates2.json";

/// cargo-binstall's manifest of installed crates below its Cargo home.
const BINSTALL_MANIFEST: &str = "binstall/crates-v1.json";

/// A crates.io install of Agentty proven to own the running binary.
#[derive(Debug, Eq, PartialEq)]
pub(crate) struct CargoInstall {
    binstall: bool,
    root: PathBuf,
}

impl CargoInstall {
    /// Returns the install that owns `executable`, a canonical path, when
    /// Cargo's install record below its root lists a crates.io install of
    /// Agentty that provides the binary.
    ///
    /// The binary must be `bin/agentty` below the root, and `.crates2.json`
    /// there must list `agentty` from the crates.io registry, with the
    /// running version or a newer one, and `agentty` among its binaries.
    /// Installs from a path, a git repository, or another registry are not
    /// owned by crates.io, and an older recorded version means something
    /// else replaced the binary. cargo-binstall writes the same record and
    /// also keeps `binstall/crates-v1.json` below the root when the root is
    /// its Cargo home; a listing there selects it as the installer.
    pub(crate) fn for_update(
        executable: &Path,
        read_file: impl Fn(&Path) -> Option<Vec<u8>>,
    ) -> Option<Self> {
        if executable.file_name()? != APP_NAME {
            return None;
        }
        let bin = executable.parent()?;
        if bin.file_name()? != "bin" {
            return None;
        }
        let root = bin.parent()?;
        let record = serde_json::from_slice::<Value>(&read_file(&root.join(CARGO_RECORD))?).ok()?;
        if !record["installs"]
            .as_object()?
            .iter()
            .any(|(package, metadata)| {
                Self::is_current_crates_io_install(package)
                    && Self::lists_app_binary(&metadata["bins"])
            })
        {
            return None;
        }
        let binstall = read_file(&root.join(BINSTALL_MANIFEST))
            .is_some_and(|contents| Self::manifest_lists_app(&contents));

        Some(Self {
            binstall,
            root: root.to_path_buf(),
        })
    }

    /// Returns whether cargo-binstall, not `cargo install`, installed Agentty.
    pub(crate) fn is_binstall(&self) -> bool {
        self.binstall
    }

    /// Returns the install root, which contains `bin/agentty`.
    pub(crate) fn root(&self) -> &Path {
        &self.root
    }

    /// Returns whether a record key such as
    /// `agentty 1.2.3 (registry+https://...)` names a crates.io install of
    /// Agentty no older than the running version.
    fn is_current_crates_io_install(package: &str) -> bool {
        let mut parts = package.splitn(3, ' ');
        let (Some(name), Some(version), Some(source)) = (parts.next(), parts.next(), parts.next())
        else {
            return false;
        };
        let installed = Version::parse(version);
        let running = Version::parse(env!("CARGO_PKG_VERSION"));

        name == APP_NAME
            && source
                .strip_prefix('(')
                .and_then(|source| source.strip_suffix(')'))
                .is_some_and(|source| CRATES_IO_SOURCES.contains(&source))
            && matches!((installed, running), (Ok(installed), Ok(running)) if installed >= running)
    }

    /// Returns whether a record's `bins` array names the Agentty executable.
    fn lists_app_binary(bins: &Value) -> bool {
        bins.as_array()
            .is_some_and(|bins| bins.iter().any(|bin| bin == APP_NAME))
    }

    /// Returns whether cargo-binstall's manifest, a series of concatenated
    /// JSON objects, records an Agentty install.
    fn manifest_lists_app(contents: &[u8]) -> bool {
        serde_json::Deserializer::from_slice(contents)
            .into_iter::<Value>()
            .map_while(Result::ok)
            .any(|entry| entry["name"] == APP_NAME && Self::lists_app_binary(&entry["bins"]))
    }
}

#[cfg(test)]
#[path = "cargo_install_test.rs"]
mod tests;
