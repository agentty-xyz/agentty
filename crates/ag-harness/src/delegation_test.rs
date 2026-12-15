//! Delegation tests: a scripted model calls `delegate`, and the child loop
//! that answers shares the turn's model, limits, budget, and report.

use std::collections::VecDeque;
use std::future::poll_fn;
use std::io::{self, Cursor};
use std::num::{NonZeroU32, NonZeroU64, NonZeroUsize};
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use async_trait::async_trait;
use futures_core::Stream;
use serde_json::{Value, json};
use tokio::sync::{Notify, Semaphore};

use super::{
    CHILD_PROMPT, DelegateModelWarning, Delegation, MODEL_REQUESTS_HINT, TOOL_CALLS_HINT,
    TURN_LIMIT_HINT, UNANSWERED_HINT,
};
use crate::budget::{BudgetLedger, Estimate, Reservation, SharedBudget, Unlimited};
use crate::catalog::{
    Capabilities, ModelCatalog, ModelHandle, ModelId, ModelSpec, Pricing, PricingSource, Role,
};
use crate::comparison::ComparisonBase;
use crate::context_budget_fixture::unbounded_context_budget;
use crate::error::ErrorKind;
use crate::event::{Item, RunEventKind, ToolCallOutcome, ToolCallStatus};
use crate::file_system::MockFileSystem;
use crate::harness::{Harness, HarnessBuildError, HarnessBuilder};
use crate::lifecycle::{LifecycleEvent, LifecycleEventKind};
use crate::limit::{LimitKind, RunLimits};
use crate::memory_store::MemoryStore;
use crate::model::{
    CompletionMetadata, CompletionUsage, Model, ModelCompletion, ModelError, ModelMessage,
    ModelMetadata, ModelRequest, ModelResponse, ReasoningEffort, TruncatedResponse,
};
use crate::model_profile::ModelProfile;
use crate::model_registry::{ModelCapabilities, ModelRegistry};
use crate::recovery::ExecutionIdentity;
use crate::repository::Repository;
use crate::request_option::GenerationParams;
use crate::run::{Run, RunOutcome, RunOutput, RunRequest, Usage};
use crate::schema_contract::{self, OutputSchema};
use crate::tool::{
    ArgumentRepair, ToolCall, ToolContext, ToolDefinition, ToolEffects, ToolError, ToolHandler,
    ToolOutput, ToolSet,
};
use crate::turn::{
    DelegateOutcome, ModelRequestActivity, ModelRequestPurpose, ToolActivity, TurnOptions,
};
use crate::usage::Cost;

/// Provider identifier of the scripted `delegate` call.
const DELEGATE_CALL: &str = "delegate-1";

/// Summary of the scripted child's answer.
const ANSWER: &str = "It is declared in the root manifest.";

/// First line of every file of the fixture repository.
const MANIFEST_LINE: &str = "[workspace]";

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
/// and 5 output tokens for every reply, with the cost its endpoint charged
/// when it has one, and records every request.
struct ScriptedModel {
    cost_micro_usd: Option<u64>,
    hanging: Arc<Notify>,
    /// Free permits recorded while the model answers each request.
    permits: Option<PermitProbe>,
    /// Whether the model rejects a schema that asks for `locations`, as a
    /// delegated child's does.
    rejects_locations: bool,
    /// Whether the model declares that its endpoint reports its cost.
    reports_cost: bool,
    requests: Arc<Mutex<Vec<ModelRequest>>>,
    /// Provider and model name reported as metadata, if any.
    served: Option<(&'static str, &'static str)>,
    /// Whether the model reports no usage with its replies.
    silent: bool,
    steps: Mutex<VecDeque<Step>>,
}

impl ScriptedModel {
    fn new(steps: Vec<Step>) -> Self {
        Self {
            cost_micro_usd: None,
            hanging: Arc::new(Notify::new()),
            permits: None,
            rejects_locations: false,
            reports_cost: false,
            requests: Arc::new(Mutex::new(Vec::new())),
            served: None,
            silent: false,
            steps: Mutex::new(steps.into()),
        }
    }

    /// Returns this model reporting `name` of `provider` as its metadata.
    fn served(mut self, provider: &'static str, name: &'static str) -> Self {
        self.served = Some((provider, name));

        self
    }
}

/// Free permits of the session and delegate models' concurrency caps, set
/// once their catalog is built, which a model records while it answers
/// each request.
#[derive(Clone, Default)]
struct PermitProbe {
    caps: Arc<OnceLock<(Arc<Semaphore>, Arc<Semaphore>)>>,
    observed: Arc<Mutex<Vec<(usize, usize)>>>,
}

#[async_trait]
impl Model for ScriptedModel {
    fn metadata(&self) -> Option<ModelMetadata> {
        self.served
            .map(|(provider, name)| ModelMetadata::new(provider, name).expect("metadata"))
    }

    fn endpoint(&self) -> Option<String> {
        self.served
            .map(|(provider, _)| format!("https://{provider}.test"))
    }

    fn reports_cost(&self) -> bool {
        self.reports_cost
    }

    async fn complete(&self, request: ModelRequest) -> Result<ModelCompletion, ModelError> {
        self.requests.lock().expect("requests lock").push(request);
        if let Some(probe) = &self.permits {
            let (session, delegate) = probe.caps.get().expect("caps set");
            probe
                .observed
                .lock()
                .expect("observed lock")
                .push((session.available_permits(), delegate.available_permits()));
        }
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
                    .with_output_tokens(Some(5))
                    .with_cost_micro_usd(self.cost_micro_usd);

                Ok(ModelCompletion::new(
                    CompletionMetadata::new("stop").with_usage((!self.silent).then_some(usage)),
                    response,
                ))
            }
        }
    }

    fn validate_schema(&self, schema: &OutputSchema) -> Result<(), ModelError> {
        if self.rejects_locations && schema.value()["properties"]["locations"].is_object() {
            return Err(ModelError::UnsupportedOutputSchema {
                reason: "arrays are not supported".to_string(),
            });
        }

        Ok(())
    }
}

/// Admits every request but its `refused`th, zero-based, which it refuses
/// at its cost cap.
struct RefusingLedger {
    refused: usize,
    reservations: AtomicUsize,
}

#[async_trait]
impl BudgetLedger for RefusingLedger {
    async fn reserve(&self, estimate: Estimate) -> Result<Reservation, LimitKind> {
        if self.reservations.fetch_add(1, Ordering::SeqCst) == self.refused {
            return Err(LimitKind::Cost);
        }

        Unlimited.reserve(estimate).await
    }

    fn commit(&self, reservation: Reservation, actual: &Usage, cost: Option<Cost>) {
        Unlimited.commit(reservation, actual, cost);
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

/// Returns a child's answer `summary` that cites each of `quotes` on the
/// first line of the manifest.
fn cites(summary: &str, quotes: &[&str]) -> Step {
    let locations = quotes
        .iter()
        .map(|quote| json!({"path": "Cargo.toml", "line": 1, "quote": quote}))
        .collect::<Vec<_>>();

    Step::Reply(ModelResponse::Output(
        json!({"found": true, "locations": locations, "summary": summary}),
    ))
}

/// Returns a child's answer `summary` whose one location matches the
/// manifest.
fn answers(summary: &str) -> Step {
    cites(summary, &[MANIFEST_LINE])
}

/// Returns the delegating model's final answer.
fn done() -> Step {
    Step::Reply(ModelResponse::Output(json!({})))
}

/// Runs `request` on `harness` and returns its events and outcome.
async fn run(harness: &Harness, request: RunRequest) -> (Vec<RunEventKind>, RunOutcome) {
    drain(harness.run(request)).await
}

/// Returns the events and outcome of `run`.
async fn drain(run: Run) -> (Vec<RunEventKind>, RunOutcome) {
    let (mut stream, handle) = run.into_parts();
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

/// Returns the hint of the result the `delegate` call was answered with in
/// `events`, or `None` for a verified answer.
fn delegate_hint(events: &[RunEventKind]) -> Option<String> {
    delegate_json(events)["hint"].as_str().map(str::to_string)
}

/// Returns the JSON result the `delegate` call was answered with in
/// `events`.
fn delegate_json(events: &[RunEventKind]) -> Value {
    serde_json::from_str(&delegate_result(events).0).expect("JSON result")
}

/// Returns the corrections and verification the `delegate` call's item
/// reports in `events`, or `None` for a call without an answer.
fn delegate_check(events: &[RunEventKind]) -> Option<(u32, bool)> {
    events.iter().find_map(|kind| match kind {
        RunEventKind::ItemCompleted {
            item: Item::ToolCall(item),
            ..
        } if item.call_id == DELEGATE_CALL => match item.outcome {
            Some(ToolCallOutcome::Delegate {
                corrections,
                verified,
                ..
            }) => Some((corrections, verified)),
            _ => None,
        },
        _ => None,
    })
}

/// Returns whether the `delegate` call's item in `events` and its activity
/// in `outcome` each report an answer that found nothing.
fn delegate_not_found(events: &[RunEventKind], outcome: &RunOutcome) -> [bool; 2] {
    let item = events.iter().any(|kind| {
        matches!(
            kind,
            RunEventKind::ItemCompleted {
                item: Item::ToolCall(item),
                ..
            } if matches!(
                item.outcome,
                Some(ToolCallOutcome::Delegate { not_found: true, .. })
            )
        )
    });
    let activity = outcome.report.tool_calls().iter().any(|activity| {
        matches!(
            activity,
            ToolActivity::Delegate {
                not_found: true,
                ..
            }
        )
    });

    [item, activity]
}

/// Returns the model requests, corrections, and verification of each
/// `delegate` call `outcome` reports.
fn delegate_activity(outcome: &RunOutcome) -> Vec<(u64, u32, bool)> {
    outcome
        .report
        .tool_calls()
        .iter()
        .filter_map(|activity| match activity {
            ToolActivity::Delegate {
                corrections,
                model_requests,
                verified,
                ..
            } => Some((*model_requests, *corrections, *verified)),
            _ => None,
        })
        .collect()
}

/// Returns how each `delegate` call of `outcome`'s report was answered.
fn delegate_outcomes(outcome: &RunOutcome) -> Vec<DelegateOutcome> {
    outcome
        .report
        .tool_calls()
        .iter()
        .filter_map(|activity| match activity {
            ToolActivity::Delegate { outcome, .. } => Some(*outcome),
            _ => None,
        })
        .collect()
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
    let model = ScriptedModel::new(vec![ask(), read_file("read-1"), answers(ANSWER), done()]);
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
    let answer = json!({
        "locations": [{"line": 1, "path": "Cargo.toml", "quote": MANIFEST_LINE}],
        "status": "verified",
        "summary": ANSWER,
    })
    .to_string();
    let answer_schema = schema_contract::delegate_answer_schema().expect("answer schema");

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
    assert_eq!(
        requests[1].schema().map(OutputSchema::value),
        Some(answer_schema.value())
    );
    // The prompt names every field of the answer, and the tool tells the
    // delegating model how an unchecked answer is marked.
    for field in ["summary", "found", "locations", "path", "line", "quote"] {
        assert!(CHILD_PROMPT.contains(&format!("`{field}`")), "{field}");
    }
    assert!(
        requests[0].tools()[1]
            .description()
            .contains("`unverified`")
    );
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
            content: answer.clone(),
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
            corrections: 0,
            model_requests: 2,
            outcome: DelegateOutcome::Answered,
            tool_calls: 1,
            verified: true,
            ..
        }]
    ));
    let activity = &outcome.report.tool_calls()[0];
    assert_eq!((activity.name(), activity.path()), ("delegate", ""));
    assert!(
        activity
            .to_string()
            .starts_with("delegate (answered, verified, 2 requests, 1 tool calls; "),
        "{activity}"
    );
    assert_eq!(
        delegate_result(&events),
        (answer, ToolCallStatus::Completed)
    );
    assert_eq!(delegate_check(&events), Some((0, true)));
}

#[tokio::test]
async fn a_wrong_quote_gets_one_correction_and_the_corrected_answer_is_verified() {
    // Arrange
    let wrong = json!({
        "found": true,
        "locations": [{"path": "Cargo.toml", "line": 1, "quote": "[package]"}],
        "summary": ANSWER,
    });
    let model = ScriptedModel::new(vec![
        ask(),
        cites(ANSWER, &["[package]"]),
        read_file("read-1"),
        answers(ANSWER),
        done(),
    ]);
    let requests = Arc::clone(&model.requests);
    let harness = harness(model);

    // Act
    let (events, outcome) = run(&harness, delegating(Delegation::new())).await;

    // Assert
    assert!(outcome.result.is_ok(), "{:?}", outcome.result);
    let requests = requests.lock().expect("requests lock");
    // The correction continues the child's conversation with what the
    // harness found, and keeps its tool and schema.
    assert!(matches!(
        requests[2].messages(),
        [
            ModelMessage::System(prompt),
            ModelMessage::User(question),
            ModelMessage::Assistant(first),
            ModelMessage::User(feedback),
        ] if prompt == CHILD_PROMPT
            && question == QUESTION
            && serde_json::from_str::<Value>(first).ok().as_ref() == Some(&wrong)
            && feedback.contains(
                "\n- `Cargo.toml` line 1: the quoted text is not at or near that line\n"
            )
            && !feedback.contains(MANIFEST_LINE)
    ));
    assert_eq!(delegate_not_found(&events, &outcome), [false, false]);
    assert_eq!(tool_names(&requests[2]), ["read"]);
    assert_eq!(requests[2].schema(), requests[1].schema());
    assert_eq!(delegate_json(&events)["status"], "verified");
    assert_eq!(delegate_hint(&events), None);
    assert_eq!(delegate_activity(&outcome), [(3, 1, true)]);
    assert_eq!(delegate_check(&events), Some((1, true)));
    assert_eq!(outcome.report.tool_calls().len(), 1);
    let activity = outcome.report.tool_calls()[0].to_string();
    assert!(activity.starts_with("delegate (answered, verified, 3 requests, 1 tool calls; "));
}

#[tokio::test]
async fn a_quote_near_its_cited_line_is_verified_at_the_line_that_holds_it() {
    // Arrange
    let miscounted = Step::Reply(ModelResponse::Output(json!({
        "found": true,
        "locations": [{"path": "Cargo.toml", "line": 4, "quote": MANIFEST_LINE}],
        "summary": ANSWER,
    })));
    let harness = harness(ScriptedModel::new(vec![ask(), miscounted, done()]));

    // Act
    let (events, outcome) = run(&harness, delegating(Delegation::new())).await;

    // Assert
    assert!(outcome.result.is_ok(), "{:?}", outcome.result);
    assert_eq!(
        delegate_json(&events),
        json!({
            "locations": [{"line": 1, "path": "Cargo.toml", "quote": MANIFEST_LINE}],
            "status": "verified",
            "summary": ANSWER,
        })
    );
    assert_eq!(delegate_activity(&outcome), [(1, 0, true)]);
}

#[tokio::test]
async fn an_answer_that_found_nothing_is_not_found_unless_it_withdraws_what_it_cited() {
    // Arrange
    let nothing = || {
        Step::Reply(ModelResponse::Output(json!({
            "found": false,
            "locations": [],
            "summary": "It is declared in src/missing.rs.",
        })))
    };
    let honest = vec![ask(), nothing(), done()];
    let withdrawn = vec![ask(), cites(ANSWER, &["[package]"]), nothing(), done()];

    // Act
    let (honest_events, honest_outcome) = run(
        &harness(ScriptedModel::new(honest)),
        delegating(Delegation::new()),
    )
    .await;
    let (withdrawn_events, withdrawn_outcome) = run(
        &harness(ScriptedModel::new(withdrawn)),
        delegating(Delegation::new()),
    )
    .await;

    // Assert
    assert!(honest_outcome.result.is_ok() && withdrawn_outcome.result.is_ok());
    // Nothing found is neither verified nor corrected.
    let result = delegate_json(&honest_events);
    assert_eq!(result["status"], "not_found");
    assert_eq!(result["locations"], json!([]));
    assert!(delegate_hint(&honest_events).is_some_and(|hint| hint.contains("nothing")));
    assert_eq!(delegate_activity(&honest_outcome), [(1, 0, false)]);
    assert_eq!(delegate_check(&honest_events), Some((0, false)));
    assert_eq!(
        delegate_not_found(&honest_events, &honest_outcome),
        [true, true]
    );
    assert_eq!(delegate_result(&honest_events).1, ToolCallStatus::Completed);
    let activity = honest_outcome.report.tool_calls()[0].to_string();
    assert!(activity.starts_with("delegate (answered, not found, 1 requests, 0 tool calls; "));
    // A correction answered by dropping the citation keeps the first
    // answer with its failing location.
    let result = delegate_json(&withdrawn_events);
    assert_eq!(result["status"], "unverified");
    assert_eq!(result["summary"], ANSWER);
    assert_eq!(
        result["locations"],
        json!([{"line": 1, "path": "Cargo.toml", "quote": "[package]", "verified": false}])
    );
    assert_eq!(delegate_activity(&withdrawn_outcome), [(2, 1, false)]);
    assert_eq!(
        delegate_not_found(&withdrawn_events, &withdrawn_outcome),
        [false, false]
    );
}

#[tokio::test]
async fn an_answer_still_wrong_after_its_correction_is_returned_unverified() {
    // Arrange
    let quotes = [MANIFEST_LINE, "[package]"];
    let model = ScriptedModel::new(vec![
        ask(),
        cites(ANSWER, &quotes),
        cites(ANSWER, &quotes),
        done(),
    ]);
    let requests = Arc::clone(&model.requests);
    let harness = harness(model);

    // Act
    let (events, outcome) = run(&harness, delegating(Delegation::new())).await;

    // Assert
    assert!(outcome.result.is_ok(), "{:?}", outcome.result);
    // The child is asked once more, not until it gets it right.
    assert_eq!(requests.lock().expect("requests lock").len(), 4);
    let result = delegate_json(&events);
    assert_eq!(result["status"], "unverified");
    assert_eq!(result["summary"], ANSWER);
    assert_eq!(
        result["locations"],
        json!([
            {"line": 1, "path": "Cargo.toml", "quote": MANIFEST_LINE},
            {"line": 1, "path": "Cargo.toml", "quote": "[package]", "verified": false},
        ])
    );
    assert!(delegate_hint(&events).is_some_and(|hint| hint.contains("Check the cited places")));
    assert_eq!(delegate_result(&events).1, ToolCallStatus::Completed);
    assert_eq!(delegate_outcomes(&outcome), [DelegateOutcome::Answered]);
    assert_eq!(delegate_activity(&outcome), [(2, 1, false)]);
    assert_eq!(delegate_check(&events), Some((1, false)));
    let activity = outcome.report.tool_calls()[0].to_string();
    assert!(activity.starts_with("delegate (answered, unverified, 2 requests, 0 tool calls; "));
}

#[tokio::test]
async fn a_correction_that_cannot_run_or_gives_no_answer_leaves_the_first_answer_unverified() {
    // Arrange
    let wrong = || cites(ANSWER, &["[package]"]);
    let failure = || Step::Fail(ModelError::request(io::Error::other("provider down")));
    let cap = |requests: u32| {
        Delegation::new().with_max_model_requests(NonZeroU32::MIN.saturating_add(requests - 1))
    };
    let run_requests =
        RunLimits::default().with_max_model_requests(NonZeroU32::MIN.saturating_add(2));
    let cases = vec![
        (
            "the delegation's request cap is spent",
            cap(1),
            RunLimits::default(),
            vec![ask(), wrong(), done()],
            (1, 0),
        ),
        (
            "the run keeps its last request back",
            Delegation::new(),
            run_requests,
            vec![ask(), wrong(), done()],
            (1, 0),
        ),
        (
            "the correction stops at the delegation's request cap",
            cap(2),
            RunLimits::default(),
            vec![ask(), wrong(), read_file("read-1"), done()],
            (2, 1),
        ),
        (
            "the correction fails",
            Delegation::new(),
            RunLimits::default(),
            vec![ask(), wrong(), failure(), done()],
            (2, 1),
        ),
    ];

    for (name, delegation, limits, steps, (child_requests, corrections)) in cases {
        let harness = harness(ScriptedModel::new(steps));

        // Act
        let (events, outcome) = run(&harness, delegating(delegation).limits(limits)).await;

        // Assert
        assert!(outcome.result.is_ok(), "{name}: {:?}", outcome.result);
        let result = delegate_json(&events);
        assert_eq!(result["status"], "unverified", "{name}");
        assert_eq!(result["locations"][0]["verified"], false, "{name}");
        assert_eq!(
            delegate_activity(&outcome),
            [(child_requests, corrections, false)],
            "{name}"
        );
        assert_eq!(
            delegate_check(&events),
            Some((corrections, false)),
            "{name}"
        );
    }
}

#[tokio::test]
async fn invalid_output_is_the_loops_to_correct_and_spends_no_verification_correction() {
    // Arrange
    let invalid = Step::Reply(ModelResponse::Output(json!({"summary": ANSWER})));
    let harness = harness(ScriptedModel::new(vec![
        ask(),
        invalid,
        cites(ANSWER, &["[package]"]),
        answers(ANSWER),
        done(),
    ]));

    // Act
    let (events, outcome) = run(&harness, delegating(Delegation::new())).await;

    // Assert
    assert!(outcome.result.is_ok(), "{:?}", outcome.result);
    assert_eq!(delegate_json(&events)["status"], "verified");
    // The invalid output is re-requested by the loop; the wrong quote
    // after it still gets the one correction.
    assert_eq!(delegate_activity(&outcome), [(3, 1, true)]);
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
    let cap_answer = Delegation::new().with_max_answer_bytes(NonZeroUsize::MIN.saturating_add(149));
    let long_answer = "añswer ".repeat(64);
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
            vec![ask(), answers(&long_answer), done()],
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
            // The result drops its location and cuts the summary to fit,
            // and is still JSON.
            assert!(result.len() <= 150, "{result}");
            let result: Value = serde_json::from_str(&result).expect("answer result");
            assert_eq!(result["status"], "verified");
            assert_eq!(result["omitted_locations"], 1);
            assert!(
                result["summary"]
                    .as_str()
                    .is_some_and(|summary| summary.starts_with("añswer añswer")),
                "{result}"
            );
            assert_eq!(status, ToolCallStatus::Completed);
            assert_eq!(delegate_check(&events), Some((0, true)));
        } else {
            assert_eq!(delegate_check(&events), None, "{name}");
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
    let mut without_schema = ScriptedModel::new(vec![ask(), done()]);
    without_schema.rejects_locations = true;
    let without_schema = harness(without_schema);
    let without_repository = Harness::new(
        ScriptedModel::new(vec![ask(), done()]),
        unbounded_context_budget(),
    );

    for harness in [without_schema, without_repository] {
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
    let ask_twice = Step::Reply(ModelResponse::ToolCalls(vec![
        delegate(DELEGATE_CALL),
        delegate("delegate-2"),
    ]));
    let cases = [
        (
            "tokens of an earlier child of the same response",
            RunLimits::default().with_max_total_tokens(NonZeroU64::MIN.saturating_add(29)),
            vec![ask_twice, answers("found")],
            vec![DelegateOutcome::Answered, DelegateOutcome::LimitReached],
        ),
        (
            "tokens already spent",
            RunLimits::default().with_max_total_tokens(NonZeroU64::MIN.saturating_add(9)),
            vec![ask()],
            vec![DelegateOutcome::LimitReached],
        ),
    ];

    for (name, limits, steps, answered) in cases {
        let harness = harness(ScriptedModel::new(steps));

        // Act
        let (events, outcome) = run(&harness, delegating(Delegation::new()).limits(limits)).await;

        // Assert
        assert_eq!(
            error_kind(&outcome),
            Some(ErrorKind::BudgetExhausted(LimitKind::Tokens)),
            "{name}"
        );
        assert_eq!(delegate_outcomes(&outcome), answered, "{name}");
        if answered == [DelegateOutcome::LimitReached] {
            assert_eq!(delegate_hint(&events).as_deref(), Some(TURN_LIMIT_HINT));
        }
    }
}

#[tokio::test]
async fn a_child_leaves_the_run_a_request_and_a_tool_call_to_use_its_answer() {
    // Arrange
    let requests = |max: u32| {
        RunLimits::default().with_max_model_requests(NonZeroU32::MIN.saturating_add(max - 1))
    };
    let tool_calls = |max: u32| {
        RunLimits::default().with_max_tool_calls(NonZeroU32::MIN.saturating_add(max - 1))
    };
    let cases = [
        (
            "a child that answers within the requests left",
            requests(4),
            vec![ask(), read_file("read-1"), answers("found"), done()],
            DelegateOutcome::Answered,
            None,
        ),
        (
            "a child stopped at the request kept back",
            requests(3),
            vec![ask(), read_file("read-1"), done()],
            DelegateOutcome::LimitReached,
            Some(MODEL_REQUESTS_HINT),
        ),
        (
            "a call refused for the request kept back",
            requests(2),
            vec![ask(), done()],
            DelegateOutcome::LimitReached,
            Some(MODEL_REQUESTS_HINT),
        ),
        (
            "a child that leaves the run a tool call",
            tool_calls(3),
            vec![
                ask(),
                read_file("read-1"),
                answers("found"),
                read_file("read-2"),
                done(),
            ],
            DelegateOutcome::Answered,
            None,
        ),
        (
            "a call refused for the tool call kept back",
            tool_calls(2),
            vec![ask(), done()],
            DelegateOutcome::LimitReached,
            Some(TOOL_CALLS_HINT),
        ),
    ];

    for (name, limits, steps, answered, hint) in cases {
        let harness = harness(ScriptedModel::new(steps));

        // Act
        let (events, outcome) = run(&harness, delegating(Delegation::new()).limits(limits)).await;

        // Assert
        assert!(outcome.result.is_ok(), "{name}: {:?}", outcome.result);
        assert_eq!(delegate_outcomes(&outcome), [answered], "{name}");
        assert_eq!(delegate_hint(&events).as_deref(), hint, "{name}");
    }
}

#[tokio::test]
async fn a_child_the_budget_ledger_refuses_says_the_run_is_at_its_limit() {
    // Arrange
    let ledger = RefusingLedger {
        refused: 1,
        reservations: AtomicUsize::new(0),
    };
    let harness = harness(ScriptedModel::new(vec![ask(), done()]));
    let request = delegating(Delegation::new()).budget(Arc::new(ledger));

    // Act
    let (events, outcome) = run(&harness, request).await;

    // Assert
    assert!(outcome.result.is_ok(), "{:?}", outcome.result);
    assert_eq!(delegate_outcomes(&outcome), [DelegateOutcome::LimitReached]);
    assert_eq!(delegate_hint(&events).as_deref(), Some(TURN_LIMIT_HINT));
}

#[tokio::test]
async fn a_childs_answer_still_cut_short_at_the_output_limit_counts_as_none() {
    // Arrange
    let cut = |answer: &str| {
        Step::Reply(ModelResponse::Truncated(TruncatedResponse::new(
            "length", answer,
        )))
    };
    let partial = vec![
        ask(),
        cut("{\"summary\": \"part "),
        cut("of "),
        cut("it"),
        done(),
    ];
    let blank = vec![ask(), cut(""), cut(" "), cut(""), done()];

    for steps in [partial, blank] {
        // Act
        let (events, outcome) = run(
            &harness(ScriptedModel::new(steps)),
            delegating(Delegation::new()),
        )
        .await;

        // Assert
        assert!(outcome.result.is_ok(), "{:?}", outcome.result);
        assert_eq!(delegate_outcomes(&outcome), [DelegateOutcome::NoAnswer]);
        assert_eq!(delegate_activity(&outcome), [(3, 0, false)]);
        assert_eq!(delegate_hint(&events).as_deref(), Some(UNANSWERED_HINT));
    }
}

#[tokio::test]
async fn a_child_reads_against_the_turns_comparison_base() {
    // Arrange
    let base = ComparisonBase::fixture("repo");
    let model = ScriptedModel::new(vec![ask(), answers("found"), done()]);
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
async fn a_childs_requests_are_priced_like_the_turns_own_at_the_cost_the_endpoint_reports() {
    // Arrange
    // The child answers, and then once more for its correction.
    let mut model = ScriptedModel::new(vec![
        ask(),
        cites(ANSWER, &["[package]"]),
        answers(ANSWER),
        done(),
    ]);
    model.cost_micro_usd = Some(7);
    let harness = harness(model).store(Arc::new(MemoryStore::new()));
    let session = harness
        .session("priced", schema())
        .create()
        .await
        .expect("session");
    let (mut stream, handle) = session.run(delegating(Delegation::new())).into_parts();
    let drain = async {
        let mut costs = Vec::new();
        while let Some(event) = poll_fn(|context| Pin::new(&mut stream).poll_next(context)).await {
            if let RunEventKind::ModelRequestCompleted { cost, .. } = event.kind {
                costs.push(cost.map(|cost| (cost.micro_usd, cost.pricing)));
            }
        }

        costs
    };

    // Act
    let (costs, outcome) = tokio::join!(drain, handle.outcome());
    let stored = session.usage().await.expect("stored usage");

    // Assert
    let charged = |micro_usd| Some((micro_usd, PricingSource::Endpoint));
    assert_eq!(costs, [charged(7); 4]);
    assert_eq!(delegate_activity(&outcome), [(2, 1, true)]);
    let total = outcome.cost.map(|cost| (cost.micro_usd, cost.pricing));
    assert_eq!(total, charged(28));
    assert_eq!(
        stored.cost.map(|cost| (cost.micro_usd, cost.pricing)),
        total
    );
}

#[tokio::test]
async fn repaired_calls_are_reported_at_the_turns_own_activity_indexes() {
    // Arrange
    let repaired_read = |id: &str| {
        let arguments = json!({"action": "file", "path": "Cargo.toml", "limit": "1"});
        let call = ToolCall::from_json(id.to_string(), "read", &arguments.to_string(), None)
            .expect("read call");

        Step::Reply(ModelResponse::ToolCall(call))
    };
    let steps = vec![
        ask(),
        repaired_read("child-read"),
        answers(ANSWER),
        repaired_read("own-read"),
        done(),
    ];
    let harness = harness(ScriptedModel::new(steps));

    // Act
    let (_, outcome) = run(&harness, delegating(Delegation::new())).await;

    // Assert
    assert!(outcome.result.is_ok(), "{:?}", outcome.result);
    assert!(matches!(
        outcome.report.tool_calls(),
        [ToolActivity::Delegate { .. }, ToolActivity::Read { .. }]
    ));
    // The child's repaired read stays out of the turn's list, which names
    // only the turn's own read, after the `delegate` call.
    let repaired = outcome
        .report
        .repaired_tool_calls()
        .iter()
        .map(|call| (call.call_index(), call.tool(), call.repairs()))
        .collect::<Vec<_>>();
    assert_eq!(
        repaired,
        [(1, "read", &[ArgumentRepair::ConvertedScalar][..])]
    );
}

#[tokio::test]
async fn a_one_shot_turn_delegates_through_its_options_without_a_session() {
    // Arrange
    let harness = harness(ScriptedModel::new(vec![ask(), answers(ANSWER), done()]));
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

/// Catalog identifier of the session's model in [`models`].
const SMART: &str = "host/smart";

/// Catalog identifier of the model named for children in [`models`].
const CHEAP: &str = "host/cheap";

/// Prices of [`SMART`]: 55 micro-USD for each scripted reply.
const SMART_PRICING: Pricing = Pricing::new(3_000_000, 5_000_000);

/// Prices of [`CHEAP`]: 15 micro-USD for each scripted reply.
const CHEAP_PRICING: Pricing = Pricing::new(1_000_000, 1_000_000);

/// Most output tokens the delegating turn of [`named_run`] asks for.
const TURN_MAX_OUTPUT: u32 = 64;

/// Cataloged maximum output of [`CHEAP`].
const CHEAP_MAX_OUTPUT: u64 = 777;

/// Ledger that admits every model request and records its estimated output
/// tokens and the micro-USD it was charged.
#[derive(Default)]
struct RecordingLedger {
    charged: Mutex<Vec<Option<u64>>>,
    estimated_output: Mutex<Vec<u64>>,
}

#[async_trait]
impl BudgetLedger for RecordingLedger {
    async fn reserve(&self, estimate: Estimate) -> Result<Reservation, LimitKind> {
        self.estimated_output
            .lock()
            .expect("estimates lock")
            .push(estimate.output_tokens);

        Ok(Reservation::new(estimate, drop))
    }

    fn commit(&self, _reservation: Reservation, _actual: &Usage, cost: Option<Cost>) {
        self.charged
            .lock()
            .expect("charged lock")
            .push(cost.map(|cost| cost.micro_usd));
    }
}

/// Returns the specification of the host model `id` that makes tool calls
/// at `pricing`, one request in flight at a time.
fn spec(id: &str, pricing: Pricing) -> ModelSpec {
    ModelSpec::new(id)
        .with_profile(ModelProfile::new(1_000_000))
        .with_capabilities(Capabilities::NONE.with_tool_calls(true))
        .with_pricing(pricing)
        .with_max_concurrency(NonZeroU32::MIN)
}

/// Returns a catalog of two models of the provider `host`: `smart` as
/// [`SMART`] in the smart role, and `cheap` as [`CHEAP`] with a maximum
/// output of [`CHEAP_MAX_OUTPUT`].
fn models(smart: ScriptedModel, cheap: ScriptedModel) -> Arc<ModelCatalog> {
    let cheap_spec = spec(CHEAP, CHEAP_PRICING).with_max_output(CHEAP_MAX_OUTPUT);

    models_with(smart, cheap, cheap_spec)
}

/// Returns the catalog of [`models`] with [`CHEAP`] described by
/// `cheap_spec`.
fn models_with(
    smart: ScriptedModel,
    cheap: ScriptedModel,
    cheap_spec: ModelSpec,
) -> Arc<ModelCatalog> {
    let catalog = ModelCatalog::builder()
        .model(
            spec(SMART, SMART_PRICING),
            Arc::new(smart.served("host", "smart")),
        )
        .model(cheap_spec, Arc::new(cheap.served("host", "cheap")))
        .assign(Role::SMART, [SMART])
        .build()
        .expect("catalog should build");

    Arc::new(catalog)
}

/// Returns the entry `id` of `catalog`.
fn entry(catalog: &ModelCatalog, id: &str) -> ModelHandle {
    catalog
        .resolve(&ModelId::new(id).into())
        .expect("cataloged model")
}

/// Returns the builder of a harness on `catalog`'s smart model that offers
/// `read` on the fixture repository and asks for high reasoning effort.
fn cataloged(catalog: &Arc<ModelCatalog>) -> HarnessBuilder {
    Harness::builder()
        .catalog(Arc::clone(catalog))
        .repository(Repository::fixture("repo"))
        .tools(ToolSet::empty().with_read())
        .file_system(files())
        .model_reasoning_effort(ReasoningEffort::High)
}

/// Returns the answering model, cost in micro-USD, and `delegate` call of
/// each model request `outcome` reports.
fn answered_by(outcome: &RunOutcome) -> Vec<(Option<&str>, Option<u64>, Option<&str>)> {
    outcome
        .report
        .model_requests()
        .iter()
        .map(|request| {
            (
                request.model().map(ModelId::as_str),
                request.cost().map(|cost| cost.micro_usd),
                request.delegate_call_id(),
            )
        })
        .collect()
}

/// The reasoning effort and maximum output tokens a request asks for, and
/// whether it carries a prompt-cache key.
type Settings = (Option<ReasoningEffort>, Option<u32>, bool);

/// Returns the settings of each of `requests`.
fn settings(requests: &Mutex<Vec<ModelRequest>>) -> Vec<Settings> {
    requests
        .lock()
        .expect("requests lock")
        .iter()
        .map(|request| {
            (
                request.model_reasoning_effort(),
                request.generation().max_output_tokens.map(NonZeroU32::get),
                request.cache_key().is_some(),
            )
        })
        .collect()
}

/// What one run of [`named_run`] sent, charged, and returned.
struct NamedRun {
    /// Settings of the requests [`CHEAP`] answered.
    cheap_settings: Vec<Settings>,
    events: Vec<RunEventKind>,
    harness: Harness,
    ledger: Arc<RecordingLedger>,
    outcome: RunOutcome,
    /// Free permits of [`SMART`] and [`CHEAP`] during each request
    /// [`CHEAP`] answered.
    permits: Vec<(usize, usize)>,
    /// Settings of the requests [`SMART`] answered.
    smart_settings: Vec<Settings>,
}

/// Runs a turn of at most [`TURN_MAX_OUTPUT`] output tokens on [`SMART`]
/// that delegates [`QUESTION`], scripted by `smart` and, for the requests
/// that reach [`CHEAP`], by `cheap`, on a harness that names [`CHEAP`] for
/// children when `named` is set.
async fn named_run(smart: Vec<Step>, cheap: Vec<Step>, named: bool) -> NamedRun {
    let smart = ScriptedModel::new(smart);
    let mut cheap = ScriptedModel::new(cheap);
    let probe = PermitProbe::default();
    cheap.permits = Some(probe.clone());
    let smart_requests = Arc::clone(&smart.requests);
    let cheap_requests = Arc::clone(&cheap.requests);
    let catalog = models(smart, cheap);
    let cap = |id: &str| entry(&catalog, id).concurrency().expect("concurrency cap");
    let _ = probe.caps.set((cap(SMART), cap(CHEAP)));
    let ledger = Arc::new(RecordingLedger::default());
    let builder = if named {
        cataloged(&catalog).delegate_model_selector(ModelId::new(CHEAP))
    } else {
        cataloged(&catalog)
    };
    let harness = builder.build().expect("harness should build");
    let max_output = NonZeroU32::new(TURN_MAX_OUTPUT).expect("nonzero output");
    let request = delegating(Delegation::new())
        .generation(GenerationParams::default().with_max_output_tokens(max_output))
        .budget(Arc::clone(&ledger) as Arc<dyn BudgetLedger>);
    let (events, outcome) = run(&harness, request).await;
    let permits = probe.observed.lock().expect("observed lock").clone();

    NamedRun {
        cheap_settings: settings(&cheap_requests),
        events,
        harness,
        ledger,
        outcome,
        permits,
        smart_settings: settings(&smart_requests),
    }
}

#[tokio::test]
async fn a_child_on_a_named_model_is_answered_metered_and_priced_by_that_model() {
    // Arrange
    let smart = vec![ask(), done()];
    let cheap = vec![read_file("read-1"), answers(ANSWER)];

    // Act
    let NamedRun {
        cheap_settings,
        events,
        harness,
        ledger,
        outcome,
        permits,
        smart_settings,
    } = named_run(smart, cheap, true).await;

    // Assert
    assert!(outcome.result.is_ok(), "{:?}", outcome.result);
    assert_eq!(harness.delegate_model().map(ModelId::as_str), Some(CHEAP));
    // The answer is checked against the worktree as on the turn's model.
    assert_eq!(delegate_json(&events)["status"], "verified");
    assert_eq!(delegate_check(&events), Some((0, true)));
    assert_eq!(
        answered_by(&outcome),
        [
            (Some(SMART), Some(55), None),
            (Some(CHEAP), Some(15), Some(DELEGATE_CALL)),
            (Some(CHEAP), Some(15), Some(DELEGATE_CALL)),
            (Some(SMART), Some(55), None),
        ]
    );
    assert_eq!(outcome.cost.map(|cost| cost.micro_usd), Some(140));
    let streamed = events
        .iter()
        .filter_map(|kind| match kind {
            RunEventKind::ModelRequestCompleted {
                cost,
                delegate_call_id: Some(_),
                model,
                ..
            } => Some((
                model.as_ref().map(ModelId::as_str),
                cost.map(|cost| cost.micro_usd),
            )),
            _ => None,
        })
        .collect::<Vec<_>>();
    assert_eq!(streamed, [(Some(CHEAP), Some(15)); 2]);
    // The run's ledger reserves the named model's own maximum output for
    // the child's requests and is charged them at its prices.
    assert_eq!(
        *ledger.estimated_output.lock().expect("estimates lock"),
        [
            u64::from(TURN_MAX_OUTPUT),
            CHEAP_MAX_OUTPUT,
            CHEAP_MAX_OUTPUT,
            u64::from(TURN_MAX_OUTPUT),
        ]
    );
    assert_eq!(
        *ledger.charged.lock().expect("charged lock"),
        [Some(55), Some(15), Some(15), Some(55)]
    );
    // Each of the child's requests holds the named model's permit and
    // leaves the session model's free.
    assert_eq!(permits, [(1, 0), (1, 0)]);
    // The child takes none of the settings chosen for the turn's model,
    // nor the run's prompt-cache key.
    let turn = (Some(ReasoningEffort::High), Some(TURN_MAX_OUTPUT), true);
    assert_eq!(smart_settings, [turn, turn]);
    assert_eq!(cheap_settings, [(None, None, false); 2]);
}

#[tokio::test]
async fn without_a_named_model_a_child_runs_on_the_turns_model_with_its_settings() {
    // Arrange
    let smart = vec![ask(), read_file("read-1"), answers(ANSWER), done()];

    // Act
    let NamedRun {
        cheap_settings,
        harness,
        ledger,
        outcome,
        smart_settings,
        ..
    } = named_run(smart, Vec::new(), false).await;

    // Assert
    assert!(outcome.result.is_ok(), "{:?}", outcome.result);
    assert_eq!(harness.delegate_model(), None);
    assert_eq!(
        answered_by(&outcome),
        [
            (Some(SMART), Some(55), None),
            (Some(SMART), Some(55), Some(DELEGATE_CALL)),
            (Some(SMART), Some(55), Some(DELEGATE_CALL)),
            (Some(SMART), Some(55), None),
        ]
    );
    assert_eq!(*ledger.charged.lock().expect("charged lock"), [Some(55); 4]);
    assert_eq!(cheap_settings, []);
    let turn = (Some(ReasoningEffort::High), Some(TURN_MAX_OUTPUT), true);
    let child = (Some(ReasoningEffort::High), Some(TURN_MAX_OUTPUT), false);
    assert_eq!(smart_settings, [turn, child, child, turn]);
}

/// Returns the specification of [`CHEAP`] without prices.
fn unpriced_cheap_spec() -> ModelSpec {
    ModelSpec::new(CHEAP)
        .with_profile(ModelProfile::new(1_000_000))
        .with_capabilities(Capabilities::NONE.with_tool_calls(true))
}

#[tokio::test]
async fn a_child_on_an_unpriced_model_costs_only_what_its_endpoint_reports() {
    // Arrange
    let cases = [
        (
            "an endpoint that reports each request's cost",
            Some(7),
            [Some(55), Some(7), Some(7), Some(55)],
            Some(124),
        ),
        (
            "an endpoint that reported no cost",
            None,
            [Some(55), None, None, Some(55)],
            None,
        ),
    ];

    for (name, reported, costs, total) in cases {
        let smart = ScriptedModel::new(vec![ask(), done()]);
        let mut cheap = ScriptedModel::new(vec![read_file("read-1"), answers(ANSWER)]);
        cheap.reports_cost = true;
        cheap.cost_micro_usd = reported;
        let ledger = Arc::new(RecordingLedger::default());
        let harness = cataloged(&models_with(smart, cheap, unpriced_cheap_spec()))
            .delegate_model_selector(ModelId::new(CHEAP))
            .build()
            .expect("harness should build");
        let request =
            delegating(Delegation::new()).budget(Arc::clone(&ledger) as Arc<dyn BudgetLedger>);

        // Act
        let (events, outcome) = run(&harness, request).await;

        // Assert
        assert!(outcome.result.is_ok(), "{name}: {:?}", outcome.result);
        let requested = answered_by(&outcome)
            .into_iter()
            .map(|(_, cost, _)| cost)
            .collect::<Vec<_>>();
        assert_eq!(requested, costs, "{name}");
        let streamed = events
            .iter()
            .filter_map(|kind| match kind {
                RunEventKind::ModelRequestCompleted { cost, .. } => {
                    Some(cost.map(|cost| cost.micro_usd))
                }
                _ => None,
            })
            .collect::<Vec<_>>();
        assert_eq!(streamed, costs, "{name}");
        // A total needs a cost for every request of the turn.
        assert_eq!(outcome.cost.map(|cost| cost.micro_usd), total, "{name}");
        // The ledger is charged what each request cost, and nothing for a
        // request without a cost.
        assert_eq!(
            *ledger.charged.lock().expect("charged lock"),
            costs,
            "{name}"
        );
    }
}

#[test]
fn an_unpriced_delegate_model_needs_a_reported_cost_under_a_priced_session_model() {
    // Arrange
    let catalog = models_with(
        ScriptedModel::new(Vec::new()),
        ScriptedModel::new(Vec::new()),
        unpriced_cheap_spec(),
    );
    let mut harness = cataloged(&catalog).build().expect("harness should build");

    // Act
    let built = cataloged(&catalog)
        .delegate_model_selector(ModelId::new(CHEAP))
        .build()
        .err()
        .expect("an unpriced model that reports no cost");
    let set = harness
        .set_delegate_model(&entry(&catalog, CHEAP))
        .expect_err("an unpriced model that reports no cost");

    // Assert
    for error in [&built, &set] {
        assert!(matches!(
            error.get_ref().downcast_ref::<HarnessBuildError>(),
            Some(HarnessBuildError::DelegateModelUnsupported { id }) if id.as_str() == CHEAP
        ));
        assert!(
            error
                .get_ref()
                .to_string()
                .ends_with("it needs prices or an endpoint that reports its cost"),
            "{error}"
        );
    }
    assert_eq!(harness.delegate_model(), None);
}

#[tokio::test]
async fn a_child_on_a_named_model_counts_toward_the_runs_limits() {
    // Arrange
    let three_requests =
        RunLimits::default().with_max_model_requests(NonZeroU32::MIN.saturating_add(2));
    let smart = ScriptedModel::new(vec![ask(), done()]);
    let cheap = ScriptedModel::new(vec![read_file("read-1")]);
    let harness = cataloged(&models(smart, cheap))
        .delegate_model_selector(ModelId::new(CHEAP))
        .build()
        .expect("harness should build");

    // Act
    let (events, outcome) = run(
        &harness,
        delegating(Delegation::new()).limits(three_requests),
    )
    .await;

    // Assert
    assert!(outcome.result.is_ok(), "{:?}", outcome.result);
    assert_eq!(delegate_outcomes(&outcome), [DelegateOutcome::LimitReached]);
    assert_eq!(delegate_hint(&events).as_deref(), Some(MODEL_REQUESTS_HINT));
    assert_eq!(
        answered_by(&outcome),
        [
            (Some(SMART), Some(55), None),
            (Some(CHEAP), Some(15), Some(DELEGATE_CALL)),
            (Some(SMART), Some(55), None),
        ]
    );
}

#[tokio::test]
async fn a_named_model_and_the_turns_model_calibrate_only_their_own_estimates() {
    // Arrange
    let ask_again = || {
        let arguments = json!({"question": "Where else is it declared?"}).to_string();
        let call = ToolCall::from_json("delegate-2".to_string(), "delegate", &arguments, None)
            .expect("delegate call");

        Step::Reply(ModelResponse::ToolCall(call))
    };
    let cases = [
        (
            "only the named model reports usage",
            (true, false),
            [false, false, false, true, false],
        ),
        (
            "only the turn's model reports usage",
            (false, true),
            [false, false, true, false, true],
        ),
    ];

    for (name, (smart_silent, cheap_silent), calibrated) in cases {
        let mut smart = ScriptedModel::new(vec![ask(), ask_again(), done()]);
        smart.silent = smart_silent;
        let mut cheap = ScriptedModel::new(vec![answers(ANSWER), answers(ANSWER)]);
        cheap.silent = cheap_silent;
        let harness = cataloged(&models(smart, cheap))
            .delegate_model_selector(ModelId::new(CHEAP))
            .build()
            .expect("harness should build");

        // Act
        let (_, outcome) = run(&harness, delegating(Delegation::new())).await;

        // Assert
        assert!(outcome.result.is_ok(), "{name}: {:?}", outcome.result);
        // The turn's requests and the two children's alternate; a request
        // is calibrated once its own model reported usage before it.
        let reported = outcome
            .report
            .model_requests()
            .iter()
            .map(|request| request.calibrated_weight().is_some())
            .collect::<Vec<_>>();
        assert_eq!(reported, calibrated, "{name}");
    }
}

/// A session on [`SMART`] that names [`CHEAP`] for children, with the
/// models it can switch to.
struct Switching {
    catalog: Arc<ModelCatalog>,
    cheap_requests: Arc<Mutex<Vec<ModelRequest>>>,
    other_requests: Arc<Mutex<Vec<ModelRequest>>>,
    /// Registers `host/next`, a catalog entry of the session's provider
    /// and endpoint; `plain`, a model of that provider and endpoint
    /// without a catalog entry; and `other`, a model of another provider.
    registry: ModelRegistry,
    session: crate::Session,
}

/// Returns a [`Switching`] session whose models answer with the scripted
/// steps `cheap`, `next`, `plain`, and `other`.
async fn switching(
    cheap: Vec<Step>,
    next: Vec<Step>,
    plain: Vec<Step>,
    other: Vec<Step>,
) -> Switching {
    let cheap = ScriptedModel::new(cheap);
    let cheap_requests = Arc::clone(&cheap.requests);
    let other = ScriptedModel::new(other).served("elsewhere", "other");
    let other_requests = Arc::clone(&other.requests);
    let catalog = models(ScriptedModel::new(Vec::new()), cheap);
    let next = ScriptedModel::new(next).served("host", "next");
    let next_catalog = ModelCatalog::builder()
        .model(spec("host/next", SMART_PRICING), Arc::new(next))
        .build()
        .expect("catalog should build");
    let capabilities = ModelCapabilities {
        image_input: false,
        profile: ModelProfile::new(1_000_000),
        tool_calls: true,
    };
    let mut registry = ModelRegistry::new();
    registry
        .register_catalog_entry(&entry(&next_catalog, "host/next"), "1")
        .expect("entry registers");
    registry
        .register(
            ExecutionIdentity::new("plain", "1").expect("identity"),
            ScriptedModel::new(plain).served("host", "plain"),
            capabilities,
        )
        .expect("model registers");
    registry
        .register(
            ExecutionIdentity::new("other", "1").expect("identity"),
            other,
            capabilities,
        )
        .expect("model registers");
    let harness = cataloged(&catalog)
        .delegate_model_selector(ModelId::new(CHEAP))
        .store(Arc::new(MemoryStore::new()))
        .build()
        .expect("harness should build");
    let session = harness
        .session("switching", schema())
        .create()
        .await
        .expect("session");

    Switching {
        catalog,
        cheap_requests,
        other_requests,
        registry,
        session,
    }
}

/// Returns the warnings `events` carry that a delegate model was dropped.
fn dropped_warnings(events: &[RunEventKind]) -> Vec<&DelegateModelWarning> {
    events
        .iter()
        .filter_map(|kind| match kind {
            RunEventKind::DelegateModelDropped(warning) => Some(warning),
            _ => None,
        })
        .collect()
}

#[tokio::test]
async fn switching_the_sessions_model_keeps_a_named_model_only_on_its_server() {
    // Arrange
    let Switching {
        catalog,
        cheap_requests,
        other_requests,
        registry,
        mut session,
    } = switching(
        vec![answers(ANSWER), answers(ANSWER)],
        vec![ask(), done()],
        vec![ask(), done()],
        vec![ask(), answers(ANSWER), done()],
    )
    .await;
    let delegate = |session: &crate::Session| drain(session.run(delegating(Delegation::new())));

    // Act
    session
        .switch_model(&registry, "host/next")
        .await
        .expect("switch within the provider");
    let kept = session.delegate_model().cloned();
    let (_, within) = delegate(&session).await;
    session
        .switch_model(&registry, "plain")
        .await
        .expect("switch to a model without a catalog entry");
    let kept_uncataloged = session.delegate_model().cloned();
    let (uncataloged_events, uncataloged) = delegate(&session).await;
    session
        .switch_model(&registry, "other")
        .await
        .expect("switch to another provider");
    let dropped = session.delegate_model().cloned();
    let (_, across) = delegate(&session).await;
    let renamed = session.set_delegate_model(&entry(&catalog, CHEAP));

    // Assert
    assert_eq!(kept, Some(ModelId::new(CHEAP)));
    assert_eq!(
        answered_by(&within),
        [
            (Some("host/next"), Some(55), None),
            (Some(CHEAP), Some(15), Some(DELEGATE_CALL)),
            (Some("host/next"), Some(55), None),
        ]
    );
    // A model registered without a catalog entry is still known by its
    // provider and endpoint, so the choice stays and nothing is reported.
    // The session already holds the first run's `delegate` call, so this
    // run's call, and the child's requests with it, take a renamed
    // identifier.
    assert_eq!(kept_uncataloged, Some(ModelId::new(CHEAP)));
    let renamed_call = format!("{DELEGATE_CALL}-2");
    assert_eq!(
        answered_by(&uncataloged),
        [
            (None, None, None),
            (Some(CHEAP), Some(15), Some(renamed_call.as_str())),
            (None, None, None),
        ]
    );
    assert_eq!(dropped_warnings(&uncataloged_events).len(), 0);
    assert_eq!(uncataloged.report.delegate_model_warning(), None);
    // After the switch to another provider, children run on the session's
    // model, and the earlier choice is refused for it.
    assert_eq!(dropped, None);
    assert!(across.result.is_ok(), "{:?}", across.result);
    assert_eq!(delegate_outcomes(&across), [DelegateOutcome::Answered]);
    assert_eq!(other_requests.lock().expect("requests lock").len(), 3);
    assert_eq!(cheap_requests.lock().expect("requests lock").len(), 2);
    let renamed = renamed.expect_err("a model of another provider");
    assert!(matches!(
        renamed.get_ref().downcast_ref::<HarnessBuildError>(),
        Some(HarnessBuildError::DelegateModelUnsupported { id }) if id.as_str() == CHEAP
    ));
    assert_eq!(session.delegate_model(), None);
}

#[tokio::test]
async fn a_dropped_delegate_model_is_reported_once_by_the_next_turn() {
    // Arrange
    let turn = || RunRequest::new("continue").output(schema());
    let mut dropped = switching(Vec::new(), Vec::new(), Vec::new(), vec![done(), done()]).await;
    let mut renamed = switching(Vec::new(), vec![done()], Vec::new(), Vec::new()).await;

    // Act
    dropped
        .session
        .switch_model(&dropped.registry, "other")
        .await
        .expect("switch to another provider");
    let (first_events, first) = drain(dropped.session.run(turn())).await;
    let (second_events, second) = drain(dropped.session.run(turn())).await;
    // A host that names a model again before the next turn is not warned.
    renamed
        .session
        .switch_model(&renamed.registry, "other")
        .await
        .expect("switch to another provider");
    renamed
        .session
        .switch_model(&renamed.registry, "host/next")
        .await
        .expect("switch back to the provider");
    renamed
        .session
        .set_delegate_model(&entry(&renamed.catalog, CHEAP))
        .expect("a model of the session's provider");
    let (renamed_events, after_renaming) = drain(renamed.session.run(turn())).await;

    // Assert
    let warning = first
        .report
        .delegate_model_warning()
        .expect("the first turn after the switch reports the drop");
    assert_eq!(warning.model.as_str(), CHEAP);
    assert_eq!(
        warning.message,
        "delegate model `host/cheap` was dropped: it does not qualify for the session's new \
         model, by its provider, endpoint, or prices, so delegated children now run on the \
         session's model"
    );
    assert_eq!(dropped_warnings(&first_events), [warning]);
    assert!(second.result.is_ok(), "{:?}", second.result);
    assert_eq!(second.report.delegate_model_warning(), None);
    assert_eq!(dropped_warnings(&second_events).len(), 0);
    assert_eq!(after_renaming.report.delegate_model_warning(), None);
    assert_eq!(dropped_warnings(&renamed_events).len(), 0);
}
