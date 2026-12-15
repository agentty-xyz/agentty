//! Lifecycle trace tests: span projection for every outcome, context
//! propagation, repeated tool call events, and bounded attributes.

use std::collections::{BTreeMap, HashSet};
use std::io::{self, Cursor};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex as StdMutex};
use std::time::Duration;

use async_trait::async_trait;
use opentelemetry::baggage::BaggageExt as _;
use opentelemetry::trace::{FutureExt as _, Span as _, SpanId, SpanKind, Status, Tracer as _};
use opentelemetry::{Array, Context, KeyValue, Value, global};
use opentelemetry_sdk::trace::{InMemorySpanExporter, SdkTracerProvider, SpanData};
use serde_json::json;
use tokio::io::AsyncRead;
use tokio::sync::{Mutex as TestMutex, Notify};
use tokio::time::{Instant, timeout};

use super::{
    ATTRIBUTE_CONTEXT_INPUT_TOKENS, ATTRIBUTE_CONTEXT_WINDOW_TOKENS, ATTRIBUTE_COST_BASIS,
    ATTRIBUTE_COST_MICRO_USD, ATTRIBUTE_COST_UPPER_BOUND, LifecycleTraceObserver,
    TOOL_CALL_ID_ATTRIBUTE_LIMIT_BYTES, TraceState, estimate_attributes, finish_span,
};
use crate::bash::CommandExit;
use crate::catalog::{Pricing, PricingSource};
use crate::context_budget_fixture::unbounded_context_budget;
use crate::error::ErrorKind;
use crate::file_system::{FileSystem, MockFileSystem};
use crate::harness::Harness;
use crate::lifecycle::{
    ContextSummaryErrorType, ContextSummaryTrigger, LifecycleEmitter, LifecycleEvent,
    LifecycleEventKind, ModelResponseType, ToolErrorType, ToolUnavailableReason, TurnErrorType,
};
use crate::limit::LimitKind;
use crate::memory_store::MemoryStore;
use crate::model::{
    CompletionMetadata, CompletionUsage, Model, ModelCompletion, ModelError, ModelErrorType,
    ModelMessage, ModelMetadata, ModelRequest, ModelResponse, ProviderStatus,
};
use crate::recovery::HostTurnRecord;
use crate::repository::Repository;
use crate::request_option::StructuredOutputMode;
use crate::schema_contract::OutputSchema;
use crate::session::{LoadedSession, NewSession, SessionError, StoreIdentity, TurnOwner};
use crate::store::{HistoryProjection, ModelSwitch, Reservation, StoreBackend, TurnAdmission};
use crate::telemetry;
use crate::telemetry::correlator::CorrelatedTool;
use crate::tool::{ReadArguments, ToolCall, ToolSet};
use crate::turn::{StructuredOutputFallbackReason, TurnError, TurnOutcome};
use crate::usage::Cost;
use crate::write_journal::{WriteRecord, WriteStatus};

static TRACE_PROVIDER_LOCK: TestMutex<()> = TestMutex::const_new(());

struct NestedSpanModel {
    call_count: AtomicUsize,
    observed_baggage: Arc<StdMutex<Vec<String>>>,
    tool_call: ToolCall,
}

#[async_trait]
impl Model for NestedSpanModel {
    fn metadata(&self) -> Option<ModelMetadata> {
        Some(
            ModelMetadata::new("test_provider", "nested-model")
                .expect("fixture metadata should be valid"),
        )
    }

    async fn complete(&self, _request: ModelRequest) -> Result<ModelCompletion, ModelError> {
        record_baggage(&self.observed_baggage);
        nested_span("mock.model.child");
        if self.call_count.fetch_add(1, Ordering::SeqCst) == 0 {
            return Ok(ModelCompletion::from_response(ModelResponse::ToolCall(
                self.tool_call.clone(),
            )));
        }

        Ok(ModelCompletion::from_response(ModelResponse::Output(
            json!({
                "summary": "workspace"
            }),
        )))
    }
}

fn nested_span(name: &'static str) {
    let tracer = global::tracer("ag-harness-test");
    let mut span = tracer.start(name);
    span.end();
}

fn record_baggage(observed_baggage: &StdMutex<Vec<String>>) {
    let baggage_value = Context::current()
        .baggage()
        .get("workflow.id")
        .expect("application baggage should be propagated")
        .to_string();
    observed_baggage
        .lock()
        .expect("baggage recorder should not be poisoned")
        .push(baggage_value);
}

fn attributes(span: &SpanData) -> BTreeMap<&str, String> {
    span.attributes
        .iter()
        .map(|attribute| (attribute.key.as_str(), attribute.value.to_string()))
        .collect()
}

fn find_span<'a>(spans: &'a [SpanData], name: &str, error_type: Option<&str>) -> &'a SpanData {
    spans
        .iter()
        .find(|span| {
            span.name == name
                && attributes(span)
                    .get(telemetry::ATTRIBUTE_ERROR_TYPE)
                    .map(String::as_str)
                    == error_type
        })
        .expect("expected span should be exported")
}

fn full_completion() -> CompletionMetadata {
    CompletionMetadata::new("stop")
        .with_response_id(Some("response-id".to_string()))
        .with_response_model(Some("response-model".to_string()))
        .with_system_fingerprint(Some("unexported-fingerprint".to_string()))
        .with_usage(Some(
            CompletionUsage::default()
                .with_cache_hit_tokens(Some(2))
                .with_cache_miss_tokens(Some(3))
                .with_cache_write_tokens(Some(1))
                .with_input_tokens(Some(5))
                .with_output_tokens(Some(8))
                .with_reasoning_tokens(Some(1))
                .with_total_tokens(Some(13)),
        ))
}

fn project_successes(emitter: &LifecycleEmitter, metadata: &ModelMetadata) {
    let successful_turn = emitter.start_turn().expect("observer should enable turns");
    let successful_turn_id = successful_turn.id();
    emitter
        .start_model_request(Some(metadata.clone()), 0, None, Some(successful_turn_id))
        .expect("observer should enable model calls")
        .with_model_spec(Some(Pricing::built_in(1_000_000, 2_000_000)), Some(200_000))
        .completed(Some(full_completion()), ModelResponseType::ToolCall);
    let mut successful_tool = emitter
        .request_tool(
            "successful-call".to_string(),
            "read".to_string(),
            Some(successful_turn_id),
        )
        .expect("turn should enable tools");
    successful_tool.started();
    successful_tool.completed(None);
    successful_turn.completed();

    let first_interleaved_turn = emitter.start_turn().expect("observer should enable turns");
    let first_interleaved_turn_id = first_interleaved_turn.id();
    let second_interleaved_turn = emitter.start_turn().expect("observer should enable turns");
    let second_interleaved_turn_id = second_interleaved_turn.id();
    emitter
        .start_model_request(
            Some(
                ModelMetadata::new("test_provider", "interleaved-one")
                    .expect("fixture metadata should be valid"),
            ),
            0,
            None,
            Some(first_interleaved_turn_id),
        )
        .expect("observer should enable model calls")
        .completed(None, ModelResponseType::ToolCall);
    emitter
        .start_model_request(
            Some(
                ModelMetadata::new("test_provider", "interleaved-two")
                    .expect("fixture metadata should be valid"),
            ),
            0,
            None,
            Some(second_interleaved_turn_id),
        )
        .expect("observer should enable model calls")
        .completed(None, ModelResponseType::ToolCall);
    let mut first_interleaved_tool = emitter
        .request_tool(
            "first-call".to_string(),
            "first".to_string(),
            Some(first_interleaved_turn_id),
        )
        .expect("turn should enable tools");
    first_interleaved_tool.started();
    let mut second_interleaved_tool = emitter
        .request_tool(
            "second-call".to_string(),
            "second".to_string(),
            Some(second_interleaved_turn_id),
        )
        .expect("turn should enable tools");
    second_interleaved_tool.started();
    second_interleaved_tool.completed(None);
    first_interleaved_tool.completed(None);
    second_interleaved_turn.completed();
    first_interleaved_turn.completed();
}

/// Returns a model request failure of `error_type` with `http_status`.
fn model_failure(error_type: ModelErrorType, http_status: Option<u16>) -> ModelError {
    ModelError::classified_request(
        error_type,
        ProviderStatus {
            http_status,
            ..ProviderStatus::default()
        },
        io::Error::other("failed").into(),
    )
}

fn project_failures(emitter: &LifecycleEmitter, metadata: &ModelMetadata) {
    let failed_turn = emitter.start_turn().expect("observer should enable turns");
    let failed_turn_id = failed_turn.id();
    emitter
        .start_model_request(Some(metadata.clone()), 0, None, Some(failed_turn_id))
        .expect("observer should enable model calls")
        .failed(&model_failure(ModelErrorType::ContextOverflow, Some(400)));
    emitter.context_overflow_retried(1, 900, 600, Some(failed_turn_id));
    emitter.context_overflow_retried(1, 900, 600, None);
    emitter
        .start_model_request(Some(metadata.clone()), 1, None, Some(failed_turn_id))
        .expect("observer should enable model calls")
        .failed(&model_failure(ModelErrorType::Transport, None));
    failed_turn.failed(
        TurnErrorType::Model(ModelErrorType::Transport),
        ErrorKind::Transport,
    );

    emitter
        .start_model_request(Some(metadata.clone()), 0, None, None)
        .expect("observer should enable standalone calls");
    emitter
        .start_model_request(Some(metadata.clone()), 0, None, None)
        .expect("observer should enable standalone calls")
        .failed(&model_failure(ModelErrorType::Provider, Some(429)));

    let denied_turn = emitter.start_turn().expect("observer should enable turns");
    let denied_turn_id = denied_turn.id();
    emitter
        .request_tool(
            "denied-call".to_string(),
            "write".to_string(),
            Some(denied_turn_id),
        )
        .expect("turn should enable tools")
        .denied(ToolUnavailableReason::Denied);
    denied_turn.failed(TurnErrorType::RepeatedToolCalls, ErrorKind::Repetition);

    let tool_failure_turn = emitter.start_turn().expect("observer should enable turns");
    let tool_failure_turn_id = tool_failure_turn.id();
    let mut failed_tool = emitter
        .request_tool(
            "failed-call".to_string(),
            "read".to_string(),
            Some(tool_failure_turn_id),
        )
        .expect("turn should enable tools");
    failed_tool.started();
    failed_tool.failed(ToolErrorType::Execution);
    tool_failure_turn.failed(TurnErrorType::Tool, ErrorKind::ToolFailed);

    let cancelled_turn = emitter.start_turn().expect("observer should enable turns");
    drop(cancelled_turn);

    emitter
        .start_model_request(Some(metadata.clone()), 0, None, None)
        .expect("observer should enable standalone calls")
        .completed(None, ModelResponseType::Output);
    emitter
        .start_model_request(None, 0, None, None)
        .expect("observer should enable unknown model calls")
        .completed(None, ModelResponseType::Output);

    let budget_turn = emitter.start_turn().expect("observer should enable turns");
    let budget_turn_id = budget_turn.id();
    emitter
        .request_tool(
            "budget-call".to_string(),
            "read".to_string(),
            Some(budget_turn_id),
        )
        .expect("turn should enable tools")
        .failed(ToolErrorType::Execution);
    budget_turn.failed(TurnErrorType::ContextBudget, ErrorKind::ContextOverflow);

    let cancelled_tool_turn = emitter.start_turn().expect("observer should enable turns");
    let cancelled_tool_turn_id = cancelled_tool_turn.id();
    let mut cancelled_tool = emitter
        .request_tool(
            "cancelled-call".to_string(),
            "write".to_string(),
            Some(cancelled_tool_turn_id),
        )
        .expect("turn should enable tools");
    cancelled_tool.started();
    drop(cancelled_tool);
    cancelled_tool_turn.failed(TurnErrorType::Tool, ErrorKind::ToolFailed);
}

fn project_optional_metadata(emitter: &LifecycleEmitter, metadata: ModelMetadata) {
    emitter
        .start_model_request(Some(metadata.clone()), 0, None, None)
        .expect("observer should enable standalone calls")
        .completed(
            Some(
                CompletionMetadata::new("stop")
                    .with_response_model(Some("usage-free-model".to_string())),
            ),
            ModelResponseType::Output,
        );
    emitter
        .start_model_request(Some(metadata), 0, None, None)
        .expect("observer should enable standalone calls")
        .completed(
            Some(CompletionMetadata::new("stop").with_usage(Some(
                CompletionUsage::default().with_input_tokens(Some(u64::MAX)),
            ))),
            ModelResponseType::Output,
        );
}

fn assert_success_spans(spans: &[SpanData]) {
    assert!(spans.iter().all(|span| {
        span.instrumentation_scope.name() == telemetry::INSTRUMENTATION_SCOPE
            && span.end_time >= span.start_time
            && !format!("{span:?}").contains("unexported-fingerprint")
    }));

    let successful_agent = find_span(spans, "invoke_agent", None);
    assert_eq!(successful_agent.span_kind, SpanKind::Internal);
    assert_eq!(successful_agent.status, Status::Unset);
    assert_eq!(
        attributes(successful_agent),
        BTreeMap::from([
            (
                telemetry::ATTRIBUTE_OPERATION_NAME,
                "invoke_agent".to_string()
            ),
            (telemetry::ATTRIBUTE_OUTPUT_TYPE, "json".to_string()),
        ])
    );
    let successful_model = find_span(spans, "chat test-model", None);
    assert_eq!(successful_model.span_kind, SpanKind::Client);
    assert_eq!(
        successful_model.parent_span_id,
        successful_agent.span_context.span_id()
    );
    let model_attributes = attributes(successful_model);
    assert_eq!(
        model_attributes.get(telemetry::ATTRIBUTE_PROVIDER_NAME),
        Some(&"test_provider".to_string())
    );
    assert_eq!(
        model_attributes.get(telemetry::ATTRIBUTE_RESPONSE_FINISH_REASONS),
        Some(&"[\"stop\"]".to_string())
    );
    assert_eq!(
        model_attributes.get(telemetry::ATTRIBUTE_RESPONSE_ID),
        Some(&"response-id".to_string())
    );
    assert_eq!(
        model_attributes.get(telemetry::ATTRIBUTE_RESPONSE_MODEL),
        Some(&"response-model".to_string())
    );
    assert_eq!(
        model_attributes.get(telemetry::ATTRIBUTE_USAGE_CACHE_READ_INPUT_TOKENS),
        Some(&"2".to_string())
    );
    assert_eq!(
        model_attributes.get(telemetry::ATTRIBUTE_USAGE_CACHE_CREATION_INPUT_TOKENS),
        Some(&"1".to_string())
    );
    // Uncached, cache-read, and cache-write input at 1 µUSD a token, and
    // output at 2 µUSD a token, since this test's built-in prices declare no
    // cache price, which makes the cost an upper bound.
    for (key, value) in [
        (ATTRIBUTE_COST_MICRO_USD, "21"),
        (ATTRIBUTE_COST_BASIS, "list"),
        (ATTRIBUTE_COST_UPPER_BOUND, "true"),
        (ATTRIBUTE_CONTEXT_INPUT_TOKENS, "5"),
        (ATTRIBUTE_CONTEXT_WINDOW_TOKENS, "200000"),
    ] {
        assert_eq!(model_attributes.get(key).map(String::as_str), Some(value));
    }
    assert_eq!(
        model_attributes.get(telemetry::ATTRIBUTE_USAGE_INPUT_TOKENS),
        Some(&"5".to_string())
    );
    assert_eq!(
        model_attributes.get(telemetry::ATTRIBUTE_USAGE_OUTPUT_TOKENS),
        Some(&"8".to_string())
    );
    assert_eq!(
        model_attributes.get(telemetry::ATTRIBUTE_USAGE_REASONING_OUTPUT_TOKENS),
        Some(&"1".to_string())
    );
    let successful_tool = find_span(spans, "execute_tool read", None);
    assert_eq!(successful_tool.span_kind, SpanKind::Internal);
    assert_eq!(
        successful_tool.parent_span_id,
        successful_agent.span_context.span_id()
    );
    assert_eq!(
        attributes(successful_tool),
        BTreeMap::from([
            (
                telemetry::ATTRIBUTE_OPERATION_NAME,
                "execute_tool".to_string()
            ),
            (
                telemetry::ATTRIBUTE_TOOL_CALL_ID,
                "successful-call".to_string()
            ),
            (telemetry::ATTRIBUTE_TOOL_NAME, "read".to_string()),
            (telemetry::ATTRIBUTE_TOOL_TYPE, "function".to_string()),
        ])
    );
}

fn assert_interleaved_spans(spans: &[SpanData]) {
    let first_interleaved_model = find_span(spans, "chat interleaved-one", None);
    let second_interleaved_model = find_span(spans, "chat interleaved-two", None);
    let first_interleaved_tool = find_span(spans, "execute_tool first", None);
    let second_interleaved_tool = find_span(spans, "execute_tool second", None);
    assert_eq!(
        first_interleaved_model.parent_span_id,
        first_interleaved_tool.parent_span_id
    );
    assert_eq!(
        second_interleaved_model.parent_span_id,
        second_interleaved_tool.parent_span_id
    );
    assert_ne!(
        first_interleaved_model.parent_span_id,
        second_interleaved_model.parent_span_id
    );
    assert!(
        spans
            .iter()
            .filter(|span| span.name == "invoke_agent")
            .any(|span| span.span_context.span_id() == first_interleaved_model.parent_span_id)
    );
    assert!(
        spans
            .iter()
            .filter(|span| span.name == "invoke_agent")
            .any(|span| span.span_context.span_id() == second_interleaved_model.parent_span_id)
    );
}

fn assert_failure_spans(spans: &[SpanData]) {
    let failed_model = find_span(spans, "chat test-model", Some("transport_error"));
    assert_eq!(failed_model.status, Status::error(""));
    let overflowed_turn = spans
        .iter()
        .find(|span| span.span_context.span_id() == failed_model.parent_span_id)
        .expect("failed model call should have its turn span");
    let retries = overflowed_turn
        .events
        .iter()
        .map(|event| {
            let attempt = event
                .attributes
                .iter()
                .find(|attribute| {
                    attribute.key.as_str() == telemetry::ATTRIBUTE_CONTEXT_OVERFLOW_ATTEMPT
                })
                .map(|attribute| attribute.value.to_string());
            (event.name.to_string(), attempt)
        })
        .collect::<Vec<_>>();
    assert_eq!(
        retries,
        [(
            telemetry::EVENT_CONTEXT_OVERFLOW_RETRY.to_string(),
            Some("1".to_string())
        )]
    );
    find_span(spans, "chat test-model", Some("429"));
    let standalone_cancelled =
        find_span(spans, "chat test-model", Some(telemetry::ERROR_CANCELLED));
    assert_eq!(standalone_cancelled.parent_span_id, SpanId::INVALID);
    let denied_agent = find_span(spans, "invoke_agent", Some("repeated_tool_calls"));
    assert_eq!(denied_agent.status, Status::error(""));
    assert!(!spans.iter().any(|span| {
        span.name == "execute_tool write"
            && !attributes(span).contains_key(telemetry::ATTRIBUTE_ERROR_TYPE)
    }));
    let failed_tool = find_span(spans, "execute_tool read", Some("tool_execution_error"));
    assert_eq!(failed_tool.status, Status::error(""));
    find_span(spans, "invoke_agent", Some("cancelled"));
    find_span(spans, "invoke_agent", Some("context_budget_exceeded"));
    find_span(spans, "execute_tool write", Some("cancelled"));
}

fn assert_optional_metadata(spans: &[SpanData]) {
    let oversized_usage = spans
        .iter()
        .find(|span| {
            span.name == "chat test-model"
                && attributes(span).contains_key(telemetry::ATTRIBUTE_RESPONSE_FINISH_REASONS)
                && !attributes(span).contains_key(telemetry::ATTRIBUTE_RESPONSE_ID)
                && !attributes(span).contains_key(telemetry::ATTRIBUTE_RESPONSE_MODEL)
        })
        .expect("completion without optional identity should be exported");
    let usage_free = spans
        .iter()
        .find(|span| {
            attributes(span).get(telemetry::ATTRIBUTE_RESPONSE_MODEL)
                == Some(&"usage-free-model".to_string())
        })
        .expect("completion without usage should be exported");
    assert!(!attributes(oversized_usage).contains_key(telemetry::ATTRIBUTE_USAGE_INPUT_TOKENS));
    assert!(
        !attributes(usage_free)
            .keys()
            .any(|key| key.starts_with("gen_ai.usage."))
    );
}

#[tokio::test]
async fn projects_correlated_semantic_spans_for_every_lifecycle_outcome() {
    // Arrange
    let _trace_provider_guard = TRACE_PROVIDER_LOCK.lock().await;
    let exporter = InMemorySpanExporter::default();
    let provider = SdkTracerProvider::builder()
        .with_simple_exporter(exporter.clone())
        .build();
    global::set_tracer_provider(provider.clone());
    let emitter = LifecycleEmitter::new(LifecycleTraceObserver::default());
    let metadata = ModelMetadata::new("test_provider", "test-model")
        .expect("fixture metadata should be valid");

    // Act
    project_successes(&emitter, &metadata);
    project_failures(&emitter, &metadata);
    project_optional_metadata(&emitter, metadata);
    provider
        .force_flush()
        .expect("finished spans should flush to memory");
    let spans = exporter
        .get_finished_spans()
        .expect("finished spans should be readable");

    // Assert
    assert_eq!(spans.len(), 24);
    assert_success_spans(&spans);
    assert_interleaved_spans(&spans);
    assert_failure_spans(&spans);
    assert_optional_metadata(&spans);

    provider.shutdown().expect("test provider should shut down");
}

#[tokio::test]
async fn context_summaries_group_their_model_requests_under_a_compaction_span() {
    // Arrange
    let _trace_provider_guard = TRACE_PROVIDER_LOCK.lock().await;
    let exporter = InMemorySpanExporter::default();
    let provider = SdkTracerProvider::builder()
        .with_simple_exporter(exporter.clone())
        .build();
    global::set_tracer_provider(provider.clone());
    let emitter = LifecycleEmitter::new(LifecycleTraceObserver::default());
    let metadata = ModelMetadata::new("test_provider", "summary-model")
        .expect("fixture metadata should be valid");

    // Act
    let turn = emitter.start_turn().expect("observer should enable turns");
    let turn_id = turn.id();
    let summary = emitter
        .start_context_summary(ContextSummaryTrigger::Proactive, Some(turn_id))
        .expect("observer should enable summaries");
    emitter
        .start_model_request(Some(metadata.clone()), 1, None, Some(turn_id))
        .expect("observer should enable model calls")
        .completed(None, ModelResponseType::Output);
    summary.completed(3);
    emitter
        .start_model_request(Some(metadata.clone()), 2, None, Some(turn_id))
        .expect("observer should enable model calls")
        .completed(None, ModelResponseType::Output);
    let unowned = emitter
        .start_context_summary(ContextSummaryTrigger::ContextOverflow, None)
        .expect("observer should enable summaries");
    emitter
        .start_model_request(Some(metadata), 0, None, None)
        .expect("observer should enable model calls")
        .completed(None, ModelResponseType::Output);
    unowned.failed(ContextSummaryErrorType::Rejected);
    turn.completed();
    provider
        .force_flush()
        .expect("finished spans should flush to memory");
    let spans = exporter
        .get_finished_spans()
        .expect("finished spans should be readable");

    // Assert
    let completed = find_span(&spans, "agent.compaction", None);
    assert_eq!(
        attributes(completed)
            .get("agentty.compaction.trigger")
            .map(String::as_str),
        Some("proactive")
    );
    let failed = find_span(&spans, "agent.compaction", Some("context_summary_rejected"));
    assert_eq!(
        attributes(failed)
            .get("agentty.compaction.trigger")
            .map(String::as_str),
        Some("context_overflow")
    );
    let turn_span = find_span(&spans, "invoke_agent", None);
    assert_eq!(completed.parent_span_id, turn_span.span_context.span_id());
    let chats: Vec<&SpanData> = spans
        .iter()
        .filter(|span| span.name == "chat summary-model")
        .collect();
    assert_eq!(chats.len(), 3);
    assert_eq!(chats[0].parent_span_id, completed.span_context.span_id());
    assert_eq!(chats[1].parent_span_id, turn_span.span_context.span_id());
    assert_ne!(chats[2].parent_span_id, failed.span_context.span_id());

    provider.shutdown().expect("test provider should shut down");
}

#[tokio::test]
async fn a_delegated_childs_spans_nest_under_its_delegate_tool_span() {
    // Arrange
    let _trace_provider_guard = TRACE_PROVIDER_LOCK.lock().await;
    let exporter = InMemorySpanExporter::default();
    let provider = SdkTracerProvider::builder()
        .with_simple_exporter(exporter.clone())
        .build();
    global::set_tracer_provider(provider.clone());
    let emitter = LifecycleEmitter::new(LifecycleTraceObserver::default());
    let metadata = ModelMetadata::new("test_provider", "delegating-model")
        .expect("fixture metadata should be valid");
    let oversized = "c".repeat(TOOL_CALL_ID_ATTRIBUTE_LIMIT_BYTES + 1);

    // Act
    let turn = emitter.start_turn().expect("observer should enable turns");
    let turn_id = Some(turn.id());
    let mut delegate = emitter
        .request_tool("call-delegate".to_string(), "delegate".to_string(), turn_id)
        .expect("observer should enable tools");
    delegate.started();
    let child = emitter.delegated("call-delegate");
    child
        .start_model_request(Some(metadata.clone()), 1, None, turn_id)
        .expect("observer should enable model calls")
        .completed(None, ModelResponseType::ToolCall);
    let mut read = child
        .request_tool("call-read".to_string(), "read".to_string(), turn_id)
        .expect("observer should enable tools");
    read.started();
    read.completed(None);
    delegate.completed(None);
    // A child whose `delegate` span is closed or unknown falls back to the
    // turn span.
    child
        .start_model_request(Some(metadata), 2, None, turn_id)
        .expect("observer should enable model calls")
        .completed(None, ModelResponseType::Output);
    let mut late = emitter
        .delegated(&oversized)
        .request_tool("call-late".to_string(), "read".to_string(), turn_id)
        .expect("observer should enable tools");
    late.started();
    late.failed(ToolErrorType::Execution);
    turn.completed();
    provider
        .force_flush()
        .expect("finished spans should flush to memory");
    let spans = exporter
        .get_finished_spans()
        .expect("finished spans should be readable");

    // Assert
    let turn_span = find_span(&spans, "invoke_agent", None)
        .span_context
        .span_id();
    let delegate_span = find_span(&spans, "execute_tool delegate", None);
    assert_eq!(delegate_span.parent_span_id, turn_span);
    assert!(!attributes(delegate_span).contains_key("agentty.delegate.call_id"));
    let delegate_span = delegate_span.span_context.span_id();
    let chats: Vec<&SpanData> = spans
        .iter()
        .filter(|span| span.name == "chat delegating-model")
        .collect();
    assert_eq!(
        chats
            .iter()
            .map(|span| span.parent_span_id)
            .collect::<Vec<_>>(),
        [delegate_span, turn_span]
    );
    let read_span = find_span(&spans, "execute_tool read", None);
    assert_eq!(read_span.parent_span_id, delegate_span);
    for span in [chats[0], chats[1], read_span] {
        assert_eq!(
            attributes(span)
                .get("agentty.delegate.call_id")
                .map(String::as_str),
            Some("call-delegate")
        );
    }
    let late_span = find_span(
        &spans,
        "execute_tool read",
        Some(telemetry::ERROR_TOOL_EXECUTION),
    );
    assert_eq!(late_span.parent_span_id, turn_span);
    assert!(!attributes(late_span).contains_key("agentty.delegate.call_id"));

    provider.shutdown().expect("test provider should shut down");
}

#[tokio::test]
async fn propagates_model_and_tool_contexts_to_nested_spans() {
    // Arrange
    let _trace_provider_guard = TRACE_PROVIDER_LOCK.lock().await;
    let exporter = InMemorySpanExporter::default();
    let provider = SdkTracerProvider::builder()
        .with_simple_exporter(exporter.clone())
        .build();
    global::set_tracer_provider(provider.clone());
    let schema = OutputSchema::new(json!({
        "type": "object",
        "properties": { "summary": { "type": "string" } },
        "required": ["summary"],
        "additionalProperties": false
    }))
    .expect("schema should be valid");
    let observed_baggage = Arc::new(StdMutex::new(Vec::new()));
    let mut file_system = MockFileSystem::new();
    file_system.expect_canonicalize().returning(|path| {
        Ok(if path == Path::new("repo") {
            PathBuf::from("/repo")
        } else {
            path.to_path_buf()
        })
    });
    let tool_baggage = Arc::clone(&observed_baggage);
    file_system
        .expect_open_beneath()
        .once()
        .return_once(move |_, _| {
            record_baggage(&tool_baggage);
            nested_span("mock.tool.child");

            Ok(Box::new(Cursor::new(b"[workspace]\n".to_vec())))
        });
    file_system.expect_replace_beneath().never();
    let harness = Harness::new(
        NestedSpanModel {
            call_count: AtomicUsize::new(0),
            observed_baggage: Arc::clone(&observed_baggage),
            tool_call: ToolCall::read(
                "mock-call".to_string(),
                serde_json::from_value::<ReadArguments>(json!({"path": "Cargo.toml", "limit": 1}))
                    .expect("read arguments"),
                None,
            ),
        },
        unbounded_context_budget(),
    )
    .file_system(file_system)
    .repository(Repository::fixture("repo"))
    .tools(ToolSet::empty().with_read())
    .with_lifecycle_observer(LifecycleTraceObserver::new());

    // Act
    let application_context =
        Context::current().with_baggage([KeyValue::new("workflow.id", "workflow-42")]);
    let output = harness
        .run_once("inspect the manifest", schema)
        .with_context(application_context)
        .await
        .expect("mock tool round trip should succeed");
    provider
        .force_flush()
        .expect("finished spans should flush to memory");
    let spans = exporter
        .get_finished_spans()
        .expect("finished spans should be readable");

    // Assert
    assert_eq!(output.output(), &json!({ "summary": "workspace" }));
    let model_span_ids = spans
        .iter()
        .filter(|span| span.name == "chat nested-model")
        .map(|span| span.span_context.span_id())
        .collect::<Vec<_>>();
    let nested_model_parents = spans
        .iter()
        .filter(|span| span.name == "mock.model.child")
        .map(|span| span.parent_span_id)
        .collect::<Vec<_>>();
    assert_eq!(model_span_ids.len(), 2);
    assert_eq!(nested_model_parents.len(), 2);
    assert!(
        nested_model_parents
            .iter()
            .all(|parent| model_span_ids.contains(parent))
    );
    assert!(
        model_span_ids
            .iter()
            .all(|span_id| nested_model_parents.contains(span_id))
    );
    let tool_span = find_span(&spans, "execute_tool read", None);
    let nested_tool = find_span(&spans, "mock.tool.child", None);
    assert_eq!(nested_tool.parent_span_id, tool_span.span_context.span_id());
    assert_eq!(
        attributes(tool_span).get(telemetry::ATTRIBUTE_TOOL_CALL_ID),
        Some(&"mock-call".to_string())
    );
    assert_eq!(
        *observed_baggage
            .lock()
            .expect("baggage recorder should not be poisoned"),
        vec!["workflow-42", "workflow-42", "workflow-42"]
    );

    provider.shutdown().expect("test provider should shut down");
}

#[tokio::test]
async fn omits_oversized_tool_call_id_attribute() {
    // Arrange
    let _trace_provider_guard = TRACE_PROVIDER_LOCK.lock().await;
    let exporter = InMemorySpanExporter::default();
    let provider = SdkTracerProvider::builder()
        .with_simple_exporter(exporter.clone())
        .build();
    global::set_tracer_provider(provider.clone());
    let emitter = LifecycleEmitter::new(LifecycleTraceObserver::new());
    let turn = emitter.start_turn().expect("observer should enable turns");
    let turn_id = turn.id();

    // Act
    let mut tool = emitter
        .request_tool(
            "x".repeat(TOOL_CALL_ID_ATTRIBUTE_LIMIT_BYTES + 1),
            "read".to_string(),
            Some(turn_id),
        )
        .expect("turn should enable tools");
    tool.started();
    tool.completed(None);
    turn.completed();
    provider
        .force_flush()
        .expect("finished spans should flush to memory");
    let spans = exporter
        .get_finished_spans()
        .expect("finished spans should be readable");

    // Assert
    let tool_span = find_span(&spans, "execute_tool read", None);
    assert!(!attributes(tool_span).contains_key(telemetry::ATTRIBUTE_TOOL_CALL_ID));

    provider.shutdown().expect("test provider should shut down");
}

#[tokio::test]
async fn bash_tool_spans_report_exit_codes_without_failing_on_a_nonzero_exit() {
    // Arrange
    let _trace_provider_guard = TRACE_PROVIDER_LOCK.lock().await;
    let exporter = InMemorySpanExporter::default();
    let provider = SdkTracerProvider::builder()
        .with_simple_exporter(exporter.clone())
        .build();
    global::set_tracer_provider(provider.clone());
    let emitter = LifecycleEmitter::new(LifecycleTraceObserver::new());
    let turn = emitter.start_turn().expect("observer should enable turns");
    let turn_id = turn.id();

    // Act
    for (call_id, exit) in [
        (
            "piped",
            Some(CommandExit::new(Some(0), None).with_pipe_status(vec![101, 0])),
        ),
        ("failed", Some(CommandExit::new(Some(101), None))),
        ("killed", Some(CommandExit::new(None, Some(9)))),
        ("read", None),
    ] {
        let mut tool = emitter
            .request_tool(call_id.to_string(), "bash".to_string(), Some(turn_id))
            .expect("turn should enable tools");
        tool.started();
        tool.completed(exit);
    }
    turn.completed();
    provider
        .force_flush()
        .expect("finished spans should flush to memory");
    let spans = exporter
        .get_finished_spans()
        .expect("finished spans should be readable");

    // Assert
    let span = |call_id: &str| {
        spans
            .iter()
            .find(|span| {
                attributes(span)
                    .get(telemetry::ATTRIBUTE_TOOL_CALL_ID)
                    .map(String::as_str)
                    == Some(call_id)
            })
            .expect("tool span should be exported")
    };
    let value = |call_id: &str, key: &str| {
        span(call_id)
            .attributes
            .iter()
            .find(|attribute| attribute.key.as_str() == key)
            .map(|attribute| attribute.value.clone())
    };
    assert_eq!(value("piped", "process.exit.code"), Some(Value::I64(0)));
    assert_eq!(
        value("piped", "agentty.tool.exit_code.pipeline"),
        Some(Value::Array(Array::I64(vec![101, 0])))
    );
    assert_eq!(value("failed", "process.exit.code"), Some(Value::I64(101)));
    assert_eq!(value("failed", "agentty.tool.exit_code.pipeline"), None);
    assert_eq!(value("killed", "process.exit.code"), None);
    assert_eq!(value("read", "process.exit.code"), None);
    // A nonzero exit is an ordinary answer, not a failed tool call.
    for call_id in ["piped", "failed", "killed", "read"] {
        assert_eq!(span(call_id).status, Status::Unset, "{call_id}");
        assert_eq!(value(call_id, telemetry::ATTRIBUTE_ERROR_TYPE), None);
    }

    provider.shutdown().expect("test provider should shut down");
}

/// Derives a run attribute from the turn's baggage, plus a tool name the
/// span's own attribute must override.
fn run_attributes(context: &Context) -> Vec<KeyValue> {
    let mut attributes = vec![KeyValue::new(telemetry::ATTRIBUTE_TOOL_NAME, "derived")];
    if let Some(run_id) = context.baggage().get("run.id") {
        attributes.push(KeyValue::new("agentty.run.id", run_id.to_string()));
    }

    attributes
}

#[tokio::test]
async fn tool_spans_repeat_attributes_derived_from_the_turn_context() {
    // Arrange
    let _trace_provider_guard = TRACE_PROVIDER_LOCK.lock().await;
    let exporter = InMemorySpanExporter::default();
    let provider = SdkTracerProvider::builder()
        .with_simple_exporter(exporter.clone())
        .build();
    global::set_tracer_provider(provider.clone());
    let emitter =
        LifecycleEmitter::new(LifecycleTraceObserver::new().with_tool_attributes(run_attributes));
    let caller = Context::current_with_baggage([KeyValue::new("run.id", "run-1")]).attach();
    let turn = emitter.start_turn().expect("observer should enable turns");
    drop(caller);
    let turn_id = turn.id();

    // Act
    let mut tool = emitter
        .request_tool("call-1".to_string(), "read".to_string(), Some(turn_id))
        .expect("turn should enable tools");
    tool.started();
    tool.completed(None);
    turn.completed();
    provider
        .force_flush()
        .expect("finished spans should flush to memory");
    let spans = exporter
        .get_finished_spans()
        .expect("finished spans should be readable");

    // Assert
    let tool_span = attributes(find_span(&spans, "execute_tool read", None));
    assert_eq!(
        tool_span.get("agentty.run.id").map(String::as_str),
        Some("run-1")
    );
    assert_eq!(
        tool_span
            .get(telemetry::ATTRIBUTE_TOOL_NAME)
            .map(String::as_str),
        Some("read")
    );
    let turn_span = find_span(&spans, telemetry::OPERATION_INVOKE_AGENT, None);
    assert!(!attributes(turn_span).contains_key("agentty.run.id"));

    provider.shutdown().expect("test provider should shut down");
}

#[tokio::test]
async fn records_repeated_tool_calls_as_turn_span_events() {
    // Arrange
    let _trace_provider_guard = TRACE_PROVIDER_LOCK.lock().await;
    let exporter = InMemorySpanExporter::default();
    let provider = SdkTracerProvider::builder()
        .with_simple_exporter(exporter.clone())
        .build();
    global::set_tracer_provider(provider.clone());
    let emitter = LifecycleEmitter::new(LifecycleTraceObserver::new());
    let turn = emitter.start_turn().expect("observer should enable turns");
    let turn_id = turn.id();

    // Act
    emitter.repeated_tool_calls("read", 3, false, Some(turn_id));
    emitter.repeated_tool_calls("read", 5, true, Some(turn_id));
    emitter.repeated_tool_calls("read", 5, true, None);
    turn.failed(TurnErrorType::RepeatedToolCalls, ErrorKind::Repetition);
    provider
        .force_flush()
        .expect("finished spans should flush to memory");
    let spans = exporter
        .get_finished_spans()
        .expect("finished spans should be readable");

    // Assert
    let turn_span = find_span(
        &spans,
        telemetry::OPERATION_INVOKE_AGENT,
        Some("repeated_tool_calls"),
    );
    let events = turn_span
        .events
        .iter()
        .map(|event| {
            let attributes = event
                .attributes
                .iter()
                .map(|attribute| (attribute.key.as_str(), attribute.value.to_string()))
                .collect::<BTreeMap<_, _>>();

            (event.name.to_string(), attributes)
        })
        .collect::<Vec<_>>();
    let expected = |repeats: &str, stopped: &str| {
        (
            telemetry::EVENT_TOOL_CALLS_REPEATED.to_string(),
            BTreeMap::from([
                (telemetry::ATTRIBUTE_REPEATS, repeats.to_string()),
                (telemetry::ATTRIBUTE_STOPPED, stopped.to_string()),
                (telemetry::ATTRIBUTE_TOOL_NAME, "read".to_string()),
            ]),
        )
    };
    assert_eq!(events, [expected("3", "false"), expected("5", "true")]);

    provider.shutdown().expect("test provider should shut down");
}

#[tokio::test]
async fn records_structured_output_modes_and_fallbacks_on_their_spans() {
    // Arrange
    let _trace_provider_guard = TRACE_PROVIDER_LOCK.lock().await;
    let exporter = InMemorySpanExporter::default();
    let provider = SdkTracerProvider::builder()
        .with_simple_exporter(exporter.clone())
        .build();
    global::set_tracer_provider(provider.clone());
    let emitter = LifecycleEmitter::new(LifecycleTraceObserver::new());
    let metadata = ModelMetadata::new("test_provider", "test-model").expect("valid metadata");
    let turn = emitter.start_turn().expect("observer should enable turns");
    let turn_id = turn.id();

    // Act
    emitter
        .start_model_request(
            Some(metadata),
            0,
            Some(StructuredOutputMode::JsonSchema),
            Some(turn_id),
        )
        .expect("observer should enable model calls")
        .failed(&model_failure(ModelErrorType::InvalidOutput, None));
    for turn_id in [Some(turn_id), None] {
        emitter.structured_output_fell_back(
            StructuredOutputMode::JsonSchema,
            StructuredOutputMode::Prompt,
            StructuredOutputFallbackReason::RepetitiveOutput,
            turn_id,
        );
    }
    turn.completed();
    provider
        .force_flush()
        .expect("finished spans should flush to memory");
    let spans = exporter
        .get_finished_spans()
        .expect("finished spans should be readable");

    // Assert
    let model_span = find_span(&spans, "chat test-model", Some("invalid_output"));
    assert_eq!(
        attributes(model_span).get(telemetry::ATTRIBUTE_STRUCTURED_OUTPUT_MODE),
        Some(&"json_schema".to_string())
    );
    let turn_span = find_span(&spans, telemetry::OPERATION_INVOKE_AGENT, None);
    let events: Vec<_> = turn_span
        .events
        .iter()
        .map(|event| {
            let attributes = event
                .attributes
                .iter()
                .map(|attribute| (attribute.key.as_str(), attribute.value.to_string()))
                .collect::<BTreeMap<_, _>>();

            (event.name.to_string(), attributes)
        })
        .collect();
    assert_eq!(
        events,
        [(
            telemetry::EVENT_STRUCTURED_OUTPUT_FALLBACK.to_string(),
            BTreeMap::from([
                (
                    telemetry::ATTRIBUTE_STRUCTURED_OUTPUT_FALLBACK_FROM,
                    "json_schema".to_string()
                ),
                (
                    telemetry::ATTRIBUTE_STRUCTURED_OUTPUT_FALLBACK_REASON,
                    "repetitive_output".to_string()
                ),
                (
                    telemetry::ATTRIBUTE_STRUCTURED_OUTPUT_FALLBACK_TO,
                    "prompt".to_string()
                ),
            ]),
        )]
    );

    provider.shutdown().expect("test provider should shut down");
}

#[test]
fn repeated_tool_calls_without_a_turn_span_are_ignored() {
    // Arrange
    let mut state = TraceState::default();
    let emitter = LifecycleEmitter::new(|_event: LifecycleEvent| {});
    let ended_turn = emitter.start_turn().expect("observer should enable turns");
    let ended_id = ended_turn.id();
    ended_turn.completed();

    // Act
    state.observe(&LifecycleEventKind::ToolCallsRepeated {
        repeats: 3,
        stopped: false,
        tool_name: "read".to_string(),
        turn_id: ended_id,
    });

    // Assert
    assert!(state.turn_spans.is_empty());
}

#[test]
fn lifecycle_error_types_are_bounded_and_documentable() {
    // Arrange
    let turn_errors = [
        TurnErrorType::Cancelled,
        TurnErrorType::Model(ModelErrorType::InvalidOutput),
        TurnErrorType::Tool,
        TurnErrorType::ApprovalTimeout,
        TurnErrorType::ContextBudget,
        TurnErrorType::RepeatedToolCalls,
        TurnErrorType::RunLimit(LimitKind::ModelRequests),
        TurnErrorType::RunLimit(LimitKind::ToolCalls),
        TurnErrorType::RunLimit(LimitKind::Tokens),
        TurnErrorType::RunLimit(LimitKind::WallTime),
        TurnErrorType::RunLimit(LimitKind::Cost),
        TurnErrorType::BudgetLedger(LimitKind::Cost),
        TurnErrorType::BudgetLedger(LimitKind::Tokens),
        TurnErrorType::BudgetLedger(LimitKind::ModelRequests),
        TurnErrorType::BudgetLedger(LimitKind::ToolCalls),
        TurnErrorType::BudgetLedger(LimitKind::WallTime),
        TurnErrorType::RunLimit(LimitKind::WindowQuota),
        TurnErrorType::BudgetLedger(LimitKind::WindowQuota),
        TurnErrorType::RepositoryRequired,
        TurnErrorType::Session,
    ];
    let tool_errors = [
        ToolErrorType::Cancelled,
        ToolErrorType::Execution,
        ToolErrorType::ApprovalDenied,
        ToolErrorType::ApprovalTimeout,
    ];

    // Act
    let turn_values = turn_errors.map(TurnErrorType::as_str);
    let tool_values = tool_errors.map(ToolErrorType::as_str);

    // Assert
    assert_eq!(
        turn_values,
        [
            "cancelled",
            "invalid_output",
            "tool_execution_error",
            "approval_timeout",
            "context_budget_exceeded",
            "repeated_tool_calls",
            "run_limit_model_requests",
            "run_limit_tool_calls",
            "run_limit_tokens",
            "run_limit_wall_time",
            "budget_ledger_cost",
            "budget_ledger_cost",
            "budget_ledger_tokens",
            "budget_ledger_model_requests",
            "budget_ledger_tool_calls",
            "budget_ledger_wall_time",
            "budget_ledger_window_quota",
            "budget_ledger_window_quota",
            "repository_required",
            "session_error",
        ]
    );
    assert_eq!(
        tool_values,
        [
            "cancelled",
            "tool_execution_error",
            "approval_denied",
            "approval_timeout"
        ]
    );
}

#[tokio::test]
async fn trace_observer_recovers_after_its_state_mutex_is_poisoned() {
    // Arrange
    let _trace_provider_guard = TRACE_PROVIDER_LOCK.lock().await;
    let observer = LifecycleTraceObserver::new();
    let _ = std::panic::catch_unwind(|| {
        let _state = observer
            .state
            .lock()
            .expect("fresh observer state should lock");
        std::panic::resume_unwind(Box::new("poison trace observer state"));
    });
    let emitter = LifecycleEmitter::new(observer);

    // Act
    let turn = emitter.start_turn().expect("observer should recover");
    turn.completed();

    // Assert
    assert!(emitter.is_enabled());
}

#[test]
fn estimate_attributes_name_the_price_source_and_omit_unknown_costs() {
    // Arrange
    let cost = |pricing: PricingSource, upper_bound: bool| {
        Some((
            Cost {
                micro_usd: 7,
                pricing,
            },
            upper_bound,
        ))
    };
    let cases = [
        (
            cost(PricingSource::BuiltIn, true),
            Some(9),
            Some("list"),
            Some("9"),
        ),
        (cost(PricingSource::Host, false), None, Some("host"), None),
        (cost(PricingSource::Mixed, false), None, Some("mixed"), None),
        (
            cost(PricingSource::Endpoint, false),
            None,
            Some("endpoint_reported"),
            None,
        ),
        (None, Some(9), None, Some("9")),
    ];

    for (cost, context_window, basis, window) in cases {
        let upper_bound = cost.map(|(_, upper_bound)| upper_bound.to_string());
        // Act
        let attributes = estimate_attributes(cost, context_window)
            .into_iter()
            .map(|attribute| (attribute.key.to_string(), attribute.value.to_string()))
            .collect::<BTreeMap<_, _>>();

        // Assert
        assert_eq!(
            attributes.get(ATTRIBUTE_COST_BASIS).map(String::as_str),
            basis
        );
        assert_eq!(
            attributes.get(ATTRIBUTE_COST_MICRO_USD).map(String::as_str),
            basis.map(|_| "7")
        );
        assert_eq!(
            attributes.get(ATTRIBUTE_COST_UPPER_BOUND),
            upper_bound.as_ref()
        );
        assert_eq!(
            attributes
                .get(ATTRIBUTE_CONTEXT_WINDOW_TOKENS)
                .map(String::as_str),
            window
        );
    }
}

#[test]
fn missing_correlations_do_not_create_partial_spans() {
    // Arrange
    let mut state = TraceState::default();
    let emitter = LifecycleEmitter::new(|_event: LifecycleEvent| {});
    let missing_turn = emitter.start_turn().expect("observer should enable turns");
    let missing_id = missing_turn.id();
    missing_turn.completed();
    let missing_tool = CorrelatedTool {
        delegate_call_id: None,
        name: "read".to_string(),
        provider_call_id: "missing-call".to_string(),
        started: true,
        turn_id: missing_id,
    };
    let metadata = ModelMetadata::new("test_provider", "missing-parent")
        .expect("fixture metadata should be valid");

    // Act
    state.start_tool(missing_id, missing_tool);
    state.observe(&LifecycleEventKind::ToolStarted {
        tool_call_id: missing_id,
        turn_id: missing_id,
    });
    state.start_model(missing_id, Some(&metadata), None, (Some(missing_id), None));
    finish_span(
        None,
        Some(telemetry::ERROR_TOOL_EXECUTION.to_string()),
        Vec::new(),
    );
    let absent_tool = LifecycleEmitter::default().request_tool(
        "absent-call".to_string(),
        "read".to_string(),
        None,
    );

    // Assert
    assert!(state.tool_spans.is_empty());
    assert!(state.model_spans.is_empty());
    assert!(absent_tool.is_none());
}

struct TracedReplacement {
    entered: Arc<Notify>,
    observed_baggage: Arc<StdMutex<Vec<String>>>,
    release: Arc<Notify>,
}

#[async_trait]
impl FileSystem for TracedReplacement {
    async fn canonicalize(&self, _path: &Path) -> io::Result<PathBuf> {
        Ok(PathBuf::from("/repo"))
    }

    async fn open_beneath(
        &self,
        _root: &Path,
        _path: &Path,
    ) -> io::Result<Box<dyn AsyncRead + Send + Unpin>> {
        Err(io::Error::from(io::ErrorKind::NotFound))
    }

    async fn replace_beneath(
        &self,
        _root: &Path,
        _path: &Path,
        _expected: Option<Vec<u8>>,
        _content: Vec<u8>,
    ) -> io::Result<()> {
        record_write_context(&self.observed_baggage, "mock.write.replace.before");
        self.entered.notify_one();
        self.release.notified().await;
        record_write_context(&self.observed_baggage, "mock.write.replace.after");

        Ok(())
    }
}

fn record_write_context(observed_baggage: &StdMutex<Vec<String>>, name: &'static str) {
    let context = Context::current();
    let value = context
        .baggage()
        .get("workflow.id")
        .map(ToString::to_string);
    observed_baggage
        .lock()
        .expect("baggage recorder")
        .push(value.unwrap_or_default());
    nested_span(name);
}

struct TracedWriteStore {
    finished: Notify,
    observed_baggage: Arc<StdMutex<Vec<String>>>,
    store: MemoryStore,
}

#[async_trait]
impl StoreBackend for TracedWriteStore {
    fn identity(&self) -> &StoreIdentity {
        self.store.identity()
    }

    async fn create_session(
        &self,
        config: &NewSession,
        metadata: Option<ModelMetadata>,
        budget: usize,
    ) -> Result<(), SessionError> {
        self.store.create_session(config, metadata, budget).await
    }

    async fn load_session(&self, id: &str) -> Result<LoadedSession, SessionError> {
        self.store.load_session(id).await
    }

    async fn publish_checkpoint(
        &self,
        session_id: &str,
        checkpoint: &crate::store::SessionCheckpoint,
    ) -> Result<(), SessionError> {
        self.store.publish_checkpoint(session_id, checkpoint).await
    }

    async fn record_compaction_backoff(
        &self,
        session_id: &str,
        backoff: crate::compaction::CompactionBackoff,
    ) -> Result<(), SessionError> {
        self.store
            .record_compaction_backoff(session_id, backoff)
            .await
    }

    async fn load_compaction_source(
        &self,
        session_id: &str,
        max_history_bytes: usize,
    ) -> Result<crate::store::CompactionSource, SessionError> {
        self.store
            .load_compaction_source(session_id, max_history_bytes)
            .await
    }

    async fn load_call_ids(&self, session_id: &str) -> Result<HashSet<String>, SessionError> {
        self.store.load_call_ids(session_id).await
    }

    async fn switch_model(&self, id: &str, switch: &ModelSwitch) -> Result<i64, SessionError> {
        self.store.switch_model(id, switch).await
    }

    async fn reserve_turn(
        &self,
        id: &str,
        admission: &TurnAdmission,
    ) -> Result<Reservation, SessionError> {
        self.store.reserve_turn(id, admission).await
    }

    async fn load_request(
        &self,
        id: &str,
        host_id: &str,
    ) -> Result<Option<HostTurnRecord>, SessionError> {
        self.store.load_request(id, host_id).await
    }

    async fn complete_request(
        &self,
        owner: &TurnOwner,
        messages: &[ModelMessage],
        outcome: &TurnOutcome,
        projection: HistoryProjection,
    ) -> Result<(), SessionError> {
        self.store
            .complete_request(owner, messages, outcome, projection)
            .await
    }

    async fn renew(&self, owner: &TurnOwner) -> Result<Instant, SessionError> {
        self.store.renew(owner).await
    }

    async fn append_messages(
        &self,
        owner: &TurnOwner,
        messages: &[ModelMessage],
    ) -> Result<(), SessionError> {
        self.store.append_messages(owner, messages).await
    }

    async fn complete_turn(
        &self,
        owner: &TurnOwner,
        messages: &[ModelMessage],
        projection: HistoryProjection,
    ) -> Result<(), SessionError> {
        self.store.complete_turn(owner, messages, projection).await
    }

    async fn fail_turn(&self, owner: &TurnOwner, error: &TurnError) -> Result<(), SessionError> {
        self.store.fail_turn(owner, error).await
    }

    async fn interrupt(&self, owner: &TurnOwner) -> Result<(), SessionError> {
        self.store.interrupt(owner).await
    }

    async fn load_writes(&self, id: &str) -> Result<Vec<WriteRecord>, SessionError> {
        self.store.load_writes(id).await
    }

    async fn write_intent(
        &self,
        owner: &TurnOwner,
        call: &str,
        root: &Path,
        path: &str,
        expected: Option<&[u8]>,
        resulting: &[u8],
    ) -> Result<i64, SessionError> {
        self.store
            .write_intent(owner, call, root, path, expected, resulting)
            .await
    }

    async fn finish_write(
        &self,
        owner: &TurnOwner,
        id: i64,
        applied: bool,
    ) -> Result<(), SessionError> {
        record_write_context(&self.observed_baggage, "mock.write.record.before");
        tokio::task::yield_now().await;
        self.store.finish_write(owner, id, applied).await?;
        record_write_context(&self.observed_baggage, "mock.write.record.after");
        self.finished.notify_one();

        Ok(())
    }
}

async fn assert_retained_write_context(drop_caller: bool) {
    // Arrange
    let _trace_provider_guard = TRACE_PROVIDER_LOCK.lock().await;
    let exporter = InMemorySpanExporter::default();
    let provider = SdkTracerProvider::builder()
        .with_simple_exporter(exporter.clone())
        .build();
    global::set_tracer_provider(provider.clone());
    let observed_baggage = Arc::new(StdMutex::new(Vec::new()));
    let entered = Arc::new(Notify::new());
    let release = Arc::new(Notify::new());
    let store = Arc::new(TracedWriteStore {
        store: MemoryStore::new(),
        observed_baggage: Arc::clone(&observed_baggage),
        finished: Notify::new(),
    });
    let harness = Harness::new(
        NestedSpanModel {
            call_count: AtomicUsize::new(0),
            observed_baggage: Arc::clone(&observed_baggage),
            tool_call: ToolCall::from_json(
                "write-call".into(),
                "write",
                &json!({
                    "path": "new.txt",
                    "patch": "--- /dev/null\n+++ b/new.txt\n@@ -0,0 +1 @@\n+new\n"
                })
                .to_string(),
                None,
            )
            .expect("write arguments"),
        },
        unbounded_context_budget(),
    )
    .store(store.clone())
    .file_system(TracedReplacement {
        entered: Arc::clone(&entered),
        release: Arc::clone(&release),
        observed_baggage: Arc::clone(&observed_baggage),
    })
    .repository(Repository::fixture("repo"))
    .tools(ToolSet::empty().with_write())
    .with_lifecycle_observer(LifecycleTraceObserver::new());
    let schema = OutputSchema::new(json!({"type": "object"})).expect("schema");
    let mut session = harness
        .session("traced-write", schema)
        .create()
        .await
        .expect("session");
    let context = Context::current().with_baggage([KeyValue::new("workflow.id", "workflow-42")]);
    let mut turn = Box::pin(session.send("create a file").with_context(context));

    // Act
    tokio::select! {
        result = &mut turn => std::panic::resume_unwind(Box::new(format!("unexpected result {result:?}"))),
        result = timeout(Duration::from_secs(5), entered.notified()) => result.expect("replacement started"),
    }
    if drop_caller {
        drop(turn);
        let spans = exporter.get_finished_spans().expect("spans");
        find_span(&spans, "execute_tool write", Some("cancelled"));
        assert!(
            !spans
                .iter()
                .any(|span| span.name == "mock.write.replace.after")
        );
        release.notify_one();
    } else {
        release.notify_one();
        timeout(Duration::from_secs(5), turn)
            .await
            .expect("turn completed")
            .expect("write succeeded");
    }
    timeout(Duration::from_secs(5), store.finished.notified())
        .await
        .expect("retained recording completed");
    provider.force_flush().expect("flush");
    let spans = exporter.get_finished_spans().expect("spans");

    // Assert
    assert_write_span_parents(&spans, drop_caller);
    let baggage = observed_baggage.lock().expect("baggage recorder").clone();
    assert_eq!(
        baggage,
        vec!["workflow-42"; if drop_caller { 5 } else { 6 }]
    );
    assert_eq!(
        session.writes().await.expect("journal")[0].status,
        WriteStatus::Applied
    );
    assert!(Context::current().baggage().get("workflow.id").is_none());
    provider.shutdown().expect("shutdown");
}

#[tokio::test]
async fn propagates_write_context_to_replacement_and_journal() {
    // Arrange, Act, Assert
    assert_retained_write_context(false).await;
}

#[tokio::test]
async fn retains_write_context_after_caller_and_tool_lifecycle_drop() {
    // Arrange, Act, Assert
    assert_retained_write_context(true).await;
}

fn assert_write_span_parents(spans: &[SpanData], drop_caller: bool) {
    let tool = find_span(
        spans,
        "execute_tool write",
        drop_caller.then_some("cancelled"),
    );
    for name in [
        "mock.write.replace.before",
        "mock.write.replace.after",
        "mock.write.record.before",
        "mock.write.record.after",
    ] {
        let child = find_span(spans, name, None);
        assert_eq!(child.parent_span_id, tool.span_context.span_id(), "{name}");
        assert_eq!(
            child.span_context.trace_id(),
            tool.span_context.trace_id(),
            "{name}"
        );
    }
}
