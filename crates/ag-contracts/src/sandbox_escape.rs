//! Commands an in-process harness turn runs outside the native sandbox once
//! the user approves them through a clarification question.
//!
//! When the model asks to run a command outside the sandbox and the user
//! has not approved that exact command, the adapter refuses the call and
//! adds a [`SandboxEscapeRequest::question`] to the turn's questions. The
//! host turns the user's answer into an approval for the following turns
//! with [`SandboxEscapeRequest::from_question`] and
//! [`SandboxEscapeScope::from_answer`], and passes the approved commands
//! back through [`SandboxEscapes::Ask`].

use std::collections::BTreeSet;

use ag_protocol::QuestionItem;

/// First line of every sandbox-escape question.
const QUESTION_TITLE: &str = "Run outside the sandbox?";
/// Prefix of the last line of every sandbox-escape question.
const REASON_PREFIX: &str = "Reason: ";
/// Longest reason a question shows, in characters.
const MAX_REASON_CHARS: usize = 300;
/// Answer that approves the command for the turn that answers it.
const RUN_ONCE: &str = "Run it outside the sandbox";
/// Answer that approves the command for the rest of the session.
const ALWAYS_RUN: &str = "Always run this command outside the sandbox in this session";
/// Answer that keeps the command in the sandbox.
const KEEP_SANDBOXED: &str = "Keep it in the sandbox";

/// Whether a turn's model may ask to run commands outside the sandbox, and
/// which exact commands the user already approved.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub enum SandboxEscapes {
    /// The model cannot ask; every command stays inside the sandbox.
    #[default]
    Unavailable,
    /// The model can ask, giving a reason. The commands in `approved` run
    /// outside the sandbox exactly as written; any other is refused and
    /// asked as a question once the turn ends.
    Ask {
        /// Exact shell commands the user approved.
        approved: BTreeSet<String>,
    },
}

/// One command the model asked to run outside the sandbox, and why.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SandboxEscapeRequest {
    /// Exact shell source the model asked to run.
    pub command: String,
    /// The model's explanation, shown to the user on one line.
    pub reason: String,
}

impl SandboxEscapeRequest {
    /// Creates a request for `command`, with `reason` folded onto one line
    /// of at most 300 characters.
    ///
    /// Returns `None` when the command cannot be shown exactly as it runs:
    /// it is blank or holds anything but printable ASCII, spaces, and line
    /// breaks, so no hidden or look-alike character can change what an
    /// approval covers.
    #[must_use]
    pub fn new(command: &str, reason: &str) -> Option<Self> {
        let displayable = !command.trim().is_empty()
            && command
                .chars()
                .all(|character| character.is_ascii_graphic() || matches!(character, ' ' | '\n'));
        if !displayable {
            return None;
        }
        let folded = reason
            .split(|character: char| character.is_whitespace() || character.is_control())
            .filter(|word| !word.is_empty())
            .collect::<Vec<_>>()
            .join(" ");
        // A shortened reason stays within the limit, so a question's reason
        // folds to itself again.
        let reason = if folded.chars().count() > MAX_REASON_CHARS {
            folded
                .chars()
                .take(MAX_REASON_CHARS - 1)
                .chain(std::iter::once('…'))
                .collect()
        } else {
            folded
        };

        Some(Self {
            command: command.to_string(),
            reason,
        })
    }

    /// Returns the question that asks the user to approve this command,
    /// with the answers [`SandboxEscapeScope::from_answer`] recognizes.
    #[must_use]
    pub fn question(&self) -> QuestionItem {
        QuestionItem::with_options(
            format!(
                "{QUESTION_TITLE}\n{}\n{REASON_PREFIX}{}",
                self.command, self.reason
            ),
            vec![
                RUN_ONCE.to_string(),
                ALWAYS_RUN.to_string(),
                KEEP_SANDBOXED.to_string(),
            ],
        )
    }

    /// Returns the request whose [`Self::question`] has exactly the text
    /// `text`, or `None` for any other question.
    #[must_use]
    pub fn from_question(text: &str) -> Option<Self> {
        let body = text.strip_prefix(QUESTION_TITLE)?.strip_prefix('\n')?;
        let (command, reason) = body.rsplit_once(&format!("\n{REASON_PREFIX}"))?;
        let request = Self::new(command, reason)?;

        (request.question().text == text).then_some(request)
    }
}

/// How long an answer to a sandbox-escape question lets its command run
/// outside the sandbox.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SandboxEscapeScope {
    /// Only during the turn that carries the answer.
    NextTurn,
    /// For every later turn of the session.
    Session,
}

impl SandboxEscapeScope {
    /// Returns the approval an answer to a [`SandboxEscapeRequest::question`]
    /// grants, or `None` when the answer keeps the command in the sandbox
    /// or is free text.
    #[must_use]
    pub fn from_answer(answer: &str) -> Option<Self> {
        match answer {
            RUN_ONCE => Some(Self::NextTurn),
            ALWAYS_RUN => Some(Self::Session),
            _ => None,
        }
    }
}

#[cfg(test)]
#[path = "sandbox_escape_test.rs"]
mod tests;
