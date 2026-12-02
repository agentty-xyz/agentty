//! Content-free observability.
//!
//! Attach a [`LifecycleObserver`] with `Harness::with_lifecycle_observer` to
//! receive turn, model, and tool events that never carry prompts or output.
//! With the `otel` feature, [`LifecycleMetrics`] and
//! [`LifecycleTraceObserver`] project those events to OpenTelemetry;
//! [`LifecycleObserverSet`] fans out to several observers.

use std::collections::VecDeque;
use std::fmt;
use std::future::Future;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::pin::Pin;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, PoisonError};
use std::task::{Context as TaskContext, Poll};
use std::thread::{self, ThreadId};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

use crate::bash::CommandExit;
use crate::catalog::Pricing;
use crate::error::ErrorKind;
use crate::limit::LimitKind;
use crate::model::{CompletionMetadata, ModelError, ModelErrorType, ModelMetadata};
use crate::request_option::StructuredOutputMode;
use crate::run::Usage;
#[cfg(feature = "otel")]
pub use crate::telemetry::LifecycleMetrics;
#[cfg(feature = "otel")]
pub use crate::trace::LifecycleTraceObserver;
use crate::turn::{StructuredOutputFallbackReason, TurnReport};
use crate::usage::Cost;

/// Stream-local identifier that correlates lifecycle events for one operation.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub struct LifecycleId(u64);

impl LifecycleId {
    /// Returns the stream-local numeric identifier.
    pub fn get(self) -> u64 {
        self.0
    }
}

/// One ordered, metadata-only harness lifecycle event.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct LifecycleEvent {
    kind: LifecycleEventKind,
    sequence: u64,
}

impl LifecycleEvent {
    /// Returns the event's zero-based position in its observer stream.
    pub fn sequence(&self) -> u64 {
        self.sequence
    }

    /// Returns the typed lifecycle fact carried by this event.
    pub fn kind(&self) -> &LifecycleEventKind {
        &self.kind
    }
}

/// Typed metadata-only facts emitted while model turns execute.
#[derive(Clone, Debug, Eq, PartialEq)]
#[non_exhaustive]
pub enum LifecycleEventKind {
    /// A complete harness turn started.
    #[non_exhaustive]
    TurnStarted {
        /// Identifier shared by all events in the turn.
        turn_id: LifecycleId,
    },
    /// A complete harness turn finished successfully.
    #[non_exhaustive]
    TurnCompleted {
        /// Elapsed turn time.
        duration: Duration,
        /// Identifier shared by all events in the turn.
        turn_id: LifecycleId,
    },
    /// A complete harness turn failed or was cancelled.
    #[non_exhaustive]
    TurnFailed {
        /// Elapsed turn time.
        duration: Duration,
        /// Stable, low-cardinality telemetry label of the failure.
        error_type: TurnErrorType,
        /// Failure classification, as [`crate::RunError::kind`] reports it.
        kind: ErrorKind,
        /// What the turn did before failing, or `None` when it failed
        /// before its first model request was prepared or was cancelled.
        report: Option<Box<TurnReport>>,
        /// Identifier shared by all events in the turn.
        turn_id: LifecycleId,
    },
    /// One provider-neutral model request started.
    #[non_exhaustive]
    ModelRequestStarted {
        /// Provider identifier of the `delegate` tool call whose child loop
        /// sent the request, or `None` for every other request. The
        /// request's later events share its `model_call_id`.
        delegate_call_id: Option<String>,
        /// Identifier shared by this request's lifecycle events.
        model_call_id: LifecycleId,
        /// Validated provider and requested-model identity, when available.
        model: Option<ModelMetadata>,
        /// Zero-based model-call position within a turn.
        request_index: u64,
        /// How the request asks for output matching its schema, or `None`
        /// without a schema or a declared mode.
        structured_output: Option<StructuredOutputMode>,
        /// Owning turn, or `None` for a standalone model request.
        turn_id: Option<LifecycleId>,
    },
    /// One provider-neutral model request completed successfully.
    #[non_exhaustive]
    ModelRequestCompleted {
        /// Normalized provider completion metadata, when available.
        completion: Option<CompletionMetadata>,
        /// Cataloged context window of the answering model in tokens, or
        /// `None` for a model without a cataloged profile.
        context_window: Option<u64>,
        /// Estimated price of this request at the answering model's prices,
        /// or `None` when the model is unpriced or the provider reported no
        /// input or output count.
        cost: Option<Cost>,
        /// Whether `cost` is an upper bound:
        /// the request read cached input, which its prices declare no
        /// separate cache-read price for, so it was priced at the input
        /// price.
        cost_upper_bound: bool,
        /// Elapsed model-request time.
        duration: Duration,
        /// Identifier shared by this request's lifecycle events.
        model_call_id: LifecycleId,
        /// Shape of the provider-neutral response.
        response_type: ModelResponseType,
        /// Owning turn, or `None` for a standalone model request.
        turn_id: Option<LifecycleId>,
    },
    /// One provider-neutral model request failed.
    #[non_exhaustive]
    ModelRequestFailed {
        /// Times the request was sent, the first included, when the model
        /// reported it: more than `1` for a request that failed once its
        /// retries ran out.
        attempts: Option<u32>,
        /// Elapsed model-request time.
        duration: Duration,
        /// Stable failure classification.
        error_type: ModelErrorType,
        /// Provider HTTP status used as `error.type`, when available.
        http_status: Option<u16>,
        /// Identifier shared by this request's lifecycle events.
        model_call_id: LifecycleId,
        /// Time the request waited between its attempts in total, where
        /// `attempts` is reported.
        retry_wait: Option<Duration>,
        /// Owning turn, or `None` for a standalone model request.
        turn_id: Option<LifecycleId>,
    },
    /// A request the provider rejected as exceeding its context window was
    /// re-sent reduced. The rejected request was reported as
    /// [`Self::ModelRequestFailed`] with [`ModelErrorType::ContextOverflow`];
    /// this event follows the re-sent request's own outcome event.
    #[non_exhaustive]
    ContextOverflowRetried {
        /// One-based recovery within the turn.
        attempt: u64,
        /// Estimated weight, without reserved output, of the rejected
        /// request.
        rejected_weight: u64,
        /// Estimated weight, without reserved output, of the reduced request.
        retry_weight: u64,
        /// Owning turn, or `None` for a standalone request.
        turn_id: Option<LifecycleId>,
    },
    /// A turn switched its requests to their model's fallback
    /// structured-output mode after an answer in its own mode failed. The
    /// failed request was reported as [`Self::ModelRequestFailed`]; this
    /// event precedes the next request's [`Self::ModelRequestStarted`].
    #[non_exhaustive]
    StructuredOutputFellBack {
        /// The mode whose answer failed.
        from: StructuredOutputMode,
        /// Why the turn switched.
        reason: StructuredOutputFallbackReason,
        /// The mode of the turn's later requests.
        to: StructuredOutputMode,
        /// Owning turn, or `None` for a standalone request.
        turn_id: Option<LifecycleId>,
    },
    /// One in-flight provider-neutral model request was cancelled.
    #[non_exhaustive]
    ModelRequestCancelled {
        /// Elapsed model-request time before cancellation.
        duration: Duration,
        /// Identifier shared by this request's lifecycle events.
        model_call_id: LifecycleId,
        /// Owning turn, or `None` for a standalone model request.
        turn_id: Option<LifecycleId>,
    },
    /// The model requested one tool operation.
    #[non_exhaustive]
    ToolRequested {
        /// Provider identifier of the `delegate` tool call whose child loop
        /// the requesting model runs in, or `None` for a call the turn's
        /// own model made. The operation's later events share its
        /// `tool_call_id`.
        delegate_call_id: Option<String>,
        /// Provider-assigned identifier for this tool call.
        provider_call_id: String,
        /// Identifier shared by this tool operation's lifecycle events.
        tool_call_id: LifecycleId,
        /// Function name the model requested: a built-in tool name or, for a
        /// tool the model invented, any name
        /// `ag_router::is_valid_function_name` accepts, at most 64 ASCII
        /// letters, digits, `_`, or `-`.
        tool_name: String,
        /// Owning turn.
        turn_id: LifecycleId,
    },
    /// One allowed tool operation started execution.
    #[non_exhaustive]
    ToolStarted {
        /// Identifier shared by this tool operation's lifecycle events.
        tool_call_id: LifecycleId,
        /// Owning turn.
        turn_id: LifecycleId,
    },
    /// One allowed tool operation completed successfully.
    #[non_exhaustive]
    ToolCompleted {
        /// Elapsed tool-execution time.
        duration: Duration,
        /// How a `bash` command exited; `None` for other tools. A nonzero
        /// exit or a signal still completes the tool.
        exit: Option<CommandExit>,
        /// Identifier shared by this tool operation's lifecycle events.
        tool_call_id: LifecycleId,
        /// Owning turn.
        turn_id: LifecycleId,
    },
    /// One requested tool was unavailable to the turn, because its tool set
    /// leaves it out or no such tool exists; the model receives an error
    /// result and the turn continues.
    #[non_exhaustive]
    ToolDenied {
        /// Elapsed time before denial.
        duration: Duration,
        /// Whether the set left out a built-in tool or no such tool exists.
        reason: ToolUnavailableReason,
        /// Identifier shared by this tool operation's lifecycle events.
        tool_call_id: LifecycleId,
        /// Owning turn.
        turn_id: LifecycleId,
    },
    /// One requested tool failed or was cancelled.
    #[non_exhaustive]
    ToolFailed {
        /// Elapsed tool-execution time.
        duration: Duration,
        /// Stable failure classification.
        error_type: ToolErrorType,
        /// Identifier shared by this tool operation's lifecycle events.
        tool_call_id: LifecycleId,
        /// Owning turn.
        turn_id: LifecycleId,
    },
    /// The model repeated one tool call, with the same arguments and the
    /// same result, or called unavailable tools under any names and arguments,
    /// or fetched one result again each time context fitting had removed it,
    /// often enough that the turn nudged it to stop or, when `stopped`, failed.
    #[non_exhaustive]
    ToolCallsRepeated {
        /// Identical calls within the recent-call window, or fetches of the
        /// one result that kept being removed.
        repeats: usize,
        /// Whether the repetition failed the turn rather than nudging it.
        stopped: bool,
        /// Bounded name of the tool the latest repeated call named.
        tool_name: String,
        /// Owning turn.
        turn_id: LifecycleId,
    },
    /// The harness started summarizing earlier tool rounds of a turn to fit
    /// its context budget. The summary's model requests follow with the same
    /// turn identifier.
    #[non_exhaustive]
    ContextSummaryStarted {
        /// Identifier shared by this summary's lifecycle events.
        summary_id: LifecycleId,
        /// Why the summary was requested.
        trigger: ContextSummaryTrigger,
        /// Owning turn, or `None` for an unobserved turn.
        turn_id: Option<LifecycleId>,
    },
    /// A summary replaced earlier tool rounds in the turn's later requests.
    #[non_exhaustive]
    ContextSummaryCompleted {
        /// Elapsed summary time, including its model requests.
        duration: Duration,
        /// Identifier shared by this summary's lifecycle events.
        summary_id: LifecycleId,
        /// Tool calls the summary stands in for, with their results.
        summarized_tool_calls: usize,
        /// Owning turn, or `None` for an unobserved turn.
        turn_id: Option<LifecycleId>,
    },
    /// A summary failed or was cancelled; the turn falls back to removing
    /// earlier tool rounds behind a deterministic note.
    #[non_exhaustive]
    ContextSummaryFailed {
        /// Elapsed summary time, including its model requests.
        duration: Duration,
        /// Stable failure classification.
        error_type: ContextSummaryErrorType,
        /// Identifier shared by this summary's lifecycle events.
        summary_id: LifecycleId,
        /// Owning turn, or `None` for an unobserved turn.
        turn_id: Option<LifecycleId>,
    },
}

/// Why the harness summarized earlier tool rounds of a turn.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[non_exhaustive]
pub enum ContextSummaryTrigger {
    /// A request outgrew the context budget while earlier rounds of the turn
    /// held enough content to be worth summarizing.
    Proactive,
    /// The provider rejected a request as too long for its context window,
    /// so every round before the latest one is summarized.
    ContextOverflow,
}

impl ContextSummaryTrigger {
    /// Returns the stable value intended for telemetry attributes.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Proactive => "proactive",
            Self::ContextOverflow => "context_overflow",
        }
    }
}

/// Stable, low-cardinality reason that a context summary failed.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[non_exhaustive]
pub enum ContextSummaryErrorType {
    /// The turn future was dropped while the summary was requested.
    Cancelled,
    /// The summary was valid but too large to replace the rounds it covers.
    Rejected,
    /// Every attempt answered with invalid output, or with a tool call
    /// instead of a summary.
    InvalidOutput,
    /// A summary request failed at the provider or in transport; its
    /// [`LifecycleEventKind::ModelRequestFailed`] carries the classification
    /// and HTTP status.
    Model,
    /// The run's [`crate::budget::BudgetLedger`] refused a summary request,
    /// which also ends the turn.
    BudgetExhausted,
}

impl ContextSummaryErrorType {
    /// Returns the stable value intended for telemetry attributes.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::BudgetExhausted => crate::telemetry::ERROR_CONTEXT_SUMMARY_BUDGET_EXHAUSTED,
            Self::Cancelled => crate::telemetry::ERROR_CANCELLED,
            Self::InvalidOutput => crate::telemetry::ERROR_CONTEXT_SUMMARY_INVALID_OUTPUT,
            Self::Model => crate::telemetry::ERROR_CONTEXT_SUMMARY_MODEL,
            Self::Rejected => crate::telemetry::ERROR_CONTEXT_SUMMARY_REJECTED,
        }
    }
}

/// Observable outcome of one provider-neutral model request.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Deserialize, Serialize)]
#[non_exhaustive]
pub enum ModelResponseType {
    /// Terminal, schema-validated structured output.
    Output,
    /// An intermediate native tool request.
    ToolCall,
    /// A response the provider stopped before it finished, at its
    /// output-token limit or on a paused turn.
    Truncated,
}

impl fmt::Display for ModelResponseType {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Output => formatter.write_str("output"),
            Self::ToolCall => formatter.write_str("tool call"),
            Self::Truncated => formatter.write_str("truncated"),
        }
    }
}

/// Stable, low-cardinality reason that a harness turn failed.
///
/// This is only the telemetry label of a failed turn, recorded as
/// `error.type`. Embedder retry and recovery policy use [`crate::ErrorKind`],
/// which [`crate::TurnError::kind`], [`crate::RunError`], and
/// [`LifecycleEventKind::TurnFailed`] report and sessions store; it also
/// separates provider, store, and configuration failures.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[non_exhaustive]
pub enum TurnErrorType {
    /// The turn future was dropped before completion.
    Cancelled,
    /// A model request failed.
    Model(ModelErrorType),
    /// A repository-scoped tool failed.
    Tool,
    /// The approval handler did not decide on a tool call in time.
    ApprovalTimeout,
    /// Mandatory request content exceeded the model's context budget.
    ContextBudget,
    /// The model kept repeating an identical tool call after a nudge.
    RepeatedToolCalls,
    /// The model kept fetching again results that context fitting had
    /// removed, after a correction: the task does not fit its context
    /// window.
    RemovedResultsRefetched,
    /// The turn reached this limit of its run's [`crate::RunLimits`].
    RunLimit(LimitKind),
    /// The turn's [`crate::budget::BudgetLedger`] refused a request at this
    /// cap.
    BudgetLedger(LimitKind),
    /// A repository-scoped tool was enabled without a repository root.
    RepositoryRequired,
    /// The comparison base belongs to a different repository scope.
    ComparisonRepositoryMismatch,
    /// Durable session coordination or persistence failed.
    Session,
    /// The native sandbox was unavailable and the harness refused to run
    /// `bash` without it.
    SandboxUnavailable,
}

impl TurnErrorType {
    /// Returns the stable value intended for telemetry attributes.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Cancelled => crate::telemetry::ERROR_CANCELLED,
            Self::Model(error_type) => error_type.as_str(),
            Self::Tool => crate::telemetry::ERROR_TOOL_EXECUTION,
            Self::ApprovalTimeout => crate::telemetry::ERROR_APPROVAL_TIMEOUT,
            Self::ContextBudget => crate::telemetry::ERROR_CONTEXT_BUDGET,
            Self::RepeatedToolCalls => crate::telemetry::ERROR_REPEATED_TOOL_CALLS,
            Self::RemovedResultsRefetched => crate::telemetry::ERROR_REMOVED_RESULTS_REFETCHED,
            Self::RunLimit(LimitKind::ModelRequests) => {
                crate::telemetry::ERROR_RUN_LIMIT_MODEL_REQUESTS
            }
            Self::RunLimit(LimitKind::ToolCalls) => crate::telemetry::ERROR_RUN_LIMIT_TOOL_CALLS,
            Self::RunLimit(LimitKind::Tokens) => crate::telemetry::ERROR_RUN_LIMIT_TOKENS,
            Self::RunLimit(LimitKind::WallTime) => crate::telemetry::ERROR_RUN_LIMIT_WALL_TIME,
            // No run limit caps cost, so only a ledger stops a turn at it.
            Self::RunLimit(LimitKind::Cost) | Self::BudgetLedger(LimitKind::Cost) => {
                crate::telemetry::ERROR_BUDGET_LEDGER_COST
            }
            Self::BudgetLedger(LimitKind::Tokens) => crate::telemetry::ERROR_BUDGET_LEDGER_TOKENS,
            Self::BudgetLedger(LimitKind::ModelRequests) => {
                crate::telemetry::ERROR_BUDGET_LEDGER_MODEL_REQUESTS
            }
            Self::BudgetLedger(LimitKind::ToolCalls) => {
                crate::telemetry::ERROR_BUDGET_LEDGER_TOOL_CALLS
            }
            Self::BudgetLedger(LimitKind::WallTime) => {
                crate::telemetry::ERROR_BUDGET_LEDGER_WALL_TIME
            }
            // No run limit has a window, so only a ledger stops a turn at it.
            Self::RunLimit(LimitKind::WindowQuota) | Self::BudgetLedger(LimitKind::WindowQuota) => {
                crate::telemetry::ERROR_BUDGET_LEDGER_WINDOW_QUOTA
            }
            Self::RepositoryRequired => crate::telemetry::ERROR_REPOSITORY_REQUIRED,
            Self::ComparisonRepositoryMismatch => {
                crate::telemetry::ERROR_COMPARISON_REPOSITORY_MISMATCH
            }
            Self::Session => crate::telemetry::ERROR_SESSION,
            Self::SandboxUnavailable => crate::telemetry::ERROR_SANDBOX_UNAVAILABLE,
        }
    }
}

/// Stable, low-cardinality reason that a tool operation failed.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[non_exhaustive]
pub enum ToolErrorType {
    /// The turn future was dropped during tool execution.
    Cancelled,
    /// The allowed tool failed while executing or encoding its result.
    Execution,
    /// The approval handler denied the call, which did not run.
    ApprovalDenied,
    /// The approval handler did not decide on the call in time.
    ApprovalTimeout,
}

impl ToolErrorType {
    /// Returns the stable value intended for telemetry attributes.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Cancelled => crate::telemetry::ERROR_CANCELLED,
            Self::Execution => crate::telemetry::ERROR_TOOL_EXECUTION,
            Self::ApprovalDenied => crate::telemetry::ERROR_APPROVAL_DENIED,
            Self::ApprovalTimeout => crate::telemetry::ERROR_APPROVAL_TIMEOUT,
        }
    }
}

/// Why a requested tool was unavailable to the turn.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[non_exhaustive]
pub enum ToolUnavailableReason {
    /// A built-in tool the turn's tool set does not hold.
    Denied,
    /// A name that is no built-in tool, such as one the model invented.
    Unknown,
}

/// Synchronous destination for ordered harness lifecycle events.
///
/// Callback entry follows sequence order across threads and permits same-thread
/// reentrancy. Observer panics never change the model or turn result.
pub trait LifecycleObserver: Send + Sync {
    /// Receives one event before the operation continues.
    fn observe(&self, event: LifecycleEvent);

    /// Enters ambient state for one poll of the identified operation.
    #[doc(hidden)]
    fn enter_operation(
        &self,
        _operation_id: LifecycleId,
    ) -> Option<Box<dyn LifecycleOperationGuard>> {
        None
    }
}

/// Guard for ambient state installed while an operation future is polled.
#[doc(hidden)]
pub trait LifecycleOperationGuard {}

impl<Observe> LifecycleObserver for Observe
where
    Observe: Fn(LifecycleEvent) + Send + Sync,
{
    fn observe(&self, event: LifecycleEvent) {
        self(event);
    }
}

/// Ordered fan-out to multiple lifecycle observers.
///
/// Observers run in registration order. A panic in one observer does not
/// prevent later observers from receiving the event. Same-thread reentrant
/// events are queued until every observer receives the current event, keeping
/// each observer's stream in sequence order.
pub struct LifecycleObserverSet {
    available: Condvar,
    observers: Vec<Arc<dyn LifecycleObserver>>,
    state: Mutex<ObserverSetState>,
}

impl LifecycleObserverSet {
    /// Creates a fan-out containing `observer`.
    pub fn new(observer: impl LifecycleObserver + 'static) -> Self {
        Self {
            available: Condvar::new(),
            observers: vec![Arc::new(observer)],
            state: Mutex::new(ObserverSetState::default()),
        }
    }

    /// Appends an observer to the fan-out.
    #[must_use]
    pub fn with_observer(mut self, observer: impl LifecycleObserver + 'static) -> Self {
        self.observers.push(Arc::new(observer));

        self
    }

    fn deliver(&self, event: &LifecycleEvent) {
        for observer in &self.observers {
            let event = event.clone();
            let _ = catch_unwind(AssertUnwindSafe(|| observer.observe(event)));
        }
    }
}

impl LifecycleObserver for LifecycleObserverSet {
    fn observe(&self, event: LifecycleEvent) {
        let current_thread = thread::current().id();
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        if state.owner == Some(current_thread) {
            state.pending.push_back(event);

            return;
        }
        state = self
            .available
            .wait_while(state, |state| state.owner.is_some())
            .unwrap_or_else(PoisonError::into_inner);
        state.owner = Some(current_thread);
        drop(state);

        let mut event = event;
        loop {
            self.deliver(&event);

            let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
            let Some(next_event) = state.pending.pop_front() else {
                state.owner = None;
                self.available.notify_one();

                return;
            };
            drop(state);
            event = next_event;
        }
    }

    fn enter_operation(
        &self,
        operation_id: LifecycleId,
    ) -> Option<Box<dyn LifecycleOperationGuard>> {
        let guards = self
            .observers
            .iter()
            .filter_map(|observer| {
                catch_unwind(AssertUnwindSafe(|| observer.enter_operation(operation_id)))
                    .ok()
                    .flatten()
            })
            .collect::<Vec<_>>();
        (!guards.is_empty()).then(|| {
            Box::new(LifecycleOperationGuardSet { guards }) as Box<dyn LifecycleOperationGuard>
        })
    }
}

struct LifecycleOperationGuardSet {
    guards: Vec<Box<dyn LifecycleOperationGuard>>,
}

impl LifecycleOperationGuard for LifecycleOperationGuardSet {}

impl Drop for LifecycleOperationGuardSet {
    fn drop(&mut self) {
        while let Some(guard) = self.guards.pop() {
            drop_operation_guard(guard);
        }
    }
}

struct IsolatedLifecycleOperationGuard {
    guard: Option<Box<dyn LifecycleOperationGuard>>,
}

impl IsolatedLifecycleOperationGuard {
    fn new(guard: Option<Box<dyn LifecycleOperationGuard>>) -> Self {
        Self { guard }
    }
}

impl Drop for IsolatedLifecycleOperationGuard {
    fn drop(&mut self) {
        if let Some(guard) = self.guard.take() {
            drop_operation_guard(guard);
        }
    }
}

fn drop_operation_guard(guard: Box<dyn LifecycleOperationGuard>) {
    let _ = catch_unwind(AssertUnwindSafe(|| drop(guard)));
}

#[derive(Default)]
struct ObserverSetState {
    owner: Option<ThreadId>,
    pending: VecDeque<LifecycleEvent>,
}

#[derive(Clone, Default)]
pub(crate) struct LifecycleEmitter {
    /// The `delegate` tool call whose child loop this emitter reports, which
    /// its model request and tool events name.
    delegate_call_id: Option<Arc<str>>,
    state: Option<Arc<LifecycleState>>,
}

impl LifecycleEmitter {
    pub(crate) fn new(observer: impl LifecycleObserver + 'static) -> Self {
        Self {
            delegate_call_id: None,
            state: Some(Arc::new(LifecycleState {
                delivery: DeliveryCoordinator::default(),
                next_id: AtomicU64::new(0),
                observer: Arc::new(observer),
            })),
        }
    }

    pub(crate) fn is_enabled(&self) -> bool {
        self.state.is_some()
    }

    /// Returns an emitter of the same event stream for the child loop that
    /// answers the `delegate` tool call `call_id`: the model requests and
    /// tool operations it starts name that call.
    pub(crate) fn delegated(&self, call_id: &str) -> Self {
        Self {
            delegate_call_id: Some(Arc::from(call_id)),
            state: self.state.clone(),
        }
    }

    pub(crate) fn start_turn(&self) -> Option<TurnLifecycle> {
        let turn_id = self.next_id()?;
        self.emit(LifecycleEventKind::TurnStarted { turn_id });

        Some(TurnLifecycle {
            active: true,
            emitter: self.clone(),
            report: None,
            started_at: Instant::now(),
            turn_id,
        })
    }

    pub(crate) fn context_overflow_retried(
        &self,
        attempt: u64,
        rejected_weight: u64,
        retry_weight: u64,
        turn_id: Option<LifecycleId>,
    ) {
        self.emit(LifecycleEventKind::ContextOverflowRetried {
            attempt,
            rejected_weight,
            retry_weight,
            turn_id,
        });
    }

    /// Emits that the turn `turn_id` switched its requests from the
    /// structured-output mode `from` to `to` for `reason`.
    pub(crate) fn structured_output_fell_back(
        &self,
        from: StructuredOutputMode,
        to: StructuredOutputMode,
        reason: StructuredOutputFallbackReason,
        turn_id: Option<LifecycleId>,
    ) {
        self.emit(LifecycleEventKind::StructuredOutputFellBack {
            from,
            reason,
            to,
            turn_id,
        });
    }

    pub(crate) fn start_model_request(
        &self,
        model: Option<ModelMetadata>,
        request_index: u64,
        structured_output: Option<StructuredOutputMode>,
        turn_id: Option<LifecycleId>,
    ) -> Option<ModelRequestLifecycle> {
        let model_call_id = self.next_id()?;
        self.emit(LifecycleEventKind::ModelRequestStarted {
            delegate_call_id: self.delegate_call_id(),
            model_call_id,
            model,
            request_index,
            structured_output,
            turn_id,
        });

        Some(ModelRequestLifecycle {
            active: true,
            context_window: None,
            emitter: self.clone(),
            model_call_id,
            pricing: None,
            started_at: Instant::now(),
            turn_id,
        })
    }

    pub(crate) fn request_tool(
        &self,
        provider_call_id: String,
        tool_name: String,
        turn_id: Option<LifecycleId>,
    ) -> Option<ToolLifecycle> {
        let turn_id = turn_id?;
        let tool_call_id = self.next_id()?;
        self.emit(LifecycleEventKind::ToolRequested {
            delegate_call_id: self.delegate_call_id(),
            provider_call_id,
            tool_call_id,
            tool_name,
            turn_id,
        });

        Some(ToolLifecycle {
            active: true,
            emitter: self.clone(),
            started_at: Instant::now(),
            tool_call_id,
            turn_id,
        })
    }

    pub(crate) fn start_context_summary(
        &self,
        trigger: ContextSummaryTrigger,
        turn_id: Option<LifecycleId>,
    ) -> Option<ContextSummaryLifecycle> {
        let summary_id = self.next_id()?;
        self.emit(LifecycleEventKind::ContextSummaryStarted {
            summary_id,
            trigger,
            turn_id,
        });

        Some(ContextSummaryLifecycle {
            active: true,
            emitter: self.clone(),
            started_at: Instant::now(),
            summary_id,
            turn_id,
        })
    }

    fn delegate_call_id(&self) -> Option<String> {
        self.delegate_call_id.as_deref().map(str::to_string)
    }

    fn next_id(&self) -> Option<LifecycleId> {
        self.state
            .as_ref()
            .map(|state| LifecycleId(state.next_id.fetch_add(1, Ordering::Relaxed)))
    }

    /// Emits that the model repeated a `tool_name` call `repeats` times
    /// within `turn_id`, nudged or, when `stopped`, failing the turn.
    pub(crate) fn repeated_tool_calls(
        &self,
        tool_name: &str,
        repeats: usize,
        stopped: bool,
        turn_id: Option<LifecycleId>,
    ) {
        let Some(turn_id) = turn_id else {
            return;
        };
        self.emit(LifecycleEventKind::ToolCallsRepeated {
            repeats,
            stopped,
            tool_name: tool_name.to_string(),
            turn_id,
        });
    }

    fn emit(&self, kind: LifecycleEventKind) {
        let Some(state) = self.state.as_ref() else {
            return;
        };
        let delivery = state.delivery.enter();
        let event = LifecycleEvent {
            kind,
            sequence: delivery.sequence(),
        };

        let _ = catch_unwind(AssertUnwindSafe(|| state.observer.observe(event)));
    }

    fn scope<F>(&self, operation_id: LifecycleId, future: F) -> LifecycleOperation<F>
    where
        F: Future,
    {
        LifecycleOperation {
            future: Box::pin(future),
            observer: self.state.as_ref().map(|state| Arc::clone(&state.observer)),
            operation_id,
        }
    }
}

struct LifecycleOperation<F> {
    future: Pin<Box<F>>,
    observer: Option<Arc<dyn LifecycleObserver>>,
    operation_id: LifecycleId,
}

impl<F> Future for LifecycleOperation<F>
where
    F: Future,
{
    type Output = F::Output;

    fn poll(self: Pin<&mut Self>, task_context: &mut TaskContext<'_>) -> Poll<Self::Output> {
        let operation = self.get_mut();
        let guard = operation.observer.as_ref().and_then(|observer| {
            catch_unwind(AssertUnwindSafe(|| {
                observer.enter_operation(operation.operation_id)
            }))
            .ok()
            .flatten()
        });
        let _guard = IsolatedLifecycleOperationGuard::new(guard);

        operation.future.as_mut().poll(task_context)
    }
}

struct LifecycleState {
    delivery: DeliveryCoordinator,
    next_id: AtomicU64,
    observer: Arc<dyn LifecycleObserver>,
}

#[derive(Default)]
struct DeliveryCoordinator {
    available: Condvar,
    state: Mutex<DeliveryState>,
}

impl DeliveryCoordinator {
    fn enter(&self) -> DeliveryPermit<'_> {
        let current_thread = thread::current().id();
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        state = self
            .available
            .wait_while(state, |state| {
                state
                    .owner
                    .as_ref()
                    .is_some_and(|owner| *owner != current_thread)
            })
            .unwrap_or_else(PoisonError::into_inner);
        state.depth += 1;
        state.owner = Some(current_thread);
        let sequence = state.next_sequence;
        state.next_sequence += 1;

        DeliveryPermit {
            coordinator: self,
            sequence,
        }
    }

    fn exit(&self) {
        let current_thread = thread::current().id();
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        debug_assert_eq!(state.owner, Some(current_thread));
        state.depth -= 1;
        if state.depth == 0 {
            state.owner = None;
            self.available.notify_one();
        }
    }
}

#[derive(Default)]
struct DeliveryState {
    depth: usize,
    next_sequence: u64,
    owner: Option<ThreadId>,
}

struct DeliveryPermit<'coordinator> {
    coordinator: &'coordinator DeliveryCoordinator,
    sequence: u64,
}

impl DeliveryPermit<'_> {
    fn sequence(&self) -> u64 {
        self.sequence
    }
}

impl Drop for DeliveryPermit<'_> {
    fn drop(&mut self) {
        self.coordinator.exit();
    }
}

pub(crate) struct TurnLifecycle {
    active: bool,
    emitter: LifecycleEmitter,
    report: Option<Box<TurnReport>>,
    started_at: Instant,
    turn_id: LifecycleId,
}

impl TurnLifecycle {
    pub(crate) fn id(&self) -> LifecycleId {
        self.turn_id
    }

    pub(crate) fn completed(mut self) {
        self.active = false;
        self.emitter.emit(LifecycleEventKind::TurnCompleted {
            duration: self.started_at.elapsed(),
            turn_id: self.turn_id,
        });
    }

    /// Keeps what the turn did before failing for its failure event.
    pub(crate) fn set_failure_report(&mut self, report: Option<Box<TurnReport>>) {
        self.report = report;
    }

    pub(crate) fn failed(mut self, error_type: TurnErrorType, kind: ErrorKind) {
        self.active = false;
        self.emitter.emit(LifecycleEventKind::TurnFailed {
            duration: self.started_at.elapsed(),
            error_type,
            kind,
            report: self.report.take(),
            turn_id: self.turn_id,
        });
    }
}

impl Drop for TurnLifecycle {
    fn drop(&mut self) {
        if self.active {
            self.emitter.emit(LifecycleEventKind::TurnFailed {
                duration: self.started_at.elapsed(),
                error_type: TurnErrorType::Cancelled,
                kind: ErrorKind::Cancelled,
                report: self.report.take(),
                turn_id: self.turn_id,
            });
        }
    }
}

pub(crate) struct ModelRequestLifecycle {
    active: bool,
    /// Cataloged context window of the answering model.
    context_window: Option<u64>,
    emitter: LifecycleEmitter,
    model_call_id: LifecycleId,
    /// Prices of the answering model, which give the completed request its
    /// cost.
    pricing: Option<Pricing>,
    started_at: Instant,
    turn_id: Option<LifecycleId>,
}

impl ModelRequestLifecycle {
    /// Describes the answering model's `pricing` and `context_window`, so
    /// the completion event carries the request's cost and window.
    #[must_use]
    pub(crate) fn with_model_spec(
        mut self,
        pricing: Option<Pricing>,
        context_window: Option<u64>,
    ) -> Self {
        self.context_window = context_window;
        self.pricing = pricing;

        self
    }

    pub(crate) fn scope<F>(&self, future: F) -> impl Future<Output = F::Output>
    where
        F: Future,
    {
        self.emitter.scope(self.model_call_id, future)
    }

    pub(crate) fn completed(
        mut self,
        completion: Option<CompletionMetadata>,
        response_type: ModelResponseType,
    ) {
        self.active = false;
        // A request without both counts has an unknown charge, not zero.
        let usage = Usage::from_completion(completion.as_ref());
        let pricing = self.pricing.filter(|_| usage.unreported_requests == 0);
        // Only a model without prices costs what its endpoint reported.
        let cost = match self.pricing {
            Some(_) => pricing.map(|pricing| Cost::of(&usage, pricing)),
            None => Cost::reported(completion.as_ref()),
        };
        let cost_upper_bound = pricing.is_some_and(|pricing| {
            usage.cache_read > 0 && !pricing.for_prompt(usage.input).declares_cache_read()
        });
        self.emitter
            .emit(LifecycleEventKind::ModelRequestCompleted {
                completion,
                context_window: self.context_window,
                cost,
                cost_upper_bound,
                duration: self.started_at.elapsed(),
                model_call_id: self.model_call_id,
                response_type,
                turn_id: self.turn_id,
            });
    }

    /// Reports that the request failed with `error`.
    pub(crate) fn failed(mut self, error: &ModelError) {
        self.active = false;
        self.emitter.emit(LifecycleEventKind::ModelRequestFailed {
            attempts: error.attempts(),
            duration: self.started_at.elapsed(),
            error_type: error.error_type(),
            http_status: error.http_status(),
            model_call_id: self.model_call_id,
            retry_wait: error.retry_wait(),
            turn_id: self.turn_id,
        });
    }
}

impl Drop for ModelRequestLifecycle {
    fn drop(&mut self) {
        if self.active {
            self.emitter
                .emit(LifecycleEventKind::ModelRequestCancelled {
                    duration: self.started_at.elapsed(),
                    model_call_id: self.model_call_id,
                    turn_id: self.turn_id,
                });
        }
    }
}

pub(crate) struct ToolLifecycle {
    active: bool,
    emitter: LifecycleEmitter,
    started_at: Instant,
    tool_call_id: LifecycleId,
    turn_id: LifecycleId,
}

impl ToolLifecycle {
    pub(crate) fn scope<F>(&self, future: F) -> impl Future<Output = F::Output>
    where
        F: Future,
    {
        self.emitter.scope(self.tool_call_id, future)
    }

    pub(crate) fn started(&mut self) {
        self.emitter.emit(LifecycleEventKind::ToolStarted {
            tool_call_id: self.tool_call_id,
            turn_id: self.turn_id,
        });
        self.started_at = Instant::now();
    }

    /// Reports the call completed, with how a `bash` command exited.
    pub(crate) fn completed(mut self, exit: Option<CommandExit>) {
        self.active = false;
        self.emitter.emit(LifecycleEventKind::ToolCompleted {
            duration: self.started_at.elapsed(),
            exit,
            tool_call_id: self.tool_call_id,
            turn_id: self.turn_id,
        });
    }

    pub(crate) fn denied(mut self, reason: ToolUnavailableReason) {
        self.active = false;
        self.emitter.emit(LifecycleEventKind::ToolDenied {
            duration: self.started_at.elapsed(),
            reason,
            tool_call_id: self.tool_call_id,
            turn_id: self.turn_id,
        });
    }

    pub(crate) fn failed(mut self, error_type: ToolErrorType) {
        self.active = false;
        self.emitter.emit(LifecycleEventKind::ToolFailed {
            duration: self.started_at.elapsed(),
            error_type,
            tool_call_id: self.tool_call_id,
            turn_id: self.turn_id,
        });
    }
}

impl Drop for ToolLifecycle {
    fn drop(&mut self) {
        if self.active {
            self.emitter.emit(LifecycleEventKind::ToolFailed {
                duration: self.started_at.elapsed(),
                error_type: ToolErrorType::Cancelled,
                tool_call_id: self.tool_call_id,
                turn_id: self.turn_id,
            });
        }
    }
}

pub(crate) struct ContextSummaryLifecycle {
    active: bool,
    emitter: LifecycleEmitter,
    started_at: Instant,
    summary_id: LifecycleId,
    turn_id: Option<LifecycleId>,
}

impl ContextSummaryLifecycle {
    pub(crate) fn completed(mut self, summarized_tool_calls: usize) {
        self.active = false;
        self.emitter
            .emit(LifecycleEventKind::ContextSummaryCompleted {
                duration: self.started_at.elapsed(),
                summary_id: self.summary_id,
                summarized_tool_calls,
                turn_id: self.turn_id,
            });
    }

    pub(crate) fn failed(mut self, error_type: ContextSummaryErrorType) {
        self.active = false;
        self.emit_failed(error_type);
    }

    fn emit_failed(&self, error_type: ContextSummaryErrorType) {
        self.emitter.emit(LifecycleEventKind::ContextSummaryFailed {
            duration: self.started_at.elapsed(),
            error_type,
            summary_id: self.summary_id,
            turn_id: self.turn_id,
        });
    }
}

impl Drop for ContextSummaryLifecycle {
    fn drop(&mut self) {
        if self.active {
            self.emit_failed(ContextSummaryErrorType::Cancelled);
        }
    }
}

#[cfg(test)]
#[path = "lifecycle_test.rs"]
mod tests;
