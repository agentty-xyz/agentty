//! The filesystem operations the check uses, behind a boundary the tests
//! replace.

use std::io;
use std::path::{Path, PathBuf};

/// External operations used by instruction validation.
#[cfg_attr(test, mockall::automock)]
pub(crate) trait Host {
    fn read(&self, path: &Path) -> io::Result<String>;
    fn inspect(&self, path: &Path) -> io::Result<Option<Entry>>;
    fn canonicalize(&self, path: &Path) -> io::Result<PathBuf>;
}

/// Entry kinds needed to distinguish guides from their aliases and deleted
/// files.
#[derive(Debug, PartialEq)]
pub(crate) enum Entry {
    File,
    Symlink(PathBuf),
    Other,
}

/// Host adapter over the real filesystem.
pub(crate) struct FsHost;

impl FsHost {
    /// Returns whether an error means the path does not exist.
    pub(crate) fn is_missing(error: &io::Error) -> bool {
        matches!(
            error.kind(),
            io::ErrorKind::NotFound | io::ErrorKind::NotADirectory
        )
    }
}

impl Host for FsHost {
    fn read(&self, path: &Path) -> io::Result<String> {
        std::fs::read_to_string(path)
    }

    fn inspect(&self, path: &Path) -> io::Result<Option<Entry>> {
        match std::fs::symlink_metadata(path) {
            Ok(metadata) if metadata.is_symlink() => {
                std::fs::read_link(path).map(|target| Some(Entry::Symlink(target)))
            }
            Ok(metadata) if metadata.is_file() => Ok(Some(Entry::File)),
            Ok(_) => Ok(Some(Entry::Other)),
            Err(error) if Self::is_missing(&error) => Ok(None),
            Err(error) => Err(error),
        }
    }

    fn canonicalize(&self, path: &Path) -> io::Result<PathBuf> {
        std::fs::canonicalize(path)
    }
}

#[cfg(test)]
#[path = "host_test.rs"]
mod tests;
