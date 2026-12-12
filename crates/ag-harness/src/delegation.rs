//! Experimental, opt-in delegation: a `delegate` tool whose call a read-only
//! child loop answers in the same runtime, so what the child reads stays out
//! of the delegating turn's context.

use std::future::Future;
use std::num::{NonZeroU32, NonZeroUsize};
use std::pin::Pin;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Instant;

use askama::Template;
use serde_json::{Value, json};
use tokio::time;

use crate::calibration::ContextCalibration;
use crate::catalog::Pricing;
use crate::context::ContextSummaryPolicy;
use crate::effect::Effects;
use crate::engine::{Engine, PriorRequests, TurnBash};
use crate::event::{DelegateToolActivity, EventSink, RunEventKind};
use crate::lifecycle::LifecycleId;
use crate::limit::{LimitKind, RunLimits};
use crate::model::{ModelError, ModelMessage, ModelRequest};
use crate::request_option::OutputMode;
use crate::reservation::WriteJournal;
use crate::run::Usage;
use crate::template_text::without_final_newline;
use crate::tool::{ArgumentRepair, ToolCall, ToolDefinition, ToolSet};
use crate::turn::{DelegateOutcome, ModelRequestActivity, ToolActivity, TurnError, TurnOptions};
use crate::usage::TurnUsage;
use crate::{argument_repair, schema_contract};

/// Model requests one child may send unless
/// [`Delegation::with_max_model_requests`] sets another cap.
const DEFAULT_MAX_MODEL_REQUESTS: NonZeroU32 = NonZeroU32::MIN.saturating_add(19);

/// Bytes of a child's answer the delegating model receives unless
/// [`Delegation::with_max_answer_bytes`] sets another cap.
const DEFAULT_MAX_ANSWER_BYTES: NonZeroUsize = NonZeroUsize::MIN.saturating_add(8 * 1024 - 1);

/// System prompt of every child, the same for each so providers can cache
/// it: the child's task and the form of its answer. The question is the
/// child's only other input.
const CHILD_PROMPT: &str =
    "You answer one question about a repository for another agent, which sees only your final \
     reply. Use the `read` tool to list, search, and read files until you can answer; you cannot \
     change anything or ask questions back. Reply in plain text and keep it short: the conclusion \
     first, then the repository-relative paths and line numbers that support it, quoting only the \
     lines that matter. If you cannot find the answer, say so and name what you checked.";

/// Hint of the result that answers a `delegate` call without a usable
/// `question`.
const INVALID_ARGUMENTS_HINT: &str =
    "This call did not run. Call `delegate` again with `question` as a non-empty string.";

/// Hint of the result that answers a `delegate` call whose child gave no
/// answer.
const UNANSWERED_HINT: &str = "The helper gave no answer. Find the answer yourself with your \
                               other tools, or ask a narrower question.";

/// Hint of the result that answers a `delegate` call the turn's
/// model-request limit refused or stopped.
const MODEL_REQUESTS_HINT: &str = "The run has at most one model request left, too few to \
                                   delegate or search. Reply now with your final answer from what \
                                   you already know.";

/// Hint of the result that answers a `delegate` call the turn's tool-call
/// limit refused or stopped.
const TOOL_CALLS_HINT: &str = "The run has at most one tool call left, too few to delegate. Use \
                               it yourself, or reply with your final answer.";

/// Hint of the result that answers a `delegate` call another limit of the
/// turn, such as its tokens or its budget ledger, refused or stopped.
const TURN_LIMIT_HINT: &str = "The run reached its own limit, so more tool calls would end it. \
                               Reply now with your final answer from what you already know.";

/// Reason of the result that answers a `delegate` call whose child was cut
/// short at its output limit before it wrote any answer.
const CUT_SHORT: &str = "the helper's response hit the output limit before it gave an answer";

/// Note that ends a child's answer still cut short at its output limit.
const INCOMPLETE_ANSWER_NOTE: &str =
    without_final_newline(include_str!("template/delegate_incomplete_answer_note.txt"));

/// Note that ends a child's answer cut at the delegation's answer size.
#[derive(Template)]
#[template(path = "delegate_answer_cut_note.txt", escape = "none")]
struct AnswerCutNoteTemplate {
    max_bytes: usize,
}

/// Turns on the experimental `delegate` tool for one run or turn, with the
/// bounds of each child it starts.
///
/// A turn with a delegation offers `delegate` after the tools of its
/// [`ToolSet`]; without one, as by default, it offers no such tool. The
/// model calls the tool with a `question`, and the harness answers the call
/// with a child loop in the same process: the turn's model, a short task
/// prompt of its own and the question, none of the turn's history or
/// instructions and no repository instruction files, and only the built-in
/// `read` tool on the turn's repository and comparison base. The child
/// cannot write, run commands, ask for approval, or delegate again, and it
/// is not recorded in the session; its answer, cut to
/// [`Self::max_answer_bytes`], is the call's result.
///
/// The child's model requests draw on the turn's budget ledger and count,
/// with its tool calls, toward the turn's [`crate::RunLimits`], which keep
/// one model request and one tool call back for the turn, so it can still
/// use the answer; a call that would leave the child nothing is refused in
/// its result. The child's requests are reported with the turn as
/// [`crate::turn::ModelRequestPurpose::Delegated`], so their usage and cost
/// are part of its totals. Cancelling the turn cancels the child. A child
/// that fails, stops at a limit, or answers nothing is reported to the
/// model in the call's result, and the turn continues.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[non_exhaustive]
pub struct Delegation {
    max_answer_bytes: NonZeroUsize,
    max_model_requests: NonZeroU32,
}

impl Delegation {
    /// Enables delegation with the default bounds: 20 model requests per
    /// child and 8 KiB per answer.
    pub fn new() -> Self {
        Self {
            max_answer_bytes: DEFAULT_MAX_ANSWER_BYTES,
            max_model_requests: DEFAULT_MAX_MODEL_REQUESTS,
        }
    }

    /// Bounds the UTF-8 bytes of a child's answer the delegating model
    /// receives; a longer answer is cut at a character boundary and marked
    /// as cut. A child's `read` results never reach the delegating turn, so
    /// this is the only bound on what one call adds to its context.
    #[must_use]
    pub fn with_max_answer_bytes(mut self, bytes: NonZeroUsize) -> Self {
        self.max_answer_bytes = bytes;

        self
    }

    /// Bounds the model requests one child may send, counting re-sent
    /// requests. A child that reaches the cap stops without an answer.
    #[must_use]
    pub fn with_max_model_requests(mut self, requests: NonZeroU32) -> Self {
        self.max_model_requests = requests;

        self
    }

    /// Returns the bound on the bytes of a child's answer.
    pub fn max_answer_bytes(&self) -> NonZeroUsize {
        self.max_answer_bytes
    }

    /// Returns the bound on the model requests of one child.
    pub fn max_model_requests(&self) -> NonZeroU32 {
        self.max_model_requests
    }
}

impl Default for Delegation {
    fn default() -> Self {
        Self::new()
    }
}

/// What the children of one turn did that the turn's own state does not
/// hold yet. A child records each model request here as it completes, so a
/// turn dropped while a child runs, as cancellation does, still reports
/// and charges the child's completed requests.
pub(crate) struct DelegatedWork {
    /// Lifecycle index the turn's next model request takes: the turn's own
    /// when the tool round started, advanced by each child of the round.
    next_request_index: u64,
    /// Journal of a durable turn, which stores its usage.
    recorder: Option<WriteJournal>,
    /// Completed requests of children the turn has not taken yet.
    requests: Arc<Mutex<Vec<ModelRequestActivity>>>,
    /// Tool calls the models of the turn's children requested so far.
    tool_calls: usize,
    /// The turn's requests when the tool round started, which a child's
    /// requests are counted and priced together with.
    turn_requests: Arc<[ModelRequestActivity]>,
}

impl DelegatedWork {
    /// Starts the record of a turn that stores its usage through
    /// `recorder`, when it is durable.
    pub(crate) fn new(recorder: Option<WriteJournal>) -> Self {
        Self {
            next_request_index: 0,
            recorder,
            requests: Arc::default(),
            tool_calls: 0,
            turn_requests: Arc::default(),
        }
    }

    /// Starts a tool round of a turn whose next model request takes
    /// `next_request_index` and that completed `turn_requests` so far.
    pub(crate) fn start_round(
        &mut self,
        next_request_index: u64,
        turn_requests: &[ModelRequestActivity],
    ) {
        self.next_request_index = next_request_index;
        self.turn_requests = Arc::from(turn_requests);
    }

    /// Takes the children's completed requests recorded since the last
    /// call, in the order they completed.
    pub(crate) fn take_requests(&self) -> Vec<ModelRequestActivity> {
        std::mem::take(&mut *lock_requests(&self.requests))
    }

    /// Returns the lifecycle index the turn's next model request takes.
    pub(crate) fn next_request_index(&self) -> u64 {
        self.next_request_index
    }

    /// Returns the tool calls the children's models requested so far.
    pub(crate) fn tool_calls(&self) -> usize {
        self.tool_calls
    }

    /// Returns the tokens the turn used so far, counting the children's
    /// requests it has not taken yet.
    fn used_tokens(&self) -> u64 {
        let usage = Usage::from_requests(&self.turn_requests)
            .saturating_add(Usage::from_requests(&lock_requests(&self.requests)));

        usage.input.saturating_add(usage.output)
    }
}

/// Ties a child loop to the `delegate` call it answers: where its
/// completed requests are recorded and its events are streamed.
pub(crate) struct DelegateLink {
    /// Provider identifier of the `delegate` call.
    call_id: String,
    /// Sink of the delegating run, when it streams events.
    events: Option<Arc<EventSink>>,
    /// The delegating turn's [`DelegatedWork::recorder`].
    recorder: Option<WriteJournal>,
    /// Prices of the delegating turn's model, under which the turn's total
    /// cost is summed.
    pricing: Option<Pricing>,
    /// The delegating turn's [`DelegatedWork::requests`].
    requests: Arc<Mutex<Vec<ModelRequestActivity>>>,
    /// The delegating turn's [`DelegatedWork::turn_requests`].
    turn_requests: Arc<[ModelRequestActivity]>,
}

impl DelegateLink {
    /// Records the child's completed request `activity` with the turn that
    /// delegated, attributed to the call, and stores the turn's usage with
    /// it on a durable turn, so a turn stopped while the child runs keeps
    /// it; then streams the request as that run's
    /// [`RunEventKind::ModelRequestCompleted`].
    pub(crate) async fn request_completed(&self, activity: &ModelRequestActivity) {
        let event = RunEventKind::ModelRequestCompleted {
            cost: activity.cost(),
            delegate_call_id: Some(self.call_id.clone()),
            model: activity.model().cloned(),
            usage: Usage::from_completion(activity.completion()),
        };
        let usage = {
            let mut requests = lock_requests(&self.requests);
            requests.push(activity.clone().delegated(&self.call_id));
            // The turn's total is priced over its own requests and its
            // children's alike, as it is once the turn takes them.
            let completed = [&*self.turn_requests, requests.as_slice()].concat();

            TurnUsage::of_requests(&completed, self.pricing)
        };
        if let Some(recorder) = &self.recorder {
            // A store that refuses the usage fails the delegating turn when
            // it records the same usage after the child.
            let _ = recorder.record_usage(&usage).await;
        }
        self.emit(event).await;
    }

    /// Streams one finished tool call of the child as the delegating run's
    /// [`RunEventKind::DelegateToolCall`].
    pub(crate) async fn tool_called(&self, activity: &ToolActivity) {
        self.emit(RunEventKind::DelegateToolCall {
            activity: DelegateToolActivity::new(activity),
            call_id: self.call_id.clone(),
        })
        .await;
    }

    async fn emit(&self, kind: RunEventKind) {
        if let Some(events) = &self.events {
            events.emit(kind).await;
        }
    }
}

/// One call to the `delegate` tool, answered by [`Self::answer`].
pub(crate) struct DelegateCall<'a> {
    pub(crate) call: &'a ToolCall,
    pub(crate) delegation: Delegation,
    /// Engine of the delegating turn, whose model, budget, and repository
    /// the child shares.
    pub(crate) engine: &'a Engine<'a>,
    /// Takes the kinds of repair made to the call's arguments.
    pub(crate) repairs: &'a mut Vec<ArgumentRepair>,
    /// Tool calls the delegating turn's model requested so far, those of
    /// the current response among them.
    pub(crate) requested_tool_calls: usize,
    pub(crate) turn_id: Option<LifecycleId>,
    pub(crate) work: &'a mut DelegatedWork,
}

/// The result of a `delegate` call with its activity.
type Answer = (String, ToolActivity);

/// Why no child runs for a `delegate` call: the call's outcome, the reason,
/// and the hint its result gives the model.
type Refusal = (DelegateOutcome, String, &'static str);

impl<'a> DelegateCall<'a> {
    /// Runs the child loop that answers the call and returns the call's
    /// result with its activity: the child's answer, or a result that says
    /// why there is none. No failure of the child fails the delegating
    /// turn. The child's run is the engine's own, so the future is boxed
    /// to end the recursion of the turn's future.
    pub(crate) fn answer(mut self) -> Pin<Box<dyn Future<Output = Answer> + Send + 'a>> {
        Box::pin(async move {
            let started_at = Instant::now();
            let first_request = self.work.next_request_index;
            let (outcome, result, tool_calls) = match self.child_turn() {
                Ok((request, options)) => self.run_child(request, &options).await,
                Err((outcome, reason, hint)) => {
                    (outcome, failure_result(outcome, &reason, hint), 0)
                }
            };
            let activity = ToolActivity::Delegate {
                duration: started_at.elapsed(),
                model_requests: self.work.next_request_index - first_request,
                outcome,
                tool_calls,
            };

            (result, activity)
        })
    }

    /// Returns the child's first request and options: the task prompt and
    /// the call's question, answered in text with only the built-in `read`
    /// on the turn's comparison base, within what the turn's limits leave
    /// and the delegation's request cap.
    ///
    /// # Errors
    /// Returns the outcome, reason, and hint of a call no child can answer:
    /// one without a question, in a turn whose limits leave a child
    /// nothing, or on a model without text output.
    fn child_turn(&mut self) -> Result<(ModelRequest, TurnOptions), Refusal> {
        let question = question(self.call, self.repairs).map_err(|reason| {
            (
                DelegateOutcome::InvalidArguments,
                reason,
                INVALID_ARGUMENTS_HINT,
            )
        })?;
        let parent = self.engine.options;
        let limits = self.child_limits().map_err(|limit| {
            (
                DelegateOutcome::LimitReached,
                format!("this call did not run: the run's {limit} limit leaves a helper nothing"),
                turn_limit_hint(limit),
            )
        })?;
        OutputMode::Text
            .check_model(self.engine.model.as_ref())
            .map_err(|error| (DelegateOutcome::Failed, error.to_string(), UNANSWERED_HINT))?;
        let mut options = TurnOptions::from_output(OutputMode::Text)
            .with_tools(ToolSet::empty().with_read())
            .with_generation(parent.generation())
            .with_limits(limits);
        if let Some(base) = parent.comparison_base() {
            options = options.with_comparison_base(base.clone());
        }
        let history = vec![ModelMessage::System(CHILD_PROMPT.to_string())];
        let request = ModelRequest::with_history(history, question, OutputMode::Text)
            .with_generation(options.generation());

        Ok((request, options))
    }

    /// Returns the limits of a child started now: what the turn's limits
    /// leave after its requests and tool calls so far, its children's among
    /// them, less the request and tool call kept back for the turn.
    ///
    /// # Errors
    /// Returns the turn's limit that leaves a child nothing.
    fn child_limits(&self) -> Result<RunLimits, LimitKind> {
        self.engine.options.limits().delegated(
            self.delegation.max_model_requests,
            self.work.next_request_index,
            self.work.used_tokens(),
            self.requested_tool_calls
                .saturating_add(self.work.tool_calls),
        )
    }

    /// Runs the child loop from `request` under `options` and returns how
    /// it answered, the call's result, and the tool calls its model
    /// requested. The child's request indexes continue the turn's.
    async fn run_child(
        &mut self,
        request: ModelRequest,
        options: &TurnOptions,
    ) -> (DelegateOutcome, String, usize) {
        let parent = self.engine;
        // The child's requests carry another prompt and tool set than the
        // turn's, so they calibrate estimates of their own, not the turn's.
        let context_calibration = ContextCalibration::default();
        let lifecycle = parent.lifecycle.delegated(self.call.id());
        let link = DelegateLink {
            call_id: self.call.id().to_string(),
            events: parent.events.clone(),
            pricing: parent.pricing,
            recorder: self.work.recorder.clone(),
            requests: Arc::clone(&self.work.requests),
            turn_requests: Arc::clone(&self.work.turn_requests),
        };
        let prior_requests = PriorRequests {
            activities: Vec::new(),
            lifecycle_requests: self.work.next_request_index,
            started_at: time::Instant::now(),
        };
        let child = Engine {
            approval: None,
            bash: TurnBash::default(),
            budget: parent.budget,
            concurrency: parent.concurrency,
            context_budget: parent.context_budget,
            context_calibration: &context_calibration,
            context_estimator: parent.context_estimator,
            context_summaries: ContextSummaryPolicy::Disabled,
            context_window: parent.context_window,
            control: None,
            delegate: Some(&link),
            effects: Effects::default(),
            events: None,
            file_system: parent.file_system,
            instruction_files: false,
            lifecycle: &lifecycle,
            max_output: parent.max_output,
            model: parent.model,
            model_id: parent.model_id,
            model_reasoning_effort: parent.model_reasoning_effort,
            options,
            pricing: parent.pricing,
            prior_requests: Some(&prior_requests),
            repository: parent.repository,
            session: None,
            summary_model: None,
        };
        let (next_request_index, report, answer) =
            match child.run(request, self.turn_id, None).await {
                Ok(finished) => {
                    let (output, report) = finished.outcome.into_parts();

                    (finished.next_request_index, Some(report), Ok(output))
                }
                Err(failure) => (
                    failure.next_request_index,
                    failure.report.map(|report| *report),
                    Err(failure.error),
                ),
            };
        // A child that failed before its first request reports no index.
        self.work.next_request_index = self.work.next_request_index.max(next_request_index);
        let (tool_calls, incomplete) = report.map_or((0, false), |report| {
            (report.tool_calls().len(), report.output_incomplete())
        });
        self.work.tool_calls = self.work.tool_calls.saturating_add(tool_calls);
        let (outcome, result) = match answer {
            Ok(output) => {
                let answer = output.as_str().unwrap_or_default();
                // An answer cut short at the output limit may hold nothing.
                if answer.trim().is_empty() {
                    let outcome = DelegateOutcome::NoAnswer;

                    (outcome, failure_result(outcome, CUT_SHORT, UNANSWERED_HINT))
                } else {
                    let max_bytes = self.delegation.max_answer_bytes;

                    (
                        DelegateOutcome::Answered,
                        answer_result(answer, max_bytes, incomplete),
                    )
                }
            }
            Err(error) => {
                let outcome = failure_outcome(&error);
                // The turn's own limit, not the delegation's cap, stopped
                // the child when it leaves another child nothing either.
                let hint = match &error {
                    TurnError::BudgetRefused { limit } => turn_limit_hint(*limit),
                    TurnError::LimitReached { .. } => self
                        .child_limits()
                        .err()
                        .map_or(UNANSWERED_HINT, turn_limit_hint),
                    _ => UNANSWERED_HINT,
                };

                (outcome, failure_result(outcome, &error.to_string(), hint))
            }
        };

        (outcome, result, tool_calls)
    }
}

fn lock_requests(
    requests: &Mutex<Vec<ModelRequestActivity>>,
) -> MutexGuard<'_, Vec<ModelRequestActivity>> {
    requests.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Returns the question of a `delegate` call, read from its arguments
/// repaired against the tool's schema like a host tool's; the kinds of
/// repair made join `repairs`.
///
/// # Errors
/// Returns why the arguments hold none: they are not a JSON object, or
/// their `question` is missing, not a string, or blank.
fn question(call: &ToolCall, repairs: &mut Vec<ArgumentRepair>) -> Result<String, String> {
    let mut arguments = call.arguments_value()?;
    let parameters = ToolDefinition::delegate();
    repairs.extend(argument_repair::repair(
        parameters.parameters(),
        &mut arguments,
    ));

    arguments
        .get("question")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|question| !question.is_empty())
        .map(str::to_string)
        .ok_or_else(|| "`question` must be a non-empty string".to_string())
}

/// Returns the result of a `delegate` call the child answered with
/// `answer`: the answer itself, cut at a character boundary to `max_bytes`
/// and then marked as cut, and marked as unfinished when the child's
/// output is `incomplete`, still cut short after its continuations.
fn answer_result(answer: &str, max_bytes: NonZeroUsize, incomplete: bool) -> String {
    let max_bytes = max_bytes.get();
    let unfinished = if incomplete {
        format!("\n{INCOMPLETE_ANSWER_NOTE}")
    } else {
        String::new()
    };
    if answer.len() <= max_bytes {
        return format!("{answer}{unfinished}");
    }
    let kept = &answer[..answer.floor_char_boundary(max_bytes)];
    let cut = AnswerCutNoteTemplate { max_bytes };

    format!("{kept}\n{cut}{unfinished}")
}

/// Returns the hint for a `delegate` call that the turn's own `limit`
/// refused or stopped: what the turn can still do, so the model does not
/// spend what is left on a search that would end the run.
fn turn_limit_hint(limit: LimitKind) -> &'static str {
    match limit {
        LimitKind::ModelRequests => MODEL_REQUESTS_HINT,
        LimitKind::ToolCalls => TOOL_CALLS_HINT,
        _ => TURN_LIMIT_HINT,
    }
}

/// Returns how a child that failed with `error` answered its call.
fn failure_outcome(error: &TurnError) -> DelegateOutcome {
    match error {
        TurnError::LimitReached { .. } | TurnError::BudgetRefused { .. } => {
            DelegateOutcome::LimitReached
        }
        TurnError::Model(ModelError::InvalidResponse) => DelegateOutcome::NoAnswer,
        _ => DelegateOutcome::Failed,
    }
}

/// Renders the error result of a `delegate` call that ended with `outcome`
/// for `reason`, with `hint` on what to do next, so the model can tell it
/// from an answer and continue.
fn failure_result(outcome: DelegateOutcome, reason: &str, hint: &str) -> String {
    json!({
        "error": schema_contract::bounded_diagnostic(reason),
        "hint": hint,
        "status": outcome.as_str(),
    })
    .to_string()
}

#[cfg(test)]
#[path = "delegation_test.rs"]
mod tests;
