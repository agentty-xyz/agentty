//! The first message of a review: the instructions of
//! `templates/review.txt`, the sentence that says what of the repository the
//! review can read, the guide files at the top of the head commit, and the
//! pull request's title, description, and diff, each fenced as untrusted
//! data.
//!
//! The template, the scope sentences, the tool descriptions, and the output
//! schema are instructions a model reads, so the evaluation inventory lists
//! each with its graded cases.

use std::fs::{self, File};
use std::io::Read;
use std::path::Path;

use askama::Template;

use crate::report::ContextScope;
use crate::tool::truncate_chars;

/// Bytes of the diff the first message carries; the agent reads the
/// changed files for the rest.
pub const INLINE_DIFF_BYTES: usize = 200_000;
/// Guide files the first message carries, when the head commit has them.
pub const GUIDE_FILES: [&str; 3] = ["AGENTS.md", "CLAUDE.md", "CONTRIBUTING.md"];
/// Bytes of each guide file the first message carries.
pub const GUIDE_BYTES: u64 = 16 * 1024;

/// The pull request's text a review reads.
#[derive(Clone, Copy, Debug)]
pub struct PullRequestText<'a> {
    /// The pull request's description.
    pub description: &'a str,
    /// The pull request's unified diff.
    pub diff: &'a str,
    /// The pull request's title.
    pub title: &'a str,
}

/// The first message of a review.
#[derive(Template)]
#[template(path = "review.txt")]
struct ReviewPrompt<'a> {
    context: &'a str,
    description: &'a str,
    diff: &'a str,
    diff_bytes: usize,
    diff_truncated: bool,
    guide_bytes: u64,
    guides: Vec<GuideText>,
    max_turns: u32,
    title: &'a str,
}

/// A guide file of the head commit, fenced as data.
struct GuideText {
    content: String,
    name: &'static str,
    truncated: bool,
}

/// Returns the first message of a review of `pull_request`: the
/// instructions, the guide files `tree_root` holds, and the pull request's
/// data fenced as untrusted, for a review that reads `scope` and may take
/// `max_turns` model turns.
pub fn review_prompt(
    pull_request: &PullRequestText<'_>,
    tree_root: &Path,
    scope: ContextScope,
    max_turns: u32,
) -> String {
    let guides = GUIDE_FILES
        .iter()
        .filter_map(|name| {
            let (content, truncated) = read_top_file(tree_root, name, GUIDE_BYTES)?;

            Some(GuideText {
                content: fenced_review_data(&content, "markdown"),
                name,
                truncated,
            })
        })
        .collect();
    let inline_diff = truncate_chars(pull_request.diff, INLINE_DIFF_BYTES);
    ReviewPrompt {
        context: scope_sentence(scope),
        description: &fenced_review_data(pull_request.description, "text"),
        diff: &fenced_review_data(inline_diff, "diff"),
        diff_bytes: INLINE_DIFF_BYTES,
        diff_truncated: inline_diff.len() < pull_request.diff.len(),
        guide_bytes: GUIDE_BYTES,
        guides,
        max_turns,
        title: &fenced_review_data(pull_request.title, "text"),
    }
    .render()
    .unwrap_or_default()
}

/// Returns the sentence of the prompt that says what of the repository the
/// review can read in `scope`.
pub const fn scope_sentence(scope: ContextScope) -> &'static str {
    match scope {
        ContextScope::Repository => "The whole repository is available.",
        ContextScope::ChangedFiles => {
            "The repository is too large to read whole, so only the files this pull request \
             changes are available."
        }
        ContextScope::DiffOnly => {
            "The repository's files could not be read, so only the diff is available."
        }
    }
}

/// Fences `value` as Markdown code in `language`, with a fence longer than
/// any run of backticks inside it, so the data cannot close it.
pub fn fenced_review_data(value: &str, language: &str) -> String {
    let mut current_run = 0;
    let mut longest_run = 0;
    for byte in value.bytes() {
        if byte == b'`' {
            current_run += 1;
            longest_run = longest_run.max(current_run);
        } else {
            current_run = 0;
        }
    }

    let fence = "`".repeat((longest_run + 1).max(3));

    format!("{fence}{language}\n{value}\n{fence}")
}

/// Returns the first `max_bytes` of the regular file `name` at the top of
/// `root`, and whether it is longer, or `None` when there is no such file.
fn read_top_file(root: &Path, name: &str, max_bytes: u64) -> Option<(String, bool)> {
    let path = root.join(name);
    let metadata = fs::symlink_metadata(&path).ok()?;
    if !metadata.is_file() {
        return None;
    }
    let mut contents = Vec::new();
    let mut file = File::open(&path).ok()?.take(max_bytes);
    file.read_to_end(&mut contents).ok()?;

    Some((
        String::from_utf8_lossy(&contents).into_owned(),
        metadata.len() > max_bytes,
    ))
}

#[cfg(test)]
#[path = "prompt_test.rs"]
mod tests;
