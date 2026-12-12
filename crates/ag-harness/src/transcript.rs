//! Read-only transcripts of a session's settled turns, returned by
//! [`crate::Session::transcript`] for the turns a [`TurnRange`] selects.
//!
//! Like [`crate::event`] items, a transcript carries prompts, model output,
//! and tool results: treat it as session content. [`TurnRecord`] and
//! [`TurnRange`] derive `Serialize`, `Deserialize`, and `JsonSchema`, so the
//! same shapes can be sent over a wire protocol. A transcript reuses the
//! [`Item`] type of live run events for what each turn produced.

use std::ops::Range;
use std::time::{Duration, SystemTime};

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64_STANDARD;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::error::{ErrorKind, ErrorKindName, ErrorKindWireError};
use crate::event::{Item, RunEvent, RunEventKind, ToolCallItem, ToolCallStatus, TurnIndex};
use crate::input::InputBlock;
use crate::limit::LimitKind;
use crate::model::ModelMessage;
use crate::run::{RunOutput, Usage};
use crate::schema_contract;
use crate::store::StoredTurn;
use crate::tool::ToolCall;
use crate::turn::TurnError;
use crate::usage::{Cost, TurnUsage};

/// Which settled turns a transcript returns, oldest first.
///
/// Only settled turns count: a turn still running is never returned and
/// never counts toward [`Self::Last`]. Selection first keeps the turns from
/// [`Self::start`] up to, not including, [`Self::end`], then keeps at most
/// the newest [`Self::newest`] of them. On the wire it is an object tagged
/// by `type`: `{"type": "all"}`, `{"type": "last", "count": 2}`, or
/// `{"type": "span", "start": 1, "end": 3}`.
#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(from = "TurnRangeFields", into = "TurnRangeFields")]
#[non_exhaustive]
pub enum TurnRange {
    /// Every settled turn.
    All,
    /// The newest settled turns, at most this many.
    Last(u64),
    /// The settled turns whose index lies in the half-open range.
    Span(Range<TurnIndex>),
}

impl TurnRange {
    /// Returns the first index the range may select.
    pub fn start(&self) -> TurnIndex {
        match self {
            Self::All | Self::Last(_) => TurnIndex::new(0),
            Self::Span(span) => span.start,
        }
    }

    /// Returns the exclusive index bound, or `None` when unbounded.
    pub fn end(&self) -> Option<TurnIndex> {
        match self {
            Self::All | Self::Last(_) => None,
            Self::Span(span) => Some(span.end),
        }
    }

    /// Returns how many of the newest settled turns between [`Self::start`]
    /// and [`Self::end`] the range keeps, or `None` to keep all of them.
    pub fn newest(&self) -> Option<u64> {
        match self {
            Self::All | Self::Span(_) => None,
            Self::Last(count) => Some(*count),
        }
    }

    /// Returns the range as stored positions: the first, the exclusive end,
    /// and how many newest turns to keep, `-1` for all, as SQLite's `LIMIT`
    /// reads it.
    pub(crate) fn stored_bounds(&self) -> (i64, i64, i64) {
        let position = |index: TurnIndex| i64::try_from(index.get()).unwrap_or(i64::MAX);

        (
            position(self.start()),
            self.end().map_or(i64::MAX, position),
            self.newest()
                .map_or(-1, |count| i64::try_from(count).unwrap_or(i64::MAX)),
        )
    }
}

impl From<TurnRangeFields> for TurnRange {
    fn from(fields: TurnRangeFields) -> Self {
        match fields {
            TurnRangeFields::All => Self::All,
            TurnRangeFields::Last { count } => Self::Last(count),
            TurnRangeFields::Span { end, start } => Self::Span(start..end),
        }
    }
}

/// Wire form of a [`TurnRange`].
#[derive(Deserialize, JsonSchema, Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
#[schemars(rename = "TurnRange")]
enum TurnRangeFields {
    /// Every settled turn.
    All,
    /// The newest settled turns, at most `count`.
    Last {
        /// How many of the newest settled turns to keep.
        count: u64,
    },
    /// The settled turns from `start` up to, not including, `end`.
    Span {
        /// Exclusive index bound.
        end: TurnIndex,
        /// First index selected.
        start: TurnIndex,
    },
}

impl From<TurnRange> for TurnRangeFields {
    fn from(range: TurnRange) -> Self {
        match range {
            TurnRange::All => Self::All,
            TurnRange::Last(count) => Self::Last { count },
            TurnRange::Span(span) => Self::Span {
                end: span.end,
                start: span.start,
            },
        }
    }
}

/// How a settled turn ended.
#[derive(Clone, Copy, Debug, Deserialize, Eq, Hash, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum TurnStatus {
    /// The turn committed its final output.
    Completed,
    /// The turn failed, for example on a model error or a run limit.
    Failed,
    /// The turn was cancelled or its owner stopped renewing it.
    Interrupted,
}

/// One settled turn of a session transcript.
#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[non_exhaustive]
pub struct TurnRecord {
    /// Price of [`Self::usage`], or `None` when the usage is unknown or
    /// derived from a stored outcome, or the turn's model had no
    /// [`crate::catalog::Pricing`].
    pub cost: Option<Cost>,
    /// Why a failed or cancelled turn stopped; `None` for a completed turn
    /// and for a turn interrupted because its owner stopped renewing it.
    pub error: Option<TurnFailure>,
    /// When the turn settled, to the second for SQLite sessions; on the
    /// wire, milliseconds since the Unix epoch.
    #[schemars(with = "u64")]
    #[serde(
        deserialize_with = "RunEvent::deserialize_at",
        serialize_with = "RunEvent::serialize_at"
    )]
    pub finished_at: SystemTime,
    /// The turn's input blocks in order.
    pub input: Vec<TranscriptInput>,
    /// Host instructions given for this turn only.
    pub instructions: Option<String>,
    /// What the model produced, in order: reasoning, assistant text, tool
    /// calls with their results, and, for a completed turn, the final
    /// output last. A tool call reports
    /// [`ToolCallStatus::Answered`] with its result, or
    /// [`ToolCallStatus::Unanswered`] with empty output when
    /// the turn stopped before answering it, and an empty summary.
    pub items: Vec<Item>,
    /// When the turn was admitted, to the second for SQLite sessions; on the
    /// wire, milliseconds since the Unix epoch.
    #[schemars(with = "u64")]
    #[serde(
        deserialize_with = "RunEvent::deserialize_at",
        serialize_with = "RunEvent::serialize_at"
    )]
    pub started_at: SystemTime,
    /// How the turn ended.
    pub status: TurnStatus,
    /// Durable position of the turn within its session.
    pub turn: TurnIndex,
    /// Tokens of the turn's completed model requests, also for a failed or
    /// interrupted turn. A turn recorded before usage was stored, or by a
    /// store that does not record it, reports the usage of its stored
    /// outcome, kept only for turns run with a host request ID, and `None`
    /// without one.
    pub usage: Option<Usage>,
}

impl TurnRecord {
    /// Builds the transcript record of the settled `turn`.
    pub(crate) fn from_stored(turn: StoredTurn) -> Self {
        let usage = TurnUsage::settled(turn.usage, turn.outcome.as_ref());
        let mut record = Self {
            cost: usage.and_then(|usage| usage.cost),
            // A record naming no kind, such as an expired lease's
            // `interrupted`, reports no failure.
            error: turn
                .error_type
                .as_deref()
                .and_then(ErrorKind::from_stored_name)
                .map(|kind| TurnFailure {
                    attempts: turn.error_attempts,
                    kind,
                    retry_wait: turn.error_retry_wait,
                }),
            finished_at: turn.finished_at,
            input: Vec::new(),
            instructions: None,
            items: Vec::new(),
            started_at: turn.started_at,
            status: turn.status,
            turn: TurnIndex::from_position(turn.position),
            usage: usage.map(|usage| usage.usage),
        };
        // Only a completed turn has a final answer; a failed or interrupted
        // one keeps the answers cut short before it stopped as messages.
        let last = (turn.status == TurnStatus::Completed)
            .then(|| {
                turn.messages.iter().rposition(|message| {
                    matches!(
                        message,
                        ModelMessage::Assistant(_) | ModelMessage::AssistantReasoning { .. }
                    )
                })
            })
            .flatten();
        let mut cut_short = String::new();
        for (index, message) in turn.messages.into_iter().enumerate() {
            let answer = (Some(index) == last, &mut cut_short);
            record.push_message(message, turn.text_output, answer);
        }

        record
    }

    /// Adds one persisted message of the turn; `answer` says whether it is
    /// the turn's last answer, and holds the text answers cut short before
    /// it.
    fn push_message(
        &mut self,
        message: ModelMessage,
        text_output: bool,
        answer: (bool, &mut String),
    ) {
        match message {
            ModelMessage::User(text) => self.input.push(TranscriptInput::Text { text }),
            ModelMessage::UserInput(input) => self
                .input
                .extend(input.blocks().iter().map(TranscriptInput::from)),
            ModelMessage::Instructions(text) => self.instructions = Some(text),
            ModelMessage::AssistantToolCall(call) => self.push_calls(&[call]),
            ModelMessage::AssistantToolCalls(calls) => self.push_calls(&calls),
            ModelMessage::ToolResult {
                call_id, content, ..
            } => self.answer_call(&call_id, content),
            ModelMessage::Assistant(content) => self.push_answer(content, text_output, answer),
            ModelMessage::AssistantReasoning {
                content,
                reasoning_content,
            } => {
                self.push_reasoning(Some(&reasoning_content));
                self.push_answer(content, text_output, answer);
            }
            ModelMessage::System(_) => {}
        }
    }

    /// Adds the readable text of a response's `reasoning_content`, if it
    /// has any; see [`Item::reasoning_text`].
    fn push_reasoning(&mut self, reasoning_content: Option<&str>) {
        if let Some(text) = reasoning_content.and_then(Item::reasoning_text) {
            self.items.push(Item::Reasoning { text });
        }
    }

    /// Adds a tool-call response: the reasoning and assistant text that
    /// travel with its first call, then every call, still unanswered.
    fn push_calls(&mut self, calls: &[ToolCall]) {
        let first = calls.first();
        self.push_reasoning(first.and_then(ToolCall::reasoning_content));
        if let Some(text) = first.and_then(ToolCall::assistant_text) {
            self.items.push(Item::Message {
                text: text.to_string(),
            });
        }
        self.items.extend(
            calls
                .iter()
                .map(|call| Item::ToolCall(ToolCallItem::unanswered(call))),
        );
    }

    /// Records `content` as the result of the unanswered call `call_id`.
    fn answer_call(&mut self, call_id: &str, content: String) {
        let call = self.items.iter_mut().rev().find_map(|item| match item {
            Item::ToolCall(call)
                if call.call_id == call_id && call.status == ToolCallStatus::Unanswered =>
            {
                Some(call)
            }
            _ => None,
        });
        if let Some(call) = call {
            call.output = content;
            call.status = ToolCallStatus::Answered;
        }
    }

    /// Adds an assistant answer. Only a completed turn's last answer is its
    /// final output: text in text output mode, joined after the answers cut
    /// short before it as the live run joined them, otherwise its JSON, kept
    /// as text if it does not parse. Any other answer is one its provider
    /// cut short, added as a message as the live run streamed it.
    fn push_answer(
        &mut self,
        content: String,
        text_output: bool,
        (last, cut_short): (bool, &mut String),
    ) {
        if !last {
            if text_output {
                cut_short.push_str(&content);
            }
            self.items.push(Item::Message { text: content });

            return;
        }
        let output = if text_output {
            let mut answer = std::mem::take(cut_short) + &content;
            schema_contract::clip_to_content_bound(&mut answer);

            RunOutput::Text(answer)
        } else {
            serde_json::from_str(&content).map_or(RunOutput::Text(content.clone()), RunOutput::Json)
        };
        self.items.push(Item::Output { output });
    }
}

/// Why a settled turn stopped, as [`crate::event::RunFailure`] reports a
/// live run's failure without its message.
///
/// On the wire it is an object with `kind`, for `budget_exhausted` the
/// `limit` it reached, and, when known, the failed model request's
/// `attempts` and `retry_wait_ms`.
#[derive(Clone, Copy, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(into = "TurnFailureFields", try_from = "TurnFailureFields")]
#[non_exhaustive]
pub struct TurnFailure {
    /// Times the model request that failed the turn was sent, the first
    /// included, as [`crate::RunError::attempts`] reports them: more than
    /// `1` once its retries ran out. `None` for a failure of anything but a
    /// model request, when the request did not report them, and for a turn
    /// recorded before they were stored.
    pub attempts: Option<u32>,
    /// Failure classification, as the live run reported it;
    /// [`ErrorKind::Cancelled`] for a cancelled turn.
    pub kind: ErrorKind,
    /// Time the failed model request waited between its attempts in total,
    /// where [`Self::attempts`] is reported; in whole milliseconds as
    /// `retry_wait_ms` on the wire.
    pub retry_wait: Option<Duration>,
}

impl TurnFailure {
    /// Returns the failure a store records for a turn that stopped on
    /// `error`.
    pub(crate) fn of(error: &TurnError) -> Self {
        let (attempts, retry_wait) = match error {
            TurnError::Model(error) => (error.attempts(), error.retry_wait()),
            _ => (None, None),
        };

        Self {
            attempts,
            kind: error.kind(),
            retry_wait,
        }
    }
}

/// One input block of a transcript turn.
#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
#[non_exhaustive]
pub enum TranscriptInput {
    /// An image.
    Image {
        /// Standard base64 encoding of the image bytes.
        data: String,
        /// IANA media type, such as `image/png`.
        media_type: String,
    },
    /// A text segment.
    Text {
        /// The text.
        text: String,
    },
}

impl From<&InputBlock> for TranscriptInput {
    fn from(block: &InputBlock) -> Self {
        match block {
            InputBlock::Image(image) => Self::Image {
                data: BASE64_STANDARD.encode(image.bytes()),
                media_type: image.media_type().as_str().to_string(),
            },
            InputBlock::Text(text) => Self::Text { text: text.clone() },
        }
    }
}

impl TryFrom<TurnFailureFields> for TurnFailure {
    type Error = ErrorKindWireError;

    fn try_from(fields: TurnFailureFields) -> Result<Self, Self::Error> {
        Ok(Self {
            attempts: fields.attempts,
            kind: fields.kind.with_limit(fields.limit)?,
            retry_wait: fields.retry_wait_ms.map(Duration::from_millis),
        })
    }
}

/// Wire form of a [`TurnFailure`].
#[derive(Deserialize, JsonSchema, Serialize)]
#[schemars(rename = "TurnFailure")]
struct TurnFailureFields {
    /// Times the model request that failed the turn was sent, the first
    /// included, when known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    attempts: Option<u32>,
    /// Failure classification; `cancelled` for a cancelled turn.
    kind: ErrorKindName,
    /// The run limit a `budget_exhausted` turn reached.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    limit: Option<LimitKind>,
    /// Milliseconds the failed model request waited between its attempts
    /// in total, where `attempts` is known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    retry_wait_ms: Option<u64>,
}

impl From<TurnFailure> for TurnFailureFields {
    fn from(failure: TurnFailure) -> Self {
        Self {
            attempts: failure.attempts,
            kind: failure.kind.into(),
            limit: match failure.kind {
                ErrorKind::BudgetExhausted(limit) => Some(limit),
                _ => None,
            },
            retry_wait_ms: failure.retry_wait.map(RunEventKind::whole_millis),
        }
    }
}

#[cfg(test)]
#[path = "transcript_test.rs"]
mod tests;
