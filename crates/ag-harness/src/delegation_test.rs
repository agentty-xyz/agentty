//! Delegation tests: a scripted model calls `delegate`, and the child loop
//! that answers shares the turn's model, limits, budget, and report.

use std::collections::VecDeque;
use std::future::poll_fn;
use std::io::{self, Cursor};
use std::num::{NonZeroU32, NonZeroU64, NonZeroUsize};
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use futures_core::Stream;
use serde_json::{Value, json};
use tokio::sync::Notify;

use super::{CHILD_PROMPT, Delegation};
use crate::budget::SharedBudget;
use crate::comparison::ComparisonBase;
use crate::context_budget_fixture::unbounded_context_budget;
use crate::error::ErrorKind;
use crate::event::{Item, RunEventKind, ToolCallStatus};
use crate::file_system::MockFileSystem;
use crate::harness::Harness;
use crate::lifecycle::{LifecycleEvent, LifecycleEventKind};
use crate::limit::{LimitKind, RunLimits};
use crate::memory_store::MemoryStore;
use crate::model::{
    CompletionMetadata, CompletionUsage, Model, ModelCompletion, ModelError, ModelMessage,
    ModelRequest, ModelResponse,
};
use crate::repository::Repository;
use crate::request_option::OutputMode;
use crate::run::{RunOutcome, RunOutput, RunRequest};
use crate::schema_contract::OutputSchema;
use crate::tool::{
    ToolCall, ToolContext, ToolDefinition, ToolEffects, ToolError, ToolHandler, ToolOutput, ToolSet,
};
use crate::turn::{
    DelegateOutcome, ModelRequestActivity, ModelRequestPurpose, ToolActivity, TurnOptions,
};

/// Provider identifier of the scripted `delegate` call.
const DELEGATE_CALL: &str = "delegate-1";

/// Answer of the scripted child.
const ANSWER: &str = "It is declared in Cargo.toml:1.";

/// Question of the scripted `delegate` call.
const QUESTION: &str = "Where is the workspace declared?";

/// What the scripted model does with its next request.
enum Step {
    Fail(ModelError),
    /// Never answers, as a request in flight when its run is cancelled.
    Hang,
    Reply(ModelResponse),
}

/// Answers each request with the next scripted step, reporting 10 input
/// and 5 output tokens for every reply, and records every request.
struct ScriptedModel {
    hanging: Arc<Notify>,
    requests: Arc<Mutex<Vec<ModelRequest>>>,
    steps: Mutex<VecDeque<Step>>,
    text_output: bool,
}

impl ScriptedModel {
    fn new(steps: Vec<Step>) -> Self {
        Self {
            hanging: Arc::new(Notify::new()),
            requests: Arc::new(Mutex::new(Vec::new())),
            steps: Mutex::new(steps.into()),
            text_output: true,
        }
    }
}

#[async_trait]
impl Model for ScriptedModel {
    async fn complete(&self, request: ModelRequest) -> Result<ModelCompletion, ModelError> {
        self.requests.lock().expect("requests lock").push(request);
        let step = self
            .steps
            .lock()
            .expect("steps lock")
            .pop_front()
            .expect("scripted step");

        match step {
            Step::Fail(error) => Err(error),
            Step::Hang => {
                self.hanging.notify_one();

                std::future::pending().await
            }
            Step::Reply(response) => {
                let usage = CompletionUsage::default()
                    .with_input_tokens(Some(10))
                    .with_output_tokens(Some(5));

                Ok(ModelCompletion::new(
                    CompletionMetadata::new("stop").with_usage(Some(usage)),
                    response,
                ))
            }
        }
    }

    fn supports_text_output(&self) -> bool {
        self.text_output
    }
}

/// A host tool that takes the name `delegate`.
struct HostDelegate;

#[async_trait]
impl ToolHandler for HostDelegate {
    fn definition(&self) -> ToolDefinition {
        ToolDefinition::new("delegate", "A host tool.", json!({"type": "object"}))
            .expect("valid definition")
    }

    fn effects(&self) -> ToolEffects {
        ToolEffects::ReadOnly
    }

    async fn call(
        &self,
        _arguments: Value,
        _context: ToolContext,
    ) -> Result<ToolOutput, ToolError> {
        Ok(ToolOutput::new("from the host"))
    }
}

/// Returns a file system whose every file reads as a small manifest.
fn files() -> MockFileSystem {
    let mut file_system = MockFileSystem::new();
    file_system.expect_canonicalize().returning(|path| {
        Ok(if path == Path::new("repo") {
            PathBuf::from("/repo")
        } else {
            PathBuf::from("/repo/Cargo.toml")
        })
    });
    file_system
        .expect_open_beneath()
        .returning(|_, _| Ok(Box::new(Cursor::new(b"[workspace]\n".to_vec()))));

    file_system
}

/// Returns a harness of `model` that offers `read` on a fixture repository.
fn harness(model: ScriptedModel) -> Harness {
    Harness::new(model, unbounded_context_budget())
        .repository(Repository::fixture("repo"))
        .tools(ToolSet::empty().with_read())
        .file_system(files())
}

fn schema() -> OutputSchema {
    OutputSchema::new(json!({"type": "object"})).expect("valid schema")
}

/// Returns a run request in JSON mode that delegates within `delegation`.
fn delegating(delegation: Delegation) -> RunRequest {
    RunRequest::new("find it")
        .output(schema())
        .delegation(delegation)
}

/// Returns the model's call to `delegate` with `arguments`.
fn delegate_call(arguments: &str) -> Step {
    let call = ToolCall::from_json(DELEGATE_CALL.to_string(), "delegate", arguments, None)
        .expect("delegate call");

    Step::Reply(ModelResponse::ToolCall(call))
}

/// Returns a call `id` to `delegate` with [`QUESTION`].
fn delegate(id: &str) -> ToolCall {
    let arguments = json!({"question": QUESTION}).to_string();

    ToolCall::from_json(id.to_string(), "delegate", &arguments, None).expect("delegate call")
}

/// Returns the model's call to `delegate` with [`QUESTION`].
fn ask() -> Step {
    delegate_call(&json!({"question": QUESTION}).to_string())
}

/// Returns a model's call `id` to `read` one file.
fn read_file(id: &str) -> Step {
    let arguments = json!({"action": "file", "path": "Cargo.toml"}).to_string();
    let call = ToolCall::from_json(id.to_string(), "read", &arguments, None).expect("read call");

    Step::Reply(ModelResponse::ToolCall(call))
}

fn text(answer: &str) -> Step {
    Step::Reply(ModelResponse::Text(answer.to_string()))
}

/// Returns the delegating model's final answer.
fn done() -> Step {
    Step::Reply(ModelResponse::Output(json!({})))
}

/// Runs `request` on `harness` and returns its events and outcome.
async fn run(harness: &Harness, request: RunRequest) -> (Vec<RunEventKind>, RunOutcome) {
    let (mut stream, handle) = harness.run(request).into_parts();
    let drain = async {
        let mut events = Vec::new();
        while let Some(event) = poll_fn(|context| Pin::new(&mut stream).poll_next(context)).await {
            events.push(event.kind);
        }

        events
    };

    tokio::join!(drain, handle.outcome())
}

/// Returns the result the `delegate` call was answered with in `events`.
fn delegate_result(events: &[RunEventKind]) -> (String, ToolCallStatus) {
    events
        .iter()
        .find_map(|kind| match kind {
            RunEventKind::ItemCompleted {
                item: Item::ToolCall(item),
                ..
            } if item.call_id == DELEGATE_CALL => Some((item.output.clone(), item.status)),
            _ => None,
        })
        .expect("delegate call item")
}

/// Returns the purpose and `delegate` call of each reported model request.
fn reported_requests(outcome: &RunOutcome) -> Vec<(ModelRequestPurpose, Option<&str>)> {
    outcome
        .report
        .model_requests()
        .iter()
        .map(|request| (request.purpose(), request.delegate_call_id()))
        .collect()
}

/// Returns the names of the tools `request` advertises.
fn tool_names(request: &ModelRequest) -> Vec<&str> {
    request.tools().iter().map(ToolDefinition::name).collect()
}

fn error_kind(outcome: &RunOutcome) -> Option<ErrorKind> {
    outcome.result.as_ref().err().map(crate::RunError::kind)
}

/// What one run of [`answered_run`] sent, emitted, and returned.
struct AnsweredRun {
    events: Vec<RunEventKind>,
    lifecycle: Vec<LifecycleEvent>,
    outcome: RunOutcome,
    requests: Vec<ModelRequest>,
}

/// Runs a turn whose model delegates [`QUESTION`] to a child that reads one
/// file and answers [`ANSWER`].
async fn answered_run() -> AnsweredRun {
    let model = ScriptedModel::new(vec![ask(), read_file("read-1"), text(ANSWER), done()]);
    let requests = Arc::clone(&model.requests);
    let lifecycle = Arc::new(Mutex::new(Vec::new()));
    let recorded = Arc::clone(&lifecycle);
    let harness = harness(model).with_lifecycle_observer(move |event: LifecycleEvent| {
        recorded.lock().expect("lifecycle lock").push(event);
    });
    let (events, outcome) = run(&harness, delegating(Delegation::new())).await;

    AnsweredRun {
        events,
        lifecycle: lifecycle.lock().expect("lifecycle lock").clone(),
        outcome,
        requests: requests.lock().expect("requests lock").clone(),
    }
}

#[tokio::test]
async fn a_delegate_call_is_answered_by_a_read_only_child_counted_in_the_turn() {
    // Arrange
    let answer = ANSWER;

    // Act
    let AnsweredRun {
        events,
        outcome,
        requests,
        ..
    } = answered_run().await;

    // Assert
    assert_eq!(
        outcome.result.as_ref().ok(),
        Some(&RunOutput::Json(json!({})))
    );
    assert_eq!(tool_names(&requests[0]), ["read", "delegate"]);
    // The child gets its task prompt and the question, and only `read`.
    assert_eq!(tool_names(&requests[1]), ["read"]);
    assert_eq!(requests[1].output(), &OutputMode::Text);
    assert_eq!(
        requests[1].messages(),
        [
            ModelMessage::System(CHILD_PROMPT.to_string()),
            ModelMessage::User(QUESTION.to_string()),
        ]
    );
    assert_eq!(
        requests[3].messages().last(),
        Some(&ModelMessage::ToolResult {
            call_id: DELEGATE_CALL.to_string(),
            content: answer.to_string(),
            name: "delegate".to_string(),
        })
    );
    assert_eq!(
        reported_requests(&outcome),
        [
            (ModelRequestPurpose::Turn, None),
            (ModelRequestPurpose::Delegated, Some(DELEGATE_CALL)),
            (ModelRequestPurpose::Delegated, Some(DELEGATE_CALL)),
            (ModelRequestPurpose::Turn, None),
        ]
    );
    assert_eq!((outcome.usage.input, outcome.usage.output), (40, 20));
    assert!(matches!(
        outcome.report.tool_calls(),
        [ToolActivity::Delegate {
            model_requests: 2,
            outcome: DelegateOutcome::Answered,
            tool_calls: 1,
            ..
        }]
    ));
    let activity = &outcome.report.tool_calls()[0];
    assert_eq!((activity.name(), activity.path()), ("delegate", ""));
    assert!(
        activity
            .to_string()
            .starts_with("delegate (answered, 2 requests, 1 tool calls; "),
        "{activity}"
    );
    assert_eq!(
        delegate_result(&events),
        (answer.to_string(), ToolCallStatus::Completed)
    );
}

#[tokio::test]
async fn a_childs_requests_and_tool_calls_are_streamed_under_their_delegate_call() {
    // Arrange
    // The run of `answered_run` is the whole fixture.

    // Act
    let AnsweredRun {
        events, lifecycle, ..
    } = answered_run().await;

    // Assert
    let request_events = events
        .iter()
        .filter_map(|kind| match kind {
            RunEventKind::ModelRequestCompleted {
                delegate_call_id,
                usage,
                ..
            } => Some((delegate_call_id.as_deref(), usage.input)),
            _ => None,
        })
        .collect::<Vec<_>>();
    assert_eq!(
        request_events,
        [
            (None, 10),
            (Some(DELEGATE_CALL), 10),
            (Some(DELEGATE_CALL), 10),
            (None, 10),
        ]
    );
    let child_calls = events
        .iter()
        .filter_map(|kind| match kind {
            RunEventKind::DelegateToolCall { activity, call_id } => {
                Some((call_id.as_str(), activity.name.as_str(), activity.status))
            }
            _ => None,
        })
        .collect::<Vec<_>>();
    assert_eq!(
        child_calls,
        [(DELEGATE_CALL, "read", ToolCallStatus::Completed)]
    );
    // The child's own call opens no item of the run.
    let call_items = events
        .iter()
        .filter(|kind| matches!(kind, RunEventKind::ToolCallRequested { .. }))
        .count();
    assert_eq!(call_items, 1);
    let started = lifecycle
        .iter()
        .filter_map(|event| match event.kind() {
            LifecycleEventKind::ModelRequestStarted {
                delegate_call_id,
                request_index,
                ..
            } => Some((delegate_call_id.as_deref(), *request_index)),
            _ => None,
        })
        .collect::<Vec<_>>();
    assert_eq!(
        started,
        [
            (None, 0),
            (Some(DELEGATE_CALL), 1),
            (Some(DELEGATE_CALL), 2),
            (None, 3),
        ]
    );
    let tools = lifecycle
        .iter()
        .filter_map(|event| match event.kind() {
            LifecycleEventKind::ToolRequested {
                delegate_call_id,
                tool_name,
                ..
            } => Some((delegate_call_id.as_deref(), tool_name.as_str())),
            _ => None,
        })
        .collect::<Vec<_>>();
    assert_eq!(tools, [(None, "delegate"), (Some(DELEGATE_CALL), "read")]);
}

#[tokio::test]
async fn a_turn_offers_delegate_only_when_enabled_and_the_name_is_free() {
    // Arrange
    let plain = ScriptedModel::new(vec![ask(), done()]);
    let plain_requests = Arc::clone(&plain.requests);
    let plain = harness(plain);
    let hosted = ScriptedModel::new(vec![ask(), done()]);
    let hosted_requests = Arc::clone(&hosted.requests);
    let tools = ToolSet::builder()
        .handler(Arc::new(HostDelegate))
        .build()
        .expect("tool set");
    let hosted = harness(hosted).tools(tools);

    // Act
    let (plain_events, plain_outcome) =
        run(&plain, RunRequest::new("find it").output(schema())).await;
    let (hosted_events, hosted_outcome) = run(&hosted, delegating(Delegation::new())).await;

    // Assert
    assert_eq!(
        tool_names(&plain_requests.lock().expect("requests lock")[0]),
        ["read"]
    );
    assert_eq!(
        delegate_result(&plain_events).1,
        ToolCallStatus::Unavailable
    );
    assert_eq!(
        reported_requests(&plain_outcome),
        [
            (ModelRequestPurpose::Turn, None),
            (ModelRequestPurpose::Turn, None)
        ]
    );
    // A host tool named `delegate` keeps the name and runs as before.
    assert_eq!(
        tool_names(&hosted_requests.lock().expect("requests lock")[0]),
        ["delegate"]
    );
    assert_eq!(
        delegate_result(&hosted_events),
        ("from the host".to_string(), ToolCallStatus::Completed)
    );
    assert!(matches!(
        hosted_outcome.report.tool_calls(),
        [ToolActivity::Host { .. }]
    ));
}

#[test]
fn a_delegation_defaults_to_bounded_children_and_answers() {
    // Arrange
    let delegation = Delegation::default();

    // Act
    let bounds = (
        delegation.max_model_requests().get(),
        delegation.max_answer_bytes().get(),
    );

    // Assert
    assert_eq!(bounds, (20, 8 * 1024));
    assert_eq!(delegation, Delegation::new());
}

#[tokio::test]
async fn a_child_without_an_answer_is_reported_in_the_result_and_the_turn_continues() {
    // Arrange
    let cap_one = Delegation::new().with_max_model_requests(NonZeroU32::MIN);
    let cap_answer = Delegation::new().with_max_answer_bytes(NonZeroUsize::MIN.saturating_add(4));
    let failure = || Step::Fail(ModelError::request(io::Error::other("provider down")));
    let cases: Vec<(&str, Delegation, Vec<Step>, DelegateOutcome, u64)> = vec![
        (
            "the delegation's request cap",
            cap_one,
            vec![ask(), read_file("read-1"), done()],
            DelegateOutcome::LimitReached,
            1,
        ),
        (
            "a provider failure",
            Delegation::new(),
            vec![ask(), failure(), done()],
            DelegateOutcome::Failed,
            1,
        ),
        (
            "empty responses",
            Delegation::new(),
            vec![ask(), text(" "), text(" "), done()],
            DelegateOutcome::NoAnswer,
            2,
        ),
        (
            "no question",
            Delegation::new(),
            vec![delegate_call("{}"), done()],
            DelegateOutcome::InvalidArguments,
            0,
        ),
        (
            "arguments that are no object",
            Delegation::new(),
            vec![delegate_call("[]"), done()],
            DelegateOutcome::InvalidArguments,
            0,
        ),
        (
            "an answer over the cap",
            cap_answer,
            vec![ask(), text("añswer"), done()],
            DelegateOutcome::Answered,
            1,
        ),
    ];

    for (name, delegation, steps, expected, child_requests) in cases {
        let harness = harness(ScriptedModel::new(steps));

        // Act
        let (events, outcome) = run(&harness, delegating(delegation)).await;

        // Assert
        assert!(outcome.result.is_ok(), "{name}: {:?}", outcome.result);
        assert!(
            matches!(
                outcome.report.tool_calls(),
                [ToolActivity::Delegate { model_requests, outcome, .. }]
                    if (*outcome, *model_requests) == (expected, child_requests)
            ),
            "{name}: {:?}",
            outcome.report.tool_calls()
        );
        let (result, status) = delegate_result(&events);
        if expected == DelegateOutcome::Answered {
            assert_eq!(
                result,
                "añsw\n[harness] The helper's answer was cut at 5 bytes."
            );
            assert_eq!(status, ToolCallStatus::Completed);
        } else {
            let result: Value = serde_json::from_str(&result).expect("error result");
            assert_eq!(result["status"], expected.as_str(), "{name}");
            assert!(result["hint"].is_string() && result["error"].is_string());
            assert_eq!(status, ToolCallStatus::Rejected, "{name}");
        }
    }
}

#[tokio::test]
async fn a_child_that_cannot_start_fails_only_its_call() {
    // Arrange
    let mut without_text = ScriptedModel::new(vec![ask(), done()]);
    without_text.text_output = false;
    let without_text = harness(without_text);
    let without_repository = Harness::new(
        ScriptedModel::new(vec![ask(), done()]),
        unbounded_context_budget(),
    );

    for harness in [without_text, without_repository] {
        // Act
        let (events, outcome) = run(&harness, delegating(Delegation::new())).await;

        // Assert
        assert!(outcome.result.is_ok(), "{:?}", outcome.result);
        assert!(matches!(
            outcome.report.tool_calls(),
            [ToolActivity::Delegate {
                model_requests: 0,
                outcome: DelegateOutcome::Failed,
                tool_calls: 0,
                ..
            }]
        ));
        assert_eq!(delegate_result(&events).1, ToolCallStatus::Rejected);
        assert_eq!(outcome.report.model_requests().len(), 2);
    }
}

#[tokio::test]
async fn a_childs_requests_and_tool_calls_count_toward_the_runs_limits() {
    // Arrange
    let three = NonZeroU32::MIN.saturating_add(2);
    let ask_twice = Step::Reply(ModelResponse::ToolCalls(vec![
        delegate("delegate-1"),
        delegate("delegate-2"),
    ]));
    let cases = [
        (
            "model requests",
            RunLimits::default().with_max_model_requests(three),
            vec![ask(), read_file("read-1"), text("found")],
            LimitKind::ModelRequests,
            vec![DelegateOutcome::Answered],
        ),
        (
            "tokens of an earlier child of the same response",
            RunLimits::default().with_max_total_tokens(NonZeroU64::MIN.saturating_add(29)),
            vec![ask_twice, text("found")],
            LimitKind::Tokens,
            vec![DelegateOutcome::Answered, DelegateOutcome::LimitReached],
        ),
        (
            "tool calls",
            RunLimits::default().with_max_tool_calls(NonZeroU32::MIN.saturating_add(1)),
            vec![
                ask(),
                read_file("read-1"),
                text("found"),
                read_file("read-2"),
            ],
            LimitKind::ToolCalls,
            vec![DelegateOutcome::Answered],
        ),
        (
            "tokens already spent",
            RunLimits::default().with_max_total_tokens(NonZeroU64::MIN.saturating_add(9)),
            vec![ask()],
            LimitKind::Tokens,
            vec![DelegateOutcome::LimitReached],
        ),
    ];

    for (name, limits, steps, limit, answered) in cases {
        let harness = harness(ScriptedModel::new(steps));

        // Act
        let (_, outcome) = run(&harness, delegating(Delegation::new()).limits(limits)).await;

        // Assert
        assert_eq!(
            error_kind(&outcome),
            Some(ErrorKind::BudgetExhausted(limit)),
            "{name}"
        );
        let delegated = outcome
            .report
            .tool_calls()
            .iter()
            .filter_map(|activity| match activity {
                ToolActivity::Delegate { outcome, .. } => Some(*outcome),
                _ => None,
            })
            .collect::<Vec<_>>();
        assert_eq!(delegated, answered, "{name}");
    }
}

#[tokio::test]
async fn a_child_reads_against_the_turns_comparison_base() {
    // Arrange
    let base = ComparisonBase::fixture("repo");
    let model = ScriptedModel::new(vec![ask(), text("found"), done()]);
    let requests = Arc::clone(&model.requests);
    let harness = harness(model);
    let request = delegating(Delegation::new()).comparison_base(base.clone());

    // Act
    let (_, outcome) = run(&harness, request).await;

    // Assert
    assert!(outcome.result.is_ok(), "{:?}", outcome.result);
    assert_eq!(
        requests.lock().expect("requests lock")[1].tools(),
        [ToolDefinition::read_with_comparison_base(Some(&base))]
    );
}

#[tokio::test]
async fn a_one_shot_turn_delegates_through_its_options_without_a_session() {
    // Arrange
    let harness = harness(ScriptedModel::new(vec![ask(), text(ANSWER), done()]));
    let options = TurnOptions::from_output(schema())
        .with_tools(ToolSet::empty().with_read())
        .with_delegation(Delegation::new());

    // Act
    let outcome = harness.turn("find it", options).await;

    // Assert
    let outcome = outcome.expect("turn");
    assert_eq!(outcome.output(), &json!({}));
    let purposes = outcome
        .report()
        .model_requests()
        .iter()
        .map(ModelRequestActivity::purpose)
        .collect::<Vec<_>>();
    assert_eq!(
        purposes,
        [
            ModelRequestPurpose::Turn,
            ModelRequestPurpose::Delegated,
            ModelRequestPurpose::Turn,
        ]
    );
}

#[tokio::test]
async fn cancelling_the_run_keeps_the_childs_completed_requests_and_charges_the_dropped_one() {
    // Arrange
    let model = ScriptedModel::new(vec![ask(), read_file("read-1"), Step::Hang]);
    let hanging = Arc::clone(&model.hanging);
    let budget = SharedBudget::new();
    let harness = harness(model).store(Arc::new(MemoryStore::new()));
    let session = harness
        .session("delegating", schema())
        .create()
        .await
        .expect("session");
    let request = delegating(Delegation::new()).budget(Arc::new(budget.clone()));
    let run = session.run(request).into_handle();
    let cancel = run.cancel_token();
    let run = tokio::spawn(run.outcome());
    tokio::time::timeout(Duration::from_secs(5), hanging.notified())
        .await
        .expect("the child's second request should start");
    let in_flight = budget.balance();

    // Act
    cancel.cancel();
    let outcome = run.await.expect("run task");
    let stored = session.usage().await.expect("stored usage");

    // Assert
    assert_eq!(error_kind(&outcome), Some(ErrorKind::Cancelled));
    // The session stored the child's completed request as it finished.
    assert_eq!((stored.usage.input, stored.usage.output), (20, 10));
    assert_eq!(
        reported_requests(&outcome),
        [
            (ModelRequestPurpose::Turn, None),
            (ModelRequestPurpose::Delegated, Some(DELEGATE_CALL)),
        ]
    );
    assert_eq!((outcome.usage.input, outcome.usage.output), (20, 10));
    // The dropped request held a reservation and is charged its estimate.
    assert!(in_flight.reserved_tokens > 0);
    let balance = budget.balance();
    assert_eq!(balance.reserved_tokens, 0);
    assert_eq!(
        balance.spent_tokens,
        30 + in_flight.reserved_tokens,
        "{balance:?}"
    );
}
