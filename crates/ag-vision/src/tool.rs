//! The review agent's read-only host tools over the head commit's files: list
//! a directory, read a file, and search text. There is no shell, no write,
//! and nothing from the repository ever runs.
//!
//! Every path a tool receives is untrusted model output. It must be
//! relative, made of plain names, and lead to no symbolic link at any
//! component, and its canonical form must stay inside the tree root, so
//! no argument reaches outside the repository. No tool reads, lists, or
//! searches Git's metadata: a component named `.git`, in any letter case,
//! is refused, because a checkout's `.git/config` may hold a token. Every
//! result is bounded so it stays well under the harness's 64 KiB tool
//! result limit, and the contents it returns are data the prompt tells the
//! model never to obey.

use std::ffi::OsStr;
use std::fs::{self, File};
use std::io::{self, BufRead, BufReader, Read};
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;

use ag_harness::ToolHandler;
use ag_harness::tool::{ToolContext, ToolDefinition, ToolEffects, ToolError, ToolOutput};
use async_trait::async_trait;
use regex::RegexBuilder;
use serde::Deserialize;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};

use crate::BoxError;

/// Name of the directory listing tool.
pub const LIST_DIRECTORY: &str = "list_directory";
/// Name of the file reading tool.
pub const READ_FILE: &str = "read_file";
/// Name of the text search tool.
pub const SEARCH_TEXT: &str = "search_text";

/// Entries one listing returns at most.
const MAX_LISTED_ENTRIES: usize = 400;
/// Bytes of file content one read returns at most.
const MAX_READ_BYTES: usize = 32 * 1024;
/// Lines one read returns at most.
const MAX_READ_LINES: u64 = 1_000;
/// Leading bytes that decide whether a file is binary.
const BINARY_PROBE_BYTES: u64 = 8 * 1024;
/// Matches one search returns at most.
const MAX_MATCHES: usize = 100;
/// Characters of a matching line one search returns at most.
const MAX_MATCH_CHARS: usize = 240;
/// Files larger than this are not searched.
const MAX_SEARCHED_FILE_BYTES: u64 = 1024 * 1024;
/// Compiled size a search pattern may have at most.
const MAX_PATTERN_BYTES: usize = 1024 * 1024;
/// Encoded bytes one result may have at most, well under the harness's
/// 64 KiB limit, past which it drops a result whole.
const MAX_RESULT_BYTES: usize = 48 * 1024;

/// The head commit's files the tools read, by their canonical root.
#[derive(Clone, Debug)]
pub struct ReviewTree {
    root: PathBuf,
}

impl ReviewTree {
    /// Returns the tree rooted at the existing directory `root`.
    ///
    /// # Errors
    ///
    /// Returns an error when `root` cannot be canonicalized.
    pub fn new(root: &Path) -> Result<Self, BoxError> {
        Ok(Self {
            root: fs::canonicalize(root)?,
        })
    }

    /// Returns the three tools over this tree.
    ///
    /// # Errors
    ///
    /// Returns an error when a tool definition is invalid.
    pub fn tools(&self) -> Result<Vec<Arc<dyn ToolHandler>>, BoxError> {
        let tools: [Arc<dyn ToolHandler>; 3] = [
            Arc::new(TreeTool::new(self.clone(), ToolKind::ListDirectory)?),
            Arc::new(TreeTool::new(self.clone(), ToolKind::ReadFile)?),
            Arc::new(TreeTool::new(self.clone(), ToolKind::SearchText)?),
        ];

        Ok(tools.into())
    }

    /// Resolves the untrusted repository path `path`, where empty or `.`
    /// is the root.
    fn resolve(&self, path: &str) -> Result<PathBuf, ToolError> {
        let relative = Path::new(path);
        if path.contains('\0') || relative.is_absolute() || path.starts_with('\\') {
            return Err(rejected(path, "must be relative to the repository root"));
        }
        let mut resolved = self.root.clone();
        for component in relative.components() {
            match component {
                Component::CurDir => {}
                Component::Normal(name) => {
                    if is_git_metadata(name) {
                        return Err(rejected(path, "is Git metadata, which no tool reads"));
                    }
                    resolved.push(name);
                    let metadata = fs::symlink_metadata(&resolved)
                        .map_err(|_| rejected(path, "does not exist"))?;
                    if metadata.file_type().is_symlink() {
                        return Err(rejected(path, "is a symbolic link"));
                    }
                }
                _ => return Err(rejected(path, "must not leave the repository")),
            }
        }
        let escaped = rejected(path, "must not leave the repository");

        fs::canonicalize(&resolved)
            .ok()
            .filter(|canonical| canonical.starts_with(&self.root))
            .ok_or(escaped)
    }

    /// Returns `path` relative to the root, with `/` separators.
    fn display(&self, path: &Path) -> String {
        path.strip_prefix(&self.root)
            .unwrap_or(path)
            .components()
            .map(|component| component.as_os_str().to_string_lossy())
            .collect::<Vec<_>>()
            .join("/")
    }

    fn list_directory(&self, arguments: &ListArguments) -> Result<Value, ToolError> {
        let directory = self.resolve(arguments.path.as_deref().unwrap_or_default())?;
        let read = fs::read_dir(&directory).map_err(|_| {
            rejected(
                arguments.path.as_deref().unwrap_or_default(),
                "is not a directory",
            )
        })?;
        let mut entries = read
            .filter_map(Result::ok)
            .filter(|entry| !is_git_metadata(&entry.file_name()))
            .filter_map(|entry| {
                let file_type = entry.file_type().ok()?;
                let kind = if file_type.is_dir() {
                    "directory"
                } else if file_type.is_file() {
                    "file"
                } else {
                    return None;
                };
                let bytes = entry.metadata().map(|metadata| metadata.len()).ok()?;

                Some((
                    entry.file_name().to_string_lossy().into_owned(),
                    kind,
                    bytes,
                ))
            })
            .collect::<Vec<_>>();
        entries.sort();
        let total = entries.len();
        entries.truncate(MAX_LISTED_ENTRIES);
        let path = self.display(&directory);
        let build = |count: usize| {
            json!({
                "path": path,
                "entries": entries[..count]
                    .iter()
                    .map(|(name, kind, bytes)| json!({ "name": name, "type": kind, "bytes": bytes }))
                    .collect::<Vec<_>>(),
                "truncated": count < total,
            })
        };

        Ok(build(fitting(entries.len(), build)))
    }

    fn read_file(&self, arguments: &ReadArguments) -> Result<Value, ToolError> {
        let path = self.resolve(&arguments.path)?;
        if !path.is_file() {
            return Err(rejected(&arguments.path, "is not a file"));
        }
        if is_binary(&path) {
            return Err(rejected(&arguments.path, "is a binary file"));
        }
        let start = arguments.start_line.unwrap_or(1).max(1);
        let end = arguments
            .end_line
            .unwrap_or(u64::MAX)
            .min(start.saturating_add(MAX_READ_LINES - 1));
        let file = File::open(&path).map_err(ToolError::failed)?;
        let read = read_lines(&mut BufReader::new(file), start, end).map_err(ToolError::failed)?;
        let display = self.display(&path);
        let build = |content: &str, kept: usize| {
            let whole: usize = read.lines[..kept].iter().map(String::len).sum();
            let last_line = (start - 1).saturating_add(u64::try_from(kept).unwrap_or(u64::MAX));
            let more = read.more || kept < read.lines.len() || content.len() < whole;

            json!({
                "path": display,
                "start_line": start,
                "end_line": last_line,
                "content": content,
                "next_start_line": more.then_some(last_line.saturating_add(1)),
            })
        };
        let kept = fitting(read.lines.len(), |count| {
            build(&read.lines[..count].concat(), count)
        });
        if kept > 0 || read.lines.is_empty() {
            return Ok(build(&read.lines[..kept].concat(), kept));
        }
        let first = &read.lines[0];
        let prefix = fitting(first.len(), |bytes| build(truncate_chars(first, bytes), 1));

        Ok(build(truncate_chars(first, prefix), 1))
    }

    fn search_text(&self, arguments: &SearchArguments) -> Result<Value, ToolError> {
        let pattern = if arguments.regex.unwrap_or(false) {
            arguments.pattern.clone()
        } else {
            regex::escape(&arguments.pattern)
        };
        let pattern_matcher = RegexBuilder::new(&pattern)
            .size_limit(MAX_PATTERN_BYTES)
            .build()
            .map_err(|error| ToolError::rejected(format!("invalid pattern: {error}")))?;
        let base = self.resolve(arguments.path.as_deref().unwrap_or_default())?;
        let mut pending = vec![base];
        let mut matches = Vec::new();
        let mut truncated = false;
        'search: while let Some(path) = pending.pop() {
            let metadata = fs::symlink_metadata(&path).ok();
            if metadata.as_ref().is_some_and(fs::Metadata::is_dir) {
                let mut children = fs::read_dir(&path)
                    .into_iter()
                    .flatten()
                    .filter_map(Result::ok)
                    .map(|entry| entry.path())
                    .filter(|child| child.file_name().is_some_and(|name| !is_git_metadata(name)))
                    .collect::<Vec<_>>();
                children.sort();
                children.reverse();
                pending.extend(children);
                continue;
            }
            let searchable = metadata.is_some_and(|metadata| {
                metadata.is_file() && metadata.len() <= MAX_SEARCHED_FILE_BYTES
            }) && !is_binary(&path);
            if !searchable {
                continue;
            }
            let contents = fs::read(&path).unwrap_or_default();
            for (index, line) in String::from_utf8_lossy(&contents).lines().enumerate() {
                if pattern_matcher.is_match(line) {
                    if matches.len() == MAX_MATCHES {
                        truncated = true;
                        break 'search;
                    }
                    matches.push(json!({
                        "path": self.display(&path),
                        "line": index + 1,
                        "text": truncate_chars(line, MAX_MATCH_CHARS),
                    }));
                }
            }
        }

        let total = matches.len();
        let build = |count: usize| json!({ "matches": matches[..count], "truncated": truncated || count < total });

        Ok(build(fitting(total, build)))
    }
}

/// Which of the three tools a [`TreeTool`] is.
#[derive(Clone, Copy, Debug)]
enum ToolKind {
    ListDirectory,
    ReadFile,
    SearchText,
}

/// One host tool over a [`ReviewTree`].
struct TreeTool {
    definition: ToolDefinition,
    kind: ToolKind,
    tree: ReviewTree,
}

impl TreeTool {
    fn new(tree: ReviewTree, kind: ToolKind) -> Result<Self, BoxError> {
        let (name, description, parameters) = match kind {
            ToolKind::ListDirectory => (
                LIST_DIRECTORY,
                "List the files and directories in one directory of the repository at the pull \
                 request's head commit. Paths are relative to the repository root.",
                json!({
                    "type": "object",
                    "properties": {
                        "path": { "type": "string", "description": "Directory; empty for the root." }
                    },
                    "additionalProperties": false
                }),
            ),
            ToolKind::ReadFile => (
                READ_FILE,
                "Read lines of one text file of the repository at the pull request's head commit. \
                 Returns at most 1000 lines or 32 KiB and the next line to read.",
                json!({
                    "type": "object",
                    "properties": {
                        "path": { "type": "string" },
                        "start_line": { "type": "integer", "minimum": 1 },
                        "end_line": { "type": "integer", "minimum": 1 }
                    },
                    "required": ["path"],
                    "additionalProperties": false
                }),
            ),
            ToolKind::SearchText => (
                SEARCH_TEXT,
                "Search the text files of the repository at the pull request's head commit for a \
                 fixed string, or a regular expression when `regex` is true. Returns at most 100 \
                 matching lines.",
                json!({
                    "type": "object",
                    "properties": {
                        "pattern": { "type": "string" },
                        "regex": { "type": "boolean" },
                        "path": { "type": "string", "description": "Directory or file to search; empty for the root." }
                    },
                    "required": ["pattern"],
                    "additionalProperties": false
                }),
            ),
        };

        Ok(Self {
            definition: ToolDefinition::new(name, description, parameters)?,
            kind,
            tree,
        })
    }
}

#[async_trait]
impl ToolHandler for TreeTool {
    fn definition(&self) -> ToolDefinition {
        self.definition.clone()
    }

    fn effects(&self) -> ToolEffects {
        ToolEffects::ReadOnly
    }

    async fn call(&self, args: Value, _ctx: ToolContext) -> Result<ToolOutput, ToolError> {
        let tree = self.tree.clone();
        let kind = self.kind;
        let result = tokio::task::spawn_blocking(move || match kind {
            ToolKind::ListDirectory => tree.list_directory(&arguments(args)?),
            ToolKind::ReadFile => tree.read_file(&arguments(args)?),
            ToolKind::SearchText => tree.search_text(&arguments(args)?),
        })
        .await
        .map_err(ToolError::failed)??;

        Ok(ToolOutput::new(result.to_string()))
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ListArguments {
    path: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ReadArguments {
    end_line: Option<u64>,
    path: String,
    start_line: Option<u64>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SearchArguments {
    path: Option<String>,
    pattern: String,
    regex: Option<bool>,
}

/// Lines a read keeps, and whether the file has more after them.
struct ReadLines {
    lines: Vec<String>,
    more: bool,
}

/// Reads lines `start` through `end` of `reader`, keeping at most
/// [`MAX_READ_BYTES`] of the file's bytes in all, counted as read rather
/// than as decoded, since a decoded invalid byte takes three. It never holds
/// more than that much of a line: lines before `start` are skipped as they
/// stream past, and a line that does not fit ends the read, cut to what fits
/// when it is the first.
fn read_lines(reader: &mut impl BufRead, start: u64, end: u64) -> io::Result<ReadLines> {
    let mut lines: Vec<String> = Vec::new();
    let mut kept: usize = 0;
    let mut line = Vec::new();
    let mut line_number = 0_u64;
    loop {
        line_number += 1;
        let keep = line_number >= start;
        let budget = if keep {
            MAX_READ_BYTES.saturating_sub(kept)
        } else {
            0
        };
        let Some(complete) = next_line(reader, &mut line, budget, !keep)? else {
            return Ok(ReadLines { lines, more: false });
        };
        if !keep {
            continue;
        }
        if line_number > end || (!complete && !lines.is_empty()) {
            return Ok(ReadLines { lines, more: true });
        }
        kept = kept.saturating_add(line.len());
        lines.push(utf8_prefix(&line));
        if !complete {
            return Ok(ReadLines { lines, more: true });
        }
    }
}

/// Reads the next line of `reader` into `line`, keeping at most `budget`
/// bytes of it. Returns `None` at the end of the input, or whether the whole
/// line was kept. With `skip_rest`, it consumes the rest of a longer line in
/// buffer-sized steps; otherwise it stops there.
fn next_line(
    reader: &mut impl BufRead,
    line: &mut Vec<u8>,
    budget: usize,
    skip_rest: bool,
) -> io::Result<Option<bool>> {
    line.clear();
    let mut started = false;
    loop {
        let available = reader.fill_buf()?;
        if available.is_empty() {
            return Ok(started.then_some(true));
        }
        started = true;
        let newline = available.iter().position(|byte| *byte == b'\n');
        let chunk = newline.map_or(available.len(), |at| at + 1);
        let room = budget.saturating_sub(line.len());
        if chunk > room {
            line.extend_from_slice(&available[..room]);
            reader.consume(room);
            if skip_rest {
                skip_line(reader)?;
            }

            return Ok(Some(false));
        }
        line.extend_from_slice(&available[..chunk]);
        reader.consume(chunk);
        if newline.is_some() {
            return Ok(Some(true));
        }
    }
}

/// Consumes `reader` through the next newline or the end of the input.
fn skip_line(reader: &mut impl BufRead) -> io::Result<()> {
    loop {
        let available = reader.fill_buf()?;
        let newline = available.iter().position(|byte| *byte == b'\n');
        let chunk = newline.map_or(available.len(), |at| at + 1);
        reader.consume(chunk);
        if newline.is_some() || chunk == 0 {
            return Ok(());
        }
    }
}

/// Returns `bytes` as text, dropping a character a cut left incomplete at
/// its end and replacing other invalid bytes.
fn utf8_prefix(bytes: &[u8]) -> String {
    let complete = match std::str::from_utf8(bytes) {
        Err(error) if error.error_len().is_none() => error.valid_up_to(),
        _ => bytes.len(),
    };

    String::from_utf8_lossy(&bytes[..complete]).into_owned()
}

/// Returns the largest `count` up to `total` for which `build(count)`
/// encodes to at most [`MAX_RESULT_BYTES`] of JSON, so a larger result is
/// shortened by whole entries, matches, or lines, or a single line by bytes.
fn fitting(total: usize, build: impl Fn(usize) -> Value) -> usize {
    let (mut fits, mut too_large) = (0, total + 1);
    while too_large - fits > 1 {
        let middle = fits + (too_large - fits) / 2;
        if encoded_len(&build(middle)) <= MAX_RESULT_BYTES {
            fits = middle;
        } else {
            too_large = middle;
        }
    }

    fits
}

fn encoded_len(value: &Value) -> usize {
    value.to_string().len()
}

fn arguments<T: DeserializeOwned>(args: Value) -> Result<T, ToolError> {
    serde_json::from_value(args)
        .map_err(|error| ToolError::rejected(format!("invalid arguments: {error}")))
}

/// Returns whether the path component `name` is Git's metadata directory
/// or file, `.git` in any letter case, since a case-insensitive file system
/// opens `.git` under `.GIT` too.
fn is_git_metadata(name: &OsStr) -> bool {
    name.eq_ignore_ascii_case(".git")
}

fn rejected(path: &str, problem: &str) -> ToolError {
    ToolError::rejected(format!("`{path}` {problem}"))
}

/// Returns whether the file at `path` has a NUL byte in its first
/// [`BINARY_PROBE_BYTES`], or cannot be read.
fn is_binary(path: &Path) -> bool {
    let mut probe = Vec::new();
    File::open(path)
        .and_then(|file| file.take(BINARY_PROBE_BYTES).read_to_end(&mut probe))
        .map_or(true, |_| probe.contains(&0))
}

/// Returns the longest prefix of `text` of at most `max_bytes` that ends on
/// a character boundary.
pub(crate) fn truncate_chars(text: &str, max_bytes: usize) -> &str {
    let mut end = text.len().min(max_bytes);
    while !text.is_char_boundary(end) {
        end -= 1;
    }

    &text[..end]
}

#[cfg(test)]
#[path = "tool_test.rs"]
mod tests;
