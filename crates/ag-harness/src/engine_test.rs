//! Turn engine unit tests for reasoning effort, output correction feedback,
//! repeated-read shortcuts, and per-tool round shares.

use std::num::NonZeroU64;
use std::sync::{Arc, Mutex};

use serde_json::json;

use crate::budget::Unlimited;
use crate::calibration::ContextCalibration;
use crate::context::{
    ContextBudget, ContextEstimator, ContextFit, ContextSummaryPolicy, HeuristicContextEstimator,
};
use crate::context_budget_fixture::unbounded_context_budget;
use crate::effect::Effects;
use crate::engine::{
    Engine, EngineFailure, MAX_OUTPUT_CORRECTIONS, RepeatedReads, RoundShare, TurnBash,
    with_approved_arguments,
};
use crate::file_system::{FileSystem, LocalFileSystem};
use crate::lifecycle::LifecycleEmitter;
use crate::model::{
    CompletionMetadata, CompletionUsage, DiscardedResponse, MockModel, Model, ModelCompletion,
    ModelError, ModelMessage, ModelRequest, ModelResponse, ReasoningEffort,
};
use crate::request_option::{OutputMode, StructuredOutputMode};
use crate::run::Usage;
use crate::sandbox::{SandboxUnavailableReason, SandboxWarning};
use crate::tool::{ReadArguments, ToolCall, ToolDefinition};
use crate::turn::{
    ModelRequestActivity, StructuredOutputFallback, StructuredOutputFallbackReason, TurnError,
};
use crate::{OutputSchema, TurnOptions};

fn object_schema() -> OutputSchema {
    OutputSchema::new(json!({"type": "object"})).expect("valid schema")
}

#[test]
fn approved_arguments_join_an_object_result_and_wrap_any_other() {
    // Arrange
    let arguments = json!({"path": "b.txt"});

    // Act
    let object = with_approved_arguments(r#"{"status":"applied"}"#, arguments.clone());
    let text = with_approved_arguments("done", arguments);

    // Assert
    assert_eq!(
        object,
        r#"{"status":"applied","approved_arguments":{"path":"b.txt"}}"#
    );
    assert_eq!(
        text,
        r#"{"approved_arguments":{"path":"b.txt"},"result":"done"}"#
    );
}

#[test]
fn preserves_request_reasoning_effort_over_harness_default() {
    // Arrange
    let mut model = MockModel::new();
    model.expect_metadata().return_const(None);
    let model: Arc<dyn Model> = Arc::new(model);
    let file_system: Arc<dyn FileSystem> = Arc::new(LocalFileSystem);
    let options = TurnOptions::from_output(object_schema());
    let lifecycle = LifecycleEmitter::default();
    let context_calibration = ContextCalibration::default();
    let context_estimator = heuristic_estimator();
    let engine = Engine {
        approval: None,
        bash: TurnBash::default(),
        budget: &Unlimited,
        concurrency: None,
        context_budget: unbounded_context_budget(),
        context_calibration: &context_calibration,
        context_estimator: &context_estimator,
        context_summaries: ContextSummaryPolicy::Disabled,
        context_window: None,
        control: None,
        delegate: None,
        delegate_model: None,
        delegate_warning: None,
        effects: Effects::default(),
        events: None,
        file_system: &file_system,
        instruction_files: false,
        lifecycle: &lifecycle,
        max_output: None,
        model: &model,
        model_id: None,
        model_reasoning_effort: Some(ReasoningEffort::Low),
        options: &options,
        pricing: None,
        prior_requests: None,
        repository: None,
        session: None,
        summary_model: None,
    };
    let request = ModelRequest::new("reply", object_schema())
        .with_model_reasoning_effort(ReasoningEffort::High);

    // Act
    let (request, tools) = engine
        .prepare_request(request, None, None)
        .expect("request preparation should succeed");

    // Assert
    assert_eq!(
        request.model_reasoning_effort(),
        Some(ReasoningEffort::High)
    );
    assert!(tools.handlers.is_empty());
}

/// Returns the default estimator as the engine shares it.
fn heuristic_estimator() -> Arc<dyn ContextEstimator> {
    Arc::new(HeuristicContextEstimator::DEFAULT)
}

#[tokio::test]
async fn a_sandbox_fallback_warning_reaches_the_turn_report() {
    // Arrange
    let warning = SandboxWarning::new(SandboxUnavailableReason::BubblewrapMissing);
    let bash = TurnBash {
        configuration: None,
        warning: Some(warning.clone()),
    };

    // Act
    let (outcome, _) = run_scripted_with(
        unbounded_context_budget(),
        vec![Ok(ModelResponse::Output(json!({})))],
        bash,
    )
    .await;

    // Assert
    let outcome = outcome
        .map_err(|failure| failure.error)
        .expect("scripted turn");
    assert_eq!(outcome.report().sandbox_warning(), Some(&warning));
}

/// Runs one tool-free turn within `context_budget` against `responses`, in
/// order, and returns the outcome with every request the model received.
async fn run_scripted(
    context_budget: ContextBudget,
    responses: Vec<Result<ModelResponse, ModelError>>,
) -> (Result<crate::TurnOutcome, TurnError>, Vec<ModelRequest>) {
    let (outcome, requests) =
        run_scripted_with(context_budget, responses, TurnBash::default()).await;

    (outcome.map_err(|failure| failure.error), requests)
}

/// Runs [`run_scripted`] with `bash` as the turn's resolved configuration,
/// keeping a failed turn's report.
async fn run_scripted_with(
    context_budget: ContextBudget,
    responses: Vec<Result<ModelResponse, ModelError>>,
    bash: TurnBash,
) -> (Result<crate::TurnOutcome, EngineFailure>, Vec<ModelRequest>) {
    run_scripted_in_modes(context_budget, responses, bash, (None, None)).await
}

/// Runs [`run_scripted_with`] for a model whose structured-output mode and
/// fallback are `modes`.
async fn run_scripted_in_modes(
    context_budget: ContextBudget,
    responses: Vec<Result<ModelResponse, ModelError>>,
    bash: TurnBash,
    modes: (Option<StructuredOutputMode>, Option<StructuredOutputMode>),
) -> (Result<crate::TurnOutcome, EngineFailure>, Vec<ModelRequest>) {
    let completions = responses
        .into_iter()
        .map(|response| response.map(ModelCompletion::from_response))
        .collect();

    run_completions_in_modes(context_budget, completions, bash, modes).await
}

/// Runs [`run_scripted_with`] against `completions`, which carry the
/// metadata their provider reported, within an unbounded context budget.
async fn run_completions(
    completions: Vec<Result<ModelCompletion, ModelError>>,
) -> (Result<crate::TurnOutcome, EngineFailure>, Vec<ModelRequest>) {
    run_completions_in_modes(
        unbounded_context_budget(),
        completions,
        TurnBash::default(),
        (None, None),
    )
    .await
}

/// Runs [`run_scripted_in_modes`] against `responses` that carry the
/// metadata their provider reported.
async fn run_completions_in_modes(
    context_budget: ContextBudget,
    responses: Vec<Result<ModelCompletion, ModelError>>,
    bash: TurnBash,
    (mode, fallback): (Option<StructuredOutputMode>, Option<StructuredOutputMode>),
) -> (Result<crate::TurnOutcome, EngineFailure>, Vec<ModelRequest>) {
    let requests = Arc::new(Mutex::new(Vec::new()));
    let recorded = Arc::clone(&requests);
    let responses = Mutex::new(responses.into_iter());
    let mut model = MockModel::new();
    model.expect_metadata().return_const(None);
    model.expect_structured_output().return_const(mode);
    model
        .expect_structured_output_fallback()
        .return_const(fallback);
    model.expect_complete().returning(move |request| {
        recorded.lock().expect("requests lock").push(request);
        responses
            .lock()
            .expect("responses lock")
            .next()
            .expect("scripted response")
    });
    let model: Arc<dyn Model> = Arc::new(model);
    let file_system: Arc<dyn FileSystem> = Arc::new(LocalFileSystem);
    let options = TurnOptions::from_output(object_schema());
    let lifecycle = LifecycleEmitter::default();
    let context_calibration = ContextCalibration::default();
    let context_estimator = heuristic_estimator();
    let engine = Engine {
        approval: None,
        bash,
        budget: &Unlimited,
        concurrency: None,
        context_budget,
        context_calibration: &context_calibration,
        context_estimator: &context_estimator,
        context_summaries: ContextSummaryPolicy::Disabled,
        context_window: None,
        control: None,
        delegate: None,
        delegate_model: None,
        delegate_warning: None,
        effects: Effects::default(),
        events: None,
        file_system: &file_system,
        instruction_files: false,
        lifecycle: &lifecycle,
        max_output: None,
        model: &model,
        model_id: None,
        model_reasoning_effort: None,
        options: &options,
        pricing: None,
        prior_requests: None,
        repository: None,
        session: None,
        summary_model: None,
    };
    let outcome = engine
        .run(ModelRequest::new("reply", object_schema()), None, None)
        .await
        .map(|finished| finished.outcome);
    let requests = requests.lock().expect("requests lock").clone();

    (outcome, requests)
}

#[test]
fn final_answers_must_match_the_requests_output_mode() {
    // Arrange
    let json_request = ModelRequest::new("reply", object_schema());
    let text_request = ModelRequest::new("reply", OutputMode::Text);
    let oversized = "a".repeat(ag_router::RESPONSE_CONTENT_LIMIT_BYTES + 1);
    let call = ToolCall::read(
        "call-1".to_string(),
        serde_json::from_value::<ReadArguments>(json!({"path": "README.md"}))
            .expect("read arguments"),
        None,
    );
    let cases = [
        (&json_request, ModelResponse::Output(json!({})), true),
        (&json_request, ModelResponse::Output(json!("plain")), false),
        (
            &json_request,
            ModelResponse::Text("plain".to_string()),
            false,
        ),
        (&json_request, ModelResponse::ToolCall(call.clone()), true),
        (
            &text_request,
            ModelResponse::Text("plain".to_string()),
            true,
        ),
        (&text_request, ModelResponse::Text(" \n".to_string()), false),
        (&text_request, ModelResponse::Text(oversized), false),
        (&text_request, ModelResponse::Output(json!("plain")), false),
        (&text_request, ModelResponse::ToolCalls(vec![call]), true),
    ];

    for (request, response, valid) in cases {
        // Act
        let result = Engine::validate_output(request.output(), &response);

        // Assert
        assert_eq!(result.is_ok(), valid, "{response:?}");
    }
}

fn invalid_json() -> ModelError {
    ModelError::InvalidJson {
        reason: "expected value at line 1 column 1; content starts with 'I'".to_string(),
    }
}

#[tokio::test]
async fn rejected_final_outputs_are_re_requested_with_bounded_feedback() {
    // Arrange
    let responses = vec![
        Err(invalid_json()),
        Ok(ModelResponse::Output(json!("plain text"))),
        Ok(ModelResponse::Output(json!({"answer": "ok"}))),
    ];

    // Act
    let (outcome, requests) = run_scripted(unbounded_context_budget(), responses).await;

    // Assert
    let outcome = outcome.expect("the third output should be accepted");
    assert_eq!(outcome.output(), &json!({"answer": "ok"}));
    assert_eq!(outcome.report().output_corrections(), 2);
    let reported = outcome.report().model_requests();
    assert_eq!(
        reported
            .iter()
            .map(ModelRequestActivity::rejected_output)
            .collect::<Vec<_>>(),
        [true, true, false]
    );
    assert!(reported.iter().all(|request| {
        request.budget_weight() > 0
            && request.unreduced_weight() > 0
            && request.estimated_weight() == request.unreduced_weight()
    }));
    assert_eq!(requests.len(), 3);
    let feedback: Vec<&str> = requests[2]
        .messages()
        .iter()
        .filter_map(|message| match message {
            ModelMessage::User(text) if text.starts_with("[harness]") => Some(text.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(feedback.len(), 2);
    assert!(feedback[0].contains("invalid JSON"));
    assert!(feedback[1].contains("violates the schema"));
    assert!(
        feedback
            .iter()
            .all(|text| text.contains("single JSON value"))
    );
    assert_eq!(requests[1].messages().len(), 2);
}

#[tokio::test]
async fn rejected_final_outputs_fail_the_turn_after_the_correction_limit() {
    // Arrange
    let responses = (0..=MAX_OUTPUT_CORRECTIONS)
        .map(|_| Err(invalid_json()))
        .collect();

    // Act
    let (outcome, requests) = run_scripted(unbounded_context_budget(), responses).await;

    // Assert
    assert!(matches!(
        outcome,
        Err(TurnError::Model(ModelError::InvalidJson { .. }))
    ));
    assert_eq!(requests.len(), MAX_OUTPUT_CORRECTIONS + 1);
}

/// Runs a scripted turn for a model asking for prompted output with native
/// output as its fallback.
async fn run_prompted(
    responses: Vec<Result<ModelResponse, ModelError>>,
) -> (Result<crate::TurnOutcome, TurnError>, Vec<ModelRequest>) {
    let (outcome, requests) = run_scripted_in_modes(
        unbounded_context_budget(),
        responses,
        TurnBash::default(),
        (
            Some(StructuredOutputMode::Prompt),
            Some(StructuredOutputMode::JsonSchema),
        ),
    )
    .await;

    (outcome.map_err(|failure| failure.error), requests)
}

/// Returns the structured-output mode each reported request asked for.
fn reported_modes(outcome: &crate::TurnOutcome) -> Vec<Option<StructuredOutputMode>> {
    outcome
        .report()
        .model_requests()
        .iter()
        .map(ModelRequestActivity::structured_output)
        .collect()
}

#[tokio::test]
async fn prompted_answers_still_invalid_after_the_corrections_get_one_native_attempt() {
    // Arrange
    let mut responses: Vec<_> = (0..=MAX_OUTPUT_CORRECTIONS)
        .map(|_| Err(invalid_json()))
        .collect();
    responses.push(Ok(ModelResponse::Output(json!({"answer": "ok"}))));

    // Act
    let (outcome, requests) = run_prompted(responses).await;

    // Assert
    let outcome = outcome.expect("the native attempt should be accepted");
    assert_eq!(
        outcome.report().output_corrections(),
        MAX_OUTPUT_CORRECTIONS
    );
    assert_eq!(
        outcome.report().structured_output_fallbacks(),
        [StructuredOutputFallback::new(
            StructuredOutputMode::Prompt,
            StructuredOutputMode::JsonSchema,
            StructuredOutputFallbackReason::InvalidOutput,
        )]
    );
    let prompt = Some(StructuredOutputMode::Prompt);
    assert_eq!(
        reported_modes(&outcome),
        [
            prompt,
            prompt,
            prompt,
            Some(StructuredOutputMode::JsonSchema)
        ]
    );
    assert_eq!(
        requests
            .iter()
            .map(ModelRequest::structured_output)
            .collect::<Vec<_>>(),
        [None, None, None, Some(StructuredOutputMode::JsonSchema)]
    );
}

#[tokio::test]
async fn the_fallback_mode_gets_one_attempt_only() {
    // Arrange
    let responses = (0..=MAX_OUTPUT_CORRECTIONS + 1)
        .map(|_| Err(invalid_json()))
        .collect();

    // Act
    let (outcome, requests) = run_prompted(responses).await;

    // Assert
    assert!(matches!(
        outcome,
        Err(TurnError::Model(ModelError::InvalidJson { .. }))
    ));
    assert_eq!(requests.len(), MAX_OUTPUT_CORRECTIONS + 2);
}

#[tokio::test]
async fn a_schema_prompt_request_without_tools_skips_the_forced_tool_fallback() {
    // Arrange
    let responses = (0..=MAX_OUTPUT_CORRECTIONS)
        .map(|_| Err(invalid_json()))
        .collect();

    // Act
    let (outcome, requests) = run_scripted_in_modes(
        unbounded_context_budget(),
        responses,
        TurnBash::default(),
        (
            Some(StructuredOutputMode::SchemaPrompt),
            Some(StructuredOutputMode::ForcedTool),
        ),
    )
    .await;

    // Assert
    assert!(matches!(
        outcome.map_err(|failure| failure.error),
        Err(TurnError::Model(ModelError::InvalidJson { .. }))
    ));
    assert!(requests.iter().all(|request| request.tools().is_empty()));
    assert_eq!(requests.len(), MAX_OUTPUT_CORRECTIONS + 1);
    assert!(
        requests
            .iter()
            .all(|request| request.structured_output().is_none())
    );
}

#[tokio::test]
async fn a_repeating_native_answer_switches_to_the_prompt_at_once() {
    // Arrange
    let responses = vec![
        Err(ModelError::RepetitiveOutput),
        Ok(ModelResponse::Output(json!({"answer": "ok"}))),
    ];

    // Act
    let (outcome, requests) = run_scripted_in_modes(
        unbounded_context_budget(),
        responses,
        TurnBash::default(),
        (
            Some(StructuredOutputMode::JsonSchema),
            Some(StructuredOutputMode::Prompt),
        ),
    )
    .await;

    // Assert
    let outcome = outcome
        .map_err(|failure| failure.error)
        .expect("the prompted answer should be accepted");
    assert_eq!(outcome.report().output_corrections(), 0);
    assert_eq!(
        outcome.report().structured_output_fallbacks(),
        [StructuredOutputFallback::new(
            StructuredOutputMode::JsonSchema,
            StructuredOutputMode::Prompt,
            StructuredOutputFallbackReason::RepetitiveOutput,
        )]
    );
    assert_eq!(
        reported_modes(&outcome),
        [
            Some(StructuredOutputMode::JsonSchema),
            Some(StructuredOutputMode::Prompt)
        ]
    );
    assert_eq!(
        requests[1].structured_output(),
        Some(StructuredOutputMode::Prompt)
    );
    assert!(requests[1].messages().iter().any(|message| matches!(
        message,
        ModelMessage::User(text) if text.contains("started repeating the same text")
    )));
}

#[tokio::test]
async fn a_repeating_prompted_answer_is_corrected_before_any_fallback() {
    // Arrange
    let responses = vec![
        Err(ModelError::RepetitiveOutput),
        Ok(ModelResponse::Output(json!({"answer": "ok"}))),
    ];

    // Act
    let (outcome, requests) = run_prompted(responses).await;

    // Assert
    let outcome = outcome.expect("the corrected answer should be accepted");
    assert_eq!(outcome.report().output_corrections(), 1);
    assert_eq!(outcome.report().structured_output_fallbacks(), []);
    assert_eq!(requests[1].structured_output(), None);
}

#[tokio::test]
async fn a_rejected_output_past_the_correction_limit_is_reported_rejected_with_its_usage() {
    // Arrange
    let usage = CompletionUsage::default()
        .with_input_tokens(Some(40))
        .with_output_tokens(Some(7));
    let responses = (0..=MAX_OUTPUT_CORRECTIONS)
        .map(|_| {
            Err(invalid_json()
                .with_metadata(CompletionMetadata::new("stop").with_usage(Some(usage))))
        })
        .collect();

    // Act
    let (outcome, _) =
        run_scripted_with(unbounded_context_budget(), responses, TurnBash::default()).await;

    // Assert
    let failure = outcome.expect_err("the third rejected output fails the turn");
    assert!(matches!(
        failure.error,
        TurnError::Model(ModelError::InvalidJson { .. })
    ));
    let report = failure.report.expect("failed turn report");
    let reported = report.model_requests();
    assert_eq!(reported.len(), MAX_OUTPUT_CORRECTIONS + 1);
    assert!(reported.iter().all(ModelRequestActivity::rejected_output));
    assert!(
        reported.iter().all(
            |request| request.completion().and_then(CompletionMetadata::usage) == Some(&usage)
        )
    );
}

#[tokio::test]
async fn a_refused_request_fails_the_turn_and_is_reported_with_its_usage() {
    // Arrange
    let usage = CompletionUsage::default()
        .with_input_tokens(Some(40))
        .with_output_tokens(Some(7));
    let refusal = ModelError::IncompleteResponse {
        reason: "refusal".to_string(),
        tail: None,
    }
    .with_metadata(CompletionMetadata::new("refusal").with_usage(Some(usage)));

    // Act
    let (outcome, _) = run_scripted_with(
        unbounded_context_budget(),
        vec![Err(refusal)],
        TurnBash::default(),
    )
    .await;

    // Assert
    let failure = outcome.expect_err("a refusal fails the turn");
    assert!(matches!(
        failure.error,
        TurnError::Model(ModelError::IncompleteResponse { .. })
    ));
    let report = failure.report.expect("failed turn report");
    assert_eq!(report.model_requests().len(), 1);
    let request = &report.model_requests()[0];
    assert!(!request.rejected_output());
    assert_eq!(
        request.completion().and_then(CompletionMetadata::usage),
        Some(&usage)
    );
}

/// Returns the metadata of a request whose only response was cut off
/// inside its stream after `output_chars` characters, without usage.
fn cut_off(output_chars: u64) -> CompletionMetadata {
    CompletionMetadata::new("error")
        .with_discarded_responses(vec![DiscardedResponse::new(None, Some(output_chars))])
}

#[tokio::test]
async fn a_response_stopped_for_repeating_itself_is_reported_with_unknown_usage() {
    // Arrange: the first response is stopped inside its stream before its
    // provider reported usage, and the corrected one answers with usage.
    let usage = CompletionUsage::default()
        .with_input_tokens(Some(40))
        .with_output_tokens(Some(7));
    let answered = ModelCompletion::new(
        CompletionMetadata::new("stop").with_usage(Some(usage)),
        ModelResponse::Output(json!({"answer": "ok"})),
    );
    let completions = vec![
        Err(ModelError::RepetitiveOutput.with_metadata(cut_off(1_840))),
        Ok(answered),
    ];

    // Act
    let (outcome, _) = run_completions(completions).await;

    // Assert: the stopped response is listed for its request, its usage
    // unknown beside how much it had streamed, and the answer is complete.
    let outcome = outcome
        .map_err(|failure| failure.error)
        .expect("the corrected answer should be accepted");
    let reported = outcome.report().model_requests();
    assert_eq!(reported.len(), 2);
    assert!(reported[0].rejected_output());
    assert_eq!(reported[0].unreported_responses(), 1);
    let stopped = reported[0].completion().expect("the stopped response");
    assert_eq!(stopped.usage(), None);
    assert_eq!(
        stopped.discarded_responses(),
        vec![DiscardedResponse::new(None, Some(1_840))]
    );
    assert!(!reported[1].rejected_output());
    assert_eq!(reported[1].unreported_responses(), 0);
    let total = Usage::from_report(outcome.report());
    assert_eq!((total.input, total.output), (40, 7));
    assert_eq!(total.unreported_requests, 0);
    assert_eq!(total.unreported_discarded_responses, 1);
}

#[tokio::test]
async fn a_response_cut_off_after_its_output_started_fails_the_turn_and_is_reported() {
    // Arrange: the response outgrew the size limit after output arrived,
    // which ends its request without a correction.
    let oversized = ModelError::ResponseBodyTooLarge.with_metadata(cut_off(12));

    // Act
    let (outcome, requests) = run_scripted_with(
        unbounded_context_budget(),
        vec![Err(oversized)],
        TurnBash::default(),
    )
    .await;

    // Assert
    let failure = outcome.expect_err("a cut-off response fails the turn");
    assert!(matches!(
        failure.error,
        TurnError::Model(ModelError::ResponseBodyTooLarge)
    ));
    assert_eq!(requests.len(), 1);
    let report = failure.report.expect("failed turn report");
    let reported = report.model_requests();
    assert_eq!(reported.len(), 1);
    assert!(!reported[0].rejected_output());
    assert_eq!(reported[0].unreported_responses(), 1);
    assert_eq!(
        reported[0]
            .completion()
            .map(CompletionMetadata::discarded_responses),
        Some(vec![DiscardedResponse::new(None, Some(12))])
    );
    let total = Usage::from_report(&report);
    assert_eq!(total.unreported_requests, 0);
    assert_eq!(total.unreported_discarded_responses, 1);
}

/// Returns an empty response the provider answered with `usage`.
fn empty_response(usage: CompletionUsage) -> ModelError {
    ModelError::InvalidResponse
        .with_metadata(CompletionMetadata::new("stop").with_usage(Some(usage)))
}

/// Returns the harness feedback messages of `request`.
fn harness_feedback(request: &ModelRequest) -> Vec<&str> {
    request
        .messages()
        .iter()
        .filter_map(|message| match message {
            ModelMessage::User(text) if text.starts_with("[harness]") => Some(text.as_str()),
            _ => None,
        })
        .collect()
}

#[tokio::test]
async fn an_empty_response_is_asked_once_for_the_final_answer() {
    // Arrange
    let empty_usage = CompletionUsage::default()
        .with_input_tokens(Some(40))
        .with_output_tokens(Some(0));
    let answer_usage = CompletionUsage::default()
        .with_input_tokens(Some(55))
        .with_output_tokens(Some(7));
    let call = read_of("read_0", &json!({"path": "notes.txt"}));
    let responses = vec![
        Ok(ModelCompletion::from_response(ModelResponse::ToolCall(
            call,
        ))),
        Err(empty_response(empty_usage)),
        Ok(ModelCompletion::new(
            CompletionMetadata::new("stop").with_usage(Some(answer_usage)),
            ModelResponse::Output(json!({"answer": "ok"})),
        )),
    ];

    // Act
    let (outcome, requests) = run_completions(responses).await;

    // Assert
    let outcome = outcome
        .map_err(|failure| failure.error)
        .expect("the answer after the empty response should be accepted");
    assert_eq!(outcome.output(), &json!({"answer": "ok"}));
    assert_eq!(outcome.report().output_corrections(), 1);
    let reported = outcome.report().model_requests();
    assert_eq!(
        reported
            .iter()
            .map(ModelRequestActivity::rejected_output)
            .collect::<Vec<_>>(),
        [false, true, false]
    );
    assert_eq!(
        reported
            .iter()
            .map(|request| request.completion().and_then(CompletionMetadata::usage))
            .collect::<Vec<_>>(),
        [None, Some(&empty_usage), Some(&answer_usage)]
    );
    assert_eq!(requests.len(), 3);
    assert_eq!(harness_feedback(&requests[1]), Vec::<&str>::new());
    assert_eq!(
        harness_feedback(&requests[2]),
        [
            "[harness] Your previous response was empty: it had no answer and no tool call. If \
             work remains, continue with a tool call. Otherwise reply now with your final answer \
             in the required output format."
        ]
    );
    // The empty request's history stays whole, followed only by the feedback.
    assert_eq!(
        requests[2].messages()[..requests[1].messages().len()],
        *requests[1].messages()
    );
    assert_eq!(
        requests[2].messages().len(),
        requests[1].messages().len() + 1
    );
}

#[tokio::test]
async fn a_second_empty_response_in_a_row_fails_the_turn_with_both_usages() {
    // Arrange
    let usage = CompletionUsage::default()
        .with_input_tokens(Some(40))
        .with_output_tokens(Some(0));
    let responses = vec![Err(empty_response(usage)), Err(empty_response(usage))];

    // Act
    let (outcome, requests) = run_completions(responses).await;

    // Assert
    let failure = outcome.expect_err("the second empty response fails the turn");
    assert!(matches!(
        failure.error,
        TurnError::Model(ModelError::InvalidResponse)
    ));
    assert_eq!(failure.error.kind(), crate::ErrorKind::InvalidOutput);
    assert_eq!(requests.len(), 2);
    let report = failure.report.expect("failed turn report");
    assert_eq!(report.output_corrections(), 1);
    let reported = report.model_requests();
    assert_eq!(
        reported
            .iter()
            .map(ModelRequestActivity::rejected_output)
            .collect::<Vec<_>>(),
        [true, true]
    );
    assert!(
        reported.iter().all(
            |request| request.completion().and_then(CompletionMetadata::usage) == Some(&usage)
        )
    );
}

#[tokio::test]
async fn a_blank_text_answer_is_asked_again_as_an_empty_response() {
    // Arrange
    let responses = vec![
        Ok(ModelResponse::Text(" \n".to_string())),
        Ok(ModelResponse::Output(json!({"answer": "ok"}))),
    ];

    // Act
    let (outcome, requests) = run_scripted(unbounded_context_budget(), responses).await;

    // Assert
    let outcome = outcome.expect("the answer after the blank one should be accepted");
    assert_eq!(outcome.report().output_corrections(), 1);
    assert_eq!(harness_feedback(&requests[1]).len(), 1);
    assert!(harness_feedback(&requests[1])[0].contains("was empty"));
}

#[tokio::test]
async fn an_answer_in_the_other_output_mode_fails_the_turn_without_a_retry() {
    // Arrange
    let responses = vec![Ok(ModelResponse::Text("plain".to_string()))];

    // Act
    let (outcome, requests) = run_scripted(unbounded_context_budget(), responses).await;

    // Assert
    assert!(matches!(
        outcome,
        Err(TurnError::Model(ModelError::InvalidResponse))
    ));
    assert_eq!(requests.len(), 1);
}

#[tokio::test]
async fn an_accepted_response_allows_asking_again_after_a_later_empty_one() {
    // Arrange
    let call = read_of("read_0", &json!({"path": "notes.txt"}));
    let responses = vec![
        Err(ModelError::InvalidResponse),
        Ok(ModelResponse::ToolCall(call)),
        Err(ModelError::InvalidResponse),
        Ok(ModelResponse::Output(json!({"answer": "ok"}))),
    ];

    // Act
    let (outcome, requests) = run_scripted(unbounded_context_budget(), responses).await;

    // Assert
    let outcome = outcome.expect("each empty response is asked again once");
    assert_eq!(outcome.report().output_corrections(), 2);
    assert_eq!(requests.len(), 4);
    assert_eq!(harness_feedback(&requests[3]).len(), 2);
}

#[tokio::test]
async fn an_empty_response_does_not_spend_the_invalid_output_corrections() {
    // Arrange
    let mut responses = vec![Err(ModelError::InvalidResponse)];
    responses.extend((0..MAX_OUTPUT_CORRECTIONS).map(|_| Err(invalid_json())));
    responses.push(Ok(ModelResponse::Output(json!({"answer": "ok"}))));

    // Act
    let (outcome, requests) = run_scripted(unbounded_context_budget(), responses).await;

    // Assert
    let outcome = outcome.expect("the corrected answer should be accepted");
    assert_eq!(
        outcome.report().output_corrections(),
        MAX_OUTPUT_CORRECTIONS + 1
    );
    assert_eq!(requests.len(), MAX_OUTPUT_CORRECTIONS + 2);
}

#[tokio::test]
async fn an_empty_response_after_a_rejected_one_still_fails_when_empty_again() {
    // Arrange
    let responses = vec![
        Err(ModelError::InvalidResponse),
        Err(invalid_json()),
        Err(ModelError::InvalidResponse),
    ];

    // Act
    let (outcome, requests) = run_scripted(unbounded_context_budget(), responses).await;

    // Assert
    assert!(matches!(
        outcome,
        Err(TurnError::Model(ModelError::InvalidResponse))
    ));
    assert_eq!(requests.len(), 3);
}

#[tokio::test]
async fn feedback_that_overflows_a_tool_free_request_fails_the_turn_typed() {
    // Arrange
    let input_weight =
        HeuristicContextEstimator::DEFAULT.message_weight(&ModelMessage::User("reply".to_string()));
    let context_budget =
        ContextBudget::new(NonZeroU64::new(input_weight + 1).expect("nonzero budget"));

    // Act
    let (outcome, requests) = run_scripted(context_budget, vec![Err(invalid_json())]).await;

    // Assert
    assert!(matches!(
        outcome,
        Err(TurnError::ContextBudgetExceeded { budget, .. }) if budget == input_weight + 1
    ));
    assert_eq!(requests.len(), 1);
}

fn tool_call(id: &str, name: &str, arguments: &serde_json::Value) -> ToolCall {
    ToolCall::from_json(id.to_string(), name, &arguments.to_string(), None).expect("tool call")
}

fn read_of(id: &str, arguments: &serde_json::Value) -> ToolCall {
    tool_call(id, "read", arguments)
}

#[test]
fn repeated_reads_point_only_to_an_identical_earlier_read() {
    // Arrange
    let fit = ContextFit::default();
    let mut reads = RepeatedReads::default();
    reads.record(
        &read_of("r1", &json!({"path": "a.txt", "limit": 20})),
        2,
        (5000, 7),
        false,
    );

    // Act
    let identical = reads.repeat_of(&read_of("r2", &json!({"path": "a.txt", "limit": 20})), &fit);
    let equivalent = reads.repeat_of(
        &read_of(
            "r3",
            &json!({"action": "file", "path": "a.txt", "limit": "20"}),
        ),
        &fit,
    );
    let narrower = reads.repeat_of(&read_of("r4", &json!({"path": "a.txt", "limit": 10})), &fit);
    let other = reads.repeat_of(&read_of("r5", &json!({"path": "b.txt", "limit": 20})), &fit);
    let bash = reads.repeat_of(&tool_call("b1", "bash", &json!({"command": "ls"})), &fit);
    let write = reads.repeat_of(
        &tool_call(
            "w1",
            "write",
            &json!({"path": "a.txt", "patch": "@@ -1 +1 @@\n-a\n+b\n"}),
        ),
        &fit,
    );

    // Assert
    assert_eq!(identical, Some(("r1".to_string(), 7)));
    assert_eq!(equivalent, Some(("r1".to_string(), 7)));
    assert_eq!(narrower, None);
    assert_eq!(other, None);
    assert_eq!(bash, None);
    assert_eq!(write, None);
}

#[test]
fn repeated_reads_run_again_after_a_write_or_command() {
    // Arrange
    let fit = ContextFit::default();
    let read = read_of("r1", &json!({"path": "a.txt"}));
    let effects = [
        tool_call("b1", "bash", &json!({"command": "touch a.txt"})),
        tool_call(
            "w1",
            "write",
            &json!({"path": "a.txt", "patch": "@@ -1 +1 @@\n-a\n+b\n"}),
        ),
    ];

    // Act
    let after_effect: Vec<Option<(String, u64)>> = effects
        .iter()
        .map(|effect| {
            let mut reads = RepeatedReads::default();
            reads.record(&read, 2, (5000, 2), false);
            reads.record(effect, 4, (10, 4), false);

            reads.repeat_of(&read, &fit)
        })
        .collect();
    let mut reads = RepeatedReads::default();
    reads.record(&read, 2, (5000, 2), false);
    reads.record(&effects[0], 4, (10, 4), false);
    reads.record(
        &read_of("r2", &json!({"path": "a.txt"})),
        6,
        (5000, 6),
        false,
    );
    let read_again = reads.repeat_of(&read, &fit);
    let malformed = ToolCall::from_json("m1".to_string(), "write", r#"{"path":"#, None)
        .expect("malformed write");
    reads.record(&malformed, 8, (10, 8), false);
    let after_malformed = reads.repeat_of(&read, &fit);

    // Assert
    assert_eq!(after_effect, [None, None]);
    assert_eq!(read_again, Some(("r2".to_string(), 6)));
    assert_eq!(after_malformed, Some(("r2".to_string(), 6)));
}

#[test]
fn repeated_reads_keep_pointing_to_the_executed_read_and_skip_small_results() {
    // Arrange
    let fit = ContextFit::default();
    let read = read_of("r1", &json!({"path": "a.txt"}));
    let small = read_of("s1", &json!({"path": "small.txt"}));
    let mut reads = RepeatedReads::default();
    reads.record(&read, 2, (5000, 2), false);
    reads.record(&read_of("r2", &json!({"path": "a.txt"})), 4, (300, 4), true);
    reads.record(&small, 6, (40, 6), false);

    // Act
    let repeated = reads.repeat_of(&read, &fit);
    let small_repeat = reads.repeat_of(&small, &fit);

    // Assert
    assert_eq!(repeated, Some(("r1".to_string(), 2)));
    assert_eq!(small_repeat, None);
}

#[test]
fn repeated_reads_run_again_once_the_earlier_result_was_reduced() {
    // Arrange
    let read = read_of("r1", &json!({"path": "a.txt"}));
    let mut request = ModelRequest::new("inspect", object_schema());
    request.record_tool_call(read.clone());
    request.record_tool_result(&read, "x".repeat(5000));
    let mut fit = ContextFit::default();
    fit.fit(
        &HeuristicContextEstimator::DEFAULT,
        ContextBudget::new(NonZeroU64::new(1000).expect("nonzero budget")),
        &request,
        None,
    )
    .expect("fits after capping");
    let mut reads = RepeatedReads::default();
    reads.record(&read, 2, (5000, 2), false);

    // Act
    let repeated = reads.repeat_of(&read, &fit);

    // Assert
    assert_eq!(repeated, None);
}

/// Weighs a `bash` result at 100 and every other message at 1, as an
/// estimator that weighs results by their tool might.
struct ToolNameEstimator;

impl ContextEstimator for ToolNameEstimator {
    fn message_weight(&self, message: &ModelMessage) -> u64 {
        match message {
            ModelMessage::ToolResult { name, .. } if name == "bash" => 100,
            _ => 1,
        }
    }

    fn tool_definition_weight(&self, _tool: &ToolDefinition) -> u64 {
        0
    }

    fn request_weight(&self, _schema: Option<&OutputSchema>) -> u64 {
        0
    }
}

#[test]
fn round_share_weighs_each_result_under_its_own_tool() {
    // Arrange
    let budget = ContextBudget::new(NonZeroU64::new(200).expect("nonzero budget"));
    let bash = ToolCall::from_json(
        "bash_0".to_string(),
        "bash",
        &json!({"command": "cargo test"}).to_string(),
        None,
    )
    .expect("bash call");
    let read = ToolCall::from_json(
        "read_1".to_string(),
        "read",
        &json!({"path": "src/lib.rs"}).to_string(),
        None,
    )
    .expect("read call");
    let mut share = RoundShare::new(Arc::new(ToolNameEstimator), budget);

    // Act
    let kept_bash = share.keeps(&bash, "{}", false);
    let kept_read = share.keeps(&read, "{}", true);

    // Assert
    // The bash result takes the whole half of the 200 capacity that one round
    // may use, so the read after it no longer fits.
    assert!(kept_bash);
    assert!(!kept_read);
    assert!(share.deferring);
}
