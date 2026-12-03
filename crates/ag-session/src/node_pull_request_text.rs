//! The title and body of a node's draft review request: host lines first,
//! then the cleaned commit message, and nothing after it, so no fence or
//! link definition in model text can swallow or redirect a host line.
//!
//! Composition is handed the cleaners, which decide what of the model's
//! text is safe on the forge. Its one rule of its own touches host text
//! only: a space after any `@`, `~`, `%`, `&`, or `$` that starts a word in
//! the host lines, so a base branch's name or the worktree's id references
//! nothing.

use crate::{FORGE_MARKDOWN_MAX_CHARS, TaskWorktreeId, clean_forge_markdown, clean_forge_title};

/// The characters of a worktree id the host lines show.
const WORKTREE_ID_CHARS: usize = 8;

/// The cleaners composition is handed, one for the title and one for the
/// body, each returning `None` when nothing is left. The title cleaner also
/// cleans the base branch's name inside a code span, so it must return one
/// line with no backtick; the body cleaner must return `None` for empty
/// input and stay within [`FORGE_MARKDOWN_MAX_CHARS`].
#[derive(Clone, Copy, Debug)]
pub struct NodeTextCleaners {
    /// Cleans one line of title text.
    pub title: fn(&str) -> Option<String>,
    /// Cleans Markdown body text.
    pub body: fn(&str) -> Option<String>,
}

impl NodeTextCleaners {
    /// The forge text cleaners, [`clean_forge_title`] and
    /// [`clean_forge_markdown`].
    pub const FORGE: Self = Self {
        title: clean_forge_title,
        body: clean_forge_markdown,
    };
}

/// What a node's review request starts from, as its second host line says.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct NodePullRequestBaseLine(BaseLine);

impl NodePullRequestBaseLine {
    /// A review request into the branch `name`.
    #[must_use]
    pub fn branch(name: &str) -> Self {
        Self(BaseLine::Branch(name.to_string()))
    }

    /// A review request stacked on the one `display_id` names, printed as
    /// stored: `#` or `!` followed by digits, or `None` for anything else.
    #[must_use]
    pub fn stacked_on(display_id: &str) -> Option<Self> {
        let digits = display_id
            .strip_prefix('#')
            .or_else(|| display_id.strip_prefix('!'))?;
        let is_display_id = !digits.is_empty() && digits.bytes().all(|byte| byte.is_ascii_digit());

        is_display_id.then(|| Self(BaseLine::StackedOn(display_id.to_string())))
    }
}

/// What a base line holds.
#[derive(Clone, Debug, Eq, PartialEq)]
enum BaseLine {
    Branch(String),
    StackedOn(String),
}

/// The title and body the host opens a node's draft review request with.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct NodePullRequestText {
    /// One line, at most as long as the title cleaner allows.
    pub title: String,
    /// The host lines, a blank line, and the cleaned rest of the message,
    /// at most [`FORGE_MARKDOWN_MAX_CHARS`] characters.
    pub body: String,
}

impl NodePullRequestText {
    /// Composes the text for `worktree` from `commit_message`, its first
    /// line that is not blank the title and its rest the body, with `base`
    /// as the second host line, cleaning model text with `cleaners`.
    ///
    /// The title falls back to [`Self::host_title`] when the first line
    /// cleans to nothing. The host lines name no forge, start with no `/`,
    /// and hold no `@`, `~`, `%`, `&`, or `$` before a word, whatever the
    /// base branch is called.
    #[must_use]
    pub fn compose(
        worktree: &TaskWorktreeId,
        commit_message: Option<&str>,
        base: &NodePullRequestBaseLine,
        cleaners: NodeTextCleaners,
    ) -> Self {
        let short_id = worktree_short_id(worktree);
        let message = commit_message
            .unwrap_or_default()
            .trim_start_matches(['\n', '\r', ' ']);
        let (subject, rest) = message.split_once('\n').unwrap_or((message, ""));
        let title = (cleaners.title)(subject).unwrap_or_else(|| Self::host_title(worktree));
        let base_line = match &base.0 {
            BaseLine::Branch(name) => {
                let name = (cleaners.title)(name).unwrap_or_else(|| "?".to_string());

                format!("Base: `{}`.", without_sigils(&name))
            }
            BaseLine::StackedOn(display_id) => format!("Stacked on {display_id}."),
        };
        let host = format!(
            "Draft opened by Agentty for a graph node (worktree {}).\n{base_line}",
            without_sigils(&short_id)
        );
        let room = FORGE_MARKDOWN_MAX_CHARS.saturating_sub(host.chars().count() + 2);
        let body = match model_body(rest, room, cleaners) {
            Some(model) => format!("{host}\n\n{model}"),
            None => host,
        };

        Self { title, body }
    }

    /// The host's own title for the pull request of `worktree`, `Agentty
    /// node <worktree>`, for when the model's or the forge's cleans to
    /// nothing.
    #[must_use]
    pub fn host_title(worktree: &TaskWorktreeId) -> String {
        format!("Agentty node {}", worktree_short_id(worktree))
    }
}

/// `rest` cleaned to at most `room` characters, cleaning a shorter cut
/// again when the cleaned text is too long, so the cleaner closes what the
/// cut opened, and `None` once nothing is left to cut.
/// The start of `worktree`'s id that host text names it by.
fn worktree_short_id(worktree: &TaskWorktreeId) -> String {
    worktree
        .worktree_id
        .chars()
        .take(WORKTREE_ID_CHARS)
        .collect()
}

fn model_body(rest: &str, room: usize, cleaners: NodeTextCleaners) -> Option<String> {
    let mut cleaned = (cleaners.body)(rest)?;
    let mut keep = room;
    while cleaned.chars().count() > room {
        if keep == 0 {
            return None;
        }
        keep = keep.saturating_sub(16);
        let cut = cleaned.chars().take(keep).collect::<String>();
        cleaned = (cleaners.body)(&cut)?;
    }

    Some(cleaned)
}

/// `text` with a space after every `@`, `~`, `%`, `&`, or `$` that starts a
/// word, so no host line references or mentions anything on any forge.
fn without_sigils(text: &str) -> String {
    let mut kept = String::with_capacity(text.len());
    let mut characters = text.chars().peekable();
    while let Some(character) = characters.next() {
        kept.push(character);
        if "@~%&$".contains(character)
            && characters
                .peek()
                .is_some_and(|next| next.is_alphanumeric() || *next == '_')
        {
            kept.push(' ');
        }
    }

    kept
}

#[cfg(test)]
#[path = "node_pull_request_text_test.rs"]
mod tests;
