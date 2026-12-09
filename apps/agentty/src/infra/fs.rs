//! Filesystem boundary used by app orchestration workflows.

use std::future::Future;
use std::path::PathBuf;
use std::pin::Pin;

use tokio::io::AsyncReadExt;

/// Boxed async result used by [`FsClient`] trait methods.
pub type FsFuture<T> = Pin<Box<dyn Future<Output = T> + Send>>;

/// Typed error returned by filesystem infrastructure operations.
///
/// Wraps I/O failures so callers can distinguish filesystem errors without
/// parsing opaque strings.
#[derive(Debug, thiserror::Error)]
pub enum FsError {
    /// A filesystem or file I/O operation failed.
    #[error("{0}")]
    Io(#[from] std::io::Error),
}

/// What a directory takes on disk, as [`FsClient::directory_size`] counted
/// it.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct DirectorySize {
    /// Bytes of the regular files counted.
    pub bytes: u64,
    /// Whether a directory it walked holds a bare Git repository: a `HEAD`
    /// file beside `objects` and `refs` directories.
    pub holds_repository: bool,
    /// Whether counting stopped early, at its entry bound or at an entry it
    /// could not read, so the directory takes at least `bytes`.
    pub is_lower_bound: bool,
}

/// Async filesystem boundary used by app-layer workflows.
///
/// Production uses [`RealFsClient`], while tests can inject
/// `MockFsClient` to avoid mutating the real filesystem.
#[cfg_attr(test, mockall::automock)]
pub trait FsClient: Send + Sync {
    /// Reclaims registered stale agent archives in immediate child worktrees
    /// of the trusted, repository-external managed-worktree `root`.
    ///
    /// # Errors
    /// Returns an error when recovery cannot inspect or remove an archive.
    fn cleanup_agent_artifacts(&self, root: PathBuf) -> FsFuture<Result<(), FsError>>;

    /// Recursively creates `path` and its missing parents.
    ///
    /// # Errors
    /// Returns an error when filesystem creation fails.
    fn create_dir_all(&self, path: PathBuf) -> FsFuture<Result<(), FsError>>;

    /// Recursively removes `path` and its contents.
    ///
    /// # Errors
    /// Returns an error when filesystem removal fails.
    fn remove_dir_all(&self, path: PathBuf) -> FsFuture<Result<(), FsError>>;

    /// Removes one empty directory at `path`.
    ///
    /// Fails with [`std::io::ErrorKind::DirectoryNotEmpty`] when the directory
    /// still contains entries, allowing callers to safely prune shared
    /// directories only when no sibling files remain.
    ///
    /// # Errors
    /// Returns an error when filesystem removal fails for any reason,
    /// including the directory still being non-empty.
    fn remove_dir(&self, path: PathBuf) -> FsFuture<Result<(), FsError>>;

    /// Reads one file into bytes without blocking the async runtime.
    ///
    /// # Errors
    /// Returns an error when file read fails.
    fn read_file(&self, path: PathBuf) -> FsFuture<Result<Vec<u8>, FsError>>;

    /// Reads at most `max_bytes` bytes from the start of a file.
    ///
    /// Longer files yield only their prefix. Callers can read one extra byte
    /// beyond their size limit to detect oversized input without loading it.
    ///
    /// # Errors
    /// Returns an error when opening or reading the file fails.
    fn read_file_prefix(&self, path: PathBuf, max_bytes: u64)
    -> FsFuture<Result<Vec<u8>, FsError>>;

    /// Writes one byte buffer to `path`, replacing any existing file.
    ///
    /// # Errors
    /// Returns an error when file creation or write fails.
    fn write_file(&self, path: PathBuf, contents: Vec<u8>) -> FsFuture<Result<(), FsError>>;

    /// Removes one file from disk.
    ///
    /// Missing files are treated as a successful no-op.
    ///
    /// # Errors
    /// Returns an error when filesystem removal fails for any reason other
    /// than the file already being absent.
    fn remove_file(&self, path: PathBuf) -> FsFuture<Result<(), FsError>>;

    /// Resolves `path` to its canonical absolute filesystem location.
    ///
    /// # Errors
    /// Returns an error when path resolution fails.
    fn canonicalize(&self, path: PathBuf) -> FsFuture<Result<PathBuf, FsError>>;

    /// Returns the bytes an unprivileged process can still write on the
    /// volume holding `path`.
    ///
    /// # Errors
    /// Returns an error when the volume cannot be inspected, such as for a
    /// missing path.
    fn available_space(&self, path: PathBuf) -> FsFuture<Result<u64, FsError>>;

    /// Counts the bytes of the regular files under the directory `path` on
    /// a blocking thread, visiting at most `max_entries` entries. Symbolic
    /// links count as nothing and are never followed, so nothing outside
    /// `path` is counted; a link at `path` itself counts nothing.
    ///
    /// # Errors
    /// Returns an error when `path` cannot be inspected, such as when it is
    /// missing.
    fn directory_size(
        &self,
        path: PathBuf,
        max_entries: usize,
    ) -> FsFuture<Result<DirectorySize, FsError>>;

    /// Returns whether `path` currently resolves to an existing filesystem
    /// entry of any kind.
    fn exists(&self, path: PathBuf) -> bool;

    /// Returns whether `path` currently resolves to an existing directory.
    fn is_dir(&self, path: PathBuf) -> bool;

    /// Returns whether `path` currently resolves to an existing regular file.
    fn is_file(&self, path: PathBuf) -> bool;

    /// Returns whether the entry at `path` is itself a symbolic link, without
    /// following it.
    fn is_symlink(&self, path: PathBuf) -> bool;
}

/// Production [`FsClient`] implementation backed by real filesystem calls.
pub struct RealFsClient;

impl FsClient for RealFsClient {
    fn cleanup_agent_artifacts(&self, root: PathBuf) -> FsFuture<Result<(), FsError>> {
        Box::pin(async move {
            tokio::task::spawn_blocking(move || {
                let entries = match std::fs::read_dir(root) {
                    Ok(entries) => entries,
                    Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
                    Err(error) => return Err(FsError::from(error)),
                };
                for entry in entries {
                    let entry = entry?;
                    if entry.file_type()?.is_dir() {
                        ag_worker::cleanup_session_worktree_artifacts(&entry.path())
                            .map_err(std::io::Error::other)?;
                    }
                }

                Ok(())
            })
            .await
            .map_err(std::io::Error::other)?
        })
    }

    fn create_dir_all(&self, path: PathBuf) -> FsFuture<Result<(), FsError>> {
        Box::pin(async move { tokio::fs::create_dir_all(path).await.map_err(FsError::from) })
    }

    fn remove_dir_all(&self, path: PathBuf) -> FsFuture<Result<(), FsError>> {
        Box::pin(async move { tokio::fs::remove_dir_all(path).await.map_err(FsError::from) })
    }

    fn remove_dir(&self, path: PathBuf) -> FsFuture<Result<(), FsError>> {
        Box::pin(async move { tokio::fs::remove_dir(path).await.map_err(FsError::from) })
    }

    fn read_file(&self, path: PathBuf) -> FsFuture<Result<Vec<u8>, FsError>> {
        Box::pin(async move { tokio::fs::read(path).await.map_err(FsError::from) })
    }

    fn read_file_prefix(
        &self,
        path: PathBuf,
        max_bytes: u64,
    ) -> FsFuture<Result<Vec<u8>, FsError>> {
        Box::pin(async move {
            let file = tokio::fs::File::open(path).await?;
            let mut bytes = Vec::new();
            file.take(max_bytes).read_to_end(&mut bytes).await?;

            Ok(bytes)
        })
    }

    fn write_file(&self, path: PathBuf, contents: Vec<u8>) -> FsFuture<Result<(), FsError>> {
        Box::pin(async move {
            tokio::fs::write(path, contents)
                .await
                .map_err(FsError::from)
        })
    }

    fn remove_file(&self, path: PathBuf) -> FsFuture<Result<(), FsError>> {
        Box::pin(async move {
            match tokio::fs::remove_file(path).await {
                Ok(()) => Ok(()),
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
                Err(error) => Err(FsError::from(error)),
            }
        })
    }

    fn canonicalize(&self, path: PathBuf) -> FsFuture<Result<PathBuf, FsError>> {
        Box::pin(async move { tokio::fs::canonicalize(path).await.map_err(FsError::from) })
    }

    fn available_space(&self, path: PathBuf) -> FsFuture<Result<u64, FsError>> {
        Box::pin(async move {
            tokio::task::spawn_blocking(move || available_bytes(&path))
                .await
                .map_err(std::io::Error::other)
                .flatten()
                .map_err(FsError::from)
        })
    }

    fn directory_size(
        &self,
        path: PathBuf,
        max_entries: usize,
    ) -> FsFuture<Result<DirectorySize, FsError>> {
        Box::pin(async move {
            tokio::task::spawn_blocking(move || directory_size_sync(&path, max_entries))
                .await
                .map_err(std::io::Error::other)
                .flatten()
                .map_err(FsError::from)
        })
    }

    fn exists(&self, path: PathBuf) -> bool {
        path.exists()
    }

    fn is_dir(&self, path: PathBuf) -> bool {
        path.is_dir()
    }

    fn is_file(&self, path: PathBuf) -> bool {
        path.is_file()
    }

    fn is_symlink(&self, path: PathBuf) -> bool {
        path.is_symlink()
    }
}

/// See [`FsClient::directory_size`]; walks on the calling thread.
fn directory_size_sync(
    path: &std::path::Path,
    max_entries: usize,
) -> std::io::Result<DirectorySize> {
    let mut size = DirectorySize::default();
    if !std::fs::symlink_metadata(path)?.is_dir() {
        return Ok(size);
    }
    let mut pending = vec![path.to_path_buf()];
    let mut visited = 0_usize;
    while let Some(directory) = pending.pop() {
        let Ok(entries) = std::fs::read_dir(&directory) else {
            size.is_lower_bound = true;

            continue;
        };
        let mut repository_parts = [false; 3];
        for entry in entries {
            if visited >= max_entries {
                size.is_lower_bound = true;

                return Ok(size);
            }
            visited += 1;
            // `DirEntry::metadata` does not follow a link.
            let entry = entry.and_then(|entry| Ok((entry.path(), entry.metadata()?)));
            size.is_lower_bound |= entry.is_err();
            match entry {
                Ok((child, metadata)) if metadata.is_dir() => {
                    repository_parts[1] |= child.ends_with("objects");
                    repository_parts[2] |= child.ends_with("refs");
                    pending.push(child);
                }
                Ok((child, metadata)) if metadata.is_file() => {
                    repository_parts[0] |= child.ends_with("HEAD");
                    size.bytes = size.bytes.saturating_add(metadata.len());
                }
                _ => {}
            }
        }
        size.holds_repository |= repository_parts.iter().all(|part| *part);
    }

    Ok(size)
}

/// Bytes an unprivileged process can still write on the volume of `path`.
///
/// Apple's `statvfs` reports block counts in 32 bits, which understates a
/// large volume, so Apple targets read the 64-bit counts of `statfs`.
#[cfg(target_vendor = "apple")]
fn available_bytes(path: &std::path::Path) -> std::io::Result<u64> {
    let stats = rustix::fs::statfs(path)?;

    Ok(stats.f_bavail.saturating_mul(u64::from(stats.f_bsize)))
}

/// Bytes an unprivileged process can still write on the volume of `path`.
#[cfg(not(target_vendor = "apple"))]
fn available_bytes(path: &std::path::Path) -> std::io::Result<u64> {
    let stats = rustix::fs::statvfs(path)?;

    Ok(stats.f_bavail.saturating_mul(stats.f_frsize))
}

#[cfg(test)]
#[path = "fs_test.rs"]
mod tests;
