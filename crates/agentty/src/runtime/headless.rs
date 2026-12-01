//! Headless session runs: `agentty run` drives one native harness session
//! through the session API, without a terminal, until it settles.
//!
//! The run takes the place of the terminal loop: it reduces app events and
//! session commands and refreshes sessions on a tick exactly as the terminal
//! does, so the session takes the interactive path through the Run Worker,
//! the agent runtime, and the harness, and stays in the database for the
//! terminal to open afterwards.

use std::fmt::Display;
use std::io::Write;
use std::time::Duration;

use ag_contracts::{ReasoningLevel, TranscriptTurn, TranscriptTurnStatus};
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
use crate::infra::db::SessionUsageRow;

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

/// What one headless run sends to its session.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct HeadlessRequest {
    /// How the run answers clarification questions.
    pub answer_questions: QuestionPolicy,
    /// Reasoning level of the session's turns; `None` keeps the project's.
    pub effort: Option<ReasoningLevel>,
    /// Messages sent one after another once the previous turn reached
    /// review.
    pub follow_ups: Vec<String>,
    /// Native harness model id, such as `muse-spark-1.3`.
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
}

/// Summary of a settled headless run, which `--json-out` writes.
#[derive(Clone, Debug, Serialize)]
pub struct HeadlessReport {
    /// The session's latest answer, if it answered.
    pub answer: Option<String>,
    /// Estimated charge of the session's model work.
    pub cost: CostSummary,
    /// What the session changed against its base branch.
    pub diff: DiffStat,
    /// Process exit code of `outcome`.
    pub exit_code: u8,
    /// Failure kind of the last turn, or the notice explaining why a
    /// message started no turn.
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
    /// order, as each completed turn's report records them.
    pub rejected_tool_calls: Vec<Value>,
    /// Model requests of the completed turns, in order.
    pub requests: Vec<RequestSummary>,
    /// Session identifier, which the terminal opens.
    pub session_id: String,
    /// Tokens of the session's model work, utilities included.
    pub tokens: TokenSummary,
    /// Every harness turn of the session, in order.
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

/// One model request of a completed turn.
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct RequestSummary {
    /// Why the provider stopped generating, such as `stop`, `tool_calls`,
    /// or `length`; `None` when the request returned no completion.
    pub finish_reason: Option<String>,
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

/// Runs `request` in a new native harness session of the app's project and
/// streams its transcript to `output` until every message settled or one
/// fails, is cut off, or asks a question the run does not answer. Failed
/// writes to `output` are ignored, so a closed output never stops the
/// session.
///
/// # Errors
/// Returns an error when the model is not an available harness model, or
/// the session cannot be created, messaged, read, or summarized.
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
    let selection = harness_selection(&context.models, &request.model)?;
    let session_id = app
        .drive_session_request(service.create_session(CreateSessionRequest {
            inherit_from_session_id: None,
            mode: CreateSessionMode::Harness,
            project_id: context.project_id,
        }))
        .await
        .map_err(workflow_error)?;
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
        printed_position: -1,
        progress: None,
        service,
        session_id,
        settled_turns: 0,
    };
    let (outcome, failure, session) = run.drive(app, &request, output).await?;
    let wall = clock.now_instant().saturating_duration_since(started_at);
    let report = run
        .report(app, outcome, failure, session, wall, request.model)
        .await;
    app.wait_for_background_cleanup_tasks().await;

    report
}

/// Selects the native harness model `model_id` among the models the host
/// offers now.
fn harness_selection(
    models: &[AgentSelection],
    model_id: &str,
) -> Result<AgentSelection, AppError> {
    let harness_models = models
        .iter()
        .filter(|selection| selection.kind() == AgentKind::Harness)
        .collect::<Vec<_>>();
    if let Some(selection) = harness_models
        .iter()
        .find(|selection| selection.model().as_str() == model_id)
    {
        return Ok(**selection);
    }
    let available = harness_models
        .iter()
        .map(|selection| selection.model().as_str())
        .collect::<Vec<_>>()
        .join(", ");

    Err(AppError::Workflow(format!(
        "Model `{model_id}` is not an available harness model. Available: {available}. Set the \
         provider's key to make its models available."
    )))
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
                session = self.settle(app, &session, output).await?;
                let turns = self.new_turns(app).await?;
                let outcome = HeadlessOutcome::of_turns(&turns);
                if outcome != HeadlessOutcome::Review {
                    let failure = turns
                        .last()
                        .and_then(|turn| turn.failure.clone())
                        .or(latest_notice(&session.messages));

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

    /// Runs the app until the message sent after `before` settled, along
    /// with the focused review, and the turns applying its suggestions, that
    /// the session's project runs after each turn, writing each new
    /// transcript message and progress line to `output`, and returns the
    /// settled session.
    async fn settle(
        &mut self,
        app: &mut App,
        before: &Session,
        output: &mut dyn Write,
    ) -> Result<Session, AppError> {
        let _session_runtime_consumer = app.sessions.foreground_consumer();
        let mut refresh = tokio::time::interval(REFRESH_INTERVAL);

        loop {
            app.process_pending_app_events().await;
            app.publish_reported_state_changes();
            let session = self.load(app).await?;
            self.write_progress(&session, output);
            if is_settled(before, &session) && !app.has_pending_review_work(&self.session_id) {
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

    /// Builds the run's summary from the settled session, its transcript,
    /// its recorded usage and turn reports, and its diff.
    async fn report(
        &self,
        app: &mut App,
        outcome: HeadlessOutcome,
        failure: Option<String>,
        session: Session,
        wall: Duration,
        model: String,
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
        let (requests, rejected_tool_calls) = report_activity(&reports);
        let answer = session
            .messages
            .iter()
            .rev()
            .find(|message| message.kind == SessionMessageKind::AssistantAnswer)
            .map(|message| message.content.clone());

        Ok(HeadlessReport {
            answer,
            cost: CostSummary::of(&usage_rows),
            diff: DiffStat {
                added_lines: diff.iter().map(|file| file.added_lines).sum(),
                deleted_lines: diff.iter().map(|file| file.deleted_lines).sum(),
                files: diff.len(),
            },
            exit_code: outcome.exit_code(),
            failure,
            focused_review: session.focused_review.map(FocusedReviewSummary::from),
            model,
            outcome,
            questions: session.questions,
            rejected_tool_calls,
            requests,
            session_id: self.session_id.to_string(),
            tokens: TokenSummary::of(&usage_rows),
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

/// Returns whether the message sent after `before` settled in `session`:
/// the session waits for review or answers with no progress line and
/// nothing queued, and a prompt started after `before` ended in an answer
/// or a notice, or a notice says why no prompt started.
///
/// The status is the stored one, which the worker updates before the live
/// session hears of it; the progress line follows the live session, so it
/// stays until post-processing, such as the commit, finished.
fn is_settled(before: &Session, session: &Session) -> bool {
    let waiting = matches!(
        session.status,
        SessionStatus::Review | SessionStatus::Question
    ) && session.progress.is_none()
        && session.queued_messages.is_empty()
        && session.queued_actions.is_empty();
    let last_before = before
        .messages
        .last()
        .map_or(-1, |message| message.position);
    let new_messages = session
        .messages
        .iter()
        .filter(|message| message.position > last_before)
        .collect::<Vec<_>>();
    let answered = new_messages
        .iter()
        .rposition(|message| message.kind == SessionMessageKind::UserPrompt)
        .map_or_else(
            || {
                new_messages
                    .iter()
                    .any(|message| message.kind == SessionMessageKind::WorkflowNotice)
            },
            |prompt| {
                new_messages[prompt..].iter().any(|message| {
                    matches!(
                        message.kind,
                        SessionMessageKind::AssistantAnswer | SessionMessageKind::WorkflowNotice
                    )
                })
            },
        );

    waiting && answered
}

/// Returns the latest workflow notice of `messages`.
fn latest_notice(messages: &[SessionMessage]) -> Option<String> {
    messages
        .iter()
        .rev()
        .find(|message| message.kind == SessionMessageKind::WorkflowNotice)
        .map(|message| message.content.clone())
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

/// Returns the model requests and the rejected tool calls the recorded
/// harness turn reports describe, in order.
fn report_activity(reports: &[String]) -> (Vec<RequestSummary>, Vec<Value>) {
    let mut requests = Vec::new();
    let mut rejected_tool_calls = Vec::new();
    for report in reports {
        let report = serde_json::from_str::<Value>(report).unwrap_or_default();
        for request in report["model_requests"].as_array().into_iter().flatten() {
            requests.push(RequestSummary {
                finish_reason: text(&request["completion"]["finish_reason"]),
                purpose: text(&request["purpose"]),
                rejected_output: request["rejected_output"].as_bool().unwrap_or_default(),
                response_type: text(&request["response_type"]),
            });
        }
        let tool_calls = report["tool_calls"].as_array().into_iter().flatten();
        rejected_tool_calls.extend(tool_calls.filter_map(rejected_tool_call));
    }

    (requests, rejected_tool_calls)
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

#[cfg(test)]
#[path = "headless_test.rs"]
mod tests;
