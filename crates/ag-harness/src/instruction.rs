//! Instruction files, such as `AGENTS.md`, that the harness hands the model:
//! the global and repository-root files when a session starts, and each
//! deeper folder's file with the first `read` or `write` result that touches
//! that folder.

use std::collections::HashSet;
use std::path::{Component, Path, PathBuf};

use serde::Serialize;
use serde_json::Value;
use tokio::io::AsyncReadExt as _;

use crate::file_system::FileSystem;
use crate::model::ModelMessage;

/// Most bytes of instruction text sent at once: the global and root files
/// together when a session starts, or one deeper folder's file.
pub(crate) const MAX_INSTRUCTION_BYTES: usize = 32 * 1024;
/// File names read in each folder, in order of preference.
const FILE_NAMES: [&str; 2] = ["AGENTS.md", "CLAUDE.md"];
/// Key under which a `read` or `write` result carries folder instruction
/// files.
const RESULT_KEY: &str = "instruction_files";
/// Note that ends instruction text cut at [`MAX_INSTRUCTION_BYTES`].
const TRUNCATION_NOTE: &str = "\n\n[Instruction text cut at the 32 KiB limit.]";
/// Opening of the system-prompt section that holds the startup files.
const STARTUP_HEADING: &str =
    "# Instruction files\n\nInstruction files hold rules for working in this repository. A \
     repository file applies to its folder and everything below it; where files disagree, the \
     file in the deeper folder wins. A folder below the repository root may hold its own \
     `AGENTS.md`: the first `read` or `write` result for a file in that folder carries it under \
     `instruction_files`. Follow every instruction file that applies to the files you work on.";

/// Instruction files the harness hands the model, enabled with
/// [`crate::HarnessBuilder::instruction_files`].
///
/// A new session's system prompt gains the optional global file and the
/// repository root's `AGENTS.md`, or its `CLAUDE.md` when there is no
/// `AGENTS.md`, together cut to 32 KiB, under a heading that explains how
/// to apply them; with a repository, the heading is added even when neither
/// file exists. They are read once, when the session is created, and stay
/// with it on resume; a one-shot turn reads them for its request. Each folder
/// below the root contributes its own file, cut to the same limit, under the
/// `instruction_files` key of the next successful file `read` or `write` in
/// that folder or below, unless a result the request still carries already
/// shows it; once context reduction drops that result, the next one carries the
/// file again. Repository files are read through the harness's
/// [`crate::tool::FileSystem`] and never from outside the repository root.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct InstructionFiles {
    global: Option<PathBuf>,
}

impl InstructionFiles {
    /// Adds the host's global instruction file, such as
    /// `~/.agentty/AGENTS.md`, placed before the repository root's file. A
    /// missing or unreadable file is skipped.
    #[must_use]
    pub fn with_global(mut self, path: impl Into<PathBuf>) -> Self {
        self.global = Some(path.into());

        self
    }

    /// Returns the host's global instruction file, if any.
    pub fn global(&self) -> Option<&Path> {
        self.global.as_deref()
    }

    /// Returns the system-prompt section holding the global file and the
    /// instruction file of the repository `root`. With a repository it is
    /// never `None`, since its heading also explains the folder files later
    /// tool results carry; without one it is `None` when there is no global
    /// file.
    pub(crate) async fn startup_prompt(
        &self,
        file_system: &dyn FileSystem,
        root: Option<&Path>,
    ) -> Option<String> {
        let mut sections = String::new();
        if let Some(global) = &self.global
            && let Some(text) = read_global(file_system, global).await
        {
            push_section(&mut sections, "Global instructions", &text);
        }
        if let Some(root) = root
            && let Some((path, text)) = folder_file(file_system, root, Path::new("")).await
        {
            push_section(&mut sections, &format!("`{path}`"), &text);
        }
        if sections.is_empty() && root.is_none() {
            return None;
        }

        Some(format!("{STARTUP_HEADING}{}", bounded(sections)))
    }
}

/// Instruction file of one folder below the repository root, as a tool
/// result carries it.
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub(crate) struct FolderInstructions {
    content: String,
    path: String,
}

/// Returns the instruction files of the folders from the repository root's
/// child down to the folder holding the repository-relative `path`,
/// outermost first, leaving out the folders in `shown`. A path with any
/// component other than a plain name contributes none.
pub(crate) async fn folder_instructions(
    file_system: &dyn FileSystem,
    root: &Path,
    path: &str,
    shown: &HashSet<String>,
) -> Vec<FolderInstructions> {
    let Some(parent) = Path::new(path).parent() else {
        return Vec::new();
    };
    if !parent
        .components()
        .all(|component| matches!(component, Component::Normal(_)))
    {
        return Vec::new();
    }
    let mut folder = PathBuf::new();
    let mut found = Vec::new();
    for component in parent.components() {
        folder.push(component);
        if shown.contains(&slash_path(&folder)) {
            continue;
        }
        if let Some((path, content)) = folder_file(file_system, root, &folder).await {
            found.push(FolderInstructions {
                content: bounded(content),
                path,
            });
        }
    }

    found
}

/// Returns the folders whose instruction files a tool result among
/// `messages` still carries.
pub(crate) fn shown_folders(messages: &[ModelMessage]) -> HashSet<String> {
    let mut shown = HashSet::new();
    for message in messages {
        let ModelMessage::ToolResult { content, .. } = message else {
            continue;
        };
        // Only results naming the key are parsed; most carry none.
        if !content.contains(RESULT_KEY) {
            continue;
        }
        let Ok(result) = serde_json::from_str::<Value>(content) else {
            continue;
        };
        let folders = result
            .get(RESULT_KEY)
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(|file| Path::new(file.get("path")?.as_str()?).parent());
        shown.extend(folders.map(slash_path));
    }

    shown
}

/// Returns the JSON object `result` with `files` under
/// [`RESULT_KEY`], or `None` when `result` does not end an object.
pub(crate) fn attach(result: &str, files: &[FolderInstructions]) -> Option<String> {
    let body = result.trim_end().strip_suffix('}')?;
    let files = serde_json::to_string(files).ok()?;

    Some(format!("{body},\"{RESULT_KEY}\":{files}}}"))
}

/// Appends a `## title` section holding `text` to `sections`.
fn push_section(sections: &mut String, title: &str, text: &str) {
    sections.push_str("\n\n## ");
    sections.push_str(title);
    sections.push_str("\n\n");
    sections.push_str(text.trim_end());
}

/// Reads the global instruction file at `path`, opening its file name
/// within its resolved parent folder.
async fn read_global(file_system: &dyn FileSystem, path: &Path) -> Option<String> {
    let resolved = file_system.canonicalize(path).await.ok()?;
    let parent = resolved.parent()?;
    let name = resolved.file_name()?;

    read_text(file_system, parent, Path::new(name)).await
}

/// Reads the instruction file of the repository-relative `folder` of the
/// canonical `root`, its `AGENTS.md` or else its `CLAUDE.md`, and returns
/// its repository-relative path with its text. A file that is a symlink
/// resolving within `root` is read at its target.
async fn folder_file(
    file_system: &dyn FileSystem,
    root: &Path,
    folder: &Path,
) -> Option<(String, String)> {
    for name in FILE_NAMES {
        let relative = folder.join(name);
        let Ok(resolved) = file_system.canonicalize(&root.join(&relative)).await else {
            continue;
        };
        let Ok(target) = resolved.strip_prefix(root) else {
            continue;
        };
        if let Some(text) = read_text(file_system, root, target).await {
            return Some((slash_path(&relative), text));
        }
    }

    None
}

/// Reads up to one byte past [`MAX_INSTRUCTION_BYTES`] of the file at
/// `relative` beneath `directory` as text, so [`bounded`] can tell that it
/// was longer.
async fn read_text(
    file_system: &dyn FileSystem,
    directory: &Path,
    relative: &Path,
) -> Option<String> {
    let file = file_system.open_beneath(directory, relative).await.ok()?;
    let mut bytes = Vec::new();
    let read = file
        .take(MAX_INSTRUCTION_BYTES as u64 + 1)
        .read_to_end(&mut bytes)
        .await;

    read.ok()
        .map(|_| String::from_utf8_lossy(&bytes).into_owned())
}

/// Returns `text` cut to [`MAX_INSTRUCTION_BYTES`], ending with
/// [`TRUNCATION_NOTE`], when it is longer.
fn bounded(mut text: String) -> String {
    if text.len() <= MAX_INSTRUCTION_BYTES {
        return text;
    }
    let end = text.floor_char_boundary(MAX_INSTRUCTION_BYTES - TRUNCATION_NOTE.len());
    text.truncate(end);
    text.push_str(TRUNCATION_NOTE);

    text
}

/// Returns `path` with its components joined by `/`.
fn slash_path(path: &Path) -> String {
    path.components()
        .map(|component| component.as_os_str().to_string_lossy())
        .collect::<Vec<_>>()
        .join("/")
}

#[cfg(test)]
#[path = "instruction_test.rs"]
mod tests;
