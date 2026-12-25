//! The workspace crates that one package builds from, as Cargo reports them.

use std::collections::{BTreeSet, HashMap};
use std::error::Error;
use std::path::{Path, PathBuf};
use std::process::Command;

use serde_json::Value as Json;

/// Returns the directories, relative to `root`, of `package` and the workspace
/// crates it builds from through normal and build dependencies, optional ones
/// included. With `with_dev`, the package's own dev dependencies count too.
pub(crate) fn directories(
    root: &Path,
    package: &str,
    with_dev: bool,
) -> Result<BTreeSet<PathBuf>, Box<dyn Error>> {
    let cargo = std::env::var_os("CARGO").unwrap_or_else(|| "cargo".into());
    let output = Command::new(cargo)
        .args(["metadata", "--locked", "--no-deps", "--format-version", "1"])
        .current_dir(root)
        .output()?;
    if !output.status.success() {
        return Err(String::from_utf8_lossy(&output.stderr).into_owned().into());
    }
    let metadata: Json = serde_json::from_slice(&output.stdout)?;
    let packages = metadata["packages"]
        .as_array()
        .ok_or("packages")?
        .iter()
        .map(|package| Ok((package["name"].as_str().ok_or("package name")?, package)))
        .collect::<Result<HashMap<_, _>, Box<dyn Error>>>()?;
    let mut pending = vec![(package, with_dev)];
    let mut seen = BTreeSet::new();
    let mut directories = BTreeSet::new();
    while let Some((name, follows_dev)) = pending.pop() {
        if !seen.insert(name) {
            continue;
        }
        let package = packages.get(name).ok_or("workspace package")?;
        let manifest = PathBuf::from(package["manifest_path"].as_str().ok_or("manifest path")?);
        let directory = manifest.parent().ok_or("package directory")?;
        directories.insert(directory.canonicalize()?.strip_prefix(root)?.to_path_buf());
        for dependency in package["dependencies"].as_array().ok_or("dependencies")? {
            let is_dev = dependency["kind"].as_str() == Some("dev");
            if dependency["path"].is_null() || (is_dev && !follows_dev) {
                continue;
            }
            pending.push((dependency["name"].as_str().ok_or("dependency name")?, false));
        }
    }

    Ok(directories)
}
