//! What a caller decides about its workspace.

use std::collections::BTreeSet;
use std::path::PathBuf;

/// The workspace-specific half of the instruction check.
///
/// Every path but `second_root` is relative to the root the check runs in,
/// with `/` separators.
#[derive(Clone, Debug, Default)]
pub struct Policy {
    /// Markdown files checked besides the `AGENTS.md` guides, each named in
    /// full, such as a contributing guide.
    pub documents: Vec<PathBuf>,
    /// Root file names whose mention in inline code must exist, such as
    /// `INDEX.md`.
    pub files: Vec<String>,
    /// The hook names that a `prek run <hook>` mention may use.
    pub hooks: BTreeSet<String>,
    /// Directories whose every `.md` file is checked, such as a folder of
    /// skills, whatever the file's name.
    pub markdown_directories: Vec<PathBuf>,
    /// Path prefixes, each ending in `/`, whose mention in inline code must
    /// exist, such as `guide/`.
    pub prefixes: Vec<String>,
    /// Another checkout against which a verified inline-code path may resolve
    /// when it does not exist below the root, for a repository whose
    /// instructions name files of a companion repository. Links never resolve
    /// against it. It is used as given: an absolute path, or one relative to
    /// the current directory.
    pub second_root: Option<PathBuf>,
}
