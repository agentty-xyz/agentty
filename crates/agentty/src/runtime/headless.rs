//! Headless session runs: `agentty run` drives one session, on the native
//! harness or on an agent CLI backend, through the session API, without a
//! terminal, until it settles.
//!
//! The run takes the place of the terminal loop: it reduces app events and
//! session commands and refreshes sessions on a tick exactly as the terminal
//! does, so the session takes the interactive path through the Run Worker,
//! the agent runtime, and its backend, and stays in the database for the
//! terminal to open afterwards.

use std::fmt::Display;
use std::io::Write;
use std::time::Duration;

use ag_contracts::{Delegation, ReasoningLevel, TranscriptTurn, TranscriptTurnStatus};
use ag_protocol::QuestionItem;
use ag_session::{
    AnswerQuestionsRequest, CreateSessionMode, CreateSessionRequest, QuestionAnswer, Session,
    SessionFocusedReview, SessionId, SessionMessage, SessionMessageKind, SessionService,
    SessionSettingsChange, SessionStatus,
};
use serde::Serialize;
use serde_json::Value;

use crate::app::{App, AppError};
use crate::domain::agent::{AgentKind, AgentSelection};
use crate::infra::db::{SessionOperationRow, SessionUsageRow};

/// How often a waiting run refreshes sessions, as the terminal's frame tick
/// does, so it never depends on an event arriving.
const REFRESH_INTERVAL: Duration = Duration::from_millis(250);

/// Harness failure kinds that stop a turn before it could finish rather
/// than because it went wrong: a run limit, the context window, a repetition
/// guard, or a cancellation.
const INCOMPLETE_FAILURES: [&str; 4] = [
    "budget_exhausted",
    "cancelled",
    "context_overflow",
    "repetition",
];

/// Start of the notice a CLI backend's turn leaves when it was stopped
/// before it finished rather than because it went wrong.
const STOPPED_NOTICE_PREFIX: &str = "[Stopped]";

/// Failure of a send that started no turn and left no notice saying why.
const NO_TURN_FAILURE: &str = "The message started no turn";

/// What one headless run sends to its session.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct HeadlessRequest {
    /// Backend the session runs on: the native harness or an agent CLI.
    pub agent: AgentKind,
    /// How the run answers clarification questions.
    pub answer_questions: QuestionPolicy,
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
    /// lists as its recommendation, when each question offers one.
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
    /// A turn failed.
    Failed,
    /// A turn was cut off before it finished, such as by a run limit or the
    /// context window.
    Incomplete,
    /// The session asked questions the run could not answer.
    Question,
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
        }
    }

    /// Returns the outcome of the turns a send started, from the last one,
    /// or [`Self::Failed`] when the send started none.
    fn of_turns(turns: &[TranscriptTurn]) -> Self {
        let Some(turn) = turns.last() else {
            return Self::Failed;
        };

        match (turn.status, turn.failure.as_deref()) {
            (TranscriptTurnStatus::Completed, _) => Self::Review,
            (TranscriptTurnStatus::Interrupted, _) => Self::Incomplete,
            (TranscriptTurnStatus::Failed, Some(kind)) if INCOMPLETE_FAILURES.contains(&kind) => {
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
    /// Calls of the experimental `delegate` tool in the completed harness
    /// turns, in order; empty without delegation and on an agent CLI
    /// backend.
    pub delegate_calls: Vec<DelegateCallSummary>,
    /// Whether the run's turns offered the experimental `delegate` tool.
    pub delegation: DelegationSummary,
    /// What the session changed against its base branch.
    pub diff: DiffStat,
    /// Process exit code of `outcome`.
    pub exit_code: u8,
    /// Failure kind of the last harness turn, or the notice explaining why
    /// an agent CLI's turn did not answer or why a message started no turn.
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
    /// order, as each completed turn's report records them; empty on an
    /// agent CLI backend.
    pub rejected_tool_calls: Vec<Value>,
    /// Tool calls whose arguments the harness repaired before the tool read
    /// them, in order, as `{"repairs": [...], "tool": ...}` with the kinds
    /// of repair each completed turn's report records; a repaired call the
    /// tool still rejected is also in `rejected_tool_calls`. Empty on an
    /// agent CLI backend.
    pub repaired_tool_calls: Vec<Value>,
    /// Model requests of the completed harness turns, in order; empty on an
    /// agent CLI backend.
    pub requests: Vec<RequestSummary>,
    /// Session identifier, which the terminal opens.
    pub session_id: String,
    /// Tokens of the session's model work, utilities included.
    pub tokens: TokenSummary,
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
    /// Charge of the metered work, or `None` when nothing was priced.
    pub charge_micro_usd: Option<u64>,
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

/// Tokens and cost of the model requests of the completed harness turns,
/// which leave out utility work such as titles and reviews.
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

/// One model request of a completed turn.
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct RequestSummary {
    /// Whether a delegated child sent the request, rather than the
    /// session's own conversation.
    pub delegated: bool,
    /// Why the provider stopped generating, such as `stop`, `tool_calls`,
    /// or `length`; `None` when the request returned no completion.
    pub finish_reason: Option<String>,
    /// Harness catalog id of the model that answered, such as
    /// `anthropic/claude-haiku-5-5`, when the harness recorded it.
    pub model: Option<String>,
    /// Work the request served, such as `Turn` or `ContextSummary`.
    pub purpose: Option<String>,
    /// Whether the harness rejected the output and asked again.
    pub rejected_output: bool,
    /// What the response carried, such as `ToolCall` or `Output`.
    pub response_type: Option<String>,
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
    /// Failure kind of a turn that did not complete, when recorded.
    pub failure: Option<String>,
    /// `completed`, `failed`, or `interrupted`.
    pub status: &'static str,
}

/// Runs `request` in a new session of the app's project, on the native
/// harness or the requested agent CLI, and streams its transcript to
/// `output` until every message settled or one fails, is cut off, or asks a
/// question the run does not answer. Failed writes to `output` are ignored,
/// so a closed output never stops the session.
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
        printed_position: -1,
        progress: None,
        service,
        session_id,
        settled_turns: 0,
    };
    let (outcome, failure, session) = run.drive(app, &request, output).await?;
    let wall = clock.now_instant().saturating_duration_since(started_at);
    let report = run
        .report(app, outcome, failure, session, wall, request)
        .await;
    app.wait_for_background_cleanup_tasks().await;

    report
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

/// State of one headless run while it messages its session.
struct HeadlessRun {
    /// Backend the session runs on.
    agent: AgentKind,
    /// Transcript position of the last message written to the output.
    printed_position: i64,
    /// Progress line last written to the output.
    progress: Option<String>,
    service: SessionService,
    session_id: SessionId,
    /// Harness turns that settled before the latest message.
    settled_turns: usize,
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

        for message in std::iter::once(&request.prompt).chain(&request.follow_ups) {
            app.drive_session_request(self.service.send_message(&self.session_id, message))
                .await
                .map_err(workflow_error)?;
            loop {
                let settled = self.settle(app, output).await?;
                let (outcome, failure) = self.send_outcome(app, &session, &settled).await?;
                session = settled;
                if outcome != HeadlessOutcome::Review {
                    return Ok((outcome, failure, session));
                }
                if session.status != SessionStatus::Question {
                    break;
                }
                write_questions(output, &session.questions);
                let Some(answers) = first_option_answers(request.answer_questions, &session) else {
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
    /// message.
    async fn settle(&mut self, app: &mut App, output: &mut dyn Write) -> Result<Session, AppError> {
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
            self.write_progress(&session, output);
            if is_settled(&session, &unfinished_operations)
                && !app.has_pending_review_work(&self.session_id)
            {
                return Ok(session);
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
            cost: CostSummary::of(&usage_rows),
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
            turn_usage,
            turns: turns.iter().map(TurnSummary::of).collect(),
            wall_ms: u64::try_from(wall.as_millis()).unwrap_or(u64::MAX),
        })
    }
}

impl CostSummary {
    /// Sums the charges recorded in `rows`.
    fn of(rows: &[SessionUsageRow]) -> Self {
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
            charge_micro_usd: micro_usd(rows.iter().filter_map(|row| row.cost_micro_usd).collect()),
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
            failure: turn.failure.clone(),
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

/// Returns each question of `session` answered with its first option, or
/// `None` when the policy stops at questions or a question offers none.
fn first_option_answers(policy: QuestionPolicy, session: &Session) -> Option<Vec<QuestionAnswer>> {
    if policy == QuestionPolicy::Fail {
        return None;
    }

    session
        .questions
        .iter()
        .map(|question| {
            Some(QuestionAnswer {
                answer: question.options.first()?.clone(),
                question: question.text.clone(),
            })
        })
        .collect()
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
            requests: requests
                .iter()
                .map(|request| RequestSummary {
                    delegated: is_delegated(request),
                    finish_reason: text(&request["completion"]["finish_reason"]),
                    model: text(&request["model"]),
                    purpose: text(&request["purpose"]),
                    rejected_output: request["rejected_output"].as_bool().unwrap_or_default(),
                    response_type: text(&request["response_type"]),
                })
                .collect(),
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
