//! Headless session runs: `agentty run` drives one session, on the native
//! harness or on an agent CLI backend, through the session API, without a
//! terminal, until it settles.
//!
//! The run takes the place of the terminal loop: it reduces app events and
//! session commands and refreshes sessions on a tick exactly as the terminal
//! does, so the session takes the interactive path through the Run Worker,
//! the agent runtime, and its backend, and stays in the database for the
//! terminal to open afterwards.

use std::collections::BTreeSet;
use std::fmt::Display;
use std::io::Write;
use std::num::NonZeroU64;
use std::time::{Duration, Instant};

use ag_contracts::{
    Delegation, ReasoningLevel, SandboxEscapeRequest, SandboxEscapeScope, TranscriptTurn,
    TranscriptTurnStatus,
};
use ag_protocol::QuestionItem;
use ag_session::{
    AnswerQuestionsRequest, CreateSessionMode, CreateSessionRequest, QuestionAnswer, Session,
    SessionFocusedReview, SessionId, SessionMessage, SessionMessageKind, SessionService,
    SessionSettingsChange, SessionStatus,
};
use ag_worker::HarnessCostCap;
use serde::Serialize;
use serde_json::Value;

use crate::app::{App, AppError, is_graph_lease_kind};
use crate::domain::agent::{AgentKind, AgentSelection};
use crate::infra::db::{SessionOperationRow, SessionUsageRow, StalledOperationRow};

/// How often a waiting run refreshes sessions, as the terminal's frame tick
/// does, so it never depends on an event arriving.
const REFRESH_INTERVAL: Duration = Duration::from_millis(250);

/// How long the run must watch a stalled operation's heartbeat stay
/// unchanged before it stops waiting for it: four heartbeat intervals, so a
/// worker that resumes after the machine slept or the clock jumped reports
/// first.
const STALL_CONFIRMATION: Duration = ag_worker::HEARTBEAT_INTERVAL.saturating_mul(4);

/// Harness failure kinds that stop a turn before it could finish rather
/// than because it went wrong: a run limit, the context window, a repetition
/// guard, or a cancellation. A failure names its kind before any `:`.
const INCOMPLETE_FAILURES: [&str; 4] = [
    "budget_exhausted",
    "cancelled",
    "context_overflow",
    "repetition",
];

/// Failure of a harness turn whose request the cost cap refused.
const COST_CAP_FAILURE: &str = "budget_exhausted:cost";

/// Start of the notice a CLI backend's turn leaves when it was stopped
/// before it finished rather than because it went wrong.
const STOPPED_NOTICE_PREFIX: &str = "[Stopped]";

/// Failure of a send that started no turn and left no notice saying why.
const NO_TURN_FAILURE: &str = "The message started no turn";

/// Micro-USD in one US dollar.
const MICRO_USD_PER_USD: u64 = 1_000_000;

/// Most decimal places of a dollar amount, one per micro-USD digit.
const USD_DECIMAL_PLACES: usize = 6;

/// What one headless run sends to its session.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct HeadlessRequest {
    /// Backend the session runs on: the native harness or an agent CLI.
    pub agent: AgentKind,
    /// How the run answers clarification questions.
    pub answer_questions: QuestionPolicy,
    /// Cap on the cost of the run's harness model requests, the same one
    /// the app's Harness workers draw from; `None` leaves the run uncapped.
    pub cost_cap: Option<HarnessCostCap>,
    /// Whether the session's turns offer the experimental `delegate` tool,
    /// which only the native harness runs.
    pub delegation: Delegation,
    /// Reasoning level of the session's turns; `None` keeps the project's.
    pub effort: Option<ReasoningLevel>,
    /// Messages sent one after another once the previous turn reached
    /// review.
    pub follow_ups: Vec<String>,
    /// Id of a model `agent` offers, such as `muse-spark-1.3`.
    pub model: String,
    /// First message of the session.
    pub prompt: String,
}

/// How a headless run answers the session's clarification questions.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, clap::ValueEnum)]
pub enum QuestionPolicy {
    /// Answers every question with its first option, which the model
    /// lists as its recommendation, when each question offers one. Only
    /// the question that asks to run a command outside the sandbox is
    /// answered with its declining option instead; it stops the run when
    /// it has none or asks again for a command the run declined.
    First,
    /// Stops at the first question.
    #[default]
    Fail,
}

/// How a headless run ended.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum HeadlessOutcome {
    /// Every turn completed and the session waits in review.
    Review,
    /// A turn failed, or its operation stopped reporting and the run
    /// stopped waiting for it.
    Failed,
    /// A turn was cut off before it finished, such as by a run limit or the
    /// context window.
    Incomplete,
    /// The session asked questions the run could not answer.
    Question,
    /// The run's cost cap refused a model request, which ended its work.
    CostCap,
}

impl HeadlessOutcome {
    /// Returns the process exit code of this outcome. Codes 1 and 2 stay
    /// with errors that end the run before its session settles and with
    /// invalid arguments.
    pub fn exit_code(self) -> u8 {
        match self {
            Self::Review => 0,
            Self::Failed => 3,
            Self::Incomplete => 4,
            Self::Question => 5,
            Self::CostCap => 6,
        }
    }

    /// Returns the outcome of the turns a send started, from the last one,
    /// or [`Self::Failed`] when the send started none. A turn the cost cap
    /// stopped ends at [`Self::CostCap`]; a request the cap refused outside
    /// the turn, such as its review's, leaves the turn's own outcome.
    fn of_turns(turns: &[TranscriptTurn]) -> Self {
        let Some(turn) = turns.last() else {
            return Self::Failed;
        };

        match (turn.status, turn.failure.as_deref()) {
            (TranscriptTurnStatus::Completed, _) => Self::Review,
            (TranscriptTurnStatus::Interrupted, _) => Self::Incomplete,
            (TranscriptTurnStatus::Failed, Some(COST_CAP_FAILURE)) => Self::CostCap,
            (TranscriptTurnStatus::Failed, Some(failure))
                if INCOMPLETE_FAILURES.contains(&failure_kind(failure)) =>
            {
                Self::Incomplete
            }
            (TranscriptTurnStatus::Failed, _) => Self::Failed,
        }
    }

    /// Returns the outcome of the last turn among the transcript `messages`
    /// a send added, with the notice that explains a failure. Every backend
    /// records these messages, so this serves agent CLI backends, which keep
    /// no harness turns.
    ///
    /// The last turn starts after the last prompt, the user's or one Agentty
    /// generated, such as a turn applying review suggestions. It failed, or
    /// was cut off when it was stopped, only when it left its backend's
    /// error as a notice; otherwise it reached review, also when it gave no
    /// answer text. A send that started no turn failed with the notice saying
    /// why, or with [`NO_TURN_FAILURE`] when it left none.
    fn of_messages(messages: &[&SessionMessage]) -> (Self, Option<String>) {
        let mut notices = messages
            .iter()
            .enumerate()
            .filter(|(_, message)| message.kind == SessionMessageKind::WorkflowNotice)
            .map(|(index, message)| (index, message.content.trim()));
        let Some(prompt) = messages
            .iter()
            .rposition(|message| message.kind.is_prompt())
        else {
            let failure = notices
                .next_back()
                .map_or(NO_TURN_FAILURE, |(_, notice)| notice);

            return (Self::Failed, Some(failure.to_string()));
        };
        let Some((_, error)) =
            notices.find(|(index, notice)| *index > prompt && is_turn_error(notice))
        else {
            return (Self::Review, None);
        };
        let outcome = if error.starts_with(STOPPED_NOTICE_PREFIX) {
            Self::Incomplete
        } else {
            Self::Failed
        };

        (outcome, Some(error.to_string()))
    }
}

/// Returns whether the trimmed workflow `notice` is the error a turn's
/// backend ended with, which the transcript keeps as the backend wrote it.
/// Every other notice of a turn, such as its commit, starts with the
/// bracketed label of its [`ag_session::TranscriptNotice`]; among backend
/// errors only a stopped turn's starts with a bracket.
fn is_turn_error(notice: &str) -> bool {
    !notice.starts_with('[') || notice.starts_with(STOPPED_NOTICE_PREFIX)
}

/// Summary of a settled headless run, which `--json-out` writes.
#[derive(Clone, Debug, Serialize)]
pub struct HeadlessReport {
    /// Backend the session ran on, such as `harness` or `claude`.
    pub agent: String,
    /// The session's latest answer, if it answered.
    pub answer: Option<String>,
    /// Estimated charge of the session's model work.
    pub cost: CostSummary,
    /// Calls of the experimental `delegate` tool in the reported harness
    /// turns, failed ones included, in order; empty without delegation and on
    /// an agent CLI backend.
    pub delegate_calls: Vec<DelegateCallSummary>,
    /// Whether the run's turns offered the experimental `delegate` tool.
    pub delegation: DelegationSummary,
    /// What the session changed against its base branch.
    pub diff: DiffStat,
    /// Process exit code of `outcome`.
    pub exit_code: u8,
    /// Failure kind of the last harness turn, the notice explaining why an
    /// agent CLI's turn did not answer or why a message started no turn, or
    /// the operation that stopped reporting and how long it was silent.
    pub failure: Option<String>,
    /// The focused review the project ran on the session's changes, when
    /// one finished.
    pub focused_review: Option<FocusedReviewSummary>,
    /// Model id the session ran.
    pub model: String,
    /// How the run ended.
    pub outcome: HeadlessOutcome,
    /// Questions the session still asks.
    pub questions: Vec<QuestionItem>,
    /// Tool calls the harness answered with an error instead of running, in
    /// order, as each turn's report records them; empty on an agent CLI
    /// backend.
    pub rejected_tool_calls: Vec<Value>,
    /// Tool calls whose arguments the harness repaired before the tool read
    /// them, in order, as `{"repairs": [...], "tool": ...}` with the kinds
    /// of repair each turn's report records; a repaired call the tool still
    /// rejected is also in `rejected_tool_calls`. Empty on an agent CLI
    /// backend.
    pub repaired_tool_calls: Vec<Value>,
    /// Model requests of the session's harness turns, in order, including
    /// those of a turn that failed but not of one stopped while it ran;
    /// empty on an agent CLI backend.
    pub requests: Vec<RequestSummary>,
    /// Session identifier, which the terminal opens.
    pub session_id: String,
    /// Tokens of the session's model work, utilities included.
    pub tokens: TokenSummary,
    /// Model responses of the session's harness turns that the provider
    /// cut off at their output limit inside a tool call, so none of their
    /// calls ran, as each turn's report records them; `0` on an agent CLI
    /// backend. Calls with malformed arguments are not counted here: they
    /// are in `rejected_tool_calls`.
    pub truncated_tool_call_responses: u64,
    /// Tokens and cost of the model requests in `requests`, for the
    /// session's own model requests alone and together with those of its
    /// delegated children.
    pub turn_usage: TurnUsageSummary,
    /// Every harness turn of the session, in order; empty on an agent CLI
    /// backend.
    pub turns: Vec<TurnSummary>,
    /// Milliseconds from the first message until the session settled.
    pub wall_ms: u64,
}

/// Outcome of the focused review of a session's changes.
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum FocusedReviewSummary {
    /// The review's Markdown.
    Ready(String),
    /// Why the review could not be produced.
    Failed(String),
}

impl From<SessionFocusedReview> for FocusedReviewSummary {
    fn from(review: SessionFocusedReview) -> Self {
        match review {
            SessionFocusedReview::Ready { text } => Self::Ready(text),
            SessionFocusedReview::Failed { message } => Self::Failed(message),
        }
    }
}

/// Estimated charge of a session's model work, in millionths of a US
/// dollar.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Serialize)]
pub struct CostSummary {
    /// API price of the work a subscription plan paid for.
    pub api_equivalent_micro_usd: Option<u64>,
    /// Cost cap the run's harness model requests drew from, or `None` for
    /// a run without one.
    pub cap_micro_usd: Option<u64>,
    /// Charge of the metered work, or `None` when nothing was priced.
    pub charge_micro_usd: Option<u64>,
    /// Whether the figures are lower bounds because some usage went
    /// unreported: a request counted in `unreported_requests`, a discarded
    /// response without usage, such as one cut off inside its stream, or
    /// work recorded before usage was detailed. Work that had no price does
    /// not set it; `charge_micro_usd` is `None` when nothing was priced.
    pub incomplete: bool,
    /// Model requests whose backend reported no input or output tokens for
    /// their answer. Each counts once, and a discarded response without
    /// usage adds none. Their charge is unknown, not zero, and is in no
    /// figure.
    pub unreported_requests: u64,
    /// Whether a figure is an upper bound because some cache reads were
    /// priced at the input price.
    pub upper_bound: bool,
}

/// Size of a session's changes against its base branch.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Serialize)]
pub struct DiffStat {
    /// Lines added.
    pub added_lines: u64,
    /// Lines removed.
    pub deleted_lines: u64,
    /// Files changed.
    pub files: usize,
}

/// Whether a run's turns offered the experimental `delegate` tool, as the
/// run asked.
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct DelegationSummary {
    /// `off`, or `on` when the turns offered the tool.
    pub mode: &'static str,
    /// Model the run named to answer delegated questions; `None` when they
    /// went to the session's model, and without delegation.
    pub model: Option<String>,
}

impl From<&Delegation> for DelegationSummary {
    fn from(delegation: &Delegation) -> Self {
        Self {
            mode: if delegation.is_on() { "on" } else { "off" },
            model: delegation.model().map(str::to_string),
        }
    }
}

/// One call of the experimental `delegate` tool in a completed turn.
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct DelegateCallSummary {
    /// Corrections the child was asked for after its answer's quotes did
    /// not all match the worktree.
    pub corrections: u64,
    /// Model requests the child sent.
    pub model_requests: u64,
    /// How the call was answered: `verified`, `unverified`, or `not_found`
    /// for an answer, and otherwise why there was none, such as
    /// `limit_reached`, `no_answer`, `failed`, or `invalid_arguments`.
    pub status: String,
    /// Tool calls the child's model requested.
    pub tool_calls: u64,
}

impl DelegateCallSummary {
    /// Summarizes the recorded `Delegate` tool activity `fields`.
    fn of(fields: &Value) -> Self {
        let outcome = fields["outcome"].as_str().unwrap_or_default();
        let check = [("verified", "verified"), ("not_found", "not_found")]
            .into_iter()
            .find_map(|(field, status)| (fields[field] == true).then_some(status))
            .unwrap_or("unverified");
        let status = if outcome == "answered" {
            check
        } else {
            outcome
        };

        Self {
            corrections: fields["corrections"].as_u64().unwrap_or_default(),
            model_requests: fields["model_requests"].as_u64().unwrap_or_default(),
            status: status.to_string(),
            tool_calls: fields["tool_calls"].as_u64().unwrap_or_default(),
        }
    }
}

/// Tokens and cost of the model requests of the reported harness turns,
/// failed ones included, which leave out utility work such as titles and
/// reviews.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Serialize)]
pub struct TurnUsageSummary {
    /// The session's own model requests, without those of delegated
    /// children.
    pub lead: RequestTotals,
    /// Every model request, those of delegated children included.
    pub total: RequestTotals,
}

/// Tokens and cost of a group of model requests, as the harness recorded
/// them for each request.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Serialize)]
pub struct RequestTotals {
    /// Price of the requests in millionths of a US dollar, at the prices of
    /// the model that answered each; `None` when the harness priced none of
    /// them or left one unpriced.
    pub cost_micro_usd: Option<u64>,
    /// Number of requests.
    pub requests: u64,
    /// Tokens of the requests.
    pub tokens: TokenSummary,
}

impl RequestTotals {
    /// Sums the recorded model `requests`, counting the responses a request
    /// discarded and sent again.
    fn of(requests: &[&Value]) -> Self {
        let usages = requests
            .iter()
            .flat_map(|request| {
                let completion = &request["completion"];
                let discarded = completion["discarded_usage"].as_array();

                discarded
                    .into_iter()
                    .flatten()
                    .chain([&completion["usage"]])
            })
            .filter(|usage| usage.is_object())
            .collect::<Vec<_>>();
        // A detail is known only when some usage was recorded and every
        // recorded usage holds it.
        let count = |field: &str| {
            usages
                .iter()
                .map(|usage| usage[field].as_u64())
                .sum::<Option<u64>>()
                .filter(|_| !usages.is_empty())
        };
        let cost = requests
            .iter()
            .map(|request| request["cost"]["micro_usd"].as_u64())
            .sum::<Option<u64>>();

        Self {
            cost_micro_usd: cost.filter(|_| !requests.is_empty()),
            requests: u64::try_from(requests.len()).unwrap_or(u64::MAX),
            tokens: TokenSummary {
                cache_read: count("cache_hit"),
                cache_write: count("cache_write"),
                input: usages
                    .iter()
                    .filter_map(|usage| usage["input"].as_u64())
                    .sum(),
                output: usages
                    .iter()
                    .filter_map(|usage| usage["output"].as_u64())
                    .sum(),
                reasoning: count("reasoning"),
            },
        }
    }
}

/// One model request of a harness turn, as the turn's report records it. A
/// figure the report does not hold is `None`, never zero.
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct RequestSummary {
    /// Times the request was sent until its response, the first included:
    /// `1` when it was not retried. A retry after a connection failure or a
    /// rate limit counts as one after a discarded response does.
    pub attempts: Option<u64>,
    /// Price of the request's reported usage in millionths of a US dollar,
    /// discarded responses included; `None` when the harness priced
    /// nothing. It is a lower bound while `unreported_responses` is not
    /// zero.
    pub cost_micro_usd: Option<u64>,
    /// Where the prices of `cost_micro_usd` came from: `built_in`, `host`,
    /// or `endpoint` for an amount the endpoint reported it charged.
    pub cost_pricing: Option<String>,
    /// Whether a delegated child sent the request, rather than the
    /// session's own conversation.
    pub delegated: bool,
    /// Each response to the request that was discarded, in order: one that
    /// failed inside its stream and was sent again, and one whose stream
    /// was cut off after its output started. `tokens` counts none of them.
    pub discarded_responses: Vec<DiscardedResponseSummary>,
    /// Milliseconds the provider request took.
    pub duration_ms: Option<u64>,
    /// Why the provider stopped generating, such as `stop`, `tool_calls`,
    /// or `length`; `None` when the request returned no completion.
    pub finish_reason: Option<String>,
    /// Catalog id of the model the request was sent to, such as a summary
    /// model's or the model named to answer delegated questions.
    pub model: Option<String>,
    /// Work the request served, such as `Turn` or `ContextSummary`.
    pub purpose: Option<String>,
    /// Whether the harness rejected the output and asked again.
    pub rejected_output: bool,
    /// Model the provider reported it answered with.
    pub response_model: Option<String>,
    /// What the response carried, such as `ToolCall` or `Output`.
    pub response_type: Option<String>,
    /// Milliseconds the request waited between its attempts in total, on
    /// rate-limit resets and retry backoff; part of `duration_ms`.
    pub retry_wait_ms: Option<u64>,
    /// Milliseconds from sending the attempt that answered until its
    /// response started streaming text, reasoning, or a tool call; `None`
    /// for a response that did not stream.
    pub time_to_first_output_ms: Option<u64>,
    /// Tokens the provider reported for the request's response.
    pub tokens: RequestTokens,
    /// Responses to the request, its own and the discarded ones, that
    /// reported no input or output tokens: their tokens and charge are
    /// unknown, and `cost_micro_usd` leaves them out. A request that ended
    /// without a response counts as one.
    pub unreported_responses: u64,
}

impl RequestSummary {
    /// Reads one entry of a harness turn report's `model_requests`.
    fn of(request: &Value) -> Self {
        let completion = &request["completion"];
        let delivery = &completion["delivery"];
        let discarded = completion["discarded_usage"].as_array();
        let discarded_output_chars = &completion["discarded_output_chars"];
        let discarded_responses: Vec<_> = discarded
            .into_iter()
            .flatten()
            .enumerate()
            .map(|(index, usage)| DiscardedResponseSummary {
                output_chars: discarded_output_chars[index].as_u64(),
                tokens: RequestTokens::of(usage),
            })
            .collect();
        let tokens = RequestTokens::of(&completion["usage"]);
        // A request that failed without a response of its own records only
        // its discarded ones.
        let unanswered = completion["usage"].is_null()
            && completion["finish_reason"] == "error"
            && !discarded_responses.is_empty();
        let unreported_discarded = discarded_responses
            .iter()
            .filter(|response| response.tokens.is_unreported())
            .count();
        let unreported_responses = u64::try_from(unreported_discarded)
            .unwrap_or(u64::MAX)
            .saturating_add(u64::from(tokens.is_unreported() && !unanswered));

        Self {
            attempts: delivery["attempts"].as_u64(),
            cost_micro_usd: request["cost"]["micro_usd"].as_u64(),
            cost_pricing: text(&request["cost"]["pricing"]),
            delegated: is_delegated(request),
            discarded_responses,
            duration_ms: Self::milliseconds(&request["duration"]),
            finish_reason: text(&completion["finish_reason"]),
            model: text(&request["model"]),
            purpose: text(&request["purpose"]),
            rejected_output: request["rejected_output"].as_bool().unwrap_or_default(),
            response_model: text(&completion["response_model"]),
            response_type: text(&request["response_type"]),
            retry_wait_ms: Self::milliseconds(&delivery["retry_wait"]),
            time_to_first_output_ms: Self::milliseconds(&delivery["time_to_first_output"]),
            tokens,
            unreported_responses,
        }
    }

    /// Reads a duration a harness turn report records as whole
    /// milliseconds, or `None` when the report holds none.
    fn milliseconds(duration: &Value) -> Option<u64> {
        serde_json::from_value::<Duration>(duration.clone())
            .ok()
            .map(|duration| u64::try_from(duration.as_millis()).unwrap_or(u64::MAX))
    }
}

/// One discarded response to a model request: what its provider reported
/// for it, and how much it had streamed. Every count is `None` for a
/// response that reported no usage, whose tokens are unknown.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Serialize)]
pub struct DiscardedResponseSummary {
    /// Characters of text, reasoning, and tool-call arguments the response
    /// had streamed when it was discarded; `None` when the harness did not
    /// count them. It sizes the output the provider generated at least and
    /// is no token count.
    pub output_chars: Option<u64>,
    /// Tokens the provider reported for the response.
    #[serde(flatten)]
    pub tokens: RequestTokens,
}

/// Tokens a provider reported for one response; a count it did not report
/// is `None`.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Serialize)]
pub struct RequestTokens {
    /// Input tokens served from the prompt cache, part of `input`.
    pub cache_read: Option<u64>,
    /// Input tokens written to the prompt cache, part of `input`.
    pub cache_write: Option<u64>,
    /// Input tokens, cache included.
    pub input: Option<u64>,
    /// Output tokens, reasoning included.
    pub output: Option<u64>,
    /// Reasoning tokens.
    pub reasoning: Option<u64>,
}

impl RequestTokens {
    /// Reads the usage a harness turn report records for one response.
    fn of(usage: &Value) -> Self {
        Self {
            cache_read: usage["cache_hit"].as_u64(),
            cache_write: usage["cache_write"].as_u64(),
            input: usage["input"].as_u64(),
            output: usage["output"].as_u64(),
            reasoning: usage["reasoning"].as_u64(),
        }
    }

    /// Returns whether the provider left out the input or output count, so
    /// the response's tokens and charge are unknown.
    fn is_unreported(&self) -> bool {
        self.input.is_none() || self.output.is_none()
    }
}

/// Tokens of a session's model work.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Serialize)]
pub struct TokenSummary {
    /// Input tokens served from the prompt cache, when reported.
    pub cache_read: Option<u64>,
    /// Input tokens written to the prompt cache, when reported.
    pub cache_write: Option<u64>,
    /// Input tokens, cache included.
    pub input: u64,
    /// Output tokens, reasoning included.
    pub output: u64,
    /// Reasoning tokens, when reported.
    pub reasoning: Option<u64>,
}

/// How one harness turn ended.
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct TurnSummary {
    /// Times the model request that failed the turn was sent, the first
    /// included; `None` when the turn did not fail on a model request or
    /// its record holds no count, as one stored before they were recorded.
    pub attempts: Option<u32>,
    /// Failure kind of a turn that did not complete, when recorded.
    pub failure: Option<String>,
    /// Milliseconds the model request that failed the turn waited between
    /// its attempts in total, where `attempts` is known.
    pub retry_wait_ms: Option<u64>,
    /// `completed`, `failed`, or `interrupted`.
    pub status: &'static str,
}

/// Runs `request` in a new session of the app's project, on the native
/// harness or the requested agent CLI, and streams its transcript to
/// `output` until every message settled or one fails, is cut off, asks a
/// question the run does not answer, or leaves an operation running that
/// stopped reporting. No turn is limited in time. Failed writes to `output`
/// are ignored, so a closed output never stops the session.
///
/// The request's delegation applies to the chat turns this process runs
/// and is not stored with the session; an agent CLI ignores it.
///
/// # Errors
/// Returns an error when the model is not one the agent offers now, or the
/// session cannot be created, messaged, read, or summarized.
pub async fn run(
    app: &mut App,
    request: HeadlessRequest,
    output: &mut dyn Write,
) -> Result<HeadlessReport, AppError> {
    let service = app.session_service();
    let context = app
        .drive_session_request(service.host_context())
        .await
        .map_err(workflow_error)?;
    let selection = agent_selection(&context.models, request.agent, &request.model)?;
    let mode = match request.agent {
        AgentKind::Harness => CreateSessionMode::Harness,
        AgentKind::Antigravity | AgentKind::Claude | AgentKind::Codex => CreateSessionMode::Regular,
    };
    // Checked before anything is created; the turn still decides whether
    // the model's provider, endpoint, and prices fit the session's model.
    if let Some(delegate_model) = request.delegation.model() {
        agent_selection(&context.models, AgentKind::Harness, delegate_model)
            .map_err(|error| AppError::Workflow(format!("`--delegate-model`: {error}")))?;
    }
    let session_id = app
        .drive_session_request(service.create_session(CreateSessionRequest {
            inherit_from_session_id: None,
            mode,
            project_id: context.project_id,
        }))
        .await
        .map_err(workflow_error)?;
    // Set before the first message starts the session's worker, which
    // reads it once.
    app.services
        .set_session_delegation(&session_id, request.delegation.clone());
    app.drive_session_request(service.update_session_settings(
        &session_id,
        SessionSettingsChange {
            agent: Some(selection.kind()),
            model: Some(selection.model()),
            reasoning_level: request.effort,
            response_style: None,
            speed_mode: None,
        },
    ))
    .await
    .map_err(workflow_error)?;

    let clock = app.services.clock();
    let started_at = clock.now_instant();
    let mut run = HeadlessRun {
        agent: request.agent,
        cost_cap: request.cost_cap.clone(),
        printed_position: -1,
        progress: None,
        service,
        session_id,
        settled_turns: 0,
        stall_guard: StallGuard::default(),
    };
    let (outcome, failure, session) = run.drive(app, &request, output).await?;
    let wall = clock.now_instant().saturating_duration_since(started_at);
    let report = run
        .report(app, outcome, failure, session, wall, request)
        .await;
    app.wait_for_background_cleanup_tasks().await;

    report
}

/// Reads a `--max-cost-usd` value into the cap the run's harness model
/// requests draw from: a US dollar amount above zero, written as digits
/// with at most six decimal places after a point, such as `5`, `0.25`,
/// `.5`, or `5.`.
///
/// # Errors
/// Returns why `value` is no such amount.
pub fn parse_max_cost_usd(value: &str) -> Result<HarnessCostCap, String> {
    let invalid = || {
        format!(
            "expected a US dollar amount above 0 with at most {USD_DECIMAL_PLACES} decimal \
             places, such as `5` or `0.25`; got `{value}`"
        )
    };
    let is_digits = |text: &str| text.bytes().all(|byte| byte.is_ascii_digit());
    let (whole, fraction) = value.split_once('.').unwrap_or((value, ""));
    if whole.len() + fraction.len() == 0
        || !is_digits(whole)
        || !is_digits(fraction)
        || fraction.len() > USD_DECIMAL_PLACES
    {
        return Err(invalid());
    }
    // The fraction padded to six digits counts micro-USD after the whole
    // dollars, so the digits together are the amount in micro-USD.
    let micro_usd = format!("{whole}{fraction:0<USD_DECIMAL_PLACES$}").parse::<u64>();

    micro_usd
        .ok()
        .and_then(NonZeroU64::new)
        .map(HarnessCostCap::new)
        .ok_or_else(invalid)
}

/// Selects the model `model_id` of `kind` among the agents and models the
/// host offers now, or names the models `kind` offers.
fn agent_selection(
    models: &[AgentSelection],
    kind: AgentKind,
    model_id: &str,
) -> Result<AgentSelection, AppError> {
    let kind_models = models
        .iter()
        .filter(|selection| selection.kind() == kind)
        .collect::<Vec<_>>();
    if let Some(selection) = kind_models
        .iter()
        .find(|selection| selection.model().as_str() == model_id)
    {
        return Ok(**selection);
    }
    let available = kind_models
        .iter()
        .map(|selection| selection.model().as_str())
        .collect::<Vec<_>>()
        .join(", ");
    let message = match kind.executable_name() {
        None => format!(
            "Model `{model_id}` is not an available harness model. Available: {available}. Set \
             the provider's key to make its models available."
        ),
        Some(executable) if kind_models.is_empty() => format!(
            "Agent `{kind}` is not available: its `{executable}` CLI was not found on `PATH`."
        ),
        Some(_) => {
            format!("Model `{model_id}` is not an available {kind} model. Available: {available}.")
        }
    };

    Err(AppError::Workflow(message))
}

/// Reports a session API or transcript failure as an application error.
fn workflow_error(error: impl Display) -> AppError {
    AppError::Workflow(error.to_string())
}

/// Reports that the run's session is gone, such as after another process
/// deleted it.
fn missing_session() -> AppError {
    AppError::Workflow("The headless session disappeared".to_string())
}

/// A running operation of the run's session that stopped reporting, which
/// the run stopped waiting for.
#[derive(Clone, Debug, Eq, PartialEq)]
struct Stall {
    /// Kind of the operation, such as `reply`.
    kind: String,
    operation_id: String,
    /// Seconds since the operation's last heartbeat, by the store's clock.
    silent_seconds: i64,
}

impl Stall {
    /// Returns how a send ended: as `sent` says, or failed with what stalled
    /// and for how long when the run stopped waiting for `stall`, which it
    /// also writes to `output`.
    fn outcome(
        stall: Option<&Self>,
        sent: (HeadlessOutcome, Option<String>),
        output: &mut dyn Write,
    ) -> (HeadlessOutcome, Option<String>) {
        let Some(stall) = stall else {
            return sent;
        };
        let failure = stall.failure();
        let _ = writeln!(output, "{failure}");

        (HeadlessOutcome::Failed, Some(failure))
    }

    /// Names the operation and how long it has been silent.
    fn failure(&self) -> String {
        format!(
            "Operation `{}` ({}) stalled: it is still marked running but reported no heartbeat \
             for {}m {}s, where one is due every {}s. The run stopped waiting for it.",
            self.kind,
            self.operation_id,
            self.silent_seconds / 60,
            self.silent_seconds % 60,
            ag_worker::HEARTBEAT_INTERVAL.as_secs()
        )
    }
}

/// Decides when a headless run stops waiting for an operation that stopped
/// reporting. It bounds silence only, never how long an operation runs.
///
/// The store lists an operation once its heartbeat is overdue by
/// `ag_worker::HEARTBEAT_STALL_WINDOW` on the clock that writes heartbeats.
/// A worker executing an operation reports on a timer while the turn waits
/// for a model response or a command, so a healthy turn is normally never
/// listed, however long it runs. That clock is the wall clock, which jumps
/// when the machine sleeps or the time is set, so a listed operation ends
/// the run only after the run itself watched the same heartbeat stay
/// unchanged for [`STALL_CONFIRMATION`] without interruption. A worker that
/// resumes after a sleep reports again within that time.
///
/// The heartbeat shares the operation's task, and a heartbeat that cannot
/// be written is only logged, so a turn can work without reporting. The
/// confirmation therefore also starts over whenever the session's
/// [`VisibleProgress`] changed: the run ends only when the heartbeat and
/// the session have both been silent.
#[derive(Default)]
struct StallGuard {
    watched: Option<WatchedOperation>,
}

impl StallGuard {
    /// Takes the store's `stalled` operations of the session and the
    /// session's `progress` at the monotonic `now`, and returns the
    /// operation the run stops waiting for, once its silence is confirmed.
    ///
    /// Graph leases are left out: no worker executes them, so they never
    /// report. A gap longer than a heartbeat interval since the previous
    /// observation means the run itself was paused or busy, and starts the
    /// confirmation over. The gap does not detect a sleeping machine, whose
    /// monotonic clock stops with it.
    fn observe(
        &mut self,
        stalled: &[StalledOperationRow],
        progress: VisibleProgress,
        now: Instant,
    ) -> Option<Stall> {
        let Some(operation) = stalled
            .iter()
            .find(|operation| !is_graph_lease_kind(&operation.kind))
        else {
            self.watched = None;

            return None;
        };
        let first_seen = self
            .watched
            .as_ref()
            .filter(|watched| {
                watched.operation_id == operation.id
                    && watched.heartbeat_at == operation.heartbeat_at
                    && watched.progress == progress
                    && now.saturating_duration_since(watched.last_seen)
                        <= ag_worker::HEARTBEAT_INTERVAL
            })
            .map_or(now, |watched| watched.first_seen);
        self.watched = Some(WatchedOperation {
            first_seen,
            heartbeat_at: operation.heartbeat_at,
            last_seen: now,
            operation_id: operation.id.clone(),
            progress,
        });

        (now.saturating_duration_since(first_seen) >= STALL_CONFIRMATION).then(|| Stall {
            kind: operation.kind.clone(),
            operation_id: operation.id.clone(),
            silent_seconds: operation.silent_seconds,
        })
    }
}

/// A stalled operation whose silence a [`StallGuard`] is confirming.
struct WatchedOperation {
    /// When the run first saw this heartbeat overdue, in this unbroken watch.
    first_seen: Instant,
    /// The overdue heartbeat; a newer one means the operation reports again.
    heartbeat_at: i64,
    /// When the run last saw this heartbeat overdue.
    last_seen: Instant,
    operation_id: String,
    /// What the session showed then; a change means its work goes on.
    progress: VisibleProgress,
}

/// What a session shows of its work, from what the run reads on every
/// pass: its status, its progress line, and its transcript and queues. A
/// working turn changes one of them as it thinks, calls tools, and answers.
#[derive(Clone, Debug, Eq, PartialEq)]
struct VisibleProgress {
    /// Position of the latest transcript message.
    last_message: Option<i64>,
    progress: Option<String>,
    queued: usize,
    status: SessionStatus,
}

impl VisibleProgress {
    /// Reads what `session` shows now.
    fn of(session: &Session) -> Self {
        Self {
            last_message: session.messages.last().map(|message| message.position),
            progress: session.progress.clone(),
            queued: session.queued_messages.len() + session.queued_actions.len(),
            status: session.status,
        }
    }
}

/// State of one headless run while it messages its session.
struct HeadlessRun {
    /// Backend the session runs on.
    agent: AgentKind,
    /// Cap the session's harness model requests draw from, if any.
    cost_cap: Option<HarnessCostCap>,
    /// Transcript position of the last message written to the output.
    printed_position: i64,
    /// Progress line last written to the output.
    progress: Option<String>,
    service: SessionService,
    session_id: SessionId,
    /// Harness turns that settled before the latest message.
    settled_turns: usize,
    /// Ends the wait for an operation that stopped reporting.
    stall_guard: StallGuard,
}

impl HeadlessRun {
    /// Sends the prompt and each follow-up, answering questions as the
    /// policy allows, and returns how the run ended, the failure that ended
    /// it, and the settled session.
    async fn drive(
        &mut self,
        app: &mut App,
        request: &HeadlessRequest,
        output: &mut dyn Write,
    ) -> Result<(HeadlessOutcome, Option<String>, Session), AppError> {
        let mut session = self.load(app).await?;
        let mut declined = BTreeSet::new();

        for message in std::iter::once(&request.prompt).chain(&request.follow_ups) {
            app.drive_session_request(self.service.send_message(&self.session_id, message))
                .await
                .map_err(workflow_error)?;
            loop {
                let (settled, stall) = self.settle(app, output).await?;
                let sent = self.send_outcome(app, &session, &settled).await?;
                let (outcome, failure) = Stall::outcome(stall.as_ref(), sent, output);
                self.write_cost_cap(outcome, output);
                session = settled;
                if outcome != HeadlessOutcome::Review {
                    return Ok((outcome, failure, session));
                }
                if session.status != SessionStatus::Question {
                    break;
                }
                write_questions(output, &session.questions);
                let Some(answers) =
                    automatic_answers(request.answer_questions, &session, &mut declined)
                else {
                    return Ok((HeadlessOutcome::Question, None, session));
                };
                app.drive_session_request(self.service.answer_questions(
                    &self.session_id,
                    AnswerQuestionsRequest {
                        answers,
                        attachments: Vec::new(),
                        graph_question_target: None,
                    },
                ))
                .await
                .map_err(workflow_error)?;
            }
        }

        Ok((HeadlessOutcome::Review, None, session))
    }

    /// Writes to `output` what the run's cost cap stopped at when it ended
    /// the send with `outcome`: the cap, what the harness model requests
    /// cost, and what the refused request was estimated at.
    fn write_cost_cap(&self, outcome: HeadlessOutcome, output: &mut dyn Write) {
        if let (HeadlessOutcome::CostCap, Some(cap)) = (outcome, &self.cost_cap) {
            let refused = cap
                .refused_estimate_micro_usd()
                .map_or_else(String::new, |estimate| {
                    format!(" The next request was estimated at ${}.", usd(estimate))
                });
            let _ = writeln!(
                output,
                "[Cost Cap] Stopped at the cost cap of ${}: the harness model requests cost ${} \
                 so far.{refused}",
                usd(cap.max_micro_usd()),
                usd(cap.spent_micro_usd())
            );
        }
    }

    /// Loads the session's current aggregate.
    async fn load(&self, app: &mut App) -> Result<Session, AppError> {
        app.drive_session_request(self.service.get_session(&self.session_id))
            .await
            .map_err(workflow_error)?
            .ok_or_else(missing_session)
    }

    /// Runs the app until the message just sent settled, along with the
    /// focused review, and the turns applying its suggestions, that the
    /// session's project runs after each turn, writing each new transcript
    /// message and progress line to `output`, and returns the settled
    /// session.
    ///
    /// The session worker's operations decide when a turn is over, since a
    /// turn that gave no answer and changed nothing leaves no transcript
    /// message. An operation that stays running without reporting, such as
    /// one whose end could not be recorded, would keep the run waiting
    /// forever, so the wait also ends, with the session as it is and the
    /// [`Stall`], once the [`StallGuard`] confirms one.
    async fn settle(
        &mut self,
        app: &mut App,
        output: &mut dyn Write,
    ) -> Result<(Session, Option<Stall>), AppError> {
        let _session_runtime_consumer = app.sessions.foreground_consumer();
        let mut refresh = tokio::time::interval(REFRESH_INTERVAL);

        loop {
            app.process_pending_app_events().await;
            app.publish_reported_state_changes();
            // The session is read first: the worker records a queued
            // message's operation before the session's queue lets go of it.
            let session = self.load(app).await?;
            let unfinished_operations = app
                .services
                .db()
                .operations()
                .load_unfinished_session_operations()
                .await?;
            let stalled_operations = app
                .services
                .db()
                .operation_liveness()
                .load_stalled_session_operations(self.session_id.as_str())
                .await?;
            let stall = self.stall_guard.observe(
                &stalled_operations,
                VisibleProgress::of(&session),
                app.services.clock().now_instant(),
            );
            self.write_progress(&session, output);
            if stall.is_some()
                || (is_settled(&session, &unfinished_operations)
                    && !app.has_pending_review_work(&self.session_id))
            {
                return Ok((session, stall));
            }
            tokio::select! {
                event = app.next_runtime_event() => app.apply_runtime_event(event).await,
                _ = refresh.tick() => {
                    app.refresh_sessions_if_needed().await;
                }
            }
        }
    }

    /// Writes the transcript messages after the last written one and the
    /// progress line when it changed.
    fn write_progress(&mut self, session: &Session, output: &mut dyn Write) {
        for message in &session.messages {
            if message.position <= self.printed_position {
                continue;
            }
            self.printed_position = message.position;
            write_message(output, message);
        }
        let progress = session
            .progress
            .as_deref()
            .and_then(|progress| progress.lines().next());
        if progress != self.progress.as_deref() {
            self.progress = progress.map(str::to_string);
            if let Some(progress) = progress {
                let _ = writeln!(output, "… {progress}");
            }
        }
        let _ = output.flush();
    }

    /// Returns how the send that took the session from `before` to the
    /// settled `session` ended, with the failure that ended it: from the
    /// harness turns it started on the native harness, and from the
    /// transcript messages it added on an agent CLI backend, which keeps no
    /// harness turns.
    async fn send_outcome(
        &mut self,
        app: &App,
        before: &Session,
        session: &Session,
    ) -> Result<(HeadlessOutcome, Option<String>), AppError> {
        let new_messages = new_messages(before, session);
        if self.agent != AgentKind::Harness {
            return Ok(HeadlessOutcome::of_messages(&new_messages));
        }
        let turns = self.new_turns(app).await?;

        Ok((
            HeadlessOutcome::of_turns(&turns),
            turn_failure(&turns, &new_messages),
        ))
    }

    /// Returns the harness turns that settled since the previous call.
    async fn new_turns(&mut self, app: &App) -> Result<Vec<TranscriptTurn>, AppError> {
        let turns = self.transcript(app).await?;
        let new_turns = turns
            .into_iter()
            .skip(self.settled_turns)
            .collect::<Vec<_>>();
        self.settled_turns += new_turns.len();

        Ok(new_turns)
    }

    /// Reads every settled harness turn of the session.
    async fn transcript(&self, app: &App) -> Result<Vec<TranscriptTurn>, AppError> {
        app.services
            .task_run_factory()
            .session_transcripts()
            .load(self.session_id.to_string())
            .await
            .map_err(workflow_error)
    }

    /// Builds the summary of the run of `request` from the settled session,
    /// its transcript, its recorded usage and turn reports, and its diff.
    async fn report(
        &self,
        app: &mut App,
        outcome: HeadlessOutcome,
        failure: Option<String>,
        session: Session,
        wall: Duration,
        request: HeadlessRequest,
    ) -> Result<HeadlessReport, AppError> {
        let turns = self.transcript(app).await?;
        let usage = app.services.db().usage();
        let usage_rows = usage.load_session_usage(self.session_id.as_str()).await?;
        let reports = usage
            .load_harness_turn_reports(self.session_id.as_str())
            .await?;
        let diff = app
            .drive_session_request(self.service.get_session_diff(&self.session_id))
            .await
            .map_err(workflow_error)?
            .unwrap_or_default();
        let ReportActivity {
            delegate_calls,
            rejected_tool_calls,
            repaired_tool_calls,
            requests,
            truncated_tool_call_responses,
            turn_usage,
        } = ReportActivity::of(&reports);
        let answer = session
            .messages
            .iter()
            .rev()
            .find(|message| message.kind == SessionMessageKind::AssistantAnswer)
            .map(|message| message.content.clone());

        Ok(HeadlessReport {
            agent: self.agent.to_string(),
            answer,
            cost: CostSummary {
                cap_micro_usd: self.cost_cap.as_ref().map(HarnessCostCap::max_micro_usd),
                ..CostSummary::of(&usage_rows, &requests)
            },
            delegate_calls,
            delegation: DelegationSummary::from(&request.delegation),
            diff: DiffStat {
                added_lines: diff.iter().map(|file| file.added_lines).sum(),
                deleted_lines: diff.iter().map(|file| file.deleted_lines).sum(),
                files: diff.len(),
            },
            exit_code: outcome.exit_code(),
            failure,
            focused_review: session.focused_review.map(FocusedReviewSummary::from),
            model: request.model,
            outcome,
            questions: session.questions,
            rejected_tool_calls,
            repaired_tool_calls,
            requests,
            session_id: self.session_id.to_string(),
            tokens: TokenSummary::of(&usage_rows),
            truncated_tool_call_responses,
            turn_usage,
            turns: turns.iter().map(TurnSummary::of).collect(),
            wall_ms: u64::try_from(wall.as_millis()).unwrap_or(u64::MAX),
        })
    }
}

impl CostSummary {
    /// Sums the charges recorded in `rows`, which are lower bounds once a
    /// row or one of the harness `requests` left usage unreported.
    fn of(rows: &[SessionUsageRow], requests: &[RequestSummary]) -> Self {
        let micro_usd = |values: Vec<i64>| {
            (!values.is_empty()).then(|| {
                values
                    .into_iter()
                    .map(|value| u64::try_from(value).unwrap_or_default())
                    .sum()
            })
        };

        Self {
            api_equivalent_micro_usd: micro_usd(
                rows.iter()
                    .filter_map(|row| row.api_equivalent_micro_usd)
                    .collect(),
            ),
            cap_micro_usd: None,
            charge_micro_usd: micro_usd(rows.iter().filter_map(|row| row.cost_micro_usd).collect()),
            incomplete: rows.iter().any(|row| {
                row.unreported_request_count > 0
                    || row.invocation_count > row.detailed_invocation_count
            }) || requests
                .iter()
                .any(|request| request.unreported_responses > 0),
            unreported_requests: rows
                .iter()
                .map(|row| u64::try_from(row.unreported_request_count).unwrap_or_default())
                .sum(),
            upper_bound: rows
                .iter()
                .any(|row| row.is_cost_upper_bound || row.is_api_equivalent_upper_bound),
        }
    }
}

impl TokenSummary {
    /// Sums the tokens recorded in `rows`; a detail is reported only when
    /// every row reported it.
    fn of(rows: &[SessionUsageRow]) -> Self {
        let count = |value: i64| u64::try_from(value).unwrap_or_default();
        let detail = |value: fn(&SessionUsageRow) -> Option<i64>| {
            rows.iter().map(value).sum::<Option<i64>>().map(count)
        };

        Self {
            cache_read: detail(|row| row.cache_read_tokens),
            cache_write: detail(|row| row.cache_write_tokens),
            input: rows.iter().map(|row| count(row.input_tokens)).sum(),
            output: rows.iter().map(|row| count(row.output_tokens)).sum(),
            reasoning: detail(|row| row.reasoning_tokens),
        }
    }
}

impl TurnSummary {
    /// Summarizes how `turn` ended.
    fn of(turn: &TranscriptTurn) -> Self {
        Self {
            attempts: turn.attempts,
            failure: turn.failure.clone(),
            retry_wait_ms: turn
                .retry_wait
                .map(|wait| u64::try_from(wait.as_millis()).unwrap_or(u64::MAX)),
            status: match turn.status {
                TranscriptTurnStatus::Completed => "completed",
                TranscriptTurnStatus::Failed => "failed",
                TranscriptTurnStatus::Interrupted => "interrupted",
            },
        }
    }
}

/// Returns whether the message last sent to `session` settled: the session
/// waits for review or answers with no progress line and nothing queued,
/// and none of the `unfinished_operations`, the queued or running ones of
/// every session, is its own.
///
/// A message is admitted with its operation before the worker shows it in
/// the session's status, and the operation finishes only after the turn's
/// post-processing, such as the commit. The transcript does not decide: a
/// turn that gave no answer and changed nothing adds no message to it.
///
/// The status is the stored one, which the worker updates before the live
/// session hears of it; the progress line follows the live session, so it
/// stays until the app heard that the turn ended.
fn is_settled(session: &Session, unfinished_operations: &[SessionOperationRow]) -> bool {
    let waiting = matches!(
        session.status,
        SessionStatus::Review | SessionStatus::Question
    ) && session.progress.is_none()
        && session.queued_messages.is_empty()
        && session.queued_actions.is_empty();
    let working = unfinished_operations
        .iter()
        .any(|operation| operation.session_id == session.id.as_str());

    waiting && !working
}

/// Returns the transcript messages `session` holds after the last one of
/// `before`.
fn new_messages<'session>(
    before: &Session,
    session: &'session Session,
) -> Vec<&'session SessionMessage> {
    let last_before = before
        .messages
        .last()
        .map_or(-1, |message| message.position);

    session
        .messages
        .iter()
        .filter(|message| message.position > last_before)
        .collect()
}

/// Returns the failure of the last of the harness `turns` a send started:
/// its failure kind, or else the latest workflow notice among the transcript
/// `messages` the send added. A send that started no turn failed with that
/// notice, or with [`NO_TURN_FAILURE`] when it left none.
fn turn_failure(turns: &[TranscriptTurn], messages: &[&SessionMessage]) -> Option<String> {
    let notice = || {
        messages
            .iter()
            .rev()
            .find(|message| message.kind == SessionMessageKind::WorkflowNotice)
            .map(|message| message.content.clone())
    };

    match turns.last() {
        Some(turn) => turn.failure.clone().or_else(notice),
        None => Some(notice().unwrap_or_else(|| NO_TURN_FAILURE.to_string())),
    }
}

/// Returns each question of `session` answered without a user, or `None`
/// when the policy stops at questions or a question has no such answer.
///
/// A question that asks to run a command outside the sandbox, recognized
/// exactly as the session API recognizes it when it records approvals,
/// takes its first option that approves nothing. Its command joins
/// `declined`, the commands earlier rounds of the run declined, and a
/// question for a command already there has no answer, so a model that
/// keeps asking for the same command ends the run instead of repeating
/// the round. Every other question takes its first option.
fn automatic_answers(
    policy: QuestionPolicy,
    session: &Session,
    declined: &mut BTreeSet<String>,
) -> Option<Vec<QuestionAnswer>> {
    if policy == QuestionPolicy::Fail {
        return None;
    }

    let mut asked = BTreeSet::new();
    let answers = session
        .questions
        .iter()
        .map(|question| {
            let answer = match SandboxEscapeRequest::from_question(&question.text) {
                Some(request) if declined.contains(&request.command) => None,
                Some(request) => {
                    asked.insert(request.command);

                    question
                        .options
                        .iter()
                        .find(|option| SandboxEscapeScope::from_answer(option).is_none())
                }
                None => question.options.first(),
            }?;

            Some(QuestionAnswer {
                answer: answer.clone(),
                question: question.text.clone(),
            })
        })
        .collect::<Option<Vec<_>>>()?;
    declined.append(&mut asked);

    Some(answers)
}

/// Writes one transcript message: prompts quoted, answers and notices as
/// they are; hidden prompts and turn summaries are left out. Like every
/// output write, a failure is ignored so a closed output never stops the
/// session.
fn write_message(output: &mut dyn Write, message: &SessionMessage) {
    match message.kind {
        SessionMessageKind::UserPrompt => {
            for line in message.content.lines() {
                let _ = writeln!(output, "> {line}");
            }
        }
        SessionMessageKind::AssistantAnswer | SessionMessageKind::WorkflowNotice => {
            let _ = writeln!(output, "{}", message.content);
        }
        SessionMessageKind::ActivitySummary | SessionMessageKind::AgentPrompt => {}
    }
}

/// Writes the session's questions with their options.
fn write_questions(output: &mut dyn Write, questions: &[QuestionItem]) {
    for question in questions {
        let _ = writeln!(output, "? {}", question.text);
        for option in &question.options {
            let _ = writeln!(output, "  - {option}");
        }
    }
    let _ = output.flush();
}

/// What the recorded harness turn reports of a session describe, in order.
#[derive(Debug, Default)]
struct ReportActivity {
    /// Calls of the `delegate` tool.
    delegate_calls: Vec<DelegateCallSummary>,
    /// Tool calls the harness answered with an error instead of running.
    rejected_tool_calls: Vec<Value>,
    /// Tool calls whose arguments the harness repaired before the tool read
    /// them.
    repaired_tool_calls: Vec<Value>,
    /// Model requests, those of delegated children included.
    requests: Vec<RequestSummary>,
    /// Responses the reports record as cut off inside a tool call.
    truncated_tool_call_responses: u64,
    /// Tokens and cost of `requests`.
    turn_usage: TurnUsageSummary,
}

impl ReportActivity {
    /// Reads the recorded turn `reports`; one that is not JSON describes
    /// nothing.
    fn of(reports: &[String]) -> Self {
        let reports = reports
            .iter()
            .map(|report| serde_json::from_str::<Value>(report).unwrap_or_default())
            .collect::<Vec<_>>();
        let requests = reports
            .iter()
            .flat_map(|report| report["model_requests"].as_array().into_iter().flatten())
            .collect::<Vec<_>>();
        let tool_calls = || {
            reports
                .iter()
                .flat_map(|report| report["tool_calls"].as_array().into_iter().flatten())
        };
        let lead = requests
            .iter()
            .copied()
            .filter(|request| !is_delegated(request))
            .collect::<Vec<_>>();

        Self {
            delegate_calls: tool_calls()
                .filter_map(|activity| activity.get("Delegate"))
                .map(DelegateCallSummary::of)
                .collect(),
            rejected_tool_calls: tool_calls().filter_map(rejected_tool_call).collect(),
            repaired_tool_calls: reports
                .iter()
                .flat_map(|report| {
                    report["repaired_tool_calls"]
                        .as_array()
                        .into_iter()
                        .flatten()
                })
                .filter_map(repaired_tool_call)
                .collect(),
            requests: requests.iter().copied().map(RequestSummary::of).collect(),
            truncated_tool_call_responses: reports
                .iter()
                .map(|report| {
                    report["truncated_tool_call_responses"]
                        .as_u64()
                        .unwrap_or_default()
                })
                .fold(0, u64::saturating_add),
            turn_usage: TurnUsageSummary {
                lead: RequestTotals::of(&lead),
                total: RequestTotals::of(&requests),
            },
        }
    }
}

/// Returns whether a delegated child sent the recorded model `request`.
fn is_delegated(request: &Value) -> bool {
    request["delegate_call_id"].is_string()
}

/// Returns a JSON string's text.
fn text(value: &Value) -> Option<String> {
    value.as_str().map(str::to_string)
}

/// Returns the kind a harness turn `failure` names before any `:`, such as
/// `budget_exhausted` for `budget_exhausted:tokens`.
fn failure_kind(failure: &str) -> &str {
    failure
        .split_once(':')
        .map_or(failure, |(kind, _limit)| kind)
}

/// Writes `micro_usd` in US dollars with two to six decimal places, such as
/// `1.20` or `0.00312`.
fn usd(micro_usd: u64) -> String {
    let fraction = format!("{:0USD_DECIMAL_PLACES$}", micro_usd % MICRO_USD_PER_USD);
    let fraction = fraction.trim_end_matches('0');

    format!("{}.{fraction:0<2}", micro_usd / MICRO_USD_PER_USD)
}

/// Returns a recorded tool activity as `{"kind": ..., <its fields>}` when
/// the harness answered the call with an error instead of running it: a
/// rejected read or write, undecodable arguments, an unavailable tool, or a
/// host tool call its handler rejected or never ran (invalid arguments or an
/// approval denial). A host call whose output was too large still ran, so it
/// is not listed. Durations are left out.
fn rejected_tool_call(activity: &Value) -> Option<Value> {
    let (kind, fields) = activity.as_object()?.iter().next()?;
    let rejected = kind.ends_with("Rejected")
        || matches!(kind.as_str(), "MalformedArguments" | "Unavailable")
        || (kind == "Host"
            && matches!(
                fields["outcome"].as_str(),
                Some("rejected" | "invalid_arguments" | "denied")
            ));
    if !rejected {
        return None;
    }
    let mut call = fields.as_object().cloned().unwrap_or_default();
    call.remove("duration");
    call.insert("kind".to_string(), Value::String(kind.clone()));

    Some(Value::Object(call))
}

/// Returns a report's record of a tool call with repaired arguments as
/// `{"repairs": [...], "tool": ...}`. Its position among one turn's tool
/// calls is left out, since the summary lists the calls of every turn.
fn repaired_tool_call(repaired: &Value) -> Option<Value> {
    let mut call = repaired.as_object()?.clone();
    call.remove("call_index");

    Some(Value::Object(call))
}

#[cfg(test)]
#[path = "headless_test.rs"]
mod tests;
