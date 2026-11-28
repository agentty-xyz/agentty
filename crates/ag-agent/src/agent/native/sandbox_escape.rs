//! Approval of `bash` commands a session turn's model asks to run outside
//! the native sandbox.
//!
//! The user approves such commands by answering a clarification question,
//! never while the turn waits: a command the user already approved runs
//! outside the sandbox, and any other is refused with feedback and asked as
//! a question once the turn ends.

use std::collections::BTreeSet;
use std::sync::{Mutex, PoisonError};

use ag_contracts::SandboxEscapeRequest;
use ag_harness::tool::ToolEffects;
use ag_harness::{ApprovalHandler, ApprovalRequest, Decision};
use ag_protocol::QuestionItem;
use async_trait::async_trait;
use serde_json::Value;

/// Feedback for a command the user has not approved yet.
const ASK_FEEDBACK: &str = "Running this command outside the sandbox needs the user's approval, \
                            which Agentty asks for when this turn ends. Continue without it and \
                            do not ask about it yourself. Once the user approves, run exactly the \
                            same command again with `outside_sandbox_reason`.";
/// Feedback for a command the user could not see exactly as it runs.
const UNDISPLAYABLE_FEEDBACK: &str = "This command cannot run outside the sandbox: the user must \
                                      see exactly what runs, so it may contain only printable \
                                      ASCII characters, spaces, and line breaks.";

/// One session turn's sandbox-escape approvals.
pub(crate) struct SandboxEscapeApprovals {
    approved: BTreeSet<String>,
    requested: Mutex<Vec<SandboxEscapeRequest>>,
}

impl SandboxEscapeApprovals {
    /// Creates the approvals of a turn whose user approved the exact
    /// commands in `approved`.
    pub(crate) fn new(approved: BTreeSet<String>) -> Self {
        Self {
            approved,
            requested: Mutex::new(Vec::new()),
        }
    }

    /// Puts [`Self::questions`] before the model's own `questions`, so the
    /// host's question limit drops the model's first: the model is told
    /// not to ask about these commands itself, so a dropped one would never
    /// reach the user.
    pub(crate) fn prepend_questions(&self, questions: &mut Vec<QuestionItem>) {
        questions.splice(0..0, self.questions());
    }

    /// Returns one question for each distinct command the turn asked to
    /// run outside the sandbox without approval, in the order it asked.
    pub(crate) fn questions(&self) -> Vec<QuestionItem> {
        self.requested
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .iter()
            .map(SandboxEscapeRequest::question)
            .collect()
    }

    /// Decides one request to run `command` outside the sandbox for
    /// `reason`.
    fn decide_escape(&self, command: &str, reason: &str) -> Decision {
        if self.approved.contains(command) {
            return Decision::AllowUnsandboxed;
        }
        let Some(request) = SandboxEscapeRequest::new(command, reason) else {
            return Decision::Deny {
                feedback: UNDISPLAYABLE_FEEDBACK.to_string(),
            };
        };
        let mut requested = self
            .requested
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if !requested.iter().any(|asked| asked.command == command) {
            requested.push(request);
        }

        Decision::Deny {
            feedback: ASK_FEEDBACK.to_string(),
        }
    }
}

#[async_trait]
impl ApprovalHandler for SandboxEscapeApprovals {
    /// Allows every call that stays inside the sandbox, and decides those
    /// that ask to leave it.
    async fn decide(&self, request: &ApprovalRequest) -> Decision {
        if request.effects != ToolEffects::ExecutesUnsandboxed {
            return Decision::Allow;
        }
        let command = request
            .arguments
            .get("command")
            .and_then(Value::as_str)
            .unwrap_or_default();

        self.decide_escape(command, request.reason.as_deref().unwrap_or_default())
    }
}

#[cfg(test)]
#[path = "sandbox_escape_test.rs"]
mod tests;
