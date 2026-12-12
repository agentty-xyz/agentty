//! Run-level API: a [`RunRequest`] starts a cancellable [`Run`] that resolves
//! to a [`RunOutcome`] with its output, aggregated [`Usage`] and its
//! [`Cost`], and the files and commands the run left.

use std::fmt;
use std::future::{Future, IntoFuture};
use std::pin::Pin;
use std::sync::Arc;
use std::time::Instant;

use schemars::JsonSchema;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use thiserror::Error;

use crate::bash::{BashConfig, CommandRecord};
use crate::budget::BudgetLedger;
use crate::cancellation::{ControlledTurn, SettlementError, TurnControl, TurnRecord};
use crate::catalog::Pricing;
use crate::comparison::ComparisonBase;
use crate::delegation::Delegation;
use crate::error::{ErrorKind, RunError};
use crate::event::{EventSink, EventStream, RunId};
use crate::input::TurnInput;
use crate::limit::RunLimits;
use crate::model::{CompletionMetadata, CompletionUsage, DiscardedResponse};
use crate::request_option::{GenerationParams, OutputMode};
use crate::session::SessionError;
use crate::store::SessionStore;
use crate::tool::ToolSet;
use crate::tool_handler::ToolSelection;
use crate::turn::{ModelRequestActivity, TurnOptions, TurnReport};
use crate::usage::Cost;
use crate::write_journal::{WriteRecord, WriteStatus};

/// Finish reason in the metadata the router gives a request that failed
/// inside its stream, including one that reported nothing of its own.
const STREAM_FAILURE_REASON: &str = "error";

/// Input and per-run options of one [`Run`], started with
/// [`crate::Session::run`] or [`crate::Harness::run`].
///
/// Every option applies to this run only and never changes a session's
/// stored defaults. An unset option keeps the default: the session's stored
/// output mode and the harness's default tool set.
#[derive(Clone)]
#[must_use = "a run request does nothing until a run is started with it"]
#[non_exhaustive]
pub struct RunRequest {
    bash: Option<BashConfig>,
    budget: Option<Arc<dyn BudgetLedger>>,
    comparison_base: Option<ComparisonBase>,
    delegation: Option<Delegation>,
    generation: GenerationParams,
    host_id: Option<String>,
    input: TurnInput,
    instructions: Option<String>,
    limits: RunLimits,
    output: Option<OutputMode>,
    tools: Option<ToolSet>,
}

impl RunRequest {
    /// Starts a request for `input`; plain strings are text input.
    pub fn new(input: impl Into<TurnInput>) -> Self {
        Self {
            bash: None,
            budget: None,
            comparison_base: None,
            delegation: None,
            generation: GenerationParams::default(),
            host_id: None,
            input: input.into(),
            instructions: None,
            limits: RunLimits::default(),
            output: None,
            tools: None,
        }
    }

    /// Makes a [`crate::Session::run`] idempotent under a host-assigned
    /// request ID, like [`crate::turn::SessionTurn::host_id`].
    ///
    /// A run that repeats the ID with the same effective request resolves to
    /// the recorded output and report without running the model or tools: it
    /// streams only its output and completion, and its outcome lists no
    /// files or commands. A run
    /// that repeats the ID of an active or stopped request, or with a
    /// changed request, fails with the [`SessionError`] the turn reports;
    /// a new attempt needs a new ID. Requires
    /// [`crate::Harness::execution_identity`] or a registered model.
    /// [`crate::Harness::run`] stores nothing a later run could repeat, so
    /// it ignores the ID.
    pub fn host_id(mut self, host_id: impl Into<String>) -> Self {
        self.host_id = Some(host_id.into());

        self
    }

    /// Bounds this run's model requests, tool calls, tokens, and wall-clock
    /// time; a run without limits is bounded only by cancellation and the
    /// model's context budget. A run that reaches a limit fails with
    /// [`ErrorKind::BudgetExhausted`]. Wall-clock time starts once the
    /// session admits the run, so it excludes waiting for the session to
    /// become free; a zero wall-clock limit fails with [`ErrorKind::Config`]
    /// before the run starts.
    pub fn limits(mut self, limits: RunLimits) -> Self {
        self.limits = limits;

        self
    }

    /// Offers exactly `tools` in this run instead of the harness's default
    /// set, like [`TurnOptions::with_tools`]. The sets are never merged: to
    /// add a tool to a default, such as [`ToolSet::builtins`], extend it
    /// with [`ToolSet::to_builder`].
    pub fn tools(mut self, tools: ToolSet) -> Self {
        self.tools = Some(tools);

        self
    }

    /// Draws this run's model requests from `ledger` instead of the
    /// harness's [`crate::HarnessBuilder::budget`]. The harness ledger is not
    /// consulted for this run, so its caps do not apply; to stack caps,
    /// pass a ledger that reserves from both. A ledger that refuses a
    /// request ends the run with [`ErrorKind::BudgetExhausted`], settled
    /// like a [`Self::limits`] stop.
    pub fn budget(mut self, ledger: Arc<dyn BudgetLedger>) -> Self {
        self.budget = Some(ledger);

        self
    }

    /// Selects the form of the run's final answer instead of the session's
    /// stored default: an [`crate::OutputSchema`] or [`OutputMode::Json`] for
    /// validated JSON, or [`OutputMode::Text`] for plain text. Required by
    /// [`crate::Harness::run`].
    pub fn output(mut self, output: impl Into<OutputMode>) -> Self {
        self.output = Some(output.into());

        self
    }

    /// Adds host instructions for this run, like
    /// [`TurnOptions::with_instructions`]: they follow the cached prompt
    /// prefix, are stored with the run's turn, and are left out when later
    /// runs replay that turn.
    pub fn instructions(mut self, instructions: impl Into<String>) -> Self {
        self.instructions = Some(instructions.into());

        self
    }

    /// Sets provider generation parameters for this run's model requests.
    pub fn generation(mut self, generation: GenerationParams) -> Self {
        self.generation = generation;

        self
    }

    /// Configures the `bash` tool for this run, like
    /// [`TurnOptions::with_bash`]. The run's tool set must still hold it.
    pub fn bash(mut self, configuration: BashConfig) -> Self {
        self.bash = Some(configuration);

        self
    }

    /// Pins the host-selected comparison base for this run, like
    /// [`TurnOptions::with_comparison_base`].
    pub fn comparison_base(mut self, base: ComparisonBase) -> Self {
        self.comparison_base = Some(base);

        self
    }

    /// Offers the experimental `delegate` tool in this run, like
    /// [`TurnOptions::with_delegation`]: the model may hand a question to a
    /// read-only child loop bounded by `delegation`. A run without it
    /// offers no such tool.
    pub fn delegation(mut self, delegation: Delegation) -> Self {
        self.delegation = Some(delegation);

        self
    }

    /// Returns the ledger set with [`Self::budget`], if any.
    pub(crate) fn ledger(&self) -> Option<Arc<dyn BudgetLedger>> {
        self.budget.clone()
    }

    /// Returns the ID set with [`Self::host_id`], if any.
    pub(crate) fn request_id(&self) -> Option<String> {
        self.host_id.clone()
    }

    /// Resolves the input and turn options, using `default_output` and
    /// `default_tools` for unset options.
    ///
    /// # Errors
    /// Returns a [`ErrorKind::Config`] failure when neither the request nor
    /// the caller supplies an output mode, or when a limit cannot be met.
    pub(crate) fn into_turn(
        self,
        default_output: Option<&OutputMode>,
        default_tools: &ToolSelection,
    ) -> Result<(TurnInput, TurnOptions), RunError> {
        if self.limits.is_unsatisfiable() {
            return Err(RunError::with_kind(ErrorKind::Config, ZeroWallTime));
        }
        let output = self
            .output
            .or_else(|| default_output.cloned())
            .ok_or_else(|| RunError::with_kind(ErrorKind::Config, OutputRequired))?;
        let tools = self.tools.unwrap_or_else(|| default_tools.resolve());
        let mut options = TurnOptions::from_output(output)
            .with_tools(tools)
            .with_generation(self.generation)
            .with_limits(self.limits);
        if let Some(configuration) = self.bash {
            options = options.with_bash(configuration);
        }
        if let Some(base) = self.comparison_base {
            options = options.with_comparison_base(base);
        }
        if let Some(delegation) = self.delegation {
            options = options.with_delegation(delegation);
        }
        if let Some(instructions) = self.instructions {
            options = options.with_instructions(instructions);
        }

        Ok((self.input, options))
    }
}

/// One started run of a [`RunRequest`].
///
/// Await it, or its [`Self::into_handle`], for the [`RunOutcome`]; nothing
/// executes until then. [`Self::into_parts`] also streams the run's typed
/// events. Dropping it, or cancelling its [`CancelToken`], cancels the run.
/// The outcome resolves only after the run's persistence, writes, and
/// commands settle, retrying failed cleanup once; cleanup that still fails
/// is reported in [`RunOutcome::settlement`], which can retry it.
#[must_use = "runs do not start until awaited"]
#[non_exhaustive]
pub struct Run {
    cancel: CancelToken,
    events: Option<Arc<EventSink>>,
    journal: RunJournal,
    id: RunId,
    turn: ControlledTurn<'static, RunError>,
}

impl Run {
    /// Returns a token that cancels this run from any task.
    pub fn cancel_token(&self) -> CancelToken {
        self.cancel.clone()
    }

    /// Returns a handle that cancels the run or awaits its outcome, for
    /// hosts that keep the run's control and outcome together.
    pub fn into_handle(self) -> RunHandle {
        RunHandle { run: self }
    }

    /// Splits the run into its ordered [`EventStream`] and a handle that
    /// cancels it or awaits its outcome.
    ///
    /// The run still starts only when the handle's outcome is awaited. Read
    /// the stream concurrently: the run waits while too many events are
    /// unread, although cancelling it still resolves its outcome. Dropping
    /// the stream discards later events without stalling or cancelling the
    /// run. Every event carries the run's [`RunId`].
    pub fn into_parts(mut self) -> (EventStream, RunHandle) {
        let (sink, stream) = EventSink::channel(self.id.clone());
        self.cancel.control.attach_events(&sink);
        self.events = Some(sink);

        (stream, self.into_handle())
    }

    /// Wraps a controlled turn whose durable records `journal` locates.
    pub(crate) fn new(turn: ControlledTurn<'static, RunError>, journal: RunJournal) -> Self {
        let control = turn.control();
        let id = RunId::generate();
        control.assign_run(id.clone());

        Self {
            cancel: CancelToken { control },
            events: None,
            id,
            journal,
            turn,
        }
    }

    /// Runs the turn, settles it, and reports its outcome, last to
    /// `events` when the run streams them.
    async fn outcome(self) -> RunOutcome {
        let Self {
            cancel: CancelToken { control },
            events,
            journal,
            turn,
            ..
        } = self;
        let started_at = Instant::now();
        let result = turn.await;
        let settlement = Self::settle(&control)
            .await
            .map_err(|error| Unsettled::new(control.clone(), error));
        let TurnRecord {
            report,
            turn_position,
        } = control.take_record();
        let (result, report) = match result {
            Ok(outcome) => {
                let (output, report) = outcome.into_parts();

                (
                    Ok(journal.output(output, report.output_incomplete())),
                    report,
                )
            }
            Err(error) => {
                let report = report.unwrap_or_else(|| {
                    TurnReport::new(started_at.elapsed(), Vec::new(), Vec::new())
                });

                (Err(error), report)
            }
        };
        let records = match turn_position {
            Some(turn_position) => journal.load(turn_position).await,
            None => Ok((Vec::new(), Vec::new())),
        };
        let (files_changed, commands, records_error) = match records {
            Ok((files_changed, commands)) => (files_changed, commands, None),
            Err(error) => (Vec::new(), Vec::new(), Some(RunError::from(error))),
        };
        let outcome = RunOutcome {
            commands,
            cost: Cost::of_report(&report, journal.pricing),
            files_changed,
            records_error,
            result,
            settlement,
            usage: Usage::from_report(&report),
            report,
        };
        if let Some(events) = events {
            events.complete(&outcome).await;
        }

        outcome
    }

    /// Waits until the turn's effects settle, retrying failed cleanup once.
    async fn settle(control: &TurnControl) -> Result<(), SettlementError> {
        if control.settled().await.is_ok() {
            return Ok(());
        }

        Self::retry_settlement(control).await
    }

    /// Retries the turn's failed cleanup and waits for its effects again.
    async fn retry_settlement(control: &TurnControl) -> Result<(), SettlementError> {
        control.retry_settlement().await?;

        control.settled().await
    }
}

impl IntoFuture for Run {
    type IntoFuture = Pin<Box<dyn Future<Output = RunOutcome> + Send>>;
    type Output = RunOutcome;

    fn into_future(self) -> Self::IntoFuture {
        Box::pin(self.outcome())
    }
}

/// Cancels a run, or awaits its outcome, from the task that owns it.
///
/// Dropping the handle, or the future returned by [`Self::outcome`], before
/// the outcome resolves cancels the run. Take a [`Self::cancel_token`] first
/// to cancel while the outcome is awaited.
#[must_use = "runs do not start until their outcome is awaited"]
#[non_exhaustive]
pub struct RunHandle {
    run: Run,
}

impl RunHandle {
    /// Requests cancellation, like [`CancelToken::cancel`].
    pub fn cancel(&self) {
        self.run.cancel.cancel();
    }

    /// Returns a token that cancels the run from any task, including while
    /// [`Self::outcome`] is awaited.
    pub fn cancel_token(&self) -> CancelToken {
        self.run.cancel_token()
    }

    /// Runs to completion and returns the outcome.
    pub async fn outcome(self) -> RunOutcome {
        self.run.await
    }
}

/// Cloneable cancellation of one [`Run`].
///
/// Cancelling stops the run promptly with [`ErrorKind::Cancelled`]; its
/// outcome still waits until started writes and commands settle. Repeated
/// calls, and calls after the run finished, have no effect.
#[derive(Clone)]
#[non_exhaustive]
pub struct CancelToken {
    control: TurnControl,
}

impl CancelToken {
    /// Requests cancellation of the run.
    pub fn cancel(&self) {
        self.control.cancel();
    }
}

/// Settled result of one [`Run`], with what the run did either way.
#[derive(Debug)]
#[non_exhaustive]
pub struct RunOutcome {
    /// Command records the run's `bash` tool calls left, in invocation
    /// order; empty unless the request configured `bash`.
    pub commands: Vec<CommandRecord>,
    /// Price of [`Self::usage`], the sum of each model request's
    /// [`Cost`] at the prices of the model that answered it, or `None`
    /// when the run's model, or any other model that answered one of its
    /// requests such as a summary model, has no
    /// [`crate::catalog::Pricing`]. Once an endpoint reported what it
    /// charged for any request, it is `None` only when a request has no
    /// cost. It is incomplete, a lower bound, while
    /// [`Usage::unreported_discarded_responses`] of [`Self::usage`] is not
    /// zero: a discarded response that reported no usage, such as one cut
    /// off inside its stream, adds nothing to it.
    pub cost: Option<Cost>,
    /// Files the run's `write` tool calls targeted, in order, with each
    /// write's status: applied, failed, or never acknowledged.
    pub files_changed: Vec<FileChange>,
    /// Why [`Self::files_changed`] and [`Self::commands`] could not be read,
    /// leaving them empty. It never changes [`Self::result`]: the run's turn
    /// and its records were committed either way.
    pub records_error: Option<RunError>,
    /// Content-free model and tool activity, including the model requests
    /// a failed, cancelled, or interrupted run completed. A run that failed
    /// before its first model request reports none.
    pub report: TurnReport,
    /// The validated output, or why the run's turn failed.
    pub result: Result<RunOutput, RunError>,
    /// Whether the run's persistence, writes, and commands settled. Cleanup
    /// that still fails after one automatic retry keeps the session from
    /// admitting a new run until [`Unsettled::retry`] succeeds or the
    /// session is reopened; it never changes [`Self::result`].
    pub settlement: Result<(), Unsettled>,
    /// Tokens of every model request in [`Self::report`].
    pub usage: Usage,
}

/// One file a run's `write` tool call targeted.
#[derive(Clone, Debug, Eq, PartialEq)]
#[non_exhaustive]
pub struct FileChange {
    /// Repository-relative target path.
    pub path: String,
    /// Whether the write was applied, failed, or never acknowledged.
    pub status: WriteStatus,
}

impl From<WriteRecord> for FileChange {
    fn from(record: WriteRecord) -> Self {
        Self {
            path: record.path,
            status: record.status,
        }
    }
}

/// Final output of a successful run.
///
/// It serializes as `{"type": "json" | "text" | "incomplete", "value": ...}`.
#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(tag = "type", content = "value", rename_all = "snake_case")]
#[non_exhaustive]
pub enum RunOutput {
    /// JSON output validated against the run's output schema.
    Json(Value),
    /// The final assistant text of a run in text output mode.
    Text(String),
    /// The partial answer of a run whose final response its provider still
    /// stopped before it finished after the turn's continuations, as
    /// [`crate::turn::TurnReport::output_incomplete`] reports: in text
    /// output mode the text of the responses cut short joined, otherwise
    /// the raw, unvalidated JSON text of the latest one. A text answer
    /// joined past the response content bound is also cut to it and
    /// reported incomplete.
    Incomplete(String),
}

impl RunOutput {
    /// Deserializes the output into `T`; text and incomplete output
    /// deserialize as a JSON string.
    ///
    /// # Errors
    /// Returns an [`ErrorKind::InvalidOutput`] failure when the output does
    /// not match `T`.
    pub fn parse<T: DeserializeOwned>(&self) -> Result<T, RunError> {
        let parsed = match self {
            Self::Json(value) => T::deserialize(value),
            Self::Text(text) | Self::Incomplete(text) => {
                T::deserialize(Value::String(text.clone()))
            }
        };

        parsed.map_err(|error| RunError::with_kind(ErrorKind::InvalidOutput, error))
    }
}

/// Cleanup of a finished run that failed to settle, keeping its session
/// from admitting a new run.
#[non_exhaustive]
pub struct Unsettled {
    control: TurnControl,
    error: RunError,
}

impl Unsettled {
    /// Returns why the run did not settle: an [`ErrorKind::Store`] failure
    /// for persistence, else an [`ErrorKind::ToolFailed`] failure for writes
    /// or commands. It downcasts to [`crate::turn::SettlementError`].
    pub fn error(&self) -> &RunError {
        &self.error
    }

    /// Retries the failed cleanup and waits for the run's effects again;
    /// never executes a model, tool, or command.
    ///
    /// # Errors
    /// Returns the cleanup that still fails, which may be retried again.
    pub async fn retry(self) -> Result<(), Self> {
        let result = Run::retry_settlement(&self.control).await;

        result.map_err(|error| Self::new(self.control, error))
    }

    /// Classifies `error` by its settlement phase.
    fn new(control: TurnControl, error: SettlementError) -> Self {
        Self {
            control,
            error: error.into(),
        }
    }
}

impl fmt::Debug for Unsettled {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("Unsettled")
            .field("error", &self.error)
            .finish_non_exhaustive()
    }
}

/// Provider-reported tokens, summed over a run's model requests.
///
/// The counts overlap: `cache_read` and a known `cache_write` are part of
/// `input`, and `reasoning` is part of `output`; [`crate::Cost`] prices them
/// accordingly. A count a provider omitted adds zero; a request whose
/// provider reported no input or output count is counted in
/// `unreported_requests`, so totals with unreported requests are lower
/// bounds. A request whose provider reported no reasoning count is counted
/// in `reasoning_unreported_requests`, and `reasoning` is known only while
/// that is zero: a zero `reasoning` alone does not say that no reasoning
/// tokens were used. A failed request counts like an answered one when its
/// provider reported usage with the failure, such as a response cut off at
/// its output-token limit. Each discarded response to a request
/// ([`crate::model::CompletionMetadata::discarded_responses`]) adds the
/// usage it reported. One that reported none, such as a stream that dropped
/// or was stopped for repeating itself after its output started, is counted
/// in `unreported_discarded_responses` and changes no other count: what the
/// request's other responses reported stays counted and priced, and the
/// totals and their [`crate::Cost`] are lower bounds. A request that failed
/// without a provider response, such as one rejected as exceeding the
/// context window, and a request in flight when the run was cancelled, are
/// not counted.
#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, Hash, JsonSchema, PartialEq, Serialize)]
#[non_exhaustive]
pub struct Usage {
    /// Input tokens, including `cache_read`.
    pub input: u64,
    /// Output tokens, including `reasoning`.
    pub output: u64,
    /// Input tokens served from the provider's prompt cache.
    pub cache_read: u64,
    /// Input tokens written to the provider's prompt cache, part of `input`,
    /// or `None` when unknown; of the built-in protocols Anthropic Messages
    /// reports them, and the `OpenAI` Responses API does for models from
    /// GPT-5.6 on.
    pub cache_write: Option<u64>,
    /// Reasoning tokens of the requests whose provider reported them; the
    /// whole count only when `reasoning_unreported_requests` is zero.
    pub reasoning: u64,
    /// Model requests whose provider reported no input or output count.
    pub unreported_requests: u32,
    /// Model requests whose provider reported no reasoning count, which
    /// leaves `reasoning` unknown; of the built-in protocols Anthropic
    /// Messages reports none. Zero in usage recorded before this count
    /// existed.
    #[serde(default)]
    pub reasoning_unreported_requests: u32,
    /// Discarded responses that reported no usage: while it is not zero,
    /// the token totals and the cost of this usage are lower bounds. Such a
    /// response adds no tokens and no unreported request, also when no
    /// other response to its request reported usage. Zero in usage recorded
    /// before this count existed.
    #[serde(default)]
    pub unreported_discarded_responses: u32,
}

impl Usage {
    /// Sums the usage of every model request in `report`.
    pub(crate) fn from_report(report: &TurnReport) -> Self {
        Self::from_requests(report.model_requests())
    }

    /// Sums the usage of `requests`; `cache_write` is known only when every
    /// request reported it.
    pub(crate) fn from_requests(requests: &[ModelRequestActivity]) -> Self {
        requests
            .iter()
            .map(|request| Self::from_completion(request.completion()))
            .reduce(Self::saturating_add)
            .unwrap_or_default()
    }

    /// Converts the usage of one request answered with `completion`: what
    /// its provider reported for that response and for each earlier
    /// response to the request that was discarded. A response without usage
    /// counts as unreported, so its charge is unknown whatever the
    /// discarded ones reported. A discarded response without usage only
    /// adds to [`Self::unreported_discarded_responses`], so what the others
    /// reported stays known. A request that failed in the end without a
    /// response of its own, whose metadata exists for its discarded
    /// responses alone, counts just those: when none of them reported usage
    /// it adds no request and no tokens, only those responses.
    pub(crate) fn from_completion(completion: Option<&CompletionMetadata>) -> Self {
        let answered = completion.and_then(CompletionMetadata::usage);
        let discarded = completion.map_or_else(Vec::new, CompletionMetadata::discarded_responses);
        let reported: Vec<_> = discarded
            .iter()
            .filter_map(DiscardedResponse::usage)
            .collect();
        let unknown = discarded.len() - reported.len();
        let failed_unanswered = answered.is_none()
            && !discarded.is_empty()
            && completion
                .is_some_and(|completion| completion.finish_reason() == STREAM_FAILURE_REASON);
        let own = (!failed_unanswered).then(|| Self::from_request(answered));
        let usage = reported
            .iter()
            .map(|usage| Self::from_request(Some(usage)))
            .chain(own)
            .reduce(Self::saturating_add)
            .unwrap_or_default();

        Self {
            unreported_discarded_responses: u32::try_from(unknown).unwrap_or(u32::MAX),
            ..usage
        }
    }

    /// Returns how many responses to the request answered with `completion`
    /// reported no input or output count: its own and its discarded ones.
    pub(crate) fn unreported_responses(completion: Option<&CompletionMetadata>) -> u32 {
        let usage = Self::from_completion(completion);

        usage
            .unreported_requests
            .saturating_add(usage.unreported_discarded_responses)
    }

    /// Returns whether this usage of one request holds nothing but
    /// discarded responses without usage: no response to it reported any,
    /// so what its provider charged is unknown.
    pub(crate) fn is_only_unreported_discarded(&self) -> bool {
        self.unreported_discarded_responses > 0
            && self.unreported_requests == 0
            && self.input == 0
            && self.output == 0
    }

    /// Adds `other` to these counts, saturating; `cache_write` stays known
    /// only when both are known.
    #[must_use]
    pub(crate) fn saturating_add(self, other: Self) -> Self {
        Self {
            input: self.input.saturating_add(other.input),
            output: self.output.saturating_add(other.output),
            cache_read: self.cache_read.saturating_add(other.cache_read),
            cache_write: self
                .cache_write
                .zip(other.cache_write)
                .map(|(total, tokens)| total.saturating_add(tokens)),
            reasoning: self.reasoning.saturating_add(other.reasoning),
            unreported_requests: self
                .unreported_requests
                .saturating_add(other.unreported_requests),
            reasoning_unreported_requests: self
                .reasoning_unreported_requests
                .saturating_add(other.reasoning_unreported_requests),
            unreported_discarded_responses: self
                .unreported_discarded_responses
                .saturating_add(other.unreported_discarded_responses),
        }
    }

    /// Converts one request's provider usage, if it reported any.
    pub(crate) fn from_request(usage: Option<&CompletionUsage>) -> Self {
        let count = |tokens: fn(CompletionUsage) -> Option<u64>| usage.copied().and_then(tokens);
        let input = count(CompletionUsage::input_tokens);
        let output = count(CompletionUsage::output_tokens);
        let reasoning = count(CompletionUsage::reasoning_tokens);

        Self {
            input: input.unwrap_or(0),
            output: output.unwrap_or(0),
            cache_read: count(CompletionUsage::cache_hit_tokens).unwrap_or(0),
            cache_write: count(CompletionUsage::cache_write_tokens),
            reasoning: reasoning.unwrap_or(0),
            unreported_requests: u32::from(input.is_none() || output.is_none()),
            reasoning_unreported_requests: u32::from(reasoning.is_none()),
            unreported_discarded_responses: 0,
        }
    }
}

/// Locates the durable records of one run's turn, and records whether the
/// turn answers in text.
pub(crate) struct RunJournal {
    bash: bool,
    pricing: Option<Pricing>,
    session_id: String,
    store: Arc<dyn SessionStore>,
    text: bool,
}

impl RunJournal {
    /// Locates records of `session_id` in `store`; command records are
    /// loaded only when `turn` configured `bash`, since stores without
    /// command storage support no other run. The run's model is priced
    /// with `pricing`.
    pub(crate) fn new(
        store: Arc<dyn SessionStore>,
        session_id: String,
        turn: &Result<(TurnInput, TurnOptions), RunError>,
        pricing: Option<Pricing>,
    ) -> Self {
        let options = turn.as_ref().ok().map(|(_, options)| options);

        Self {
            bash: options.is_some_and(|options| options.bash().is_some()),
            pricing,
            session_id,
            store,
            text: options.is_some_and(|options| options.output() == &OutputMode::Text),
        }
    }

    /// Wraps the output of the run's turn: a text turn's output, and the
    /// partial answer of an `incomplete` one, is a JSON string holding its
    /// text.
    fn output(&self, output: Value, incomplete: bool) -> RunOutput {
        match output {
            Value::String(text) if incomplete => RunOutput::Incomplete(text),
            Value::String(text) if self.text => RunOutput::Text(text),
            output => RunOutput::Json(output),
        }
    }

    /// Loads the file changes and command records of the turn at
    /// `turn_position`.
    async fn load(
        &self,
        turn_position: i64,
    ) -> Result<(Vec<FileChange>, Vec<CommandRecord>), SessionError> {
        let writes = self.store.load_writes(&self.session_id).await?;
        let files_changed = writes
            .into_iter()
            .filter(|write| write.turn_position == turn_position)
            .map(FileChange::from)
            .collect();
        let mut commands = if self.bash {
            self.store.load_commands(&self.session_id).await?
        } else {
            Vec::new()
        };
        commands.retain(|command| command.owner().turn_position == turn_position);

        Ok((files_changed, commands))
    }
}

/// A one-shot run without an output schema.
#[derive(Debug, Error)]
#[error("run requires an output mode; call `RunRequest::output`")]
struct OutputRequired;

/// A run whose wall-clock limit is zero.
#[derive(Debug, Error)]
#[error("run wall-clock limit must be greater than zero")]
struct ZeroWallTime;
