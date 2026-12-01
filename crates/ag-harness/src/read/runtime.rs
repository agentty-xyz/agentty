//! `ReadTool`, the bounded built-in repository inspector, and its read
//! limits.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use super::command::{LocalRepositoryCommandRunner, RepositoryCommandRunner};
use super::{InspectionError, ReadError, ReadOutput, ResultFits};
use crate::ComparisonBase;
use crate::file_system::FileSystem;
use crate::tool::{ReadAction, ReadArguments, ReadSide};

pub(super) const DEFAULT_RESULT_LINES: u64 = 200;
pub(super) const MAX_READ_BYTES: usize = 50 * 1024;
pub(super) const MAX_READ_LINES: u64 = 2_000;
pub(super) const MAX_SCAN_BYTES: usize = 8 * 1024 * 1024;
pub(super) const MAX_UNTRACKED_DIFF_FILES: usize = 100;

/// Bounded built-in repository inspector.
pub(crate) struct ReadTool {
    pub(super) comparison_base: Option<ComparisonBase>,
    pub(super) command_runner: Arc<dyn RepositoryCommandRunner>,
    pub(super) file_system: Arc<dyn FileSystem>,
    pub(super) repository_root: PathBuf,
}

impl ReadTool {
    /// Creates a repository reader backed by an injected filesystem.
    pub(crate) fn with_git(
        file_system: Arc<dyn FileSystem>,
        repository_root: PathBuf,
        git_executable: PathBuf,
        comparison_base: Option<ComparisonBase>,
    ) -> Self {
        Self {
            comparison_base,
            command_runner: Arc::new(LocalRepositoryCommandRunner::new(git_executable)),
            file_system,
            repository_root,
        }
    }

    pub(crate) async fn execute(&self, arguments: &ReadArguments) -> Result<ReadOutput, ReadError> {
        self.execute_file(arguments, arguments.path()).await
    }

    /// Returns the absolute `path` relative to this reader's repository
    /// root, as [`repository_relative_path`] resolves it.
    ///
    /// # Errors
    /// Returns the errors of [`repository_relative_path`].
    pub(crate) async fn repository_relative_path(
        &self,
        path: &str,
    ) -> Result<Option<String>, ReadError> {
        repository_relative_path(self.file_system.as_ref(), &self.repository_root, path).await
    }

    /// Runs one read action and returns its result, bounded to what `fits`
    /// accepts, with its summary.
    pub(crate) async fn execute_inspection(
        &self,
        arguments: &ReadArguments,
        fits: ResultFits<'_>,
    ) -> Result<(String, String), InspectionError> {
        match arguments.action() {
            ReadAction::Diff => self.diff(arguments, fits).await,
            ReadAction::File => {
                let output = self.execute_file(arguments, arguments.path()).await?;
                let summary = output.path().to_string();
                let (result, _) = output.to_tool_result_within(fits)?;

                Ok((result, summary))
            }
            ReadAction::List => self.list(arguments, fits).await,
            ReadAction::Search => {
                self.search(arguments, arguments.query().unwrap_or_default(), fits)
                    .await
            }
            ReadAction::Show => {
                self.show(
                    arguments,
                    arguments.path(),
                    arguments.side().unwrap_or(ReadSide::Head),
                    fits,
                )
                .await
            }
        }
    }
}

/// Returns the absolute `path` relative to `repository_root`: `None` for
/// the root itself, or for `/` alone, which models send to mean it, else
/// the components beneath the root, joined by `/`. A path matches the root
/// as configured or canonicalized, compared lexically, so it is not
/// resolved through symbolic links; callers validate and contain the
/// returned path like any other.
///
/// # Errors
/// Returns [`ReadError::OutsideRepository`] for a path outside the root,
/// or [`ReadError::RepositoryRoot`] when the root cannot be resolved.
pub(crate) async fn repository_relative_path(
    file_system: &dyn FileSystem,
    repository_root: &Path,
    path: &str,
) -> Result<Option<String>, ReadError> {
    if path.chars().all(|character| character == '/') {
        return Ok(None);
    }
    let root = file_system
        .canonicalize(repository_root)
        .await
        .map_err(|source| ReadError::RepositoryRoot { source })?;
    let requested = Path::new(path);
    let remainder = [repository_root, root.as_path()]
        .into_iter()
        .find_map(|base| requested.strip_prefix(base).ok())
        .ok_or_else(|| ReadError::OutsideRepository {
            path: path.to_string(),
        })?;
    let components = remainder
        .components()
        .map(|component| component.as_os_str().to_string_lossy())
        .collect::<Vec<_>>();

    Ok((!components.is_empty()).then(|| components.join("/")))
}
