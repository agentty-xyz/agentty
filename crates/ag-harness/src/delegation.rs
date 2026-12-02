//! Experimental, opt-in delegation: a `delegate` tool whose call a read-only
//! child loop answers in the same runtime, so what the child reads stays out
//! of the delegating turn's context.

use std::future::Future;
use std::num::{NonZeroU32, NonZeroUsize};
use std::pin::Pin;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Instant;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::time;

use crate::argument_repair;
use crate::calibration::ContextCalibration;
use crate::catalog::{ModelId, Pricing};
use crate::context::ContextSummaryPolicy;
use crate::delegate_answer::{AnswerStatus, DelegateAnswer};
use crate::effect::Effects;
use crate::engine::{Engine, PriorRequests, TurnBash};
use crate::event::{DelegateToolActivity, EventSink, RunEventKind};
use crate::lifecycle::LifecycleId;
use crate::limit::{LimitKind, RunLimits};
use crate::model::{ModelError, ModelMessage, ModelRequest};
use crate::read::ReadTool;
use crate::request_option::OutputMode;
use crate::reservation::WriteJournal;
use crate::run::Usage;
use crate::schema_contract::{self, OutputSchema};
use crate::tool::{ArgumentRepair, ToolCall, ToolDefinition, ToolSet};
use crate::turn::{DelegateOutcome, ModelRequestActivity, ToolActivity, TurnError, TurnOptions};
use crate::usage::TurnUsage;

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
     change anything or ask questions back. Reply in the required JSON format: a short `summary`, \
     conclusion first, and the `locations` that support it, each a repository-relative `path`, a \
     one-based `line`, and a `quote` copied exactly from that one line. Every quote is checked \
     against its file, so cite only lines you have read, and quote a meaningful part of the line: \
     a quote with fewer than 8 non-whitespace characters never counts. Take the line number from \
     a `search` hit, or count it from the `start_line` of a file read. If you cannot find the \
     answer, set `found` to false, leave `locations` empty, and name what you checked in the \
     summary.";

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
/// short at its output limit before it finished its answer.
const CUT_SHORT: &str = "the helper's response hit the output limit before it finished an answer";

/// Turns on the experimental `delegate` tool for one run or turn, with the
/// bounds of each child it starts.
///
/// A turn with a delegation offers `delegate` after the tools of its
/// [`ToolSet`]; without one, as by default, it offers no such tool. The
/// model calls the tool with a `question`, and the harness answers the call
/// with a child loop in the same process: the turn's model, or the model
/// the harness names for children (see
/// [`crate::HarnessBuilder::delegate_model_selector`]), a short task
/// prompt of its own and the question, none of the turn's history or
/// instructions and no repository instruction files, and only the built-in
/// `read` tool on the turn's repository and comparison base. The child
/// cannot write, run commands, ask for approval, or delegate again, and it
/// is not recorded in the session.
///
/// The child answers with a summary and the locations that support it,
/// each a path in the worktree, a line, and text quoted from that line.
/// The harness reads every cited line as the `read` tool would and compares
/// it with the quote after trimming surrounding whitespace: the quote must
/// have at least 8 non-whitespace bytes and be the line or a part of it. A
/// quote found within five lines of the cited one verifies too, and the
/// result then names the line that holds it. A child whose answer fails
/// gets one correction that says why each location failed, never what its
/// file holds, and answers again within its request cap. The call's result
/// is JSON of at most [`Self::max_answer_bytes`] with a `status`, the
/// `summary`, and the `locations`: `verified` when the answer cites at
/// least one location and all match, `not_found` when the child says it
/// found nothing and cites nothing, and `unverified` otherwise, with each
/// location that did not match marked `"verified": false`. A child that
/// answers its correction by withdrawing what it cited keeps its first
/// answer, unverified. The checks are not tool calls and count toward no
/// limit.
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

    /// Bounds the UTF-8 bytes of the JSON result the delegating model
    /// receives for a child's answer. A longer result first drops locations
    /// from the end, counted in its `omitted_locations`, and then cuts the
    /// summary at a character boundary; it stays valid JSON, so a cap below
    /// its fixed fields, a few hundred bytes, is exceeded by them. A child's
    /// `read` results never reach the delegating turn, so this is the only
    /// bound on what one call adds to its context.
    #[must_use]
    pub fn with_max_answer_bytes(mut self, bytes: NonZeroUsize) -> Self {
        self.max_answer_bytes = bytes;

        self
    }

    /// Bounds the model requests one child may send, counting re-sent
    /// requests and those of its correction. A child that reaches the cap
    /// stops without an answer, or, during its correction, with its first
    /// answer unverified.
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

/// Warning that the model a host named for delegated children
/// ([`crate::HarnessBuilder::delegate_model_selector`]) was dropped when
/// [`crate::Session::switch_model`] selected a model whose server does not
/// answer it, so children run on the session's model, at its prices.
#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[non_exhaustive]
pub struct DelegateModelWarning {
    /// What was dropped and where children run now.
    pub message: String,
    /// Catalog identifier of the dropped model.
    pub model: ModelId,
}

impl DelegateModelWarning {
    /// Returns the warning that the named `model` was dropped.
    pub(crate) fn dropped(model: ModelId) -> Self {
        Self {
            message: format!(
                "delegate model `{model}` was dropped: it does not qualify for the session's new \
                 model, by its provider, endpoint, or prices, so delegated children now run on \
                 the session's model"
            ),
            model,
        }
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
    /// Engine of the delegating turn, whose budget and repository the
    /// child shares, with its model unless the harness names another.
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

/// What one loop of a child returned: its final output with the messages
/// of its conversation, or why it stopped.
type Finished = Result<(Value, Vec<ModelMessage>), TurnError>;

/// The child of one `delegate` call, ready to run.
struct Child {
    /// Options of the child's loops.
    options: TurnOptions,
    /// Reads the lines the child's answer cites.
    reader: ReadTool,
    /// The child's first request.
    request: ModelRequest,
    /// Schema of the child's answer.
    schema: OutputSchema,
}

/// How a `delegate` call was answered.
struct Answered {
    /// Corrections the child was asked for.
    corrections: u32,
    /// Whether the child answered that it found nothing.
    not_found: bool,
    outcome: DelegateOutcome,
    /// Result the delegating model receives.
    result: String,
    /// Tool calls the child's model requested.
    tool_calls: usize,
    /// Whether the harness verified the child's answer.
    verified: bool,
}

impl Answered {
    /// Describes a call that ended with `outcome` and no answer, for
    /// `reason`, with `hint` on what to do next, after the child's model
    /// requested `tool_calls` tool calls.
    fn without_answer(
        outcome: DelegateOutcome,
        reason: &str,
        hint: &str,
        tool_calls: usize,
    ) -> Self {
        Self {
            corrections: 0,
            not_found: false,
            outcome,
            result: failure_result(outcome, reason, hint),
            tool_calls,
            verified: false,
        }
    }
}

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
            let answered = match self.child() {
                Ok(child) => self.run_child(child).await,
                Err((outcome, reason, hint)) => Answered::without_answer(outcome, &reason, hint, 0),
            };
            let activity = ToolActivity::Delegate {
                corrections: answered.corrections,
                duration: started_at.elapsed(),
                model_requests: self.work.next_request_index - first_request,
                not_found: answered.not_found,
                outcome: answered.outcome,
                tool_calls: answered.tool_calls,
                verified: answered.verified,
            };

            (answered.result, activity)
        })
    }

    /// Returns the call's child: its first request, the task prompt and the
    /// call's question, and its options, which answer in the delegated
    /// answer's schema with only the built-in `read` on the turn's
    /// comparison base, within what the turn's limits leave and the
    /// delegation's request cap.
    ///
    /// # Errors
    /// Returns the outcome, reason, and hint of a call no child can answer:
    /// one without a question, in a turn whose limits leave a child
    /// nothing, on a model that rejects the answer's schema, or without a
    /// repository.
    fn child(&mut self) -> Result<Child, Refusal> {
        let question = question(self.call, self.repairs).map_err(|reason| {
            (
                DelegateOutcome::InvalidArguments,
                reason,
                INVALID_ARGUMENTS_HINT,
            )
        })?;
        let parent = self.engine.options;
        let limits = self
            .child_limits(self.delegation.max_model_requests)
            .map_err(|limit| {
                (
                    DelegateOutcome::LimitReached,
                    format!(
                        "this call did not run: the run's {limit} limit leaves a helper nothing"
                    ),
                    turn_limit_hint(limit),
                )
            })?;
        let (schema, reader) = self
            .answer_contract()
            .map_err(|reason| (DelegateOutcome::Failed, reason, UNANSWERED_HINT))?;
        let mut options = TurnOptions::from_output(schema.clone())
            .with_tools(ToolSet::empty().with_read())
            .with_limits(limits);
        // The turn's generation settings were chosen for its own model, so
        // a child on a named model keeps that model's defaults.
        if self.engine.delegate_model.is_none() {
            options = options.with_generation(parent.generation());
        }
        if let Some(base) = parent.comparison_base() {
            options = options.with_comparison_base(base.clone());
        }
        let history = vec![ModelMessage::System(CHILD_PROMPT.to_string())];
        let request = ModelRequest::with_history(history, question, schema.clone())
            .with_generation(options.generation());

        Ok(Child {
            options,
            reader,
            request,
            schema,
        })
    }

    /// Returns the schema a child answers in and the reader that checks the
    /// lines its answer cites, which reads the turn's worktree as its
    /// `read` tool does.
    ///
    /// # Errors
    /// Returns why no child can answer: the child's model rejects the
    /// schema, or the turn has no repository.
    fn answer_contract(&self) -> Result<(OutputSchema, ReadTool), String> {
        let schema = schema_contract::delegate_answer_schema()
            .as_ref()
            .map_err(ToString::to_string)?
            .clone();
        let model = self
            .engine
            .delegate_model
            .map_or(self.engine.model, |named| &named.model);
        OutputMode::Json(schema.clone())
            .check_model(model.as_ref())
            .map_err(|error| error.to_string())?;
        let repository = self
            .engine
            .repository
            .ok_or_else(|| TurnError::RepositoryRequired.to_string())?;
        let reader = ReadTool::with_git(
            Arc::clone(self.engine.file_system),
            repository.root().to_path_buf(),
            repository.git_executable().to_path_buf(),
            None,
        );

        Ok((schema, reader))
    }

    /// Returns the limits of a child started now that may send at most
    /// `max_requests` model requests: what the turn's limits leave after
    /// its requests and tool calls so far, its children's among them, less
    /// the request and tool call kept back for the turn.
    ///
    /// # Errors
    /// Returns the turn's limit that leaves a child nothing.
    fn child_limits(&self, max_requests: NonZeroU32) -> Result<RunLimits, LimitKind> {
        self.engine.options.limits().delegated(
            max_requests,
            self.work.next_request_index,
            self.work.used_tokens(),
            self.requested_tool_calls
                .saturating_add(self.work.tool_calls),
        )
    }

    /// Returns the limits of the correction of a child whose first request
    /// took the index `first_request`: what its request cap and the turn's
    /// limits still leave, or `None` when they leave it no request.
    fn correction_limits(&self, first_request: u64) -> Option<RunLimits> {
        let sent = self.work.next_request_index - first_request;
        let left = u64::from(self.delegation.max_model_requests.get()).saturating_sub(sent);
        let left = u32::try_from(left).ok().and_then(NonZeroU32::new)?;

        self.child_limits(left).ok()
    }

    /// Runs `child` and returns how the call was answered. An answer whose
    /// locations do not all match the worktree is sent back to the child
    /// once, in a second loop that continues its conversation with what
    /// the harness found, while the delegation's request cap and the
    /// turn's limits leave that loop a request; the answer that stands is
    /// the corrected one, or the first when the correction gives none.
    /// Invalid output is the loop's own to correct and uses none of this.
    async fn run_child(&mut self, child: Child) -> Answered {
        let Child {
            options,
            reader,
            request,
            schema,
        } = child;
        let first_request = self.work.next_request_index;
        let (finished, mut tool_calls) = self.run_loop(request, &options).await;
        let (output, messages) = match finished {
            Ok(finished) => finished,
            Err(error) => {
                let outcome = failure_outcome(&error);
                // The turn's own limit, not the delegation's cap, stopped
                // the child when it leaves another child nothing either.
                let hint = match &error {
                    TurnError::BudgetRefused { limit } => turn_limit_hint(*limit),
                    TurnError::LimitReached { .. } => self
                        .child_limits(self.delegation.max_model_requests)
                        .err()
                        .map_or(UNANSWERED_HINT, turn_limit_hint),
                    _ => UNANSWERED_HINT,
                };

                return Answered::without_answer(outcome, &error.to_string(), hint, tool_calls);
            }
        };
        // Output still cut short at the output limit is no answer.
        let Some(mut answer) = DelegateAnswer::parse(output) else {
            let outcome = DelegateOutcome::NoAnswer;

            return Answered::without_answer(outcome, CUT_SHORT, UNANSWERED_HINT, tool_calls);
        };
        let mut verification = answer.verify(&reader).await;
        let mut corrections = 0;
        if verification.status() == AnswerStatus::Unverified
            && let Some(limits) = self.correction_limits(first_request)
        {
            corrections = 1;
            let feedback = answer.correction(&verification);
            let request = ModelRequest::with_history(messages, feedback, schema)
                .with_generation(options.generation());
            let (finished, corrected_tool_calls) =
                self.run_loop(request, &options.with_limits(limits)).await;
            tool_calls = tool_calls.saturating_add(corrected_tool_calls);
            // A correction that fails or gives no answer leaves the first
            // answer, unverified.
            if let Some(corrected) = finished
                .ok()
                .and_then(|(output, _)| DelegateAnswer::parse(output))
            {
                let corrected_verification = corrected.verify(&reader).await;
                // A child that withdraws what it cited instead of
                // supporting it keeps its first answer, unverified.
                if !answer.withdrawn_by(&corrected_verification) {
                    verification = corrected_verification;
                    answer = corrected;
                }
            }
        }
        let status = verification.status();

        Answered {
            corrections,
            not_found: status == AnswerStatus::NotFound,
            outcome: DelegateOutcome::Answered,
            result: answer.to_result(&verification, self.delegation.max_answer_bytes),
            tool_calls,
            verified: status == AnswerStatus::Verified,
        }
    }

    /// Runs one loop of the child from `request` under `options` and
    /// returns what it finished with and the tool calls its model
    /// requested. The loop's request indexes continue the turn's.
    async fn run_loop(
        &mut self,
        request: ModelRequest,
        options: &TurnOptions,
    ) -> (Finished, usize) {
        let parent = self.engine;
        // The child's requests carry another prompt and tool set than the
        // turn's, so on the turn's model they calibrate estimates of their
        // own, not the turn's.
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
            delegate_model: None,
            delegate_warning: None,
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
        // A model the host named for children answers in place of the
        // turn's, with a calibration its children share.
        let child = match parent.delegate_model {
            Some(named) => named.answering(child),
            None => child,
        };
        let (next_request_index, report, finished) =
            match child.run(request, self.turn_id, None).await {
                Ok(finished) => {
                    let (output, report) = finished.outcome.into_parts();

                    (
                        finished.next_request_index,
                        Some(report),
                        Ok((output, finished.messages)),
                    )
                }
                Err(failure) => (
                    failure.next_request_index,
                    failure.report.map(|report| *report),
                    Err(failure.error),
                ),
            };
        // A loop that failed before its first request reports no index.
        self.work.next_request_index = self.work.next_request_index.max(next_request_index);
        let tool_calls = report.map_or(0, |report| report.tool_calls().len());
        self.work.tool_calls = self.work.tool_calls.saturating_add(tool_calls);

        (finished, tool_calls)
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
