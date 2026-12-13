//! Current text of small changed files, carried in the shared prompt of a
//! review whose diff fits one discovery batch, so its passes need not read
//! those files before they start.

use std::collections::BTreeSet;
use std::path::Path;

use ag_git::DiffFile;
use askama::Template;

use super::diff_prompt::PROMPT_BUDGET;
use crate::infra::fs::FsClient;

/// Largest changed file whose text the prompt carries, about 400 lines of
/// code. A longer file is usually inspected only in part, so carrying all
/// of it costs more than the reads it saves.
pub(super) const MAX_FILE_BYTES: usize = 16_384;

/// Most changed-file entries, with their labels and fences, one prompt
/// carries: two fifths of [`PROMPT_BUDGET`], leaving the rest for the
/// instructions, criteria, history, and diff of a review that still fits one
/// discovery batch.
pub(super) const MAX_TOTAL_BYTES: usize = 24_576;

/// Room below which no further changed file is read: a few lines of code.
pub(super) const MIN_FILE_ROOM: usize = 256;

/// Room a shared prompt carrying changed files leaves within
/// [`PROMPT_BUDGET`] for the longest text a pass appends after it: the
/// reduce trailer, the single-batch guidance, or the cross-file overview and
/// its instruction.
pub(super) const PASS_INSTRUCTION_ROOM: usize = 4_096;

/// Dependency lock files whose names have no `.lock` extension.
const LOCK_FILES: [&str; 4] = [
    "go.sum",
    "npm-shrinkwrap.json",
    "package-lock.json",
    "pnpm-lock.yaml",
];

/// Markers that code generators write near the top of their output.
const GENERATED_MARKERS: [&str; 2] = ["@generated", "DO NOT EDIT"];

/// Askama view model for the changed-file section of the review prompt.
#[derive(Template)]
#[template(path = "review_changed_files_prompt.md", escape = "none")]
struct ChangedFilesTemplate<'a> {
    /// Each file's JSON-encoded path and fenced text.
    files: &'a str,
}

/// Renders the review prompt section holding the current text of the
/// changed files in `diff`, read from the worktree `folder`, ending with a
/// blank line, or an empty string when none qualifies. The section takes at
/// most `space` bytes, and its files at most [`MAX_TOTAL_BYTES`]; files keep
/// diff order, and reading stops once less than [`MIN_FILE_ROOM`] is left.
/// Files without hunks, deleted files, symbolic links, lock files, files
/// resolving outside `folder`, and files that are unreadable, larger than
/// [`MAX_FILE_BYTES`] or the space left, binary, non-UTF-8, or generated are
/// left out.
pub(super) async fn section(fs: &dyn FsClient, folder: &Path, diff: &str, space: usize) -> String {
    let frame = ChangedFilesTemplate { files: "" }
        .render()
        .map_or(usize::MAX, |frame| frame.trim_end().len() + 2);
    let mut remaining = space.saturating_sub(frame).min(MAX_TOTAL_BYTES);
    if remaining < MIN_FILE_ROOM {
        return String::new();
    }
    let mut candidates = BTreeSet::new();
    let paths: Vec<String> = DiffFile::parse(diff)
        .into_iter()
        .filter(changed_text)
        .map(|file| file.new_path)
        .filter(|path| candidates.insert(path.clone()))
        .collect();
    if paths.is_empty() {
        return String::new();
    }
    let Ok(root) = fs.canonicalize(folder.to_path_buf()).await else {
        return String::new();
    };
    let mut entries = Vec::new();
    for path in paths {
        if remaining < MIN_FILE_ROOM {
            break;
        }
        if let Some(entry) = read(fs, &root, &path, remaining).await {
            // The blank line joining entries counts against the room too.
            remaining = remaining.saturating_sub(entry.len() + 2);
            entries.push(entry);
        }
    }
    if entries.is_empty() {
        return String::new();
    }

    ChangedFilesTemplate {
        files: &entries.join("\n\n"),
    }
    .render()
    .map_or_default(|section| format!("{}\n\n", section.trim_end()))
}

/// Whether `prompt`, a shared review prompt carrying changed files, leaves
/// [`PASS_INSTRUCTION_ROOM`] within [`PROMPT_BUDGET`].
pub(super) fn fits(prompt: &str) -> bool {
    prompt.len() + PASS_INSTRUCTION_ROOM <= PROMPT_BUDGET
}

/// Renders a shared review prompt with the changed-file section `files`,
/// or without it when it is empty or leaves too little room for a pass's
/// instruction, so carried files never cause a local over-length rejection.
///
/// # Errors
/// Returns the first rendering failure.
pub(super) fn render_with<E>(
    files: &str,
    render: impl Fn(&str) -> Result<String, E>,
) -> Result<String, E> {
    if !files.is_empty() {
        let prompt = render(files)?;
        if fits(&prompt) {
            return Ok(prompt);
        }
    }

    render("")
}

/// Whether `file` changed the text of a file that still exists, judged from
/// its diff header alone: it has hunks and is no deletion, symbolic link, or
/// lock file. Binary changes have no hunks.
fn changed_text(file: &DiffFile<'_>) -> bool {
    let header = file.text.split("\n@@ ").next().unwrap_or_default();
    let name = file.new_path.rsplit('/').next().unwrap_or_default();

    header.len() < file.text.len()
        && !header.lines().any(|line| {
            line.starts_with("deleted file mode")
                || line == "+++ /dev/null"
                || line.ends_with(" 120000")
        })
        && Path::new(name)
            .extension()
            .is_none_or(|extension| extension != "lock")
        && !LOCK_FILES.contains(&name)
}

/// Reads `path` under the canonical worktree `root` as one fenced section
/// entry of at most `space` bytes, or `None` when it resolves outside
/// `root`, cannot be read, or is oversized, non-UTF-8, binary, or generated.
/// Reads no more than one byte beyond the text that could fit.
async fn read(fs: &dyn FsClient, root: &Path, path: &str, space: usize) -> Option<String> {
    let resolved = fs.canonicalize(root.join(path)).await.ok()?;
    if !resolved.starts_with(root) {
        return None;
    }
    let max_bytes = MAX_FILE_BYTES.min(space);
    let limit = u64::try_from(max_bytes + 1).unwrap_or(u64::MAX);
    let bytes = fs.read_file_prefix(resolved, limit).await.ok()?;
    let text = String::from_utf8(bytes).ok()?;
    let generated = text
        .lines()
        .take(5)
        .any(|line| GENERATED_MARKERS.iter().any(|marker| line.contains(marker)));
    let entry = ag_protocol::fenced_file(path, &text);

    (text.len() <= max_bytes && entry.len() <= space && !text.contains('\0') && !generated)
        .then_some(entry)
}

#[cfg(test)]
#[path = "review_files_test.rs"]
mod tests;
