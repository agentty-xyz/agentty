//! Read-only transcripts of a session's settled turns, for hosts that show
//! what an in-process harness session put into and got out of its model.
//!
//! A transcript carries prompts, model output, and tool results: treat it as
//! session content, never telemetry, and never replay it to a provider.

use std::time::{Duration, SystemTime};

use crate::{AgentError, AgentFuture};

/// Reads the durable transcript of a session.
#[cfg_attr(any(test, feature = "test-utils"), mockall::automock)]
pub trait SessionTranscriptClient: Send + Sync {
    /// Returns every settled turn of `session_id`, oldest first; a session
    /// whose harness keeps no transcript returns no turns.
    ///
    /// The read may wait on the session's database, which can first apply
    /// migrations or settle turns whose lease expired, so hosts call it off
    /// their foreground task.
    ///
    /// # Errors
    /// Returns an error when the transcript exists but cannot be read.
    fn load(&self, session_id: String) -> AgentFuture<Result<Vec<TranscriptTurn>, AgentError>>;
}

/// One settled turn of a session transcript.
///
/// Build one with [`Self::new`] and set the other fields on it.
#[derive(Clone, Debug, Eq, PartialEq)]
#[non_exhaustive]
pub struct TranscriptTurn {
    /// Times the model request that failed the turn was sent, the first
    /// included: more than `1` once its retries ran out. `None` when the
    /// turn did not fail on a model request or the harness did not record
    /// them.
    pub attempts: Option<u32>,
    /// Why a failed or interrupted turn stopped, when the harness recorded
    /// a reason; a run limit or cost cap names what it reached after a
    /// colon, such as `budget_exhausted:cost`.
    pub failure: Option<String>,
    /// When the turn settled.
    pub finished_at: SystemTime,
    /// Durable position of the turn within its session, from zero.
    pub index: u64,
    /// The turn's input blocks in order, as text; a block that is not text,
    /// such as an image, reads `[image input]`.
    pub input: Vec<String>,
    /// Host instructions given for this turn only.
    pub instructions: Option<String>,
    /// What the model produced, in order.
    pub items: Vec<TranscriptItem>,
    /// Time the model request that failed the turn waited between its
    /// attempts in total, where [`Self::attempts`] is known.
    pub retry_wait: Option<Duration>,
    /// When the turn was admitted.
    pub started_at: SystemTime,
    /// How the turn ended.
    pub status: TranscriptTurnStatus,
    /// Tokens of the turn's completed model requests, when known.
    pub usage: Option<TranscriptUsage>,
}

impl TranscriptTurn {
    /// Returns the turn at `index` that was admitted at `started_at` and
    /// settled with `status` at `finished_at`, with no input, instructions,
    /// items, failure, or usage.
    pub fn new(
        index: u64,
        status: TranscriptTurnStatus,
        started_at: SystemTime,
        finished_at: SystemTime,
    ) -> Self {
        Self {
            attempts: None,
            failure: None,
            finished_at,
            index,
            input: Vec::new(),
            instructions: None,
            items: Vec::new(),
            retry_wait: None,
            started_at,
            status,
            usage: None,
        }
    }
}

/// How a settled transcript turn ended.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum TranscriptTurnStatus {
    /// The turn committed its final output.
    Completed,
    /// The turn failed, for example on a model error or a run limit.
    Failed,
    /// The turn was cancelled or abandoned.
    Interrupted,
}

/// Tokens one transcript turn used.
///
/// Build one with [`Self::new`] and set the other fields on it.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
#[non_exhaustive]
pub struct TranscriptUsage {
    /// Input tokens served from the provider's prompt cache.
    pub cache_read: u64,
    /// Input tokens, including `cache_read`.
    pub input: u64,
    /// Output tokens, including `reasoning`.
    pub output: u64,
    /// Reasoning tokens, or `None` when a model request of the turn did not
    /// report its count; `Some(0)` is a reported zero.
    pub reasoning: Option<u64>,
    /// Model requests of the turn whose provider reported no input or output
    /// count. While it is not zero, `input` and `output` are lower bounds,
    /// and no request reported usage when both are also zero.
    pub unreported_requests: u32,
}

impl TranscriptUsage {
    /// Returns usage of `input` and `output` tokens, with no cached input,
    /// an unknown reasoning count, and no unreported request.
    pub fn new(input: u64, output: u64) -> Self {
        Self {
            cache_read: 0,
            input,
            output,
            reasoning: None,
            unreported_requests: 0,
        }
    }

    /// Returns whether no model request of the turn reported its input or
    /// output count, which leaves every count unknown.
    pub fn is_unreported(&self) -> bool {
        self.unreported_requests > 0 && self.input == 0 && self.output == 0
    }
}

/// One thing the model produced in a transcript turn.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum TranscriptItem {
    /// Assistant text written beside tool calls.
    Message(String),
    /// The validated final output of a completed turn, as text: plain text,
    /// or pretty-printed JSON.
    Output(String),
    /// Readable provider reasoning.
    Reasoning(String),
    /// A tool call and the result the model received.
    ToolCall(TranscriptToolCall),
}

/// A tool call of a transcript turn and its result.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct TranscriptToolCall {
    /// Whether the call was answered before the turn stopped.
    pub answered: bool,
    /// Arguments as the model sent them, as JSON text.
    pub arguments: String,
    /// Tool name the model called.
    pub name: String,
    /// Result text the model received; empty when unanswered.
    pub output: String,
}

#[cfg(test)]
#[path = "transcript_test.rs"]
mod tests;
