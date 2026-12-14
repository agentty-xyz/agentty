//! The Markdown body of a review: the program's notice, if any, then the
//! `## Review` structure, built from the typed answer.
//!
//! Every string the model wrote is untrusted and rendered inert: as one
//! inline code span on one line, which GitHub's Markdown does not format,
//! so it can carry no link, image, HTML, heading, list, or other block. The
//! span also breaks every `@`, `#`, and `://` with a zero-width space, so a
//! mention, a cross-reference, or a bare address stays text even if
//! GitHub's reference filters looked inside code. A finding's file must be
//! a [`plain_path`] or the finding is dropped, and the number and length of
//! bullets and the whole body are capped.
//!
//! A posted body ends with the hidden marker of the head commit it reviews,
//! [`with_head_marker`], by which a program finds its own earlier review of
//! that commit even when every program posts under one shared account.

use std::fmt::Write as _;
use std::path::{Component, Path, PathBuf};

use unicode_general_category::{GeneralCategory, get_general_category};

use crate::agent::{Finding, ReviewOutput, Severity};
use crate::report::{ContextScope, Notice};

/// Components a [`plain_path`] has at most.
pub const MAX_PATH_DEPTH: usize = 64;
/// Bytes a [`plain_path`] has at most.
pub const MAX_PATH_BYTES: usize = 1_024;

/// Impact bullets a review posts at most.
const MAX_IMPACT_BULLETS: usize = 10;
/// Findings a review posts at most.
const MAX_FINDINGS: usize = 20;
/// Characters of one impact bullet a review posts at most.
const MAX_IMPACT_CHARS: usize = 300;
/// Characters of one finding's text a review posts at most.
const MAX_FINDING_CHARS: usize = 600;
/// Bytes of the whole body at most, under GitHub's 65,536-character limit.
const MAX_BODY_BYTES: usize = 60_000;
/// Zero-width space, which ends a mention, a reference, or an address.
const BREAK: char = '\u{200B}';

/// Returns the review body for `output`, which read `scope` of the
/// repository, from a program named `name` that leads with `notice`, if
/// any.
pub fn review_body(
    output: &ReviewOutput,
    scope: ContextScope,
    name: &str,
    notice: Option<&Notice>,
) -> String {
    let impact: Vec<String> = output
        .impact
        .iter()
        .filter_map(|impact| inert(impact, MAX_IMPACT_CHARS))
        .take(MAX_IMPACT_BULLETS)
        .collect();
    let findings: Vec<String> = output
        .findings
        .iter()
        .filter_map(finding_line)
        .take(MAX_FINDINGS)
        .collect();
    let lead = [notice.map(Notice::lead), scope.note(name)]
        .into_iter()
        .flatten()
        .collect::<Vec<_>>()
        .join(" ");
    // Impact bullets are short enough to always fit; findings go last
    // first until the body does.
    let mut finding_count = findings.len();
    loop {
        let body = assemble(&lead, &impact, &findings[..finding_count]);
        if body.len() <= MAX_BODY_BYTES || finding_count == 0 {
            return body;
        }
        finding_count -= 1;
    }
}

/// Returns the untrusted repository path `path` when every component is a
/// plain name (not empty, not absolute, without `.`, `..`, or a control
/// character), and it is within [`MAX_PATH_DEPTH`] components and
/// [`MAX_PATH_BYTES`].
pub fn plain_path(path: &str) -> Option<PathBuf> {
    let parsed = Path::new(path);
    let plain = !path.is_empty()
        && path.len() <= MAX_PATH_BYTES
        && !path.chars().any(char::is_control)
        && !path.contains("//")
        && !path.ends_with('/')
        && parsed.components().count() <= MAX_PATH_DEPTH
        && path
            .split('/')
            .all(|component| !component.is_empty() && component != "." && component != "..")
        && parsed
            .components()
            .all(|component| matches!(component, Component::Normal(_)));

    plain.then(|| parsed.to_path_buf())
}

/// Returns `body` with the hidden marker of `head` on a last line of its
/// own. A [`review_body`] stays within GitHub's body limit with it.
pub fn with_head_marker(body: &str, head: &HeadSha) -> String {
    format!("{body}\n\n{}", head.marker())
}

/// Returns whether `body` carries the hidden marker of `head` on a line of
/// its own, as [`with_head_marker`] writes it.
pub fn has_head_marker(body: &str, head: &HeadSha) -> bool {
    let marker = head.marker();

    body.lines().any(|line| line.trim() == marker)
}

/// The commit a review addresses: 40 (SHA-1) or 64 (SHA-256) hexadecimal
/// digits, lowercase.
#[derive(Clone, Debug, Eq, Hash, PartialEq)]
pub struct HeadSha(String);

impl HeadSha {
    /// Returns `sha`, lowercased, when it is 40 or 64 hexadecimal digits,
    /// so a marker never carries other text.
    pub fn parse(sha: &str) -> Option<Self> {
        let hexadecimal =
            matches!(sha.len(), 40 | 64) && sha.bytes().all(|byte| byte.is_ascii_hexdigit());

        hexadecimal.then(|| Self(sha.to_ascii_lowercase()))
    }

    /// Returns the digits.
    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// Returns the hidden marker of this commit: an HTML comment, which
    /// GitHub's Markdown does not show.
    fn marker(&self) -> String {
        format!("<!-- agentty-vision head {} -->", self.0)
    }
}

/// Returns the body: `lead` when there is one, then the review's sections.
fn assemble(lead: &str, impact: &[String], findings: &[String]) -> String {
    let mut body = String::new();
    if !lead.is_empty() {
        body.push_str(lead);
        body.push_str("\n\n");
    }
    body.push_str("## Review\n\n### Project Impact\n\n");
    push_bullets(&mut body, impact);
    body.push_str("\n\n### Suggestions\n\n");
    push_bullets(&mut body, findings);

    body
}

fn push_bullets(body: &mut String, bullets: &[String]) {
    if bullets.is_empty() {
        body.push_str("- None");
        return;
    }
    let lines: Vec<String> = bullets.iter().map(|bullet| format!("- {bullet}")).collect();
    body.push_str(&lines.join("\n"));
}

/// Returns the finding's bullet, or `None` when its file is not a plain
/// relative path or its text is empty.
fn finding_line(finding: &Finding) -> Option<String> {
    plain_path(&finding.file)?;
    let severity = match finding.severity {
        Severity::High => "High",
        Severity::Medium => "Medium",
    };
    let mut location = finding.file.clone();
    if let Some(start) = finding.start_line {
        let _ = write!(location, ":{start}");
        if let Some(end) = finding.end_line.filter(|end| *end > start) {
            let _ = write!(location, "-{end}");
        }
    }

    Some(format!(
        "[{severity}] {}: {}",
        inert(&location, usize::MAX)?,
        inert(&finding.text, MAX_FINDING_CHARS)?
    ))
}

/// Returns `text` as one inert inline code span of at most `max_chars`
/// characters, or `None` when nothing printable is left.
fn inert(text: &str, max_chars: usize) -> Option<String> {
    let words = text
        .chars()
        .map(|character| match character {
            '`' => '\'',
            character if character.is_whitespace() => ' ',
            character => character,
        })
        .filter(|character| !is_invisible(*character))
        .collect::<String>();
    let mut line = words.split_whitespace().collect::<Vec<_>>().join(" ");
    if line.is_empty() {
        return None;
    }
    if line.chars().count() > max_chars {
        line = line.chars().take(max_chars).collect::<String>() + "…";
    }
    let mut span = String::with_capacity(line.len() + 8);
    span.push('`');
    let mut previous = ' ';
    for character in line.chars() {
        if previous == ':' && character == '/' {
            span.push(BREAK);
        }
        span.push(character);
        if matches!(character, '@' | '#') {
            span.push(BREAK);
        }
        previous = character;
    }
    span.push('`');

    Some(span)
}

/// Returns whether `character` could carry text a reader does not see: a
/// format, control, private-use, surrogate, or unassigned character by its
/// Unicode general category, or a variation selector or the combining
/// grapheme joiner, which are marks that draw nothing. Ordinary combining
/// marks stay.
fn is_invisible(character: char) -> bool {
    matches!(
        get_general_category(character),
        GeneralCategory::Format
            | GeneralCategory::Control
            | GeneralCategory::PrivateUse
            | GeneralCategory::Surrogate
            | GeneralCategory::Unassigned
    ) || matches!(
        character,
        '\u{034F}' | '\u{180B}'..='\u{180F}' | '\u{FE00}'..='\u{FE0F}' | '\u{E0100}'..='\u{E01EF}'
    )
}

#[cfg(test)]
#[path = "render_test.rs"]
mod tests;
