//! What the collector reads from the filesystem. Nothing here writes, and an
//! entry that cannot be read counts as absent. The reads go to the real disk
//! and not through [`Host`](crate::Host): the worktrees they read are the
//! ones real Git made, in a caller's tests too.

use std::fs;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

/// Returns whether `path` is a directory, not a link to one.
pub(crate) fn is_directory(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok_and(|metadata| metadata.is_dir())
}

/// Returns the entries of `directory`, sorted.
pub(crate) fn entries(directory: &Path) -> Vec<PathBuf> {
    let mut entries: Vec<PathBuf> = fs::read_dir(directory)
        .into_iter()
        .flatten()
        .flatten()
        .map(|entry| entry.path())
        .collect();
    entries.sort();

    entries
}

/// Returns the newest modification time among `files` and the directories
/// from `directory` down to `depth` levels below it.
pub(crate) fn newest_change(
    files: &[PathBuf],
    directory: &Path,
    depth: usize,
) -> Option<SystemTime> {
    let mut paths = files.to_vec();
    directories(directory, depth, &mut paths);

    paths
        .iter()
        .filter_map(|path| fs::symlink_metadata(path).ok()?.modified().ok())
        .max()
}

/// Appends `directory` and the directories up to `depth` levels below it.
fn directories(directory: &Path, depth: usize, found: &mut Vec<PathBuf>) {
    if !is_directory(directory) {
        return;
    }
    found.push(directory.to_path_buf());
    if depth > 0 {
        for entry in entries(directory) {
            directories(&entry, depth - 1, found);
        }
    }
}

#[cfg(test)]
#[path = "disk_test.rs"]
mod tests;
