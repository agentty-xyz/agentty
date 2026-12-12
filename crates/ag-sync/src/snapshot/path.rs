//! Path resolution inside a snapshot. Every path a model gives is untrusted:
//! it must be relative and made only of plain names, no component may be a
//! symbolic link or `.git`, and the canonical form of what it names must lie
//! inside the snapshot's root.

use std::fs::{self, Metadata};
use std::path::{Component, Path, PathBuf};

use crate::planner::tool::ReadFailure;

/// The one directory a snapshot holds that no tool reads.
pub(super) const GIT_DIRECTORY: &str = ".git";

/// A path that passed every check.
pub(super) struct Resolved {
    /// What the path's last component is: not a symbolic link.
    pub(super) metadata: Metadata,
    /// The path below the root.
    pub(super) path: PathBuf,
    /// The path as the model reads it: names joined by `/`, empty for the
    /// root.
    pub(super) relative: String,
}

/// Returns the path `given` names below `root`, which must be canonical.
/// `""` and `.` name the root, and one trailing `/` is ignored. `.git` is
/// refused in any letter case, because a case-insensitive file system serves
/// it under each of them.
///
/// # Errors
///
/// Returns a rejected [`ReadFailure`] when the path is absolute, holds `..`,
/// `.`, an empty name, a backslash, or a NUL byte, names `.git`, goes through
/// a symbolic link, does not exist, or leaves `root`.
pub(super) fn resolve(root: &Path, given: &str) -> Result<Resolved, ReadFailure> {
    if given.starts_with('/') || Path::new(given).is_absolute() {
        return Err(ReadFailure::rejected(
            "the path must be relative to the repository root",
        ));
    }
    let trimmed = given.strip_suffix('/').unwrap_or(given);
    let names: Vec<&str> = if matches!(trimmed, "" | ".") {
        Vec::new()
    } else {
        trimmed.split('/').collect()
    };
    for name in &names {
        if !is_plain_name(name) {
            return Err(ReadFailure::rejected(
                "the path may hold only plain names: no `.`, `..`, empty name, backslash, or NUL",
            ));
        }
        if name.eq_ignore_ascii_case(GIT_DIRECTORY) {
            return Err(ReadFailure::rejected(
                "`.git` is not one of the repository's files",
            ));
        }
    }

    let relative = names.join("/");
    let mut path = root.to_path_buf();
    let mut metadata = fs::symlink_metadata(&path).ok();
    for name in &names {
        path.push(name);
        metadata = fs::symlink_metadata(&path).ok();
        match &metadata {
            Some(found) if found.is_symlink() => {
                return Err(ReadFailure::rejected(
                    "the path goes through a symbolic link, which is not followed",
                ));
            }
            Some(_) => {}
            None => return Err(not_found(&relative)),
        }
    }

    let inside = path
        .canonicalize()
        .ok()
        .filter(|canonical| canonical.starts_with(root));
    let Some((metadata, _)) = metadata.zip(inside) else {
        return Err(not_found(&relative));
    };

    Ok(Resolved {
        metadata,
        path,
        relative,
    })
}

/// Returns whether `name` is one plain name: neither `.` nor `..`, and with
/// no separator, prefix, or NUL byte.
fn is_plain_name(name: &str) -> bool {
    let mut components = Path::new(name).components();

    !name.contains(['\\', '\0'])
        && matches!(components.next(), Some(Component::Normal(_)))
        && components.next().is_none()
}

/// Returns the refusal of a path that names nothing the tools may read.
fn not_found(relative: &str) -> ReadFailure {
    ReadFailure::rejected(format!(
        "no such file or directory in the repository: {relative}"
    ))
}

#[cfg(test)]
#[path = "path_test.rs"]
mod tests;
