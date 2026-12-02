//! Model-aware projection of bounded session history into provider requests.

use std::cmp::Reverse;
use std::collections::{HashMap, HashSet};
use std::fmt::Write as _;
use std::num::NonZeroU64;
use std::ops::Range;

use askama::Template;
use serde::Deserialize;
use serde_json::{Map, Value, json};
use thiserror::Error;

use crate::bash::Enforcement;
use crate::calibration::UNCALIBRATED_CAPACITY_PERCENT;
use crate::error::ErrorKind;
use crate::input::TurnInput;
use crate::lifecycle::ContextSummaryTrigger;
use crate::model::{ModelMessage, ModelRequest};
use crate::round_summary::{self, CoveredCalls, RoundSummaryJob, SOURCE_TEXT_LEVELS};
use crate::schema_contract::OutputSchema;
use crate::session_model::{self, RecordedModel, ReplayTarget};
use crate::template_text::without_final_newline;
use crate::tool::{
    Builtin, ReadAction, ReadArguments, ToolCall, ToolCallArguments, ToolDefinition,
};
use crate::tool_handler::ToolEntry;
use crate::turn::{ContextActivity, TurnError, TurnOptions};
use crate::{compaction, read};

/// Share, in percent, of the request capacity left after reserved output
/// that an over-budget request's results, reasoning, and `write` patches are
/// cleared down to. A request is reduced only once it exceeds the budget,
/// and then deeply, so the following tool rounds append to one reduced
/// prefix for several requests instead of each clearing one more result.
pub(crate) const FIT_TARGET_PERCENT: u64 = 50;

/// Share, in percent, of the request capacity left after reserved output
/// that dropping whole history turns and earlier tool rounds stops at. A
/// dropped round also loses the text the model wrote beside its calls, so
/// rounds are dropped only down to this shallower share, once clearing could
/// not reach [`FIT_TARGET_PERCENT`].
pub(crate) const DROP_TARGET_PERCENT: u64 = 70;

/// Tool results of the current turn, newest first and by whole rounds, that
/// an over-budget request keeps whole, with their rounds' reasoning and
/// patches, until every older result, and every older reasoning and patch
/// outside [`KEEP_REASONING_PERCENT`], is cleared. The latest round is always
/// kept, however many results it holds.
pub(crate) const KEEP_RECENT_RESULTS: usize = 5;

/// Share, in percent, of the request capacity left after reserved output
/// within which the call messages of the current turn's newest earlier
/// rounds, newest first, keep their provider reasoning, with any `write`
/// patches beside it, after their results are cleared. A model that keeps
/// its findings only in reasoning loses them with that reasoning, so these
/// messages outlive the results they describe and are never cleared to
/// reach [`FIT_TARGET_PERCENT`], nor their rounds dropped to reach
/// [`DROP_TARGET_PERCENT`]. They lose their reasoning, in one rewrite like
/// any older call message, once newer rounds push them out of this share,
/// or before a replayed history turn would be dropped, and their rounds are
/// dropped only when the request would not fit otherwise. A tenth holds many
/// rounds of short notes and bounds what long reasoning costs.
pub(crate) const KEEP_REASONING_PERCENT: u64 = 10;

/// Share, in percent, of the request capacity left after reserved output
/// that one tool result may keep. A `read` result is cut to it as it runs;
/// any other result of the latest round still larger once a request exceeds
/// the budget is cut to it while the round is new, so the cut costs no cached
/// prefix. A quarter still holds a large file page, so one oversized output
/// never forces earlier rounds out of the request.
pub(crate) const RESULT_CAP_PERCENT: u64 = 25;

/// Share, in percent, of the request capacity left after reserved output
/// that the latest round's results may keep together. A `read` that runs
/// past it is deferred with the call that fetches it; once a request exceeds
/// the budget, the new round's largest results are cut to one common size
/// within it. Half leaves a fifth of the capacity below
/// [`DROP_TARGET_PERCENT`] for instructions and the older rounds' notices.
pub(crate) const LATEST_ROUND_CAP_PERCENT: u64 = 50;

/// Share, in percent, of the request capacity left after reserved output
/// that the current turn's latest earlier rounds keep whole when the rounds
/// before them are summarized; the latest round is always kept.
pub(crate) const SUMMARY_KEEP_TAIL_PERCENT: u64 = 25;

/// Share, in percent, of the request capacity left after reserved output
/// that earlier rounds not yet summarized must weigh before a request that
/// outgrew the budget asks for a summary, so the extra model request only
/// runs when it replaces enough content.
pub(crate) const SUMMARY_MIN_SOURCE_PERCENT: u64 = 20;

/// Share, in percent, of the request capacity left after reserved output
/// that one summary may use, bounded by [`compaction::MAX_SUMMARY_BYTES`].
pub(crate) const SUMMARY_MAX_PERCENT: u64 = 15;

/// Failed summaries after which a turn stops requesting them and only
/// reduces its requests deterministically.
pub(crate) const MAX_SUMMARY_FAILURES_PER_TURN: usize = 2;

/// Share, in percent, of a request's message weight that clearing the older
/// tool results later calls superseded must save before a request within
/// the budget clears them. A file read before the model rewrote it, or one
/// it read again, shows outdated or duplicate text the model may still act
/// on, but clearing it rewrites the cached prefix from that result on, so
/// stale results are cleared together, only once removing them shrinks
/// every following request by a large share.
pub(crate) const STALE_RESULTS_PERCENT: u64 = 25;

/// Placeholder that replaces cleared provider reasoning. Providers that
/// require reasoning on replayed assistant tool calls still receive a
/// non-empty value.
pub(crate) const CLEARED_REASONING: &str =
    without_final_newline(include_str!("template/reasoning_cleared_placeholder.txt"));

/// `status` of the result that answers a call to a tool the turn does not
/// make available; such a call never ran.
pub(crate) const UNAVAILABLE_STATUS: &str = "unavailable";

/// How a notice naming a newer result in `superseded_by` tells the model to
/// use it. A notice is never rewritten once sent, and the newer result may be
/// cleared or cut later, so the guidance covers both.
macro_rules! newer_result_guidance {
    () => {
        "Use that newer result while it is shown; if it was cleared or cut too, what it lacks is \
         not available, so read it again before using it."
    };
}

/// Leading bytes of every cleared-result notice, so a notice loaded from
/// reduced history is never cleared again.
const CLEARED_RESULT_PREFIX: &str = r#"{"context_cleared":"#;

/// Leading bytes of the result that answers a repeated `read` without
/// running it, so that result never supersedes the read it points to.
const REPEATED_READ_PREFIX: &str = r#"{"unchanged":true,"#;

/// Leading bytes of the result that stands in for a `read` whose result its
/// round had no room for, so that result never supersedes an earlier read.
const DEFERRED_READ_PREFIX: &str = r#"{"deferred":"#;

/// Notice that replaces a repeated-read result once the earlier result it
/// points to was cleared.
const CLEARED_REPEAT_NOTICE: &str = "This read repeated an earlier read whose result was since \
                                     cleared or cut to fit the context window, so what it no \
                                     longer shows is not available. Read it again, narrowed with \
                                     offset/limit, before using it.";

/// Notice that replaces a repeated-read result once the earlier result it
/// points to was cleared because a later read returned it again.
const SUPERSEDED_REPEAT_NOTICE: &str = concat!(
    "This read repeated an earlier read whose result was since cleared because a later read, \
     named in superseded_by, returned it again. ",
    newer_result_guidance!()
);

/// Outcome fields of a `bash` or `write` result kept in its cleared notice.
const OUTCOME_KEYS: [&str; 7] = [
    "execution_failure",
    "exit_code",
    "path",
    "pipe_status",
    "signal",
    "status",
    "termination",
];

/// Longest outcome string value kept in a cleared notice.
const MAX_OUTCOME_VALUE_BYTES: usize = 256;

/// Most numbers an outcome array, such as a pipeline's exit statuses, may
/// hold to be kept in a cleared notice.
const MAX_OUTCOME_ARRAY_ITEMS: usize = 64;

/// Multiple of the history byte limit up to which a turn too large to load
/// whole is still weighed in its elided form. A larger turn loads only in
/// brief form, so a store never reads more than this multiple of the limit
/// for one turn.
pub(crate) const ELIDED_SOURCE_LIMIT_FACTOR: usize = 8;

/// Approximate request-weight budget for one registered model configuration.
///
/// Weights are deterministic approximations produced by a [`ContextEstimator`];
/// they never claim exact provider token counts. Every harness requires one:
/// [`crate::HarnessBuilder`] derives it from the model's declared
/// [`crate::model::Model::profile`] unless
/// [`crate::HarnessBuilder::context_budget`] overrides it, `Harness::new`
/// takes it explicitly, and a registration's [`crate::model::ModelProfile`]
/// supplies it for `Harness::from_registry`. Like the profile, the budget
/// never enters request fingerprints or stored history. The budget governs
/// every provider request of a turn: the initial request replays the session's
/// history in its sticky stored projection, re-projected only once that
/// history outgrows what the budget leaves for it. Within a turn, requests only
/// append until one exceeds the budget; that request is reduced once, deeply,
/// by clearing older tool results that a later call superseded, capping the new
/// round's oversized tool results (a `read` result by whole lines, as when it
/// ran, any other to a head and tail excerpt), clearing the other older tool
/// results, then reasoning and write patches, keeping the newest results whole
/// longest and the newest rounds' reasoning within a tenth of the capacity
/// past their results, dropping the oldest history turns, then the current
/// turn's oldest tool rounds behind an appended note, and finally cutting the
/// latest results further and the latest write patches to their outcome. Every
/// reduced message keeps its reduced form, so the following requests append to
/// it. With [`ContextSummaryPolicy::Enabled`], earlier tool rounds may instead
/// be replaced by a model-written summary before those steps. Superseded
/// results are also cleared from a request within the budget, all at once,
/// once that saves a quarter of its message weight (see
/// [`STALE_RESULTS_PERCENT`]).
/// The stored byte-based replay budget still bounds how much history is
/// loaded. For a model with a declared context window, a new session's stored
/// byte budget is derived from this request budget, capped at 256 KiB (see
/// [`crate::Harness::max_history_bytes`]).
/// Provider-reported input tokens calibrate the weights against this
/// budget in memory; until a provider reports usage, requests use 90% of the
/// capacity left after reserved output.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ContextBudget {
    max_request_weight: NonZeroU64,
    reserved_output_weight: u64,
}

impl ContextBudget {
    /// Declares the total approximate weight available to one provider
    /// request.
    pub fn new(max_request_weight: NonZeroU64) -> Self {
        Self {
            max_request_weight,
            reserved_output_weight: 0,
        }
    }

    /// Reserves approximate weight for the model's response.
    ///
    /// # Errors
    /// Returns [`ContextBudgetError`] when the reservation leaves no request
    /// capacity.
    pub fn with_reserved_output(
        mut self,
        reserved_output_weight: u64,
    ) -> Result<Self, ContextBudgetError> {
        if reserved_output_weight >= self.max_request_weight.get() {
            return Err(ContextBudgetError::ReservedOutputExceedsBudget {
                max_request_weight: self.max_request_weight.get(),
                reserved_output_weight,
            });
        }
        self.reserved_output_weight = reserved_output_weight;

        Ok(self)
    }

    /// Returns the total approximate weight available to one request.
    pub fn max_request_weight(self) -> NonZeroU64 {
        self.max_request_weight
    }

    /// Returns the approximate weight reserved for the model's response.
    pub fn reserved_output_weight(self) -> u64 {
        self.reserved_output_weight
    }

    /// Returns this budget with `capacity` left after reserved output, at
    /// least one unit, and the same output reservation.
    pub(crate) fn with_capacity(self, capacity: u64) -> Self {
        let max_request_weight = self.reserved_output_weight.saturating_add(capacity.max(1));

        Self {
            max_request_weight: NonZeroU64::new(max_request_weight).unwrap_or(NonZeroU64::MAX),
            reserved_output_weight: self.reserved_output_weight,
        }
    }
}

/// Invalid context-budget configuration.
#[derive(Clone, Copy, Debug, Eq, Error, PartialEq)]
#[non_exhaustive]
pub enum ContextBudgetError {
    /// The output reservation consumes the entire request budget.
    #[error(
        "reserved output weight {reserved_output_weight} leaves no request capacity within \
         {max_request_weight}"
    )]
    ReservedOutputExceedsBudget {
        /// Declared total request weight.
        max_request_weight: u64,
        /// Rejected output reservation.
        reserved_output_weight: u64,
    },
}

/// Whether a turn may ask the model to summarize its earlier tool rounds
/// once a request outgrows the [`ContextBudget`].
///
/// A summary costs one extra model request, which continues the turn's last
/// request when the model keeps its cached prefix across output schemas
/// (see [`crate::model::Model::keeps_prefix_across_schemas`]) and is a
/// tool-free request of its own otherwise. It replaces the summarized
/// rounds in the turn's later requests only; canonical turn
/// messages, durable journals, and replayed history keep every round. A
/// failed or rejected summary falls back to removing the rounds behind a
/// deterministic note, and a turn stops asking after
/// two failures.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
#[non_exhaustive]
pub enum ContextSummaryPolicy {
    /// Earlier tool rounds are only elided and removed deterministically.
    #[default]
    Disabled,
    /// A request that still exceeds 50% of the capacity after clearing
    /// superseded results and capping oversized ones first summarizes the
    /// current turn's earlier tool rounds, keeping the latest round and the
    /// rounds before it within a quarter of the capacity whole, when the
    /// rounds not yet summarized weigh at least a fifth of the capacity.
    Enabled,
}

/// Share, in percent, of the weight left for history that
/// [`ContextPolicy::auto_compact`] lets replayed history fill before it
/// compacts, so compaction runs shortly before re-projection would shorten
/// or evict turns.
pub(crate) const DEFAULT_AUTO_COMPACT_THRESHOLD_PERCENT: u8 = 90;

/// What a durable session does with finished turns once its replayed
/// history no longer fits the weight a turn's first request leaves for it.
///
/// A session replays a published compaction checkpoint ahead of the turns
/// it does not cover (see [`crate::Session::compact`]). Without a newer
/// checkpoint, history that outgrows its share of the [`ContextBudget`] is
/// re-projected: older turns replay in shorter forms and the oldest are
/// evicted from the request, which [`crate::turn::HistoryActivity`] counts.
/// Sessions keep the policy of the harness that built them.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
#[non_exhaustive]
pub enum ContextPolicy {
    /// Re-projects and evicts history without a model call.
    #[default]
    Evict,
    /// Compacts before re-projection: when the uncovered history, in the
    /// forms it replays in, weighs more than `threshold_percent` of the
    /// weight the turn's first request leaves for history after the
    /// checkpoint, or when the replayed history already leaves out turns no
    /// checkpoint covers (the history byte limit, re-projection, or an
    /// earlier request's fitting can leave them out before the rest reaches
    /// that share), the turn first publishes a new checkpoint like
    /// [`crate::Session::compact`], on the same summary model and prompt,
    /// covering the oldest uncovered turns that fit its source but never the
    /// newest one while another is uncovered, and then admits the turn
    /// against the new checkpoint. One compaction covers what its source
    /// holds, so a long uncovered history can take one compaction per turn
    /// until the checkpoint reaches the replayed history. When compaction
    /// fails or the history still does not fit, the turn falls back to
    /// eviction. After a failed compaction the session skips automatic
    /// compaction for the next turn, and for twice as many turns after each
    /// further consecutive failure, up to 32, so a failing summary model is
    /// not asked again before every turn. The session's store keeps this
    /// backoff, which a handle reads when it resumes, so a handle resumed
    /// for each turn honours it; a live handle does not see what another
    /// handle stores. A successful automatic compaction clears it, and so
    /// does [`crate::Session::switch_model`]; a manual
    /// [`crate::Session::compact`] and a changed summary model leave it.
    /// Compaction may send all but one of
    /// the run's [`crate::RunLimits::max_model_requests`] and use half its
    /// [`crate::RunLimits::max_total_tokens`], and is skipped when that
    /// leaves it nothing; reaching that share fails the compaction, while
    /// the run's budget ledger refusing a request, its wall-clock limit, or
    /// a store failure fails the turn, except that a backoff the store
    /// refuses to keep fails nothing. A streamed run reports each attempt
    /// as [`crate::RunEventKind::Compacted`], and its
    /// [`crate::TurnReport`] lists the compaction requests as
    /// [`crate::turn::ModelRequestPurpose::Compaction`], so their usage
    /// counts toward the run's. Lifecycle observers see the compaction
    /// requests inside the turn's own lifecycle turn, at its first model
    /// request indexes, rather than as a separate turn.
    ///
    /// Build it with [`Self::auto_compact`] or [`Self::auto_compact_at`].
    #[non_exhaustive]
    AutoCompact {
        /// Share, from `1` to `100` percent, of the weight left for history
        /// that replayed history may fill before compaction runs; lower
        /// values compact earlier. Turns the replayed history already
        /// leaves out uncovered are compacted at any share.
        threshold_percent: u8,
    },
}

impl ContextPolicy {
    /// Returns [`Self::AutoCompact`] at a threshold of 90 percent, so
    /// compaction runs shortly before re-projection would shorten or evict
    /// turns. The default threshold may be retuned.
    pub const fn auto_compact() -> Self {
        Self::AutoCompact {
            threshold_percent: DEFAULT_AUTO_COMPACT_THRESHOLD_PERCENT,
        }
    }

    /// Returns [`Self::AutoCompact`] at `threshold_percent`, or `None`
    /// unless it is from `1` to `100`.
    pub const fn auto_compact_at(threshold_percent: u8) -> Option<Self> {
        if threshold_percent == 0 || threshold_percent > 100 {
            return None;
        }

        Some(Self::AutoCompact { threshold_percent })
    }

    /// Returns the history weight above which this policy compacts within
    /// `available` history weight, or `None` when it never compacts.
    pub(crate) fn compaction_threshold(self, available: u64) -> Option<u64> {
        match self {
            Self::Evict => None,
            Self::AutoCompact { threshold_percent } => {
                Some(available.saturating_mul(u64::from(threshold_percent)) / 100)
            }
        }
    }
}

/// Injectable approximate weighing of provider request content.
///
/// Estimates cover instructions, historical messages including tool groups,
/// advertised tool definitions, and the fixed cost of each request. The
/// current ordered text/image input is admitted as the canonical user message
/// it becomes, so projection and in-turn fitting share one accounting.
/// Implementations must be deterministic and use the same units as
/// [`ContextBudget`]; estimates never claim exact provider token counts.
pub trait ContextEstimator: Send + Sync {
    /// Approximates one system, user, or historical conversation message.
    fn message_weight(&self, message: &ModelMessage) -> u64;

    /// Approximates one advertised tool definition.
    fn tool_definition_weight(&self, tool: &ToolDefinition) -> u64;

    /// Approximates the fixed cost a provider adds to every request beyond
    /// its messages and tool definitions, such as chat-template framing, the
    /// tool-calling preamble, and an output `schema` rendered into the
    /// prompt; a plain-text request has no schema.
    fn request_weight(&self, schema: Option<&OutputSchema>) -> u64;
}

/// Byte-rate estimator with per-model parameters: payload bytes at a rate of
/// tokens per 1,000 bytes plus fixed tokens per message, per tool definition,
/// and per request, with images at their base64 data-URL length.
///
/// Replayed provider reasoning is weighed like any payload: model clients keep
/// reasoning only for providers that require it replayed, and sessions never
/// switch history holding it to another model, so a request carries only the
/// reasoning its provider receives.
///
/// [`Self::DEFAULT`] approximates any model at four bytes per token with four
/// tokens per message and tool definition and no fixed request cost. A
/// [`crate::model::ModelProfile`] declares a model's measured parameters, and
/// harnesses built from its registration weigh requests with them.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct HeuristicContextEstimator {
    message_tokens: u64,
    message_tokens_per_kilobyte: u64,
    output_schema_in_prompt: bool,
    request_tokens: u64,
    tool_tokens: u64,
    tool_tokens_per_kilobyte: u64,
}

impl HeuristicContextEstimator {
    /// Model-agnostic parameters: 250 tokens per 1,000 bytes for messages and
    /// tool definitions, four tokens per message and tool definition, and
    /// no fixed request cost or output schema.
    pub const DEFAULT: Self = Self {
        message_tokens: 4,
        message_tokens_per_kilobyte: 250,
        output_schema_in_prompt: false,
        request_tokens: 0,
        tool_tokens: 4,
        tool_tokens_per_kilobyte: 250,
    };

    /// Weighs message payload at `tokens_per_kilobyte` tokens per 1,000
    /// bytes plus `tokens_per_message` for each message's framing.
    #[must_use]
    pub const fn with_messages(
        mut self,
        tokens_per_kilobyte: u64,
        tokens_per_message: u64,
    ) -> Self {
        self.message_tokens = tokens_per_message;
        self.message_tokens_per_kilobyte = tokens_per_kilobyte;

        self
    }

    /// Weighs each tool definition's name, description, and parameter schema
    /// at `tokens_per_kilobyte` tokens per 1,000 bytes plus
    /// `tokens_per_definition`.
    #[must_use]
    pub const fn with_tool_definitions(
        mut self,
        tokens_per_kilobyte: u64,
        tokens_per_definition: u64,
    ) -> Self {
        self.tool_tokens = tokens_per_definition;
        self.tool_tokens_per_kilobyte = tokens_per_kilobyte;

        self
    }

    /// Adds `request_tokens` to every request for the provider's fixed
    /// framing, including any tool-calling preamble.
    #[must_use]
    pub const fn with_request_tokens(mut self, request_tokens: u64) -> Self {
        self.request_tokens = request_tokens;

        self
    }

    /// Weighs every request's output schema as one more message, for a
    /// provider that renders the schema into the prompt.
    #[must_use]
    pub const fn with_output_schema_in_prompt(mut self) -> Self {
        self.output_schema_in_prompt = true;

        self
    }

    fn weigh(bytes: usize, tokens_per_kilobyte: u64, item_tokens: u64) -> u64 {
        let bytes = u128::try_from(bytes).unwrap_or(u128::MAX);
        let tokens = bytes
            .saturating_mul(u128::from(tokens_per_kilobyte))
            .div_ceil(1_000);

        u64::try_from(tokens)
            .unwrap_or(u64::MAX)
            .saturating_add(item_tokens)
    }
}

impl Default for HeuristicContextEstimator {
    fn default() -> Self {
        Self::DEFAULT
    }
}

impl ContextEstimator for HeuristicContextEstimator {
    fn message_weight(&self, message: &ModelMessage) -> u64 {
        Self::weigh(
            message.retained_bytes(),
            self.message_tokens_per_kilobyte,
            self.message_tokens,
        )
    }

    fn tool_definition_weight(&self, tool: &ToolDefinition) -> u64 {
        let bytes = tool
            .name()
            .len()
            .saturating_add(tool.description().len())
            .saturating_add(tool.parameters().to_string().len());

        Self::weigh(bytes, self.tool_tokens_per_kilobyte, self.tool_tokens)
    }

    fn request_weight(&self, schema: Option<&OutputSchema>) -> u64 {
        let schema_weight = match schema {
            Some(schema) if self.output_schema_in_prompt => Self::weigh(
                schema.value().to_string().len(),
                self.message_tokens_per_kilobyte,
                self.message_tokens,
            ),
            _ => 0,
        };

        self.request_tokens.saturating_add(schema_weight)
    }
}

/// One finished session turn loaded for replay.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct HistoryTurn {
    /// Persisted messages in order, starting with the turn's user input.
    pub messages: Vec<ModelMessage>,
    /// Model selection recorded when the turn was reserved; `None` for a
    /// legacy turn without a snapshot. Replay reads only its provider and
    /// model names: a later request to a model of another reasoning family
    /// replays the turn's provider reasoning as notes instead of natively.
    /// A turn without a snapshot replays natively only until the session
    /// first switches models, and as notes after that.
    pub model: Option<RecordedModel>,
    /// Why the turn stopped; `None` for a completed turn.
    pub stop: Option<TurnStop>,
}

impl HistoryTurn {
    /// Creates a completed turn of `messages` without a model snapshot.
    pub(crate) fn new(messages: Vec<ModelMessage>) -> Self {
        Self {
            messages,
            model: None,
            stop: None,
        }
    }

    /// Returns the messages replayed for this turn. Its host instructions
    /// applied to that turn only, so they stay stored but are not replayed.
    /// A completed turn otherwise replays verbatim. A stopped turn adds a
    /// placeholder result for every tool call without a recorded result, in
    /// the request only, and ends with its stop note.
    pub(crate) fn replay(&self) -> Vec<ModelMessage> {
        self.replay_with_instructions(false)
    }

    /// Returns the messages replayed for this turn to `target`: as
    /// [`Self::replay`], but with the turn's host instructions where they
    /// were first sent when the target replays them, so its requests only
    /// grow.
    pub(crate) fn replay_for(&self, target: &ReplayTarget) -> Vec<ModelMessage> {
        self.replay_with_instructions(target.replays_turn_instructions())
    }

    fn replay_with_instructions(&self, instructions: bool) -> Vec<ModelMessage> {
        let replayed = self
            .messages
            .iter()
            .filter(|message| instructions || !matches!(message, ModelMessage::Instructions(_)));
        let Some(stop) = &self.stop else {
            return replayed.cloned().collect();
        };
        let mut replay = Vec::with_capacity(self.messages.len().saturating_add(1));
        let mut unanswered = Vec::new();
        for message in replayed {
            if let ModelMessage::ToolResult { call_id, .. } = message {
                unanswered.retain(|call: &&ToolCall| call.id() != call_id);
            } else {
                Self::push_placeholder_results(&mut replay, &mut unanswered);
                match message {
                    ModelMessage::AssistantToolCall(call) => unanswered.push(call),
                    ModelMessage::AssistantToolCalls(calls) => unanswered.extend(calls),
                    _ => {}
                }
            }
            replay.push(message.clone());
        }
        Self::push_placeholder_results(&mut replay, &mut unanswered);
        replay.push(stop.note());

        replay
    }

    /// Returns this turn with its tool traffic reduced the way an
    /// over-budget request reduces older rounds: tool results become
    /// tool-aware notices, assistant reasoning a placeholder, and `write`
    /// patches a note on their outcome. Tool calls keep their identifiers,
    /// other arguments, and assistant text, so tool groups stay well-formed
    /// and the model's notes on what it found survive.
    pub(crate) fn elided(&self) -> Self {
        let records = CallRecords::new(&self.messages);
        let messages = self
            .messages
            .iter()
            .map(|message| {
                [
                    Reduction::ElideResult,
                    Reduction::ClearReasoning,
                    Reduction::ShrinkWrite,
                ]
                .into_iter()
                .fold(message.clone(), |message, reduction| {
                    reduction.apply(&message, &records).unwrap_or(message)
                })
            })
            .collect();

        Self {
            messages,
            model: self.model.clone(),
            stop: self.stop.clone(),
        }
    }

    /// Returns this turn reduced to its input and, for a completed turn, its
    /// final output with reasoning cleared. A stopped turn still replays its
    /// stop note.
    pub(crate) fn brief(&self) -> Self {
        let output = self
            .messages
            .get(1..)
            .and_then(<[ModelMessage]>::last)
            .filter(|_| self.stop.is_none())
            .map(|output| {
                Reduction::ClearReasoning
                    .apply(output, &CallRecords::default())
                    .unwrap_or_else(|| output.clone())
            });

        Self {
            messages: self
                .messages
                .first()
                .cloned()
                .into_iter()
                .chain(output)
                .collect(),
            model: self.model.clone(),
            stop: self.stop.clone(),
        }
    }

    /// Returns this turn in `form`, with the form it took: brief instead of
    /// elided when the turn retains more than `elided_source_bytes`.
    pub(crate) fn in_form(
        &self,
        form: ReplayForm,
        elided_source_bytes: usize,
    ) -> (Self, ReplayForm) {
        match form {
            ReplayForm::Full => (self.clone(), form),
            ReplayForm::Elided if retained_bytes(&self.messages) <= elided_source_bytes => {
                (self.elided(), form)
            }
            ReplayForm::Elided | ReplayForm::Brief => (self.brief(), ReplayForm::Brief),
        }
    }

    /// Returns the most complete form of this turn, full, then elided, then
    /// brief, whose retained bytes fit `max_bytes`. The elided form is only
    /// considered while the full turn stays within
    /// [`ELIDED_SOURCE_LIMIT_FACTOR`] times `max_history_bytes`.
    pub(crate) fn fit_bytes(self, max_bytes: usize, max_history_bytes: usize) -> Option<Self> {
        let full_bytes = retained_bytes(&self.messages);
        if full_bytes <= max_bytes {
            return Some(self);
        }
        let elided = (full_bytes <= max_history_bytes.saturating_mul(ELIDED_SOURCE_LIMIT_FACTOR))
            .then(|| self.elided());

        elided
            .into_iter()
            .chain([self.brief()])
            .find(|turn| retained_bytes(&turn.messages) <= max_bytes)
    }

    /// Answers each tool call still awaiting a result, so a stopped turn
    /// replays as a well-formed tool group.
    fn push_placeholder_results(replay: &mut Vec<ModelMessage>, unanswered: &mut Vec<&ToolCall>) {
        for call in unanswered.drain(..) {
            replay.push(ModelMessage::ToolResult {
                call_id: call.id().to_string(),
                content: r#"{"error":"no result was recorded before the turn stopped"}"#
                    .to_string(),
                name: call.name().to_string(),
            });
        }
    }
}

impl From<Vec<ModelMessage>> for HistoryTurn {
    /// Describes a completed turn without a model snapshot.
    fn from(messages: Vec<ModelMessage>) -> Self {
        Self::new(messages)
    }
}

/// Sticky boundaries, by turn position, of the forms in which a session's
/// finished turns replay in later requests.
///
/// Turns before [`Self::start`] are left out, the following turns before
/// [`Self::brief_before`] replay in brief form, the following turns before
/// [`Self::elided_before`] replay with their tool traffic cleared, and every
/// later turn, including each new one, replays in full. Each turn request
/// replays its history in these forms, so a new turn only appends to the
/// previous turn's history. Only once that history outgrows its byte or
/// weight limit are the boundaries moved, and then deeply (see
/// [`HISTORY_REPROJECT_PERCENT`]); they only ever advance, so a turn once
/// replayed in a shorter form is never replayed more completely again. A
/// session's store keeps the projection its latest completed turn left, and
/// a new session or one stored before projections were kept starts from
/// [`Self::default`], which replays every turn in full.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) struct HistoryProjection {
    brief_before: i64,
    elided_before: i64,
    start: i64,
}

impl HistoryProjection {
    /// Restores stored boundaries, raising `brief_before` to at least
    /// `start` and `elided_before` to at least `brief_before`, so each form
    /// covers contiguous turns.
    pub(crate) fn new(start: i64, brief_before: i64, elided_before: i64) -> Self {
        let brief_before = brief_before.max(start);

        Self {
            brief_before,
            elided_before: elided_before.max(brief_before),
            start,
        }
    }

    /// Position of the oldest turn later requests may replay.
    pub(crate) fn start(self) -> i64 {
        self.start
    }

    /// Position before which replayed turns appear in brief form.
    #[cfg(feature = "sqlite")]
    pub(crate) fn brief_before(self) -> i64 {
        self.brief_before
    }

    /// Position before which replayed turns appear with their tool traffic
    /// cleared; later turns replay in full.
    #[cfg(feature = "sqlite")]
    pub(crate) fn elided_before(self) -> i64 {
        self.elided_before
    }

    /// Returns the form the turn at `position` replays in, or `None` when it
    /// is left out.
    pub(crate) fn form(self, position: i64) -> Option<ReplayForm> {
        if position < self.start {
            None
        } else if position < self.brief_before {
            Some(ReplayForm::Brief)
        } else if position < self.elided_before {
            Some(ReplayForm::Elided)
        } else {
            Some(ReplayForm::Full)
        }
    }

    /// Returns this projection with every turn before `position` left out.
    #[must_use]
    pub(crate) fn drop_before(self, position: i64) -> Self {
        Self::new(
            self.start.max(position),
            self.brief_before,
            self.elided_before,
        )
    }

    /// Returns this projection with every turn before `position` replayed
    /// at most with its tool traffic cleared.
    #[must_use]
    pub(crate) fn elide_before(self, position: i64) -> Self {
        Self::new(
            self.start,
            self.brief_before,
            self.elided_before.max(position),
        )
    }

    /// Returns the boundaries that replay exactly the `kept` turns, newest
    /// first with forms never more complete than a newer turn's, after
    /// which `next` is the first position replayed in full; no boundary
    /// moves back.
    pub(crate) fn reprojected(self, kept: &[(i64, ReplayForm)], next: i64) -> Self {
        let oldest_at_least = |form: ReplayForm| {
            kept.iter()
                .filter(|(_, kept_form)| *kept_form >= form)
                .map(|(position, _)| *position)
                .min()
                .unwrap_or(next)
        };

        Self::new(
            oldest_at_least(ReplayForm::Brief).max(self.start),
            oldest_at_least(ReplayForm::Elided).max(self.brief_before),
            oldest_at_least(ReplayForm::Full).max(self.elided_before),
        )
    }
}

/// Form in which one finished turn replays, from least to most complete.
#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub(crate) enum ReplayForm {
    /// Input and, for a completed turn, final output.
    Brief,
    /// Every message, with tool traffic cleared.
    Elided,
    /// Every message.
    Full,
}

impl ReplayForm {
    /// Returns this form and every shorter one, most complete first.
    fn and_shorter(self) -> impl Iterator<Item = Self> {
        [Self::Full, Self::Elided, Self::Brief]
            .into_iter()
            .filter(move |form| *form <= self)
    }
}

/// Share, in percent, of a history limit that re-projected history is cut
/// down to once the projected history outgrows the limit, so the following
/// turns append to one projection for several turns before the next one.
pub(crate) const HISTORY_REPROJECT_PERCENT: u64 = 50;

/// Returns the share of a history `limit` re-projected history is cut down
/// to (see [`HISTORY_REPROJECT_PERCENT`]).
pub(crate) fn reprojection_target(limit: u64) -> u64 {
    limit.saturating_mul(HISTORY_REPROJECT_PERCENT) / 100
}

/// Returns the room re-projection gives the next older turn once newer
/// turns `used` part of the `target`: the whole `limit` for the newest
/// turn, which keeps its most complete form that fits, and what the target
/// leaves for every other turn.
pub(crate) fn reprojection_room(limit: u64, target: u64, used: u64, newest: bool) -> u64 {
    if newest {
        limit
    } else {
        target.saturating_sub(used)
    }
}

/// Bound on the history one request replays: the largest total measure of
/// its turns, in their replayed forms.
pub(crate) struct HistoryLimit<'a> {
    /// Retained bytes above which a turn is never elided but replayed in
    /// brief form, so a store never loads more of one turn than this.
    elided_source_bytes: usize,
    limit: u64,
    /// Weighs each turn's replay, or counts its retained bytes when `None`.
    estimator: Option<&'a dyn ContextEstimator>,
}

impl<'a> HistoryLimit<'a> {
    /// Bounds the retained bytes of history kept for replay, as a store
    /// loads it.
    pub(crate) fn bytes(max_bytes: usize) -> Self {
        Self {
            elided_source_bytes: max_bytes.saturating_mul(ELIDED_SOURCE_LIMIT_FACTOR),
            estimator: None,
            limit: u64::try_from(max_bytes).unwrap_or(u64::MAX),
        }
    }

    /// Bounds the weight `estimator` gives the turns' replays to the
    /// `available_weight` one turn's first request leaves for history.
    pub(crate) fn weight(available_weight: u64, estimator: &'a dyn ContextEstimator) -> Self {
        Self {
            elided_source_bytes: usize::MAX,
            estimator: Some(estimator),
            limit: available_weight,
        }
    }

    fn measure(&self, turn: &HistoryTurn) -> u64 {
        match self.estimator {
            Some(estimator) => weigh_messages(estimator, &turn.replay()),
            None => u64::try_from(retained_bytes(&turn.messages)).unwrap_or(u64::MAX),
        }
    }
}

/// Projects finished `turns`, oldest first with their positions and each in
/// at least the form `projection` replays it in, under `limit`.
///
/// Turns from [`HistoryProjection::start`] replay in the forms `projection`
/// gives them while they fit `limit` together, so a new turn only appends.
/// Once they no longer fit, they are re-projected newest first down to
/// [`HISTORY_REPROJECT_PERCENT`] of the limit: each turn in the most complete
/// form that fits what is left, never more complete than its projected form
/// or than the newer turn after it, until a turn does not fit even in brief
/// form; it and every older turn are left out. Returns the replayed turns,
/// oldest first, with the projection they follow.
pub(crate) fn project_history(
    turns: &[(i64, HistoryTurn)],
    projection: HistoryProjection,
    limit: &HistoryLimit<'_>,
) -> (Vec<(i64, HistoryTurn)>, HistoryProjection) {
    let candidates = || {
        turns
            .iter()
            .rev()
            .take_while(|(position, _)| *position >= projection.start)
    };
    let mut kept = Vec::new();
    let mut total = 0_u64;
    for (position, turn) in candidates() {
        let form = projection.form(*position).unwrap_or(ReplayForm::Brief);
        let (turn, _) = turn.in_form(form, limit.elided_source_bytes);
        total = total.saturating_add(limit.measure(&turn));
        if total > limit.limit {
            return reproject(turns, projection, limit);
        }
        kept.push((*position, turn));
    }
    kept.reverse();

    (kept, projection)
}

/// Returns the weight `estimator` gives the turns from
/// [`HistoryProjection::start`] in the forms `projection` replays them in,
/// which [`project_history`] compares with its limit before re-projecting.
pub(crate) fn projected_history_weight(
    turns: &[(i64, HistoryTurn)],
    projection: HistoryProjection,
    estimator: &dyn ContextEstimator,
) -> u64 {
    let limit = HistoryLimit::weight(u64::MAX, estimator);

    turns
        .iter()
        .filter_map(|(position, turn)| projection.form(*position).map(|form| (turn, form)))
        .fold(0_u64, |total, (turn, form)| {
            let (turn, _) = turn.in_form(form, limit.elided_source_bytes);

            total.saturating_add(limit.measure(&turn))
        })
}

/// Re-projects `turns` that outgrew `limit` in their projected forms, as
/// [`project_history`] describes.
fn reproject(
    turns: &[(i64, HistoryTurn)],
    projection: HistoryProjection,
    limit: &HistoryLimit<'_>,
) -> (Vec<(i64, HistoryTurn)>, HistoryProjection) {
    let target = reprojection_target(limit.limit);
    let mut used = 0_u64;
    let mut cap = ReplayForm::Full;
    let mut kept = Vec::new();
    let mut forms = Vec::new();
    for (position, turn) in turns.iter().rev() {
        let Some(projected) = projection.form(*position) else {
            break;
        };
        let room = reprojection_room(limit.limit, target, used, kept.is_empty());
        let fitting = cap.min(projected).and_shorter().find_map(|form| {
            let (turn, form) = turn.in_form(form, limit.elided_source_bytes);
            let measure = limit.measure(&turn);

            (measure <= room).then_some((turn, form, measure))
        });
        let Some((turn, form, measure)) = fitting else {
            break;
        };
        used = used.saturating_add(measure);
        cap = form;
        kept.push((*position, turn));
        forms.push((*position, form));
    }
    kept.reverse();
    let next = turns
        .last()
        .map_or(projection.start, |(position, _)| position.saturating_add(1));

    (kept, projection.reprojected(&forms, next))
}

/// Why a replayed turn stopped and which of its effects have no recorded
/// outcome, as named by the turn's stop note.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub(crate) struct TurnStop {
    /// Whether the turn failed rather than being interrupted.
    pub failed: bool,
    /// Stored classification, such as [`ErrorKind::Cancelled`], or `None`
    /// for a turn whose owner stopped renewing it.
    pub kind: Option<ErrorKind>,
    /// Shell sources of commands without a recorded outcome.
    pub unfinished_commands: Vec<String>,
    /// Repository paths of writes without a recorded outcome.
    pub unfinished_writes: Vec<String>,
}

/// Askama view model for the note that closes a stopped turn's replay.
#[derive(Template)]
#[template(path = "turn_stop_note.txt", escape = "none")]
struct TurnStopNoteTemplate<'a> {
    commands: &'a str,
    ending: &'a str,
    reason: &'a str,
    writes: &'a str,
}

impl TurnStop {
    const MAX_NAMED_EFFECTS: usize = 8;
    const MAX_NAMED_EFFECT_BYTES: usize = 200;

    /// Renders the bounded note that closes this turn's replay.
    fn note(&self) -> ModelMessage {
        let ending = if self.failed {
            "failed"
        } else {
            "was interrupted"
        };
        let reason = match self.kind {
            Some(ErrorKind::BudgetExhausted(limit)) => format!(" (budget_exhausted: {limit})"),
            Some(kind) => format!(" ({kind})"),
            None => String::new(),
        };
        let note = TurnStopNoteTemplate {
            commands: &Self::name_effects(&self.unfinished_commands),
            ending,
            reason: &reason,
            writes: &Self::name_effects(&self.unfinished_writes),
        };

        ModelMessage::User(note.to_string())
    }

    fn name_effects(effects: &[String]) -> String {
        let mut named: Vec<String> = effects
            .iter()
            .take(Self::MAX_NAMED_EFFECTS)
            .map(|effect| {
                let mut end = effect.len().min(Self::MAX_NAMED_EFFECT_BYTES);
                while !effect.is_char_boundary(end) {
                    end -= 1;
                }

                format!("`{}`", &effect[..end])
            })
            .collect();
        let omitted = effects.len().saturating_sub(Self::MAX_NAMED_EFFECTS);
        if omitted > 0 {
            named.push(format!("and {omitted} more"));
        }

        named.join(", ")
    }
}

/// Admits the content every request must carry and returns the approximate
/// weight left for history.
///
/// The current input is weighed as the canonical user message the request
/// sends, so this admission matches [`ContextFit::fit`]'s per-message
/// accounting for the same content.
///
/// # Errors
/// Returns [`TurnError::ContextBudgetExceeded`] when the fixed request cost,
/// instructions, the current input, advertised tool definitions, and the
/// reserved output cannot fit.
pub(crate) fn admit_mandatory_content(
    estimator: &dyn ContextEstimator,
    budget: ContextBudget,
    system_prompt: Option<&str>,
    input: &TurnInput,
    options: &TurnOptions,
) -> Result<u64, TurnError> {
    let user_message = input.clone().into_user_message();
    let mut required = budget
        .reserved_output_weight()
        .saturating_add(instruction_weight(estimator, system_prompt, options))
        .saturating_add(estimator.message_weight(&user_message));
    if let Some(instructions) = options.instructions() {
        let message = ModelMessage::Instructions(instructions.to_string());
        required = required.saturating_add(estimator.message_weight(&message));
    }
    let budget_weight = budget.max_request_weight().get();
    if required > budget_weight {
        return Err(TurnError::ContextBudgetExceeded {
            budget: budget_weight,
            required,
        });
    }

    Ok(budget_weight - required)
}

/// Mixed prose and code whose repetition probes an estimator's byte rate.
/// A single repeated character would let a tokenizer-backed estimator
/// compress the probe and overstate the bytes each weight unit holds.
const HISTORY_RATE_SAMPLE: &str = "Fix `parse(&input)?` in src/lib.rs: it returns Err(e) \
                                   early.\nfn main() { let total: u32 = [1, 2].iter().sum(); }\n";

/// Repetitions of [`HISTORY_RATE_SAMPLE`] in the rate probe.
const HISTORY_RATE_SAMPLE_REPEATS: usize = 100;

/// Share, in percent, of the request capacity left after reserved output
/// that a derived history budget leaves for the current turn's input.
const HISTORY_INPUT_RESERVE_PERCENT: u128 = 10;

/// Derives the retained-byte budget of a new session's history from the
/// model's request budget, at most `max_bytes`, or returns `None` when no
/// history fits or `estimator` gives payload bytes no weight, so weight
/// cannot convert to bytes.
///
/// The history may use the share of the request capacity left after the
/// reserved output that uncalibrated requests fill
/// ([`crate::calibration::UNCALIBRATED_CAPACITY_PERCENT`]), less
/// [`HISTORY_INPUT_RESERVE_PERCENT`] of that capacity for the current input
/// and less the fixed request cost, the system prompt, and the tool
/// definitions that `options` advertise. That weight converts to bytes at
/// the estimator's marginal message rate, measured on a probe of mixed prose
/// and code, so the result approximates an upper bound; per-request weight
/// fitting still decides what each request carries.
pub(crate) fn window_history_bytes(
    estimator: &dyn ContextEstimator,
    budget: ContextBudget,
    system_prompt: Option<&str>,
    options: &TurnOptions,
    max_bytes: usize,
) -> Option<usize> {
    let capacity = u128::from(budget.max_request_weight().get() - budget.reserved_output_weight());
    let usable = capacity * u128::from(UNCALIBRATED_CAPACITY_PERCENT) / 100;
    let fixed = capacity * HISTORY_INPUT_RESERVE_PERCENT / 100
        + u128::from(instruction_weight(estimator, system_prompt, options));
    let history_weight = usable.saturating_sub(fixed);
    if history_weight == 0 {
        return None;
    }
    let bytes = payload_bytes_within(estimator, history_weight)?.min(max_bytes as u128);

    Some(usize::try_from(bytes).unwrap_or(max_bytes))
}

/// Returns the payload bytes `estimator` weighs within `weight` at its
/// marginal message rate, measured on [`HISTORY_RATE_SAMPLE`] repeated, or
/// `None` when `estimator` gives payload bytes no weight, so weight cannot
/// convert to bytes. A share of the capacity, such as the derived history
/// budget or the size a round summary may take, thereby converts at the
/// estimator's own rate for representative mixed text rather than a fixed
/// one.
pub(crate) fn payload_bytes_within(estimator: &dyn ContextEstimator, weight: u128) -> Option<u128> {
    let empty = estimator.message_weight(&ModelMessage::User(String::new()));
    let probe = HISTORY_RATE_SAMPLE.repeat(HISTORY_RATE_SAMPLE_REPEATS);
    let probe_bytes = probe.len() as u128;
    let probe_weight = estimator
        .message_weight(&ModelMessage::User(probe))
        .saturating_sub(empty);
    if probe_weight == 0 {
        return None;
    }

    Some(weight.saturating_mul(probe_bytes) / u128::from(probe_weight))
}

/// Weighs what every request carries besides history and the current
/// input: the fixed request cost, the system prompt, and the tool
/// definitions `options` advertise.
fn instruction_weight(
    estimator: &dyn ContextEstimator,
    system_prompt: Option<&str>,
    options: &TurnOptions,
) -> u64 {
    let mut weight = estimator.request_weight(options.schema());
    if let Some(system_prompt) = system_prompt {
        let message = ModelMessage::System(system_prompt.to_string());
        weight = weight.saturating_add(estimator.message_weight(&message));
    }
    for tool in advertised_tools(options) {
        weight = weight.saturating_add(estimator.tool_definition_weight(&tool));
    }

    weight
}

/// Monotonic record of how earlier requests of one turn were reduced, with
/// each reduced message cached by its canonical index.
///
/// Canonical turn messages only grow by appending, and every reduction is
/// sticky: a message is reduced at most once, when a request exceeds the
/// budget or clearing its superseded results saves
/// [`STALE_RESULTS_PERCENT`] of it, and
/// keeps that form in every later request. Results and call
/// messages are reduced oldest first behind watermarks, dropped rounds are
/// named by notes appended after the earlier ones, and the latest round's
/// cut results stay cut. A request that fits therefore only appends its new
/// messages to the previous request's reduced copy, so requests between two
/// reductions share one byte-identical prefix, and each reduction rewrites
/// only from its first newly reduced message.
#[derive(Debug, Default)]
pub(crate) struct ContextFit {
    /// Weight of the canonical messages synced so far, before any reduction.
    canonical_weight: u64,
    capped_results: usize,
    /// Canonical index before which every result was considered for
    /// capping by a fit that exceeded the budget.
    capped_results_before: usize,
    /// Canonical index before which every call message's reasoning and
    /// `write` patches were considered for clearing.
    cleared_calls_before: usize,
    dropped_history_turns: usize,
    dropped_rounds: DroppedRounds,
    elided_results_before: usize,
    fitted: Option<ModelRequest>,
    /// Canonical index of the current turn's input; replayed history before
    /// it is only ever cleared to the elided form a later turn replays.
    history_end: usize,
    /// Index of the round whose `write` patches were shrunk as the last
    /// resort while it was the latest, with how many calls changed.
    latest_shrunk_writes: Option<(usize, usize)>,
    messages: Vec<FitMessage>,
    records: CallRecords,
    /// Whether any request of this turn was reduced.
    reduced: bool,
    /// Canonical index of the latest result synced for each call
    /// identifier.
    result_indices: HashMap<String, usize>,
    reduced_counts: [usize; 3],
    required: u64,
    sent_weight: u64,
    /// Whether summaries continue the turn's last request, which the model
    /// serves from its cached prefix, instead of sending a source of their
    /// own.
    shared_prefix_summaries: bool,
    /// Canonical index through which earlier rounds were already offered to
    /// a summary request, successful or not.
    summary_attempted_through: usize,
    summary_failures: usize,
    superseded_results: usize,
    unreduced_weight: u64,
}

/// How a turn's last request carried the history turns its first request
/// replayed, oldest first.
#[derive(Debug, Default, Eq, PartialEq)]
pub(crate) struct SentHistory {
    /// Oldest replayed turns the turn's requests left out.
    pub(crate) dropped_turns: usize,
    /// Messages of each following replayed turn, as last sent.
    pub(crate) turns: Vec<Vec<ModelMessage>>,
}

/// The finished turns one turn's first request replayed, oldest first with
/// their positions and in their stored forms, the projection they follow,
/// and the model the request replayed them to.
#[derive(Debug, Default)]
pub(crate) struct ReplayedHistory {
    pub(crate) projection: HistoryProjection,
    /// The request's model, which decides which turns replayed their
    /// reasoning as notes (see [`session_model::project_turn`]).
    pub(crate) target: ReplayTarget,
    pub(crate) turns: Vec<(i64, HistoryTurn)>,
}

impl ReplayedHistory {
    /// Returns the projection the next turn continues once this turn's
    /// requests carried its history as `sent` reports. Turns they left out
    /// stay left out, and the oldest following turns they sent exactly as
    /// their elided replay stay elided, so the next turn's first request
    /// repeats what this turn last sent instead of restoring it.
    pub(crate) fn after_turn(&self, sent: &SentHistory) -> HistoryProjection {
        let (dropped, kept) = self
            .turns
            .split_at(sent.dropped_turns.min(self.turns.len()));
        let mut projection = dropped.last().map_or(self.projection, |(position, _)| {
            self.projection.drop_before(position.saturating_add(1))
        });
        for ((position, turn), messages) in kept.iter().zip(&sent.turns) {
            // The fit elides the projected turn; projection commutes with
            // elision, so this is also how the next request replays it.
            if *messages
                != session_model::project_turn(turn, &self.target)
                    .elided()
                    .replay_for(&self.target)
            {
                break;
            }
            projection = projection.elide_before(position.saturating_add(1));
        }

        projection
    }
}

/// What a turn does next to send its grown request within the budget.
#[derive(Debug)]
pub(crate) enum FitStep<'fit> {
    /// Send this reduced copy, or the canonical request when `None`, with
    /// the reductions it carries.
    Send(Option<&'fit ModelRequest>, ContextActivity),
    /// Summarize earlier tool rounds first, then fit again.
    Summarize(Box<RoundSummaryJob>),
}

impl ContextFit {
    /// Returns a fit for one turn whose summaries continue its last request
    /// when `shared_prefix_summaries` holds: the model keeps its cached
    /// prefix across output schemas (see
    /// [`crate::model::Model::keeps_prefix_across_schemas`]).
    pub(crate) fn new(shared_prefix_summaries: bool) -> Self {
        Self {
            shared_prefix_summaries,
            ..Self::default()
        }
    }

    /// Returns the approximate weight of the request the last
    /// [`Self::fit`] returned, as sent and without reserved output.
    pub(crate) fn sent_weight(&self) -> u64 {
        self.sent_weight
    }

    /// Returns what the request the last [`Self::fit`] saw would weigh with
    /// no reduction, without reserved output.
    pub(crate) fn unreduced_weight(&self) -> u64 {
        self.unreduced_weight
    }

    /// Returns how many summaries of this turn failed or were rejected.
    pub(crate) fn summary_failures(&self) -> usize {
        self.summary_failures
    }

    /// Returns how the last request this fit returned carried the
    /// projected history turns of `request`, the turn's canonical request:
    /// how many of the oldest it left out, then each remaining turn's
    /// messages as sent.
    pub(crate) fn sent_history(&self, request: &ModelRequest) -> SentHistory {
        let starts = request.history_turn_starts();
        let end = request.input_index();
        let turns = (self.dropped_history_turns..starts.len())
            .map(|turn| {
                let next = starts.get(turn + 1).copied().unwrap_or(end);
                (starts[turn]..next)
                    .map(|index| {
                        self.messages
                            .get(index)
                            .and_then(|message| message.reduced.clone())
                            .unwrap_or_else(|| request.messages()[index].clone())
                    })
                    .collect()
            })
            .collect();

        SentHistory {
            dropped_turns: self.dropped_history_turns,
            turns,
        }
    }

    /// Returns the copy of `request` to send in its place, or `None` when the
    /// canonical request fits and no earlier request was reduced, with the
    /// reductions the copy carries.
    ///
    /// A request within the budget is sent as the previous request's reduced
    /// copy with the new messages appended. A request that exceeds the budget
    /// first clears every older tool result that a later call of the request
    /// superseded (see [`Self::elide_superseded`]), as does a request within
    /// the budget once clearing them saves [`STALE_RESULTS_PERCENT`] of it.
    /// It then caps each result the latest round added above
    /// [`RESULT_CAP_PERCENT`] of its capacity, and the round's largest results
    /// while together they exceed [`LATEST_ROUND_CAP_PERCENT`] (see
    /// [`Self::excerpt_within`]), and is reduced to [`FIT_TARGET_PERCENT`] of
    /// its capacity, oldest first (replayed history before the current
    /// turn): the other tool results become notices, then assistant reasoning
    /// and `write` patches are cleared together, one message at a time; the
    /// rounds holding the newest [`KEEP_RECENT_RESULTS`] results are cleared
    /// the same way only after everything older. The call messages of the
    /// newest earlier rounds that carry reasoning, within
    /// [`KEEP_REASONING_PERCENT`] of the capacity, keep their reasoning
    /// through these steps, after their results are cleared, and their rounds
    /// are dropped only while the request exceeds the budget. Whole projected
    /// history turns, then whole earlier tool rounds of the current turn,
    /// oldest first, are then dropped down to [`DROP_TARGET_PERCENT`], each
    /// fit's dropped rounds named by one note appended after the earlier ones.
    /// The latest tool-call round is never reduced by these steps. Only when
    /// the request still exceeds the budget are the latest round's results,
    /// largest first, cut further, and as the last resort its `write` patches
    /// replaced by a note on their recorded outcome. Tool calls keep their
    /// identifiers so groups stay well-formed, and every reduced message keeps
    /// its reduced form in later requests.
    ///
    /// With a `summary` trigger, a request that still exceeds
    /// [`FIT_TARGET_PERCENT`] after superseded results are cleared and
    /// oversized results capped instead returns [`FitStep::Summarize`] for
    /// the current turn's earlier rounds (see [`Self::summary_job`]); the
    /// caller installs the summary or records its failure and fits again.
    /// [`ContextSummaryTrigger::ContextOverflow`] asks for that summary even
    /// when the request fits.
    ///
    /// # Errors
    /// Returns [`TurnError::ContextBudgetExceeded`] when even the fully
    /// reduced request does not fit.
    pub(crate) fn fit(
        &mut self,
        estimator: &dyn ContextEstimator,
        budget: ContextBudget,
        request: &ModelRequest,
        summary: Option<ContextSummaryTrigger>,
    ) -> Result<FitStep<'_>, TurnError> {
        let synced = self.sync(estimator, request);
        self.history_end = request.input_index();
        self.dropped_rounds.open = false;
        let fixed = budget
            .reserved_output_weight()
            .saturating_add(estimator.request_weight(request.schema()));
        let base = request.tools().iter().fold(fixed, |weight, tool| {
            weight.saturating_add(estimator.tool_definition_weight(tool))
        });
        let budget_weight = budget.max_request_weight().get();
        self.unreduced_weight =
            base.saturating_add(self.canonical_weight) - budget.reserved_output_weight();
        let previous = self.fitted.take();
        let forced = summary == Some(ContextSummaryTrigger::ContextOverflow);
        let layout = Layout::new(request);
        let mut changed = self.clear_stale_results(estimator, request, &layout, base);
        if !forced
            && !changed
            && previous.is_none()
            && !self.reduced
            && base.saturating_add(self.required) <= budget_weight
        {
            self.sent_weight = base.saturating_add(self.required) - budget.reserved_output_weight();

            return Ok(FitStep::Send(None, ContextActivity::default()));
        }
        let over = base.saturating_add(self.required) > budget_weight;
        if over && self.clear_stale_and_cap(estimator, budget, request, &layout, base) {
            changed = true;
        }
        if let Some(trigger) = summary
            && (forced
                || (over
                    && base.saturating_add(self.required)
                        > Self::target(budget, FIT_TARGET_PERCENT)))
        {
            // The last request sent: the reduced copy, or the canonical
            // messages synced before this fit while none was reduced.
            let canonical;
            let sent = match &previous {
                Some(previous) => Some(previous),
                None if self.shared_prefix_summaries && !self.reduced && synced > 0 => {
                    canonical = request.with_fitted_messages(request.messages()[..synced].to_vec());
                    Some(&canonical)
                }
                None => None,
            };
            if let Some(job) =
                self.summary_job(estimator, (budget, base), request, &layout, trigger, sent)
            {
                // The taken copy is rebuilt after the summary, carrying every
                // reduction made so far.
                self.reduced |= changed;

                return Ok(FitStep::Summarize(Box::new(job)));
            }
        }
        if over && self.extend(estimator, budget, request, &layout, base) {
            changed = true;
        }
        if base.saturating_add(self.required) > budget_weight
            && self.cut_latest_round(estimator, request, layout.latest_round, base, budget_weight)
        {
            changed = true;
        }
        if base.saturating_add(self.required) > budget_weight
            && self.shrink_latest_writes(estimator, request, layout.latest_round)
        {
            changed = true;
        }
        let required = base.saturating_add(self.required);
        if required > budget_weight {
            return Err(TurnError::ContextBudgetExceeded {
                budget: budget_weight,
                required,
            });
        }
        self.reduced |= changed;
        let fitted = match previous {
            Some(mut fitted) if !changed => {
                fitted
                    .messages_mut()
                    .extend_from_slice(&request.messages()[synced..]);

                fitted
            }
            _ => self.build(request, &layout),
        };
        let shrunk_latest_write_calls = self
            .latest_shrunk_writes
            .filter(|(round, _)| *round == layout.latest_round)
            .map_or(0, |(_, calls)| calls);
        let activity = ContextActivity::new(
            self.reduced_counts[Reduction::ClearReasoning.slot()],
            self.dropped_history_turns,
            self.dropped_rounds.calls - self.dropped_rounds.summarized_calls,
            self.reduced_counts[Reduction::ElideResult.slot()],
            shrunk_latest_write_calls,
            self.reduced_counts[Reduction::ShrinkWrite.slot()]
                - usize::from(shrunk_latest_write_calls > 0),
            self.capped_results,
        )
        .with_superseded_results(self.superseded_results)
        .with_summarized_tool_calls(self.dropped_rounds.summarized_calls);
        self.sent_weight = required - budget.reserved_output_weight();

        Ok(FitStep::Send(Some(&*self.fitted.insert(fitted)), activity))
    }

    /// Weighs and caches the canonical messages `request` appended since the
    /// last fit, and returns how many were cached before.
    fn sync(&mut self, estimator: &dyn ContextEstimator, request: &ModelRequest) -> usize {
        let synced = self.messages.len();
        for (index, message) in request.messages().iter().enumerate().skip(synced) {
            let weight = estimator.message_weight(message);
            self.canonical_weight = self.canonical_weight.saturating_add(weight);
            self.required = self.required.saturating_add(weight);
            self.records.record(message);
            let repeats = repeated_call(message)
                .and_then(|call_id| self.result_indices.get(&call_id).copied());
            if let ModelMessage::ToolResult { call_id, .. } = message {
                self.result_indices.insert(call_id.clone(), index);
            }
            self.messages.push(FitMessage {
                changes: 0,
                reduced: None,
                repeats,
                span: ReadSpan::parse(message),
                weight,
            });
        }

        synced
    }

    /// Replaces the earlier rounds `job` covers with `summary` in this and
    /// later requests, behind one note that carries the summary and names
    /// every dropped round's applied writes, commands, and read targets in
    /// place of the earlier notes. Returns how many tool calls the summary
    /// stands in for, or `None`, changing nothing, when the note would not
    /// weigh less than the rounds and the notes it replaces.
    pub(crate) fn install_summary(
        &mut self,
        estimator: &dyn ContextEstimator,
        request: &ModelRequest,
        job: &RoundSummaryJob,
        summary: Value,
    ) -> Option<usize> {
        let range = job.range();
        let mut note = RoundNote::merged(&self.dropped_rounds.notes);
        let calls_before = note.calls;
        for message in &request.messages()[range.clone()] {
            let calls = tool_calls(message);
            if !calls.is_empty() {
                note.record(calls, &self.records);
            }
        }
        let summarized_calls = note.calls - calls_before;
        note.summary = Some(summary.clone());
        note.weight = estimator.message_weight(&note.message());
        let notes_weight = self.dropped_rounds.weight();
        let replaced = self.weight_of(range.clone()).saturating_add(notes_weight);
        if note.weight >= replaced {
            return None;
        }
        self.leave_out(range.clone());
        self.required = self
            .required
            .saturating_sub(notes_weight)
            .saturating_add(note.weight);
        self.dropped_rounds.notes = vec![note];
        self.dropped_rounds.calls += summarized_calls;
        self.dropped_rounds.summarized_calls += summarized_calls;
        self.dropped_rounds.summary = Some(summary);
        self.dropped_rounds.end = range.end;
        self.reduced = true;
        self.clear_repeats(
            estimator,
            request.messages(),
            |pointed| range.contains(&pointed),
            None,
        );
        // Left-out messages are never reduced again, or their savings would
        // count twice.
        for watermark in [
            &mut self.capped_results_before,
            &mut self.cleared_calls_before,
            &mut self.elided_results_before,
        ] {
            *watermark = (*watermark).max(range.end);
        }

        Some(summarized_calls)
    }

    /// Records that a summary failed or was rejected; after
    /// [`MAX_SUMMARY_FAILURES_PER_TURN`] failures no further summary is
    /// requested.
    pub(crate) fn summary_failed(&mut self) {
        self.summary_failures += 1;
    }

    /// Returns whether the last request sent the current turn's canonical
    /// message at `index` whole: neither reduced, cut, nor left out. A
    /// message appended after that request is still whole.
    pub(crate) fn sends_whole(&self, index: usize) -> bool {
        index >= self.dropped_rounds.end
            && self
                .messages
                .get(index)
                .is_none_or(|entry| entry.changes == 0)
    }

    /// Returns whether the last request left out, cleared, or cut the
    /// current turn's canonical message at `index` to fit the context
    /// window. A result cleared because a later call superseded it was not:
    /// the request still shows what it held, in the newer result.
    pub(crate) fn removed_to_fit(&self, index: usize) -> bool {
        !self.sends_whole(index)
            && self
                .messages
                .get(index)
                .is_none_or(|entry| entry.changes & SUPERSEDED_FLAG == 0)
    }

    /// Returns the capacity `budget` leaves after reserved output.
    fn capacity(budget: ContextBudget) -> u64 {
        budget.max_request_weight().get() - budget.reserved_output_weight()
    }

    /// Returns the weight a reduction step stops at: `percent` of the
    /// capacity, plus reserved output.
    fn target(budget: ContextBudget, percent: u64) -> u64 {
        budget
            .reserved_output_weight()
            .saturating_add(Self::capacity(budget).saturating_mul(percent) / 100)
    }

    /// Clears every older result of the current turn that a later call
    /// superseded, past the elision watermark and before the latest round,
    /// once clearing them would save at least [`STALE_RESULTS_PERCENT`] of
    /// the request's message weight, and returns whether any sent message
    /// changed. Each result becomes the notice naming its newer call, so the
    /// model stops acting on a file's text from before it rewrote the file.
    /// A result its notice would not shrink saves nothing, so it never
    /// counts toward the share. This runs before every fit, also within the
    /// budget: the savings must build up again before the next such rewrite
    /// of the cached prefix.
    fn clear_stale_results(
        &mut self,
        estimator: &dyn ContextEstimator,
        request: &ModelRequest,
        layout: &Layout<'_>,
        base: u64,
    ) -> bool {
        let messages = request.messages();
        let stale = self.stale_results(messages, layout.latest_round);
        let savings: u64 = stale
            .iter()
            .filter_map(|(index, supersession)| {
                let notice = elided_result(&messages[*index], &self.records, Some(supersession))?;

                self.messages[*index]
                    .weight
                    .checked_sub(estimator.message_weight(&notice))
            })
            .sum();
        if savings.saturating_mul(100) < self.required.saturating_mul(STALE_RESULTS_PERCENT) {
            return false;
        }
        let mut changed = false;
        let mut tier = Tier {
            base,
            changed: &mut changed,
            estimator,
            messages,
            // Clearing stale results reads no target: every one goes.
            target: 0,
        };
        self.elide_stale(&mut tier, stale);

        changed
    }

    /// Elides superseded older results, then caps the oversized results of
    /// the latest round that no earlier over-budget fit considered, the
    /// reductions that precede any summary, and returns whether any sent
    /// message changed. An older result is never capped: it was sent whole,
    /// so capping it would rewrite the cached prefix only to rewrite it again
    /// once the result is elided.
    fn clear_stale_and_cap(
        &mut self,
        estimator: &dyn ContextEstimator,
        budget: ContextBudget,
        request: &ModelRequest,
        layout: &Layout<'_>,
        base: u64,
    ) -> bool {
        let mut changed = false;
        let mut tier = Tier {
            base,
            changed: &mut changed,
            estimator,
            messages: request.messages(),
            target: Self::target(budget, FIT_TARGET_PERCENT),
        };
        // Superseded results go first, so none is kept as a capped excerpt.
        self.elide_superseded(&mut tier, layout.latest_round);
        if self.cap_results(
            estimator,
            request,
            layout.latest_round,
            Self::capacity(budget),
        ) {
            changed = true;
        }

        changed
    }

    /// Returns a job summarizing the current turn's earlier tool rounds that
    /// no summary or dropped-round note covers yet, or `None` when this turn
    /// already failed [`MAX_SUMMARY_FAILURES_PER_TURN`] summaries, no whole
    /// round precedes the kept tail, a proactive summary would cover less than
    /// [`SUMMARY_MIN_SOURCE_PERCENT`] of the capacity not yet offered to a
    /// summary, or even the tightest source does not fit the budget.
    ///
    /// A proactive summary keeps the latest round and the rounds before it
    /// within [`SUMMARY_KEEP_TAIL_PERCENT`] of the capacity whole; a
    /// context-overflow summary keeps only the latest round. With shared
    /// prefix summaries, the job continues `sent`, the turn's last request,
    /// with an instruction naming the covered calls, so the model serves it
    /// from its cached prefix and summarizes the rounds as it last saw them,
    /// when that request fits the budget whose fixed weight is `base`.
    /// Otherwise its source carries the task, any earlier summary, and each
    /// covered round with superseded results as their notices, its text cut
    /// to the first of [`SOURCE_TEXT_LEVELS`] that fits, then without its
    /// oldest rounds, which the note still names.
    fn summary_job(
        &mut self,
        estimator: &dyn ContextEstimator,
        (budget, base): (ContextBudget, u64),
        request: &ModelRequest,
        layout: &Layout<'_>,
        trigger: ContextSummaryTrigger,
        sent: Option<&ModelRequest>,
    ) -> Option<RoundSummaryJob> {
        if self.summary_failures >= MAX_SUMMARY_FAILURES_PER_TURN {
            return None;
        }
        let messages = request.messages();
        let capacity = Self::capacity(budget);
        let start = self.dropped_rounds.end.max(layout.rounds_start);
        let mut round_starts: Vec<usize> = (start..layout.latest_round)
            .filter(|index| is_tool_call_message(&messages[*index]))
            .collect();
        let tail_start = match trigger {
            ContextSummaryTrigger::Proactive => self.tail_start(
                &round_starts,
                layout.latest_round,
                capacity.saturating_mul(SUMMARY_KEEP_TAIL_PERCENT) / 100,
            ),
            ContextSummaryTrigger::ContextOverflow => layout.latest_round,
        };
        round_starts.retain(|round_start| *round_start < tail_start);
        if round_starts.is_empty() {
            return None;
        }
        let unoffered = self.weight_of(start.max(self.summary_attempted_through)..tail_start);
        if trigger == ContextSummaryTrigger::Proactive
            && unoffered < capacity.saturating_mul(SUMMARY_MIN_SOURCE_PERCENT) / 100
        {
            return None;
        }
        let max_summary_bytes = payload_bytes_within(
            estimator,
            u128::from(capacity.saturating_mul(SUMMARY_MAX_PERCENT) / 100),
        )
        .map_or(compaction::MAX_SUMMARY_BYTES, |bytes| {
            usize::try_from(bytes)
                .unwrap_or(usize::MAX)
                .min(compaction::MAX_SUMMARY_BYTES)
        });
        let schema = compaction::summary_schema().ok()?;
        if let Some(sent) = sent.filter(|_| self.shared_prefix_summaries) {
            let job = RoundSummaryJob::continuing(
                start..tail_start,
                trigger,
                sent,
                &self.covered_calls(messages, &round_starts),
                self.sent_bytes(messages, start..tail_start),
                max_summary_bytes,
                schema.clone(),
            );
            if base.saturating_add(weigh_messages(estimator, job.request().messages()))
                <= budget.max_request_weight().get()
            {
                self.summary_attempted_through = tail_start;

                return Some(job);
            }
        }
        // The first round also carries any request-only message before it.
        round_starts[0] = start;
        let rounds: Vec<Vec<ModelMessage>> = round_starts
            .iter()
            .zip(round_starts.iter().skip(1).chain([&tail_start]))
            .map(|(round_start, round_end)| {
                self.summary_source_messages(request, *round_start..*round_end)
            })
            .collect();
        let rounds: Vec<&[ModelMessage]> = rounds.iter().map(Vec::as_slice).collect();
        let tightest = SOURCE_TEXT_LEVELS[SOURCE_TEXT_LEVELS.len() - 1];
        let attempts = SOURCE_TEXT_LEVELS
            .iter()
            .map(|level| (0, *level))
            .chain((1..rounds.len()).map(|skipped| (skipped, tightest)));
        for (skipped, max_text_bytes) in attempts {
            let source = round_summary::render_source(
                &messages[layout.input_index],
                self.dropped_rounds.summary.as_ref(),
                &rounds[skipped..],
                max_text_bytes,
                max_summary_bytes,
            );
            let job = RoundSummaryJob::new(
                start..tail_start,
                trigger,
                source,
                max_summary_bytes,
                schema.clone(),
            );
            let required = weigh_messages(estimator, job.request().messages())
                .saturating_add(estimator.request_weight(job.request().schema()))
                .saturating_add(budget.reserved_output_weight());
            if required <= budget.max_request_weight().get() {
                self.summary_attempted_through = tail_start;

                return Some(job);
            }
        }

        None
    }

    /// Returns where the kept tail of earlier rounds starts: the latest
    /// round always stays, and each round before it, newest first, while
    /// together they weigh at most `keep`.
    fn tail_start(&self, round_starts: &[usize], latest_round: usize, keep: u64) -> usize {
        let mut tail_start = latest_round;
        let mut kept = 0_u64;
        for round_start in round_starts.iter().rev() {
            let weight = self.weight_of(*round_start..tail_start);
            if kept.saturating_add(weight) > keep {
                break;
            }
            kept = kept.saturating_add(weight);
            tail_start = *round_start;
        }

        tail_start
    }

    /// Returns the cached weight of the messages in `range`.
    fn weight_of(&self, range: Range<usize>) -> u64 {
        self.messages[range]
            .iter()
            .fold(0_u64, |weight, entry| weight.saturating_add(entry.weight))
    }

    /// Names the first call of the round at the first of `round_starts` and
    /// the last call of the round at the last, with whether an installed
    /// summary stands in for still earlier rounds.
    fn covered_calls<'m>(
        &self,
        messages: &'m [ModelMessage],
        round_starts: &[usize],
    ) -> CoveredCalls<'m> {
        let last_calls = tool_calls(&messages[round_starts[round_starts.len() - 1]]);

        CoveredCalls {
            carries_summary: self.dropped_rounds.summary.is_some(),
            first: tool_calls(&messages[round_starts[0]])[0].id(),
            last: last_calls[last_calls.len() - 1].id(),
        }
    }

    /// Returns the retained bytes of the canonical messages in `range`, each
    /// in its cached reduced form or whole.
    fn sent_bytes(&self, messages: &[ModelMessage], range: Range<usize>) -> usize {
        range
            .map(|index| {
                self.messages[index]
                    .reduced
                    .as_ref()
                    .unwrap_or(&messages[index])
                    .retained_bytes()
            })
            .sum()
    }

    /// Returns the canonical messages in `range` as a summary sees them: a
    /// superseded result as the notice that names its newer call, and every
    /// other message whole.
    fn summary_source_messages(
        &self,
        request: &ModelRequest,
        range: Range<usize>,
    ) -> Vec<ModelMessage> {
        range
            .map(|index| {
                let entry = &self.messages[index];
                match &entry.reduced {
                    Some(reduced) if entry.changes & SUPERSEDED_FLAG != 0 => reduced.clone(),
                    _ => request.messages()[index].clone(),
                }
            })
            .collect()
    }

    /// Reduces messages past the watermarks until the request weighs at most
    /// [`FIT_TARGET_PERCENT`] of its capacity, then drops whole history turns
    /// and earlier rounds until it weighs at most [`DROP_TARGET_PERCENT`],
    /// advances the watermarks past what it reduced, and returns whether any
    /// sent message changed.
    ///
    /// Results before the recent rounds (see [`Self::recent_start`]) become
    /// notices first, then those rounds' calls lose their reasoning and
    /// `write` patches, and only then are the recent rounds before the latest
    /// one reduced the same way. The call messages of the rounds whose
    /// reasoning is kept (see [`Self::kept_reasoning_start`]) are skipped by
    /// both passes, and those rounds are dropped only while the request
    /// exceeds the budget.
    fn extend(
        &mut self,
        estimator: &dyn ContextEstimator,
        budget: ContextBudget,
        request: &ModelRequest,
        layout: &Layout<'_>,
        base: u64,
    ) -> bool {
        let recent_start = self.recent_start(request.messages(), layout);
        let kept_reasoning_start =
            self.kept_reasoning_start(request.messages(), layout, Self::capacity(budget));
        let latest_round = layout.latest_round;
        let mut changed = false;
        let mut tier = Tier {
            base,
            changed: &mut changed,
            estimator,
            messages: request.messages(),
            target: Self::target(budget, FIT_TARGET_PERCENT),
        };
        for end in [recent_start, latest_round] {
            self.elided_results_before =
                self.elide_results(&mut tier, self.elided_results_before, end);
            self.cleared_calls_before = self.clear_calls(
                &mut tier,
                self.cleared_calls_before,
                end.min(kept_reasoning_start),
            );
        }
        // A replayed history turn that clearing reached is cleared whole, so
        // the next turn can replay it as this request sent it.
        if let Some(end) = self.history_turn_end(layout) {
            tier.target = 0;
            self.elided_results_before =
                self.elide_results(&mut tier, self.elided_results_before, end);
            self.cleared_calls_before = self.clear_calls(&mut tier, self.cleared_calls_before, end);
        }
        let drop_target = Self::target(budget, DROP_TARGET_PERCENT);
        // Kept reasoning never costs a whole earlier turn: it is cleared,
        // oldest first, before any history turn is dropped.
        if base.saturating_add(self.required) > drop_target
            && layout.history_turn_starts.len() > self.dropped_history_turns
        {
            tier.target = drop_target;
            self.cleared_calls_before =
                self.clear_calls(&mut tier, self.cleared_calls_before, latest_round);
        }
        let kept_reasoning_start = kept_reasoning_start.max(self.cleared_calls_before);
        while base.saturating_add(self.required) > drop_target && self.drop_history_turn(layout) {
            changed = true;
        }
        while base.saturating_add(self.required) > drop_target
            && self.drop_round(estimator, request, layout, kept_reasoning_start)
        {
            changed = true;
        }
        // The rounds that keep their reasoning are dropped only to fit.
        while base.saturating_add(self.required) > budget.max_request_weight().get()
            && self.drop_round(estimator, request, layout, latest_round)
        {
            changed = true;
        }
        // With every earlier round that may be dropped gone, the notes are
        // what remains.
        if base.saturating_add(self.required) > drop_target && self.dropped_rounds.notes.len() > 1 {
            self.merge_notes(estimator);
            changed = true;
        }

        changed
    }

    /// Replaces the dropped-round notes with one note naming everything they
    /// name and carrying the latest summary, which bounds what the notes of a
    /// long turn weigh.
    fn merge_notes(&mut self, estimator: &dyn ContextEstimator) {
        let mut note = RoundNote::merged(&self.dropped_rounds.notes);
        note.summary.clone_from(&self.dropped_rounds.summary);
        note.weight = estimator.message_weight(&note.message());
        self.required = self
            .required
            .saturating_sub(self.dropped_rounds.weight())
            .saturating_add(note.weight);
        self.dropped_rounds.notes = vec![note];
    }

    /// Returns the end of the replayed history turn that clearing reached
    /// without clearing it whole, or of all replayed history once clearing
    /// passed it, when either watermark still lags behind that end.
    fn history_turn_end(&self, layout: &Layout<'_>) -> Option<usize> {
        let reached = self.elided_results_before.max(self.cleared_calls_before);
        let starts = layout
            .history_turn_starts
            .get(self.dropped_history_turns..)?;
        let end = starts
            .iter()
            .copied()
            .chain([layout.input_index])
            .find(|start| *start >= reached)
            .unwrap_or(layout.input_index);
        let lagging = self.elided_results_before.min(self.cleared_calls_before);

        (starts.first().is_some_and(|start| reached > *start) && lagging < end).then_some(end)
    }

    /// Returns where the current turn's recent rounds start: the latest
    /// round, and each round before it, newest first, until together they
    /// hold [`KEEP_RECENT_RESULTS`] tool results.
    fn recent_start(&self, messages: &[ModelMessage], layout: &Layout<'_>) -> usize {
        let floor = self.dropped_rounds.end.max(layout.rounds_start);
        let results = |range: Range<usize>| {
            messages[range]
                .iter()
                .filter(|message| matches!(message, ModelMessage::ToolResult { .. }))
                .count()
        };
        let mut start = layout.latest_round;
        let mut kept = results(start..messages.len());
        let round_starts: Vec<usize> = (floor..layout.latest_round)
            .filter(|index| is_tool_call_message(&messages[*index]))
            .collect();
        for round_start in round_starts.into_iter().rev() {
            if kept >= KEEP_RECENT_RESULTS {
                break;
            }
            kept += results(round_start..start);
            start = round_start;
        }

        start
    }

    /// Returns where the current turn's rounds whose reasoning outlives
    /// their results start: the oldest round carrying reasoning among the
    /// rounds before the latest one, newest first and from the first call
    /// message not yet considered for clearing, whose messages other than
    /// results weigh at most [`KEEP_REASONING_PERCENT`] of `capacity`
    /// together, up to a call message with a `write` patch to clear but no
    /// reasoning. A call message with neither, such as one whose reasoning
    /// repeats the cleared placeholder, is passed over, as clearing would not
    /// change it, but still counts. The latest round when no round carrying
    /// reasoning qualifies, so a model whose reasoning is never replayed
    /// reduces as if none were kept.
    fn kept_reasoning_start(
        &self,
        messages: &[ModelMessage],
        layout: &Layout<'_>,
        capacity: u64,
    ) -> usize {
        let floor = self
            .dropped_rounds
            .end
            .max(layout.rounds_start)
            .max(self.cleared_calls_before);
        let share = capacity.saturating_mul(KEEP_REASONING_PERCENT) / 100;
        let mut start = layout.latest_round;
        let mut newer_round = layout.latest_round;
        let mut kept = 0_u64;
        let round_starts: Vec<usize> = (floor..layout.latest_round)
            .filter(|index| is_tool_call_message(&messages[*index]))
            .collect();
        for round_start in round_starts.into_iter().rev() {
            kept = (round_start..newer_round)
                .filter(|index| !matches!(messages[*index], ModelMessage::ToolResult { .. }))
                .fold(kept, |weight, index| {
                    weight.saturating_add(self.messages[index].weight)
                });
            let message = &messages[round_start];
            let reasoned = carries_reasoning(message);
            if kept > share
                || (!reasoned
                    && Reduction::ShrinkWrite
                        .apply(message, &self.records)
                        .is_some())
            {
                break;
            }
            if reasoned {
                start = round_start;
            }
            newer_round = round_start;
        }

        start
    }

    /// Cuts the latest round's tool results that no earlier over-budget fit
    /// considered to one common weight that keeps the round's results
    /// together within [`LATEST_ROUND_CAP_PERCENT`] of `capacity`, and each
    /// to at most [`RESULT_CAP_PERCENT`] (see [`Self::excerpt_within`]);
    /// caches each excerpt so later requests carry it unchanged, clears the
    /// repeated-read results pointing to a cut result, and returns whether
    /// any result was cut. A fit that only retries a rejected request still
    /// considers its latest round. Older results are only ever elided, so
    /// none is rewritten twice.
    fn cap_results(
        &mut self,
        estimator: &dyn ContextEstimator,
        request: &ModelRequest,
        latest_round: usize,
        capacity: u64,
    ) -> bool {
        let messages = request.messages();
        let result_cap = capacity.saturating_mul(RESULT_CAP_PERCENT) / 100;
        let latest_weights = (latest_round..messages.len())
            .filter(|index| matches!(messages[*index], ModelMessage::ToolResult { .. }))
            .map(|index| self.messages[index].weight.min(result_cap))
            .collect();
        let cap = Self::common_cap(
            latest_weights,
            capacity.saturating_mul(LATEST_ROUND_CAP_PERCENT) / 100,
        )
        .min(result_cap);
        let start = self.capped_results_before.max(latest_round);
        self.capped_results_before = messages.len();
        let mut cut = Vec::new();
        for (index, message) in messages.iter().enumerate().skip(start) {
            let ModelMessage::ToolResult {
                call_id,
                content,
                name,
            } = message
            else {
                continue;
            };
            let entry = &self.messages[index];
            let current = entry.weight;
            if current <= cap || entry.changes & Reduction::ElideResult.flag() != 0 {
                continue;
            }
            let excerpt = Self::excerpt_within(estimator, (call_id, content, name), cap);
            let weight = estimator.message_weight(&excerpt);
            if weight < current {
                self.required -= current - weight;
                self.capped_results += 1;
                let entry = &mut self.messages[index];
                entry.changes |= CAPPED_FLAG;
                entry.reduced = Some(excerpt);
                entry.weight = weight;
                cut.push(index);
            }
        }
        self.clear_repeats(estimator, messages, |pointed| cut.contains(&pointed), None);

        !cut.is_empty()
    }

    /// Returns the largest weight that, applied as a cap to each of
    /// `weights`, keeps their sum within `share`; `u64::MAX` when they
    /// already fit.
    fn common_cap(mut weights: Vec<u64>, share: u64) -> u64 {
        let mut rest = weights
            .iter()
            .fold(0_u64, |sum, weight| sum.saturating_add(*weight));
        if rest <= share {
            return u64::MAX;
        }
        weights.sort_unstable_by_key(|weight| Reverse(*weight));

        weights
            .iter()
            .enumerate()
            .find_map(|(position, weight)| {
                rest -= weight;
                let capped = u64::try_from(position + 1).unwrap_or(u64::MAX);
                let cap = share.saturating_sub(rest) / capped;

                weights
                    .get(position + 1)
                    .is_none_or(|next| cap >= *next)
                    .then_some(cap)
            })
            .unwrap_or(0)
    }

    /// Returns the tool result `(call_id, content, name)` cut to weigh at
    /// most `allowed`: a `read` result to its leading whole lines or items,
    /// marked as cut, as when the read ran, and any other result, or a read
    /// result no whole line of which fits, to the longest head and tail
    /// excerpt that fits, or to the bare notice when none does.
    fn excerpt_within(
        estimator: &dyn ContextEstimator,
        (call_id, content, name): (&str, &str, &str),
        allowed: u64,
    ) -> ModelMessage {
        let result = |content: String| ModelMessage::ToolResult {
            call_id: call_id.to_string(),
            content,
            name: name.to_string(),
        };
        if name == Builtin::Read.name()
            && let Some(page) = read::fit_tool_result(content, &|candidate| {
                estimator.message_weight(&result(candidate.to_string())) <= allowed
            })
        {
            return result(page);
        }
        let excerpt = |kept_bytes| result(truncated_result(content, kept_bytes));
        let (mut low, mut high) = (0, content.len());
        while low < high {
            let middle = low + (high - low).div_ceil(2);
            if estimator.message_weight(&excerpt(middle)) <= allowed {
                low = middle;
            } else {
                high = middle - 1;
            }
        }

        excerpt(low)
    }

    /// Elides every tool result past the elision watermark, before the
    /// latest round, that a later call of the request superseded (see
    /// [`Self::stale_results`]). Staleness is weighed while a request exceeds
    /// the budget or once clearing it would save [`STALE_RESULTS_PERCENT`]
    /// of the request, and all of it is cleared in that one rewrite, since
    /// no stale result is worth a later rewrite of the cached prefix. A
    /// result elided this way stays elided, so later requests keep sharing
    /// the reduced prefix.
    fn elide_superseded(&mut self, tier: &mut Tier<'_>, latest_round: usize) {
        let stale = self.stale_results(tier.messages, latest_round);
        self.elide_stale(tier, stale);
    }

    /// Returns the results past the elision watermark, before the latest
    /// round, not yet elided, that a later call superseded: it re-read the
    /// same target over at least their lines, applied a write to the file
    /// they read, or reran the same command. Replayed history is cleared
    /// only with the plain notices of its elided form, so the next turn can
    /// replay it as sent.
    fn stale_results<'a>(
        &self,
        messages: &'a [ModelMessage],
        latest_round: usize,
    ) -> Vec<(usize, Supersession<'a>)> {
        find_superseded(
            messages,
            &self.messages,
            self.elided_results_before.max(self.history_end)..latest_round,
        )
    }

    /// Replaces each of the `stale` results with the notice naming the call
    /// that superseded it, when the notice weighs less.
    fn elide_stale(&mut self, tier: &mut Tier<'_>, stale: Vec<(usize, Supersession<'_>)>) {
        for (index, supersession) in stale {
            if self.elide(tier, index, Some(&supersession)) {
                self.messages[index].changes |= SUPERSEDED_FLAG;
                self.superseded_results += 1;
            }
        }
    }

    /// Elides the tool results from `start` to `end`, oldest first, that are
    /// not yet elided, until the request weighs at most the tier's target,
    /// and returns the index it stopped at, never before `start`.
    fn elide_results(&mut self, tier: &mut Tier<'_>, start: usize, end: usize) -> usize {
        for index in start..end {
            if tier.base.saturating_add(self.required) <= tier.target {
                return index;
            }
            if self.messages[index].changes & Reduction::ElideResult.flag() == 0 {
                self.elide(tier, index, None);
            }
        }

        start.max(end)
    }

    /// Replaces the tool result at `index` with the notice that stands in
    /// for it (see [`elided_result`]), and every repeated-read result, whole
    /// or cut, pointing to it with a notice that it is no longer shown;
    /// returns whether the result was elided.
    fn elide(
        &mut self,
        tier: &mut Tier<'_>,
        index: usize,
        supersession: Option<&Supersession<'_>>,
    ) -> bool {
        // A notice describes the original result, not its capped excerpt.
        let Some(reduced) = elided_result(&tier.messages[index], &self.records, supersession)
        else {
            return false;
        };
        if !self.replace(tier, index, reduced, &[Reduction::ElideResult]) {
            return false;
        }
        self.clear_repeats(
            tier.estimator,
            tier.messages,
            |pointed| pointed == index,
            supersession
                .filter(|supersession| supersession.cause == SupersessionCause::Reread)
                .map(|supersession| supersession.by),
        );

        true
    }

    /// Replaces every repeated-read result still in the request, and not yet
    /// cleared, that points to an earlier result `pointed` selects with a
    /// notice that the result is no longer shown whole, naming
    /// `superseded_by` when a later read returned it again.
    fn clear_repeats(
        &mut self,
        estimator: &dyn ContextEstimator,
        messages: &[ModelMessage],
        pointed: impl Fn(usize) -> bool,
        superseded_by: Option<&str>,
    ) {
        let repeats: Vec<(usize, &str)> = (self.dropped_rounds.end.max(self.history_end)
            ..messages.len())
            .filter_map(|repeat| match (&self.messages[repeat], &messages[repeat]) {
                (entry, ModelMessage::ToolResult { call_id, .. })
                    if entry.changes & Reduction::ElideResult.flag() == 0
                        && entry.repeats.is_some_and(&pointed) =>
                {
                    Some((repeat, call_id.as_str()))
                }
                _ => None,
            })
            .collect();
        for (repeat, call_id) in repeats {
            let notice = cleared_repeat_result(call_id, &self.records, superseded_by);
            let weight = estimator.message_weight(&notice);
            let entry = &mut self.messages[repeat];
            self.required = self
                .required
                .saturating_sub(entry.weight)
                .saturating_add(weight);
            self.reduced_counts[Reduction::ElideResult.slot()] += 1;
            if entry.changes & CAPPED_FLAG != 0 {
                entry.changes &= !CAPPED_FLAG;
                self.capped_results -= 1;
            }
            entry.changes |= Reduction::ElideResult.flag();
            entry.reduced = Some(notice);
            entry.weight = weight;
        }
    }

    /// Clears the reasoning and `write` patches of the call messages, and
    /// the reasoning of other assistant messages, from `start` to `end`,
    /// oldest first, each message once with every clearing that applies,
    /// until the request weighs at most the tier's target, and returns the
    /// index it stopped at, never before `start`.
    fn clear_calls(&mut self, tier: &mut Tier<'_>, start: usize, end: usize) -> usize {
        for index in start..end {
            if tier.base.saturating_add(self.required) <= tier.target {
                return index;
            }
            // Only the last resort shrinks a call message earlier, while its
            // round is the latest, and it leaves the reasoning.
            let entry = &self.messages[index];
            let message = entry.reduced.as_ref().unwrap_or(&tier.messages[index]);
            let pending = |reduction: Reduction| entry.changes & reduction.flag() == 0;
            let reasoning = pending(Reduction::ClearReasoning)
                .then(|| Reduction::ClearReasoning.apply(message, &self.records))
                .flatten();
            let writes = pending(Reduction::ShrinkWrite)
                .then(|| {
                    Reduction::ShrinkWrite
                        .apply(reasoning.as_ref().unwrap_or(message), &self.records)
                })
                .flatten();
            let (reduced, reductions): (ModelMessage, &[Reduction]) = match (reasoning, writes) {
                (Some(_), Some(both)) => {
                    (both, &[Reduction::ClearReasoning, Reduction::ShrinkWrite])
                }
                (Some(reasoning), None) => (reasoning, &[Reduction::ClearReasoning]),
                (None, Some(writes)) => (writes, &[Reduction::ShrinkWrite]),
                (None, None) => continue,
            };
            self.replace(tier, index, reduced, reductions);
        }

        start.max(end)
    }

    /// Caches `reduced` in place of the message at `index`, recorded as
    /// `reductions`, when it weighs less, and returns whether it did.
    fn replace(
        &mut self,
        tier: &mut Tier<'_>,
        index: usize,
        reduced: ModelMessage,
        reductions: &[Reduction],
    ) -> bool {
        let weight = tier.estimator.message_weight(&reduced);
        let entry = &mut self.messages[index];
        // A replayed history message takes its elided form even when that
        // weighs no less, as the next turn replays it.
        if weight >= entry.weight && index >= self.history_end {
            return false;
        }
        self.required = self
            .required
            .saturating_sub(entry.weight)
            .saturating_add(weight);
        if entry.changes & CAPPED_FLAG != 0 {
            entry.changes &= !CAPPED_FLAG;
            self.capped_results -= 1;
        }
        for reduction in reductions {
            self.reduced_counts[reduction.slot()] += 1;
            entry.changes |= reduction.flag();
        }
        entry.reduced = Some(reduced);
        entry.weight = weight;
        *tier.changed = true;

        true
    }

    /// Leaves the oldest remaining projected history turn out of the
    /// request; returns `false` when none remains.
    fn drop_history_turn(&mut self, layout: &Layout<'_>) -> bool {
        let Some(start) = layout
            .history_turn_starts
            .get(self.dropped_history_turns)
            .copied()
        else {
            return false;
        };
        self.dropped_history_turns += 1;
        let end = layout
            .history_turn_starts
            .get(self.dropped_history_turns)
            .copied()
            .unwrap_or(layout.input_index);
        self.leave_out(start..end);

        true
    }

    /// Leaves the oldest remaining earlier tool round of the current turn,
    /// its call message with every result and any request-only message
    /// before it, out of the request and names it in this fit's note, which
    /// follows the notes of earlier fits unchanged; returns `false` when no
    /// round starts before `before`, at most the latest round, including when
    /// the current turn has no tool round.
    fn drop_round(
        &mut self,
        estimator: &dyn ContextEstimator,
        request: &ModelRequest,
        layout: &Layout<'_>,
        before: usize,
    ) -> bool {
        let messages = request.messages();
        let start = self.dropped_rounds.end.max(layout.rounds_start);
        let Some(call_index) = messages
            .get(start..before)
            .and_then(|earlier| earlier.iter().position(is_tool_call_message))
            .map(|offset| start + offset)
        else {
            return false;
        };
        let end = messages[call_index + 1..layout.latest_round]
            .iter()
            .position(is_tool_call_message)
            .map_or(layout.latest_round, |offset| call_index + 1 + offset);
        let calls = tool_calls(&messages[call_index]);
        self.leave_out(start..end);
        // A kept round may be dropped before clearing reached it; left-out
        // messages are never reduced again, or their savings would count
        // twice.
        for watermark in [
            &mut self.capped_results_before,
            &mut self.cleared_calls_before,
            &mut self.elided_results_before,
        ] {
            *watermark = (*watermark).max(end);
        }
        let mut note = if self.dropped_rounds.open {
            self.dropped_rounds.notes.pop().unwrap_or_default()
        } else {
            RoundNote::default()
        };
        self.required = self.required.saturating_sub(note.weight);
        note.record(calls, &self.records);
        note.weight = estimator.message_weight(&note.message());
        self.required = self.required.saturating_add(note.weight);
        self.dropped_rounds.notes.push(note);
        self.dropped_rounds.open = true;
        self.dropped_rounds.calls += calls.len();
        self.dropped_rounds.end = end;

        true
    }

    /// Removes the cached messages in `range` from the request's weight and
    /// reduction counts.
    fn leave_out(&mut self, range: Range<usize>) {
        for entry in &self.messages[range] {
            self.required = self.required.saturating_sub(entry.weight);
            if entry.changes & CAPPED_FLAG != 0 {
                self.capped_results -= 1;
            }
            if entry.changes & SUPERSEDED_FLAG != 0 {
                self.superseded_results -= 1;
            }
            for reduction in [
                Reduction::ClearReasoning,
                Reduction::ElideResult,
                Reduction::ShrinkWrite,
            ] {
                if entry.changes & reduction.flag() != 0 {
                    self.reduced_counts[reduction.slot()] -= 1;
                }
            }
        }
    }

    /// Assembles the reduced request from the cached messages, leaving out
    /// dropped history turns and dropped rounds, whose notes follow the
    /// current input in the order they were added.
    fn build(&self, request: &ModelRequest, layout: &Layout<'_>) -> ModelRequest {
        let history_start = layout
            .history_turn_starts
            .first()
            .copied()
            .unwrap_or(layout.input_index);
        let history_end = layout
            .history_turn_starts
            .get(self.dropped_history_turns)
            .copied()
            .unwrap_or(layout.input_index);
        let rounds_start = layout.rounds_start;
        let rounds_end = self.dropped_rounds.end.max(rounds_start);
        let mut messages = Vec::with_capacity(request.messages().len());
        for (index, message) in request.messages().iter().enumerate() {
            if index == rounds_start {
                messages.extend(self.dropped_rounds.notes.iter().map(RoundNote::message));
            }
            if (history_start..history_end).contains(&index)
                || (rounds_start..rounds_end).contains(&index)
            {
                continue;
            }
            messages.push(
                self.messages[index]
                    .reduced
                    .clone()
                    .unwrap_or_else(|| message.clone()),
            );
        }

        request.with_fitted_messages(messages)
    }

    /// Cuts the latest round's tool results, largest first, to the longest
    /// excerpt (see [`Self::excerpt_within`]) that brings the request within
    /// `budget_weight`, caches each cut so later requests carry it
    /// unchanged, clears the repeated-read results pointing to a cut result,
    /// and returns whether any result was cut.
    fn cut_latest_round(
        &mut self,
        estimator: &dyn ContextEstimator,
        request: &ModelRequest,
        latest_round: usize,
        base: u64,
        budget_weight: u64,
    ) -> bool {
        let mut results: Vec<(usize, &str, &str, &str)> = request.messages()[latest_round..]
            .iter()
            .enumerate()
            .filter_map(|(offset, message)| match message {
                ModelMessage::ToolResult {
                    call_id,
                    content,
                    name,
                } => Some((
                    latest_round + offset,
                    call_id.as_str(),
                    content.as_str(),
                    name.as_str(),
                )),
                _ => None,
            })
            .collect();
        results.sort_by_key(|(index, ..)| Reverse(self.messages[*index].weight));
        let mut cut = Vec::new();
        // Passes repeat while they cut, since a cleared repeated-read result
        // can outweigh the note it replaced.
        loop {
            let cut_before = cut.len();
            for &(index, call_id, content, name) in &results {
                let required = base.saturating_add(self.required);
                if required <= budget_weight {
                    break;
                }
                let current = self.messages[index].weight;
                let allowed = current.saturating_sub(required - budget_weight);
                let excerpt = Self::excerpt_within(estimator, (call_id, content, name), allowed);
                let weight = estimator.message_weight(&excerpt);
                // A repeated-read result cleared with the result it points to
                // keeps its notice.
                let cleared = self.messages[index].changes & Reduction::ElideResult.flag() != 0;
                if weight < current && !cleared {
                    self.required -= current - weight;
                    let entry = &mut self.messages[index];
                    if entry.changes & CAPPED_FLAG == 0 {
                        entry.changes |= CAPPED_FLAG;
                        self.capped_results += 1;
                    }
                    entry.reduced = Some(excerpt);
                    entry.weight = weight;
                    cut.push(index);
                    self.clear_repeats(
                        estimator,
                        request.messages(),
                        |pointed| pointed == index,
                        None,
                    );
                }
            }
            if cut.len() == cut_before || base.saturating_add(self.required) <= budget_weight {
                break;
            }
        }

        !cut.is_empty()
    }

    /// Replaces the patches of the latest round's `write` calls with a note
    /// on their recorded outcome, keeping their reasoning, caches the result
    /// so later requests carry it unchanged, and returns whether it changed
    /// the round.
    fn shrink_latest_writes(
        &mut self,
        estimator: &dyn ContextEstimator,
        request: &ModelRequest,
        latest_round: usize,
    ) -> bool {
        let Some(message) = request.messages().get(latest_round) else {
            return false;
        };
        let Some(reduced) = Reduction::ShrinkWrite.apply(message, &self.records) else {
            return false;
        };
        let weight = estimator.message_weight(&reduced);
        // A patch already shrunk weighs the same again.
        let current = self.messages[latest_round].weight;
        if weight >= current {
            return false;
        }
        let changed_calls = match (message, &reduced) {
            (
                ModelMessage::AssistantToolCalls(calls),
                ModelMessage::AssistantToolCalls(reduced),
            ) => calls
                .iter()
                .zip(reduced)
                .filter(|(call, reduced)| call != reduced)
                .count(),
            _ => 1,
        };
        self.required -= current - weight;
        self.reduced_counts[Reduction::ShrinkWrite.slot()] += 1;
        let entry = &mut self.messages[latest_round];
        entry.changes |= Reduction::ShrinkWrite.flag();
        entry.reduced = Some(reduced);
        entry.weight = weight;
        self.latest_shrunk_writes = Some((latest_round, changed_calls));

        true
    }
}

/// Returns the oldest of `oldest_first` turns, keyed by position, that fit
/// `max_bytes` in order, each in the most complete form that fits what is
/// left, stopping at the first turn that fits in no form. The first turn is
/// always kept, in brief form when no form fits, so compaction can advance
/// past it.
pub(crate) fn fit_oldest_history_bytes(
    oldest_first: impl IntoIterator<Item = (i64, HistoryTurn)>,
    max_bytes: usize,
) -> Vec<(i64, HistoryTurn)> {
    let mut remaining = max_bytes;
    let mut kept = Vec::new();
    for (position, turn) in oldest_first {
        let brief = kept.is_empty().then(|| turn.brief());
        let Some(turn) = turn.fit_bytes(remaining, max_bytes).or(brief) else {
            break;
        };
        remaining = remaining.saturating_sub(retained_bytes(&turn.messages));
        kept.push((position, turn));
    }

    kept
}

/// Returns the definitions the engine advertises for these options, in order.
pub(crate) fn advertised_tools(options: &TurnOptions) -> Vec<ToolDefinition> {
    options
        .tools()
        .entries()
        .iter()
        .map(|entry| match entry {
            ToolEntry::Builtin(builtin) => builtin_definition(*builtin, options),
            ToolEntry::Handler { definition, .. } => definition.clone(),
        })
        .chain(options.delegate_tool().map(|_| ToolDefinition::delegate()))
        .collect()
}

/// Returns the definition of `builtin` under `options`.
pub(crate) fn builtin_definition(builtin: Builtin, options: &TurnOptions) -> ToolDefinition {
    match builtin {
        Builtin::Read => ToolDefinition::read_with_comparison_base(options.comparison_base()),
        Builtin::Write => ToolDefinition::write(),
        // Without a configuration the turn fails before any command runs;
        // still claim no isolation rather than one nothing provides.
        Builtin::Bash => options.bash().map_or_else(
            || ToolDefinition::bash(Enforcement::None),
            ToolDefinition::bash_for,
        ),
    }
}

/// One message reduction, in the order an over-budget request applies them.
#[derive(Clone, Copy)]
enum Reduction {
    ClearReasoning,
    ElideResult,
    ShrinkWrite,
}

impl Reduction {
    /// Returns `message` reduced, or `None` when this reduction does not
    /// apply or would not shrink it.
    fn apply(self, message: &ModelMessage, records: &CallRecords) -> Option<ModelMessage> {
        match (self, message) {
            (Self::ElideResult, _) => elided_result(message, records, None),
            (
                Self::ClearReasoning,
                ModelMessage::AssistantReasoning {
                    content,
                    reasoning_content,
                },
            ) if session_model::clears_reasoning(reasoning_content) => {
                Some(ModelMessage::AssistantReasoning {
                    content: content.clone(),
                    reasoning_content: CLEARED_REASONING.to_string(),
                })
            }
            // Reasoning another family wrote, projected to an assistant note.
            (Self::ClearReasoning, ModelMessage::Assistant(text)) => {
                session_model::cleared_note_text(text, true).map(ModelMessage::Assistant)
            }
            (Self::ClearReasoning, _) => reduce_calls(message, cleared_reasoning_call),
            (Self::ShrinkWrite, _) => reduce_calls(message, |call| {
                shrunk_write_call(call, &records.write_outcomes)
            }),
        }
    }

    /// Position of this reduction's count among the cached counts.
    fn slot(self) -> usize {
        match self {
            Self::ClearReasoning => 0,
            Self::ElideResult => 1,
            Self::ShrinkWrite => 2,
        }
    }

    /// Change flag recorded for a message this reduction changed.
    fn flag(self) -> u8 {
        1 << self.slot()
    }
}

/// Change flag recorded for a tool result capped to an excerpt, beside the
/// [`Reduction`] flags.
const CAPPED_FLAG: u8 = 1 << 3;

/// Change flag recorded, beside [`Reduction::ElideResult`]'s, for a tool
/// result elided because a later call superseded it.
const SUPERSEDED_FLAG: u8 = 1 << 4;

/// What the calls of one request recorded, by call identifier: each `read`
/// call's target, each `write` result's `status`, and the calls answered as
/// unavailable, which never ran.
#[derive(Debug, Default)]
struct CallRecords {
    read_targets: HashMap<String, String>,
    unavailable: HashSet<String>,
    write_outcomes: HashMap<String, String>,
}

impl CallRecords {
    fn new(messages: &[ModelMessage]) -> Self {
        let mut records = Self::default();
        for message in messages {
            records.record(message);
        }

        records
    }

    /// Remembers the read targets of a tool-call message, the outcome of a
    /// `write` result, and whether a result answered its call as unavailable.
    fn record(&mut self, message: &ModelMessage) {
        for call in tool_calls(message) {
            if let Some(arguments) = call.read_arguments() {
                self.read_targets
                    .insert(call.id().to_string(), read_target(arguments));
            }
        }
        if let Some((call_id, status)) = write_outcome(message) {
            self.write_outcomes.insert(call_id, status);
        }
        if let Some(call_id) = unavailable_call(message) {
            self.unavailable.insert(call_id.to_string());
        }
    }
}

/// Cached form of one canonical message of the current request.
#[derive(Debug)]
struct FitMessage {
    changes: u8,
    reduced: Option<ModelMessage>,
    /// Canonical index of the earlier result a repeated-read result points
    /// to.
    repeats: Option<usize>,
    /// Lines returned by a successful `file` or `show` read result.
    span: Option<ReadSpan>,
    weight: u64,
}

/// One-based line window that a successful `file` or `show` read returned.
#[derive(Clone, Copy, Debug, Deserialize)]
struct ReadSpan {
    end_line: Option<u64>,
    start_line: u64,
}

impl ReadSpan {
    /// Returns the window a `read` result reports, or `None` for any other
    /// message, a rejected read, or an inspection without line numbers.
    fn parse(message: &ModelMessage) -> Option<Self> {
        let ModelMessage::ToolResult { content, name, .. } = message else {
            return None;
        };
        if name != "read" {
            return None;
        }

        serde_json::from_str(content).ok()
    }

    /// Whether this window includes every line of `earlier`; an empty
    /// earlier window only needs the same or an earlier start.
    fn covers(self, earlier: Self) -> bool {
        self.start_line <= earlier.start_line
            && earlier
                .end_line
                .is_none_or(|end| self.end_line.is_some_and(|own_end| own_end >= end))
    }
}

/// The later call that made an earlier tool result stale.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct Supersession<'a> {
    by: &'a str,
    cause: SupersessionCause,
}

/// How a later call superseded an earlier tool result.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum SupersessionCause {
    /// A later read returned the same target over at least the same lines.
    Reread,
    /// The same shell command ran again.
    Rerun,
    /// A later applied write changed the file the read showed.
    Write,
    /// A later applied write changed the file an earlier write showed
    /// lines of.
    Rewrite,
}

impl SupersessionCause {
    /// Returns the notice text for a result this cause superseded.
    fn notice(self) -> &'static str {
        match self {
            Self::Reread => concat!(
                "This earlier read result was cleared from the context because a later read of \
                 the same target, named in superseded_by, returned it again. ",
                newer_result_guidance!()
            ),
            Self::Rerun => {
                "This earlier command result was cleared from the context because the same command \
                 ran again later, in the call named in superseded_by. That newer result supersedes \
                 it; do NOT repeat the command to recover this output."
            }
            Self::Write => {
                "This earlier read result was cleared from the context because a later write, \
                 named in superseded_by, changed a file it showed, so its content may no longer be \
                 current. That write is the latest applied write to a file this read showed; its \
                 `current` shows the lines it changed, as written; use them while shown. If you \
                 need other lines, or that result was cleared too, read the file again, narrowed \
                 with offset/limit, before using it."
            }
            Self::Rewrite => {
                "This earlier write result was cleared from the context because a later write, \
                 named in superseded_by, changed the same file again, so the lines it showed may \
                 no longer be current. The call already ran with the outcome recorded here; do NOT \
                 repeat it."
            }
        }
    }
}

/// Notice for a rejected write's result that a later applied write to the
/// same file superseded: the rejected edit never happened, so it may still
/// be needed, but against the file as it is now.
const REJECTED_REWRITE_NOTICE: &str =
    "This earlier write result was cleared from the context because a later write, named in \
     superseded_by, changed the same file. This write was rejected and changed nothing; the file \
     has since changed, so check its current lines before retrying the edit.";

/// Earlier tool rounds of the current turn left out of the request, the
/// notes that stand in for them, and any summary of what they established.
#[derive(Clone, Debug, Default)]
struct DroppedRounds {
    calls: usize,
    end: usize,
    /// One note per fit that dropped rounds, oldest first, or one note
    /// carrying the latest summary and every earlier note's names.
    notes: Vec<RoundNote>,
    /// Whether the current fit added the last note, so further rounds it
    /// drops extend that note instead of adding one.
    open: bool,
    summarized_calls: usize,
    summary: Option<Value>,
}

impl DroppedRounds {
    /// Returns the combined weight of the notes.
    fn weight(&self) -> u64 {
        self.notes
            .iter()
            .fold(0_u64, |weight, note| weight.saturating_add(note.weight))
    }
}

/// The note that stands in for some dropped rounds: the effects it names
/// and any summary it carries.
#[derive(Clone, Debug, Default)]
struct RoundNote {
    calls: usize,
    commands: Vec<String>,
    /// Distinct paths of applied writes.
    files_modified: Vec<String>,
    /// Distinct paths of `file` reads.
    files_read: Vec<String>,
    /// Distinct targets of every other read.
    reads: Vec<String>,
    summary: Option<Value>,
    weight: u64,
}

/// Askama view model for the note that stands in for dropped rounds.
#[derive(Template)]
#[template(path = "dropped_rounds_note.txt", escape = "none")]
struct DroppedRoundsNoteTemplate<'a> {
    calls: usize,
    commands: &'a str,
    files_modified: &'a str,
    files_read: &'a str,
    has_reads: bool,
    reads: &'a str,
    summary: Option<String>,
}

impl RoundNote {
    /// Most paths one list of the note names; a long turn's further paths
    /// are counted instead.
    const MAX_NAMED_FILES: usize = 64;

    /// Returns one note naming everything `notes` name, without a summary.
    fn merged(notes: &[Self]) -> Self {
        let mut merged = Self::default();
        for note in notes {
            merged.calls += note.calls;
            merged.commands.extend(note.commands.iter().cloned());
            for (names, merged_names) in [
                (&note.files_read, &mut merged.files_read),
                (&note.files_modified, &mut merged.files_modified),
                (&note.reads, &mut merged.reads),
            ] {
                for name in names {
                    Self::add(merged_names, name.clone());
                }
            }
        }

        merged
    }

    /// Counts one dropped round's calls and remembers the paths of its
    /// files read and applied writes, the sources of its commands, and its
    /// other distinct read targets. A call answered as unavailable never ran,
    /// so it is counted but names nothing.
    fn record(&mut self, calls: &[ToolCall], records: &CallRecords) {
        self.calls += calls.len();
        for call in calls {
            if records.unavailable.contains(call.id()) {
                continue;
            }
            match call.arguments() {
                ToolCallArguments::Bash(arguments) => {
                    self.commands.push(arguments.command().to_string());
                }
                ToolCallArguments::Read(arguments) if arguments.action() == ReadAction::File => {
                    Self::add(&mut self.files_read, arguments.path().to_string());
                }
                ToolCallArguments::Read(arguments) => {
                    Self::add(&mut self.reads, read_target(arguments));
                }
                ToolCallArguments::Write(arguments)
                    if records.write_outcomes.get(call.id()).map(String::as_str)
                        == Some("applied") =>
                {
                    Self::add(&mut self.files_modified, arguments.path().to_string());
                }
                ToolCallArguments::Write(_)
                | ToolCallArguments::Malformed(_)
                | ToolCallArguments::Unknown(_) => {}
            }
        }
    }

    /// Remembers `name` unless `names` already holds it.
    fn add(names: &mut Vec<String>, name: String) {
        if !names.contains(&name) {
            names.push(name);
        }
    }

    /// Renders the bounded note that stands in for its dropped rounds,
    /// carrying their summary, when one exists, as data, and listing the
    /// files they read and wrote as the harness recorded them.
    fn message(&self) -> ModelMessage {
        let note = DroppedRoundsNoteTemplate {
            calls: self.calls,
            commands: &TurnStop::name_effects(&self.commands),
            files_modified: &Self::name_files(&self.files_modified),
            files_read: &Self::name_files(&self.files_read),
            has_reads: !self.files_read.is_empty() || !self.reads.is_empty(),
            reads: &TurnStop::name_effects(&self.reads),
            summary: self.summary.as_ref().map(ToString::to_string),
        };

        ModelMessage::User(note.to_string())
    }

    /// Names up to [`Self::MAX_NAMED_FILES`] paths, each bounded like a
    /// stop note's effects, and counts the rest.
    fn name_files(paths: &[String]) -> String {
        let mut names: Vec<String> = paths
            .iter()
            .take(Self::MAX_NAMED_FILES)
            .map(|path| TurnStop::name_effects(std::slice::from_ref(path)))
            .collect();
        let omitted = paths.len().saturating_sub(Self::MAX_NAMED_FILES);
        if omitted > 0 {
            names.push(format!("and {omitted} more"));
        }

        names.join(", ")
    }
}

/// Where the parts of one canonical request start.
struct Layout<'a> {
    history_turn_starts: &'a [usize],
    input_index: usize,
    /// Index of the current turn's latest tool-call message, or the message
    /// count when the turn has none. Request-only messages, such as output
    /// feedback, may follow it.
    latest_round: usize,
    /// Index after the current turn's input and host instructions, where
    /// its tool rounds start; fitting never leaves out what precedes it.
    rounds_start: usize,
}

impl<'a> Layout<'a> {
    fn new(request: &'a ModelRequest) -> Self {
        let input_index = request.input_index();
        let messages = request.messages();
        let latest_round = messages[input_index..]
            .iter()
            .rposition(is_tool_call_message)
            .map_or(messages.len(), |offset| input_index + offset);

        Self {
            history_turn_starts: request.history_turn_starts(),
            input_index,
            latest_round,
            rounds_start: request.rounds_start(),
        }
    }
}

/// Shared inputs of one reduction tier.
struct Tier<'a> {
    base: u64,
    changed: &'a mut bool,
    estimator: &'a dyn ContextEstimator,
    messages: &'a [ModelMessage],
    target: u64,
}

/// Returns the calls an assistant tool-call message carries; empty for any
/// other message.
pub(crate) fn tool_calls(message: &ModelMessage) -> &[ToolCall] {
    match message {
        ModelMessage::AssistantToolCall(call) => std::slice::from_ref(call),
        ModelMessage::AssistantToolCalls(calls) => calls,
        _ => &[],
    }
}

fn is_tool_call_message(message: &ModelMessage) -> bool {
    !tool_calls(message).is_empty()
}

/// Returns whether any call of an assistant tool-call message carries
/// provider reasoning that clearing would shorten.
fn carries_reasoning(message: &ModelMessage) -> bool {
    tool_calls(message).iter().any(|call| {
        call.reasoning_content()
            .is_some_and(session_model::clears_reasoning)
    })
}

/// Returns, oldest first, each tool result whose index lies in `range`, not
/// yet elided, that a later call of `messages` superseded, with the nearest
/// such call, or the latest when writes to its file superseded it. A repeat
/// or deferred `read` result neither supersedes nor is superseded; an
/// earlier write's result is superseded by a later applied write to the
/// same path.
/// Results pair with the latest earlier call of their identifier, so
/// identifiers reused across turns stay distinct.
fn find_superseded<'a>(
    messages: &'a [ModelMessage],
    cached: &[FitMessage],
    range: Range<usize>,
) -> Vec<(usize, Supersession<'a>)> {
    let mut calls: Vec<(&ToolCall, Option<usize>)> = Vec::new();
    let mut awaiting: HashMap<&str, usize> = HashMap::new();
    for (index, message) in messages.iter().enumerate() {
        if let ModelMessage::ToolResult { call_id, .. } = message {
            if let Some(position) = awaiting.remove(call_id.as_str()) {
                calls[position].1 = Some(index);
            }
            continue;
        }
        for call in tool_calls(message) {
            awaiting.insert(call.id(), calls.len());
            calls.push((call, None));
        }
    }

    calls
        .iter()
        .enumerate()
        .filter_map(|(position, (call, result))| {
            // A result without content of its own stands in for nothing a
            // later call could return again; an elided one is already gone.
            let result = result.filter(|result| {
                range.contains(result)
                    && cached[*result].changes & Reduction::ElideResult.flag() == 0
                    && !is_contentless_read(&messages[*result])
            })?;
            let mut supersessions =
                calls[position + 1..]
                    .iter()
                    .filter_map(|(later, later_result)| {
                        let later_result = (*later_result)?;
                        let cause = supersession_cause(
                            (call, &cached[result]),
                            (later, &messages[later_result], &cached[later_result]),
                        )?;

                        Some(Supersession {
                            by: later.id(),
                            cause,
                        })
                    });
            let nearest = supersessions.next()?;
            // A write's notice points to the latest write to the file, whose
            // result shows its lines as they are now.
            let supersession = match nearest.cause {
                SupersessionCause::Write | SupersessionCause::Rewrite => supersessions
                    .rfind(|later| later.cause == nearest.cause)
                    .unwrap_or(nearest),
                SupersessionCause::Reread | SupersessionCause::Rerun => nearest,
            };

            Some((result, supersession))
        })
        .collect()
}

/// Returns how the `later` call, with its result, superseded the `earlier`
/// call's result, or `None` when it did not.
fn supersession_cause(
    (earlier, earlier_cached): (&ToolCall, &FitMessage),
    (later, later_result, later_cached): (&ToolCall, &ModelMessage, &FitMessage),
) -> Option<SupersessionCause> {
    match (earlier.arguments(), later.arguments()) {
        (ToolCallArguments::Read(earlier), ToolCallArguments::Read(later))
            if !is_contentless_read(later_result)
                && rereads(earlier, earlier_cached.span, later, later_cached.span) =>
        {
            Some(SupersessionCause::Reread)
        }
        (ToolCallArguments::Read(earlier), ToolCallArguments::Write(later))
            if read_shows_path(earlier, later.path())
                && write_outcome(later_result).is_some_and(|(_, status)| status == "applied") =>
        {
            Some(SupersessionCause::Write)
        }
        (ToolCallArguments::Write(earlier), ToolCallArguments::Write(later))
            if earlier.path() == later.path()
                && write_outcome(later_result).is_some_and(|(_, status)| status == "applied") =>
        {
            Some(SupersessionCause::Rewrite)
        }
        (ToolCallArguments::Bash(earlier), ToolCallArguments::Bash(later))
            if earlier.command() == later.command() =>
        {
            Some(SupersessionCause::Rerun)
        }
        _ => None,
    }
}

/// Whether the `later` read returned the `earlier` read's target again over
/// at least its result: the same action, path, query, letter-case matching,
/// and side, with a line window covering the earlier one for `file` and
/// `show`, or the same or a larger limit otherwise. An earlier `file` or
/// `show` read that returned no window, such as a rejection, is covered by
/// any later read of its target.
fn rereads(
    earlier: &ReadArguments,
    earlier_span: Option<ReadSpan>,
    later: &ReadArguments,
    later_span: Option<ReadSpan>,
) -> bool {
    if earlier.action() != later.action()
        || earlier.path_filter() != later.path_filter()
        || earlier.query() != later.query()
        || earlier.ignore_case() != later.ignore_case()
        || earlier.side() != later.side()
    {
        return false;
    }

    match earlier.action() {
        ReadAction::File | ReadAction::Show => match (earlier_span, later_span) {
            (None, _) => true,
            (Some(earlier), later) => later.is_some_and(|later| later.covers(earlier)),
        },
        ReadAction::Diff | ReadAction::List | ReadAction::Search => {
            match (earlier.limit(), later.limit()) {
                (Some(earlier), Some(later)) => later >= earlier,
                (earlier, later) => earlier == later,
            }
        }
    }
}

/// Whether a worktree write to `path` changes what `read` showed: a `file`
/// read of that path, or a `diff` whose path filter includes it.
fn read_shows_path(read: &ReadArguments, path: &str) -> bool {
    match read.action() {
        ReadAction::File => read.path() == path,
        ReadAction::Diff => read.path_filter().is_none_or(|filter| {
            path.strip_prefix(filter)
                .is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
        }),
        ReadAction::List | ReadAction::Search | ReadAction::Show => false,
    }
}

/// Whether `message` answers a `read` without content of its own: a repeat
/// answered without running, or a read its round had no room for.
fn is_contentless_read(message: &ModelMessage) -> bool {
    matches!(
        message,
        ModelMessage::ToolResult { content, .. }
            if content.starts_with(REPEATED_READ_PREFIX) || content.starts_with(DEFERRED_READ_PREFIX)
    )
}

/// Returns the earlier call a repeated-read result points to; `None` for
/// any other message.
fn repeated_call(message: &ModelMessage) -> Option<String> {
    let ModelMessage::ToolResult { content, name, .. } = message else {
        return None;
    };
    if name != Builtin::Read.name() || !content.starts_with(REPEATED_READ_PREFIX) {
        return None;
    }
    let result = serde_json::from_str::<Value>(content).ok()?;

    Some(result.get("same_as_call")?.as_str()?.to_string())
}

/// Returns the notice that replaces the result of the repeated read
/// `call_id` once the earlier result it points to is no longer shown whole,
/// naming the read's target and any later call that returned it again.
fn cleared_repeat_result(
    call_id: &str,
    records: &CallRecords,
    superseded_by: Option<&str>,
) -> ModelMessage {
    let mut notice = Map::new();
    let text = superseded_by.map_or(CLEARED_REPEAT_NOTICE, |_| SUPERSEDED_REPEAT_NOTICE);
    notice.insert("context_cleared".to_string(), text.into());
    notice.extend(
        records
            .read_targets
            .get(call_id)
            .map(|target| ("read".to_string(), Value::from(target.as_str()))),
    );
    notice.extend(superseded_by.map(|by| ("superseded_by".to_string(), Value::from(by))));

    ModelMessage::ToolResult {
        call_id: call_id.to_string(),
        content: Value::Object(notice).to_string(),
        name: Builtin::Read.name().to_string(),
    }
}

/// Describes what a `read` call inspected: its action, then any query,
/// letter-case matching, path, revision side, and line window, such as
/// `file src/lib.rs offset=40 limit=20`.
fn read_target(arguments: &ReadArguments) -> String {
    let mut target = arguments.action().as_str().to_string();
    if let Some(query) = arguments.query() {
        let _ = write!(target, " {query:?}");
    }
    if arguments.ignore_case() {
        target.push_str(" ignore_case");
    }
    if let Some(path) = arguments.path_filter() {
        if arguments.query().is_some() {
            target.push_str(" in");
        }
        let _ = write!(target, " {path}");
    }
    if let Some(side) = arguments.side() {
        target.push_str(&format!(" {side:?}").to_ascii_lowercase());
    }
    if let Some(offset) = arguments.offset() {
        let _ = write!(target, " offset={offset}");
    }
    if let Some(limit) = arguments.limit() {
        let _ = write!(target, " limit={limit}");
    }

    target
}

/// Returns a `write` result's call identifier and recorded `status`.
fn write_outcome(message: &ModelMessage) -> Option<(String, String)> {
    let ModelMessage::ToolResult {
        call_id,
        content,
        name,
    } = message
    else {
        return None;
    };
    if name != "write" {
        return None;
    }
    let result = serde_json::from_str::<Value>(content).ok()?;

    Some((call_id.clone(), result.get("status")?.as_str()?.to_string()))
}

/// Returns the call identifier of a result that answered its call as
/// unavailable, kept when the result was cleared since its `status` is an
/// outcome key.
fn unavailable_call(message: &ModelMessage) -> Option<&str> {
    let ModelMessage::ToolResult {
        call_id, content, ..
    } = message
    else {
        return None;
    };
    // Only results naming the status are parsed; most results are reads.
    if !content.contains(UNAVAILABLE_STATUS) {
        return None;
    }
    let result = serde_json::from_str::<Value>(content).ok()?;

    (result.get("status")?.as_str()? == UNAVAILABLE_STATUS).then_some(call_id.as_str())
}

/// Applies `reduce_call` to each call of an assistant tool-call message and
/// returns the message when any call changed.
fn reduce_calls(
    message: &ModelMessage,
    reduce_call: impl Fn(&ToolCall) -> Option<ToolCall>,
) -> Option<ModelMessage> {
    match message {
        ModelMessage::AssistantToolCall(call) => {
            reduce_call(call).map(ModelMessage::AssistantToolCall)
        }
        ModelMessage::AssistantToolCalls(calls) => {
            let reduced: Vec<Option<ToolCall>> = calls.iter().map(&reduce_call).collect();

            reduced.iter().any(Option::is_some).then(|| {
                ModelMessage::AssistantToolCalls(
                    reduced
                        .into_iter()
                        .zip(calls)
                        .map(|(reduced, call)| reduced.unwrap_or_else(|| call.clone()))
                        .collect(),
                )
            })
        }
        _ => None,
    }
}

/// Rebuilds a tool call with its provider reasoning replaced by
/// [`CLEARED_REASONING`], keeping its identifier, arguments, assistant
/// text, signature, and reasoning state, which the provider requires back
/// unchanged; a call without reasoning instead clears the projected
/// reasoning note leading its assistant text.
fn cleared_reasoning_call(call: &ToolCall) -> Option<ToolCall> {
    let Some(reasoning) = call.reasoning_content() else {
        let text = session_model::cleared_note_text(call.assistant_text()?, false)?;

        return Some(call.replayed_as(None, Some(text)));
    };
    if !session_model::clears_reasoning(reasoning) {
        return None;
    }

    ToolCall::from_json(
        call.id().to_string(),
        call.name(),
        &call.arguments_json().ok()?,
        Some(CLEARED_REASONING.to_string()),
    )
    .and_then(|cleared| cleared.with_assistant_text(call.assistant_text().map(str::to_string)))
    .and_then(|cleared| cleared.with_thought_signature(call.thought_signature().cloned()))
    .and_then(|cleared| cleared.with_reasoning_details(call.reasoning_details().cloned()))
    .ok()
}

/// Rebuilds a `write` call with its patch replaced by a note on the outcome
/// its result recorded, keeping its identifier, path, argument order,
/// reasoning, assistant text, signature, and reasoning state.
fn shrunk_write_call(
    call: &ToolCall,
    write_outcomes: &HashMap<String, String>,
) -> Option<ToolCall> {
    let arguments = call.write_arguments()?;
    let patch = match write_outcomes.get(call.id()).map(String::as_str) {
        Some("applied") => {
            "[patch cleared to fit the context window; this write was applied, so read the file \
             for its current content]"
        }
        Some("rejected") => {
            "[patch cleared to fit the context window; this write was rejected and changed nothing]"
        }
        _ => "[patch cleared to fit the context window; see this call's result]",
    };
    if arguments.patch().len() <= patch.len() {
        return None;
    }

    ToolCall::from_json(
        call.id().to_string(),
        call.name(),
        &call.arguments_with(&[("patch", Some(patch)), ("path", Some(arguments.path()))])?,
        call.reasoning_content().map(str::to_string),
    )
    .and_then(|shrunk| shrunk.with_assistant_text(call.assistant_text().map(str::to_string)))
    .and_then(|shrunk| shrunk.with_thought_signature(call.thought_signature().cloned()))
    .and_then(|shrunk| shrunk.with_reasoning_details(call.reasoning_details().cloned()))
    .ok()
}

/// Returns `message` as the notice that stands in for its cleared result,
/// naming the later call that superseded it, if any; `None` for any other
/// message, a result already cleared, a short result answering a call as
/// unavailable, whose notice would wrongly say it ran, or one the notice would
/// not shrink.
fn elided_result(
    message: &ModelMessage,
    records: &CallRecords,
    superseded: Option<&Supersession<'_>>,
) -> Option<ModelMessage> {
    let ModelMessage::ToolResult {
        call_id,
        content,
        name,
    } = message
    else {
        return None;
    };
    if content.starts_with(CLEARED_RESULT_PREFIX) || records.unavailable.contains(call_id) {
        return None;
    }
    let notice = cleared_result_notice(
        name,
        content,
        records.read_targets.get(call_id).map(String::as_str),
        superseded,
    );

    (notice.len() < content.len()).then(|| ModelMessage::ToolResult {
        call_id: call_id.clone(),
        content: notice,
        name: name.clone(),
    })
}

/// Renders the notice that stands in for one cleared tool result. A `read`
/// may be repeated to recover its content, so its notice names the target
/// when `read_target` is known; any other call already ran, so its notice
/// keeps the recorded outcome fields and warns against repeating it. A
/// superseded result's notice says why and names the superseding call.
fn cleared_result_notice(
    name: &str,
    content: &str,
    read_target: Option<&str>,
    superseded: Option<&Supersession<'_>>,
) -> String {
    let is_read = name == "read";
    let rejected = || {
        serde_json::from_str::<Value>(content)
            .is_ok_and(|result| result.get("status") == Some(&Value::from("rejected")))
    };
    let text = match superseded {
        Some(supersession) if supersession.cause == SupersessionCause::Rewrite && rejected() => {
            REJECTED_REWRITE_NOTICE
        }
        Some(supersession) => supersession.cause.notice(),
        None if is_read => {
            "This earlier read result was cleared to fit the context window, so its content is not \
             available. Read it again, narrowed with offset/limit, before using any of it."
        }
        None => {
            "This earlier tool result was cleared to fit the context window, so its output is not \
             available. The call already ran with the outcome recorded here; do NOT repeat it to \
             recover its output."
        }
    };
    let mut notice = Map::new();
    notice.insert("context_cleared".to_string(), text.into());
    notice.insert("original_bytes".to_string(), content.len().into());
    if let Some(supersession) = superseded {
        notice.insert("superseded_by".to_string(), supersession.by.into());
    }
    if is_read {
        if let Some(target) = read_target {
            notice.insert("read".to_string(), target.into());
        }

        return Value::Object(notice).to_string();
    }
    if let Ok(Value::Object(result)) = serde_json::from_str::<Value>(content) {
        for key in OUTCOME_KEYS {
            let Some(value) = result.get(key) else {
                continue;
            };
            let short_scalar = match value {
                Value::Bool(_) | Value::Number(_) => true,
                Value::String(text) => text.len() <= MAX_OUTCOME_VALUE_BYTES,
                Value::Array(items) => {
                    items.len() <= MAX_OUTCOME_ARRAY_ITEMS && items.iter().all(Value::is_number)
                }
                Value::Null | Value::Object(_) => false,
            };
            if short_scalar {
                notice.insert(key.to_string(), value.clone());
            }
        }
    }

    Value::Object(notice).to_string()
}

/// Renders the short result that answers a `read` repeating the earlier
/// call `same_as_call` of the current turn, whose result the request still
/// carries whole, with no write or command run since.
pub(crate) fn repeated_read_result(same_as_call: &str) -> String {
    let note = "This read repeats an earlier read of this turn whose result is shown above, and \
                nothing was written or run since, so that result is unchanged. Use it instead of \
                reading again.";

    // Fields are written in this order so the result starts with
    // `REPEATED_READ_PREFIX`.
    format!(
        "{REPEATED_READ_PREFIX}\"same_as_call\":{},\"note\":{}}}",
        Value::from(same_as_call),
        Value::from(note)
    )
}

/// Renders the result that stands in for a `read` with `arguments` whose
/// result its round had no room for: the round's earlier results already
/// fill [`LATEST_ROUND_CAP_PERCENT`] of the capacity. It repeats the call's
/// exact arguments, so the model can fetch the result in a later response.
pub(crate) fn deferred_read_result(arguments: &ReadArguments) -> String {
    let note = "Not shown: this response's earlier results fill one round's share of the context \
                window. Call read with these arguments in a later response.";
    // Read arguments hold only strings, integers, and unit enums, so their
    // JSON conversion cannot fail.
    let call = serde_json::json!(arguments);

    // Fields are written in this order so the result starts with
    // `DEFERRED_READ_PREFIX`.
    format!(
        "{DEFERRED_READ_PREFIX}{},\"call\":{call}}}",
        Value::from(note)
    )
}

/// Renders a tool result cut to its first and last `kept_bytes`, split
/// evenly, as JSON that tells the model how to request the rest.
fn truncated_result(content: &str, kept_bytes: usize) -> String {
    let head_end = content.floor_char_boundary(kept_bytes / 2);
    let tail_start = content
        .ceil_char_boundary(content.len() - (kept_bytes - kept_bytes / 2))
        .max(head_end);

    json!({
        "context_truncated": "This tool result was cut to its head and tail to fit the context \
                              window, so its omitted middle is not available. Request a narrower \
                              result (offset/limit, a narrower path or search) before relying on \
                              it.",
        "head": &content[..head_end],
        "omitted_bytes": tail_start - head_end,
        "tail": &content[tail_start..],
    })
    .to_string()
}

fn weigh_messages(estimator: &dyn ContextEstimator, messages: &[ModelMessage]) -> u64 {
    messages.iter().fold(0_u64, |weight, message| {
        weight.saturating_add(estimator.message_weight(message))
    })
}

pub(crate) fn retained_bytes(messages: &[ModelMessage]) -> usize {
    messages.iter().fold(0, |bytes, message| {
        bytes.saturating_add(message.retained_bytes())
    })
}

#[cfg(test)]
#[path = "context_test.rs"]
mod tests;
