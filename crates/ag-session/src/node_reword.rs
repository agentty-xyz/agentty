//! Which commit messages of a node branch are not in their cleaned form, and
//! what to reword them to. Pure, so every rule is a table test.
//!
//! A node's commits are written by the host: one parent, a message cleaned by
//! [`crate::clean_forge_commit_message`], and Agentty's trailer after it.
//! When the cleaner changes, commits made before it hold messages that a
//! forge could show as a mention or an issue reference. The host rewords
//! only commits it wrote, and never an unclean one under a commit it did
//! not write, since rewording a commit rebuilds everything above it.
//!
//! The host reads Git and maps its answers to these types: `ag-session` does
//! not depend on `ag-git`.

use crate::clean_forge_commit_message;

/// One commit of a node branch's range, as the host read it.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum RewordCommit {
    /// The commit's full message, as its object holds it.
    Message(String),
    /// A commit whose message the host cannot judge, since a forge could
    /// show it otherwise than the host reads it.
    Unreadable,
}

/// What to do about the messages of a node branch's commits.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum RewordPlan {
    /// Every message is in its cleaned form.
    Clean,
    /// Reword: `messages` has one full message for each commit, oldest
    /// first, with those of the `changed` unclean commits cleaned and the
    /// others as they were.
    Reword {
        /// How many messages differ from the commits' own.
        changed: usize,
        /// The message of each commit, oldest first.
        messages: Vec<String>,
    },
    /// A message is not in its cleaned form, and the host cannot reword it
    /// without rewriting a commit it did not write: the unclean commit is
    /// not the host's own, or one that is not stands above the first unclean
    /// one.
    Foreign,
}

/// Decides how to reword `commits`, a node branch's range, oldest first, to
/// messages that end with `trailer` after a blank line and are otherwise in
/// the cleaned form.
///
/// A commit is the host's own when its message ends with `trailer` on a line
/// of its own after a blank line. A message that cleans to nothing becomes
/// the cleaned `fallback`. A commit that is clean stays as it is, and so does
/// every commit below the first unclean one; a clean commit above it is
/// rebuilt with the message it has, so it must be the host's own too.
#[must_use]
pub fn reword_plan(commits: &[RewordCommit], trailer: &str, fallback: &str) -> RewordPlan {
    let kinds = commits
        .iter()
        .map(|commit| CommitKind::of(commit, trailer))
        .collect::<Vec<_>>();
    let Some(first) = kinds.iter().position(|kind| kind.is_unclean) else {
        return RewordPlan::Clean;
    };
    if kinds[first..].iter().any(|kind| !kind.is_own) {
        return RewordPlan::Foreign;
    }
    let fallback = clean_forge_commit_message(fallback).unwrap_or_default();
    let messages = kinds
        .iter()
        .map(|kind| {
            if !kind.is_unclean {
                return kind.text.to_string();
            }
            let body = own_body(kind.text, trailer).unwrap_or(kind.text);
            let cleaned = clean_forge_commit_message(body).unwrap_or_else(|| fallback.clone());

            format!("{cleaned}\n\n{trailer}\n")
        })
        .collect();

    RewordPlan::Reword {
        changed: kinds.iter().filter(|kind| kind.is_unclean).count(),
        messages,
    }
}

/// Whether `message`, the full message of a node worktree commit, is one the
/// host could have written: in its cleaned form, alone or followed by a
/// blank line and `trailer`.
#[must_use]
pub fn is_clean_node_commit_message(message: &str, trailer: &str) -> bool {
    let message = message.trim_end();
    let cleaned_part = own_body(message, trailer).unwrap_or(message);

    clean_forge_commit_message(cleaned_part).as_deref() == Some(cleaned_part)
}

/// What the host says in the chat about the `changed` commit messages of
/// node `node` it reworded, so that none mentions anyone or references an
/// issue once published.
#[must_use]
pub fn reworded_wording(node: &str, changed: usize) -> String {
    let messages = if changed == 1 {
        "1 commit message".to_string()
    } else {
        format!("{changed} commit messages")
    };

    format!(
        "Reworded {messages} of node \"{node}\" so that none mentions anyone or references an \
         issue once published."
    )
}

/// What the plan knows about one commit.
struct CommitKind<'commit> {
    /// Whether the commit is one the host wrote.
    is_own: bool,
    /// Whether its message is not in its cleaned form.
    is_unclean: bool,
    /// Its message, empty when the host cannot read it.
    text: &'commit str,
}

impl<'commit> CommitKind<'commit> {
    fn of(commit: &'commit RewordCommit, trailer: &str) -> Self {
        match commit {
            RewordCommit::Message(message) => Self {
                is_own: own_body(message, trailer).is_some(),
                is_unclean: !is_clean_node_commit_message(message, trailer),
                text: message,
            },
            RewordCommit::Unreadable => Self {
                is_own: false,
                is_unclean: true,
                text: "",
            },
        }
    }
}

/// The part of `message` before its trailing `trailer`, which follows a
/// blank line, or `None` when the message does not end with it.
fn own_body<'message>(message: &'message str, trailer: &str) -> Option<&'message str> {
    message
        .trim_end()
        .strip_suffix(trailer)
        .and_then(|body| body.strip_suffix("\n\n"))
}

#[cfg(test)]
#[path = "node_reword_test.rs"]
mod tests;
