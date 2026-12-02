//! Projection of harness lifecycle events to OpenTelemetry `GenAI` spans.

use std::collections::HashMap;
use std::sync::{Mutex, PoisonError};

use opentelemetry::trace::{SpanKind, Status, TraceContextExt, Tracer};
use opentelemetry::{Array, Context, KeyValue, StringValue, Value, global};

use crate::bash::CommandExit;
use crate::catalog::PricingSource;
use crate::lifecycle::{
    LifecycleEvent, LifecycleEventKind, LifecycleId, LifecycleObserver, LifecycleOperationGuard,
};
use crate::model::{CompletionMetadata, ModelErrorType, ModelMetadata};
use crate::request_option::StructuredOutputMode;
use crate::telemetry;
use crate::usage::Cost;

const TOOL_CALL_ID_ATTRIBUTE_LIMIT_BYTES: usize = 128;

/// Span grouping one context summary's model requests, named like the
/// compaction span of app-server agents.
const SPAN_CONTEXT_SUMMARY: &str = "agent.compaction";

/// Why a context summary was requested.
const ATTRIBUTE_SUMMARY_TRIGGER: &str = "agentty.compaction.trigger";

/// Input tokens of a request, cache included: what the model saw.
const ATTRIBUTE_CONTEXT_INPUT_TOKENS: &str = "agentty.context.input_tokens";

/// Cataloged context window of the answering model.
const ATTRIBUTE_CONTEXT_WINDOW_TOKENS: &str = "agentty.context.window_tokens";

/// Where a request's estimated price came from: `list`, `host`, `mixed`, or
/// `endpoint_reported` for the amount its endpoint reported.
const ATTRIBUTE_COST_BASIS: &str = "agentty.usage.cost.basis";

/// Estimated price of a request in micro-USD.
const ATTRIBUTE_COST_MICRO_USD: &str = "agentty.usage.cost.micro_usd";

/// Whether a request's estimated price is an upper bound, its cache reads
/// priced at the input price.
const ATTRIBUTE_COST_UPPER_BOUND: &str = "agentty.usage.cost.upper_bound";

/// Exit code of a `bash` command's shell (OpenTelemetry process
/// semantic conventions).
const ATTRIBUTE_PROCESS_EXIT_CODE: &str = "process.exit.code";

/// Exit statuses of each stage of a `bash` command's final pipeline, as an
/// integer array, first stage first, when it had several.
const ATTRIBUTE_PIPELINE_EXIT_CODES: &str = "agentty.tool.exit_code.pipeline";

/// Provider identifier of the `delegate` tool call whose child loop sent a
/// request or made a tool call; absent on a turn's own spans.
const ATTRIBUTE_DELEGATE_CALL_ID: &str = "agentty.delegate.call_id";

/// Projects one ordered harness lifecycle stream to OpenTelemetry `GenAI`
/// spans. A delegated child's `chat` and `execute_tool` spans nest under
/// the `execute_tool delegate` span of the call it answers.
///
/// Install an OpenTelemetry tracer provider before operations start, then
/// attach one observer to a [`crate::Harness`] or
/// [`crate::model::ModelClient`]. Applications retain ownership of exporter
/// configuration, flushing, and shutdown.
pub struct LifecycleTraceObserver {
    state: Mutex<TraceState>,
}

impl LifecycleTraceObserver {
    /// Creates an empty lifecycle trace projection.
    pub fn new() -> Self {
        Self {
            state: Mutex::new(TraceState::default()),
        }
    }

    /// Repeats the attributes `attributes` derives from each turn's
    /// context on that turn's `execute_tool` spans, so a host can attribute
    /// tool calls to the run that owns the turn without joining ancestor
    /// spans. The context is the turn span's, beneath the caller context
    /// current when the turn started. Span-specific attributes, such as the
    /// tool name, take precedence over derived attributes with the same key.
    #[must_use]
    pub fn with_tool_attributes(self, attributes: fn(&Context) -> Vec<KeyValue>) -> Self {
        self.state
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .tool_attributes = Some(attributes);

        self
    }
}

impl Default for LifecycleTraceObserver {
    fn default() -> Self {
        Self::new()
    }
}

impl LifecycleObserver for LifecycleTraceObserver {
    fn observe(&self, event: LifecycleEvent) {
        self.state
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .observe(event.kind());
    }

    fn enter_operation(
        &self,
        operation_id: LifecycleId,
    ) -> Option<Box<dyn LifecycleOperationGuard>> {
        let context = self
            .state
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .operation_context(operation_id)?;

        Some(Box::new(TraceOperationGuard {
            _guard: context.attach(),
        }))
    }
}

struct TraceOperationGuard {
    _guard: opentelemetry::ContextGuard,
}

impl LifecycleOperationGuard for TraceOperationGuard {}

#[derive(Default)]
struct TraceState {
    model_spans: HashMap<LifecycleId, Context>,
    pending_tools: HashMap<LifecycleId, PendingTool>,
    /// Turn and provider call identifier of each open tool span.
    started_tools: HashMap<LifecycleId, (LifecycleId, String)>,
    /// Open context-summary spans by summary, with their owning turn.
    summary_spans: HashMap<LifecycleId, (Option<LifecycleId>, Context)>,
    /// Host attributes derived from a turn's context for its tool spans.
    tool_attributes: Option<fn(&Context) -> Vec<KeyValue>>,
    tool_spans: HashMap<LifecycleId, Context>,
    turn_spans: HashMap<LifecycleId, Context>,
}

impl TraceState {
    fn operation_context(&self, operation_id: LifecycleId) -> Option<Context> {
        self.model_spans
            .get(&operation_id)
            .or_else(|| self.tool_spans.get(&operation_id))
            .cloned()
    }

    fn observe(&mut self, event: &LifecycleEventKind) {
        match event {
            LifecycleEventKind::TurnStarted { turn_id } => self.start_turn(*turn_id),
            LifecycleEventKind::TurnCompleted { turn_id, .. } => {
                finish_span(self.turn_spans.remove(turn_id), None, Vec::new());
            }
            LifecycleEventKind::TurnFailed {
                error_type,
                turn_id,
                ..
            } => self.fail_turn(*turn_id, error_type.as_str()),
            LifecycleEventKind::ModelRequestStarted {
                delegate_call_id,
                model,
                model_call_id,
                structured_output,
                turn_id,
                ..
            } => self.start_model(
                *model_call_id,
                model.as_ref(),
                *structured_output,
                (*turn_id, delegate_call_id.as_deref()),
            ),
            LifecycleEventKind::ModelRequestCompleted {
                completion,
                context_window,
                cost,
                cost_upper_bound,
                model_call_id,
                ..
            } => self.complete_model(
                *model_call_id,
                completion.as_ref(),
                cost.map(|cost| (cost, *cost_upper_bound)),
                *context_window,
            ),
            LifecycleEventKind::ModelRequestFailed {
                error_type,
                http_status,
                model_call_id,
                ..
            } => self.fail_model(*model_call_id, *error_type, *http_status),
            LifecycleEventKind::ContextOverflowRetried {
                attempt, turn_id, ..
            } => self.record_overflow_retry(*turn_id, *attempt),
            LifecycleEventKind::StructuredOutputFellBack {
                from,
                reason,
                to,
                turn_id,
            } => self.record_structured_output_fallback(*turn_id, *from, *to, reason.as_str()),
            LifecycleEventKind::ModelRequestCancelled { model_call_id, .. } => {
                self.cancel_model(*model_call_id);
            }
            LifecycleEventKind::ToolRequested {
                delegate_call_id,
                provider_call_id,
                tool_call_id,
                tool_name,
                turn_id,
            } => {
                let calls = (provider_call_id.clone(), delegate_call_id.clone());
                let tool = PendingTool::new(tool_name, calls, *turn_id);
                self.pending_tools.insert(*tool_call_id, tool);
            }
            LifecycleEventKind::ToolStarted {
                tool_call_id,
                turn_id,
            } => self.start_tool(*tool_call_id, *turn_id),
            LifecycleEventKind::ToolCompleted {
                exit, tool_call_id, ..
            } => self.finish_tool(*tool_call_id, exit.as_ref()),
            LifecycleEventKind::ToolDenied { tool_call_id, .. } => {
                self.pending_tools.remove(tool_call_id);
            }
            LifecycleEventKind::ToolFailed {
                error_type,
                tool_call_id,
                ..
            } => self.fail_tool(*tool_call_id, error_type.as_str()),
            LifecycleEventKind::ToolCallsRepeated {
                repeats,
                stopped,
                tool_name,
                turn_id,
            } => self.record_repetition(*turn_id, tool_name, *repeats, *stopped),
            LifecycleEventKind::ContextSummaryStarted {
                summary_id,
                trigger,
                turn_id,
            } => self.start_summary(*summary_id, trigger.as_str(), *turn_id),
            LifecycleEventKind::ContextSummaryCompleted { summary_id, .. } => {
                self.finish_summary(*summary_id, None);
            }
            LifecycleEventKind::ContextSummaryFailed {
                error_type,
                summary_id,
                ..
            } => self.finish_summary(*summary_id, Some(error_type.as_str())),
        }
    }

    /// Closes a failed model request's span, typed by its HTTP status when
    /// it has one and else by `error_type`.
    fn fail_model(
        &mut self,
        model_call_id: LifecycleId,
        error_type: ModelErrorType,
        http_status: Option<u16>,
    ) {
        let error_type = http_status.map_or_else(
            || error_type.as_str().to_string(),
            |status| status.to_string(),
        );
        finish_span(
            self.model_spans.remove(&model_call_id),
            Some(error_type),
            Vec::new(),
        );
    }

    /// Closes a cancelled model request's span.
    fn cancel_model(&mut self, model_call_id: LifecycleId) {
        finish_span(
            self.model_spans.remove(&model_call_id),
            Some(telemetry::ERROR_CANCELLED.to_string()),
            Vec::new(),
        );
    }

    /// Closes a completed model request's span with its completion metadata,
    /// estimated cost, and context window.
    fn complete_model(
        &mut self,
        model_call_id: LifecycleId,
        completion: Option<&CompletionMetadata>,
        cost: Option<(Cost, bool)>,
        context_window: Option<u64>,
    ) {
        let mut attributes = completion_attributes(completion);
        attributes.extend(estimate_attributes(cost, context_window));
        finish_span(self.model_spans.remove(&model_call_id), None, attributes);
    }

    /// Closes a failed turn's span with `error_type`.
    fn fail_turn(&mut self, turn_id: LifecycleId, error_type: &str) {
        finish_span(
            self.turn_spans.remove(&turn_id),
            Some(error_type.to_string()),
            Vec::new(),
        );
    }

    /// Closes a completed tool call's span with a `bash` command's exit
    /// code and, when its final pipeline had several stages, their
    /// statuses. A nonzero exit is an ordinary answer to the model, such as
    /// `grep` finding nothing, so it leaves the span's status unset, as the
    /// duration metric records it.
    fn finish_tool(&mut self, tool_call_id: LifecycleId, exit: Option<&CommandExit>) {
        let mut attributes = Vec::new();
        if let Some(exit_code) = exit.and_then(|exit| exit.exit_code) {
            attributes.push(KeyValue::new(
                ATTRIBUTE_PROCESS_EXIT_CODE,
                i64::from(exit_code),
            ));
        }
        if let Some(exit) = exit.filter(|exit| exit.pipe_status.len() > 1) {
            let statuses = exit.pipe_status.iter().copied().map(i64::from).collect();
            attributes.push(KeyValue::new(
                ATTRIBUTE_PIPELINE_EXIT_CODES,
                Value::Array(Array::I64(statuses)),
            ));
        }
        self.started_tools.remove(&tool_call_id);
        finish_span(self.tool_spans.remove(&tool_call_id), None, attributes);
    }

    /// Forgets a failed tool call and closes its span, if it started, with
    /// `error_type`.
    fn fail_tool(&mut self, tool_call_id: LifecycleId, error_type: &str) {
        self.pending_tools.remove(&tool_call_id);
        self.started_tools.remove(&tool_call_id);
        finish_span(
            self.tool_spans.remove(&tool_call_id),
            Some(error_type.to_string()),
            Vec::new(),
        );
    }

    /// Adds a context-overflow retry event to the turn's span.
    fn record_overflow_retry(&self, turn_id: Option<LifecycleId>, attempt: u64) {
        if let Some(turn) = turn_id.and_then(|turn_id| self.turn_spans.get(&turn_id)) {
            turn.span().add_event(
                telemetry::EVENT_CONTEXT_OVERFLOW_RETRY,
                vec![KeyValue::new(
                    telemetry::ATTRIBUTE_CONTEXT_OVERFLOW_ATTEMPT,
                    i64::try_from(attempt).unwrap_or(i64::MAX),
                )],
            );
        }
    }

    /// Adds a structured-output fallback event to the turn's span.
    fn record_structured_output_fallback(
        &self,
        turn_id: Option<LifecycleId>,
        from: StructuredOutputMode,
        to: StructuredOutputMode,
        reason: &'static str,
    ) {
        if let Some(turn) = turn_id.and_then(|turn_id| self.turn_spans.get(&turn_id)) {
            turn.span().add_event(
                telemetry::EVENT_STRUCTURED_OUTPUT_FALLBACK,
                vec![
                    KeyValue::new(
                        telemetry::ATTRIBUTE_STRUCTURED_OUTPUT_FALLBACK_FROM,
                        from.as_str(),
                    ),
                    KeyValue::new(
                        telemetry::ATTRIBUTE_STRUCTURED_OUTPUT_FALLBACK_TO,
                        to.as_str(),
                    ),
                    KeyValue::new(
                        telemetry::ATTRIBUTE_STRUCTURED_OUTPUT_FALLBACK_REASON,
                        reason,
                    ),
                ],
            );
        }
    }

    /// Adds a repeated-tool-call event to the turn's span.
    fn record_repetition(
        &self,
        turn_id: LifecycleId,
        tool_name: &str,
        repeats: usize,
        stopped: bool,
    ) {
        let Some(turn) = self.turn_spans.get(&turn_id) else {
            return;
        };
        turn.span().add_event(
            telemetry::EVENT_TOOL_CALLS_REPEATED,
            vec![
                KeyValue::new(telemetry::ATTRIBUTE_TOOL_NAME, tool_name.to_string()),
                KeyValue::new(
                    telemetry::ATTRIBUTE_REPEATS,
                    i64::try_from(repeats).unwrap_or(i64::MAX),
                ),
                KeyValue::new(telemetry::ATTRIBUTE_STOPPED, stopped),
            ],
        );
    }

    /// Closes one context summary's span, with `error_type` when it failed.
    fn finish_summary(&mut self, summary_id: LifecycleId, error_type: Option<&str>) {
        let context = self
            .summary_spans
            .remove(&summary_id)
            .map(|(_, context)| context);
        finish_span(context, error_type.map(str::to_string), Vec::new());
    }

    /// Opens the span that groups one context summary's model requests
    /// under its turn.
    fn start_summary(
        &mut self,
        summary_id: LifecycleId,
        trigger: &'static str,
        turn_id: Option<LifecycleId>,
    ) {
        let parent = turn_id.and_then(|turn_id| self.turn_spans.get(&turn_id));
        let context = start_span(
            SPAN_CONTEXT_SUMMARY,
            SpanKind::Internal,
            vec![KeyValue::new(ATTRIBUTE_SUMMARY_TRIGGER, trigger)],
            parent,
        );
        self.summary_spans.insert(summary_id, (turn_id, context));
    }

    fn start_turn(&mut self, turn_id: LifecycleId) {
        let context = start_span(
            telemetry::OPERATION_INVOKE_AGENT,
            SpanKind::Internal,
            vec![
                KeyValue::new(
                    telemetry::ATTRIBUTE_OPERATION_NAME,
                    telemetry::OPERATION_INVOKE_AGENT,
                ),
                KeyValue::new(telemetry::ATTRIBUTE_OUTPUT_TYPE, telemetry::OUTPUT_JSON),
            ],
            None,
        );
        self.turn_spans.insert(turn_id, context);
    }

    /// Opens a model request's span, naming the structured-output mode it
    /// asks for when it has one.
    fn start_model(
        &mut self,
        model_call_id: LifecycleId,
        model: Option<&ModelMetadata>,
        structured_output: Option<StructuredOutputMode>,
        (turn_id, delegate_call_id): (Option<LifecycleId>, Option<&str>),
    ) {
        let Some(model) = model else {
            return;
        };
        let name = format!("{} {}", telemetry::OPERATION_CHAT, model.model());
        let mut attributes = vec![
            KeyValue::new(
                telemetry::ATTRIBUTE_OPERATION_NAME,
                telemetry::OPERATION_CHAT,
            ),
            KeyValue::new(
                telemetry::ATTRIBUTE_PROVIDER_NAME,
                model.provider().to_string(),
            ),
            KeyValue::new(
                telemetry::ATTRIBUTE_REQUEST_MODEL,
                model.model().to_string(),
            ),
            KeyValue::new(telemetry::ATTRIBUTE_OUTPUT_TYPE, telemetry::OUTPUT_JSON),
        ];
        attributes.extend(
            structured_output.map(|mode| {
                KeyValue::new(telemetry::ATTRIBUTE_STRUCTURED_OUTPUT_MODE, mode.as_str())
            }),
        );
        attributes.extend(delegate_attribute(delegate_call_id));
        // A turn summarizes at most once at a time, so its open summary span
        // parents its requests; requests outside a turn never nest. A
        // delegated child's requests nest under its `delegate` tool span.
        let summary = turn_id.and_then(|turn_id| {
            self.summary_spans
                .values()
                .find(|(summary_turn, _)| *summary_turn == Some(turn_id))
                .map(|(_, context)| context)
        });
        let delegate = turn_id.and_then(|turn_id| self.delegate_span(turn_id, delegate_call_id));
        let context = match (summary.or(delegate), turn_id) {
            (Some(parent), _) => start_span(name, SpanKind::Client, attributes, Some(parent)),
            (None, Some(turn_id)) => {
                let Some(parent) = self.turn_spans.get(&turn_id) else {
                    return;
                };
                start_span(name, SpanKind::Client, attributes, Some(parent))
            }
            (None, None) => start_span(name, SpanKind::Client, attributes, None),
        };
        self.model_spans.insert(model_call_id, context);
    }

    fn start_tool(&mut self, tool_call_id: LifecycleId, turn_id: LifecycleId) {
        let Some(tool) = self.pending_tools.remove(&tool_call_id) else {
            return;
        };
        debug_assert_eq!(tool.turn_id, turn_id);
        let name = format!("{} {}", telemetry::OPERATION_EXECUTE_TOOL, tool.name);
        let mut attributes = vec![
            KeyValue::new(
                telemetry::ATTRIBUTE_OPERATION_NAME,
                telemetry::OPERATION_EXECUTE_TOOL,
            ),
            KeyValue::new(telemetry::ATTRIBUTE_TOOL_NAME, tool.name),
            KeyValue::new(
                telemetry::ATTRIBUTE_TOOL_TYPE,
                telemetry::TOOL_TYPE_FUNCTION,
            ),
        ];
        if tool.provider_call_id.len() <= TOOL_CALL_ID_ATTRIBUTE_LIMIT_BYTES {
            attributes.push(KeyValue::new(
                telemetry::ATTRIBUTE_TOOL_CALL_ID,
                tool.provider_call_id.clone(),
            ));
        }
        let delegate_call_id = tool.delegate_call_id.as_deref();
        attributes.extend(delegate_attribute(delegate_call_id));
        let Some(turn) = self.turn_spans.get(&turn_id) else {
            return;
        };
        // A delegated child's tool calls nest under its `delegate` tool span.
        let parent = self
            .delegate_span(turn_id, delegate_call_id)
            .unwrap_or(turn);
        if let Some(tool_attributes) = self.tool_attributes {
            let derived = tool_attributes(parent)
                .into_iter()
                .filter(|derived| {
                    attributes
                        .iter()
                        .all(|attribute| attribute.key != derived.key)
                })
                .collect::<Vec<_>>();
            attributes.extend(derived);
        }
        let context = start_span(name, SpanKind::Internal, attributes, Some(parent));
        self.tool_spans.insert(tool_call_id, context);
        self.started_tools
            .insert(tool_call_id, (turn_id, tool.provider_call_id));
    }

    /// Returns the open tool span of the turn `turn_id` whose provider call
    /// is `delegate_call_id`: the `delegate` call a child loop answers.
    fn delegate_span(
        &self,
        turn_id: LifecycleId,
        delegate_call_id: Option<&str>,
    ) -> Option<&Context> {
        let delegate_call_id = delegate_call_id?;
        let (tool_call_id, _) = self.started_tools.iter().find(|(_, (turn, call_id))| {
            *turn == turn_id && call_id.as_str() == delegate_call_id
        })?;

        self.tool_spans.get(tool_call_id)
    }
}

struct PendingTool {
    /// Provider identifier of the `delegate` call whose child loop made
    /// this call, if one did.
    delegate_call_id: Option<String>,
    name: String,
    provider_call_id: String,
    turn_id: LifecycleId,
}

impl PendingTool {
    /// Describes a call to the tool `name` that the turn `turn_id`
    /// requested, by its provider identifier and that of the `delegate`
    /// call whose child loop made it, if one did.
    fn new(
        name: &str,
        (provider_call_id, delegate_call_id): (String, Option<String>),
        turn_id: LifecycleId,
    ) -> Self {
        Self {
            delegate_call_id,
            name: name.to_string(),
            provider_call_id,
            turn_id,
        }
    }
}

/// Returns the attribute naming the `delegate` call whose child loop a
/// span belongs to, unless the identifier is absent or oversized.
fn delegate_attribute(delegate_call_id: Option<&str>) -> Option<KeyValue> {
    delegate_call_id
        .filter(|call_id| call_id.len() <= TOOL_CALL_ID_ATTRIBUTE_LIMIT_BYTES)
        .map(|call_id| KeyValue::new(ATTRIBUTE_DELEGATE_CALL_ID, call_id.to_string()))
}

fn start_span(
    name: impl Into<std::borrow::Cow<'static, str>>,
    kind: SpanKind,
    attributes: Vec<KeyValue>,
    parent: Option<&Context>,
) -> Context {
    let tracer = global::tracer(telemetry::INSTRUMENTATION_SCOPE);
    let builder = tracer
        .span_builder(name)
        .with_kind(kind)
        .with_attributes(attributes);
    let parent = parent.cloned().unwrap_or_else(Context::current);
    let span = builder.start_with_context(&tracer, &parent);

    parent.with_span(span)
}

fn finish_span(context: Option<Context>, error_type: Option<String>, attributes: Vec<KeyValue>) {
    let Some(context) = context else {
        return;
    };
    let span = context.span();
    span.set_attributes(attributes);
    if let Some(error_type) = error_type {
        span.set_attribute(KeyValue::new(telemetry::ATTRIBUTE_ERROR_TYPE, error_type));
        span.set_status(Status::error(""));
    }
    span.end();
}

fn completion_attributes(completion: Option<&CompletionMetadata>) -> Vec<KeyValue> {
    let Some(completion) = completion else {
        return Vec::new();
    };
    let mut attributes = vec![KeyValue::new(
        telemetry::ATTRIBUTE_RESPONSE_FINISH_REASONS,
        Value::Array(Array::String(vec![StringValue::from(
            completion.finish_reason().to_string(),
        )])),
    )];
    if let Some(response_id) = completion.response_id() {
        attributes.push(KeyValue::new(
            telemetry::ATTRIBUTE_RESPONSE_ID,
            response_id.to_string(),
        ));
    }
    if let Some(response_model) = completion.response_model() {
        attributes.push(KeyValue::new(
            telemetry::ATTRIBUTE_RESPONSE_MODEL,
            response_model.to_string(),
        ));
    }
    if let Some(usage) = completion.usage() {
        push_token_attribute(
            &mut attributes,
            telemetry::ATTRIBUTE_USAGE_CACHE_CREATION_INPUT_TOKENS,
            usage.cache_write_tokens(),
        );
        push_token_attribute(
            &mut attributes,
            telemetry::ATTRIBUTE_USAGE_CACHE_READ_INPUT_TOKENS,
            usage.cache_hit_tokens(),
        );
        push_token_attribute(
            &mut attributes,
            ATTRIBUTE_CONTEXT_INPUT_TOKENS,
            usage.input_tokens(),
        );
        push_token_attribute(
            &mut attributes,
            telemetry::ATTRIBUTE_USAGE_INPUT_TOKENS,
            usage.input_tokens(),
        );
        push_token_attribute(
            &mut attributes,
            telemetry::ATTRIBUTE_USAGE_OUTPUT_TOKENS,
            usage.output_tokens(),
        );
        push_token_attribute(
            &mut attributes,
            telemetry::ATTRIBUTE_USAGE_REASONING_OUTPUT_TOKENS,
            usage.reasoning_tokens(),
        );
    }

    attributes
}

/// Returns the attributes of a request's estimated `cost`, with whether it
/// is an upper bound, and its model's `context_window`; an unknown cost is
/// omitted, never reported as zero.
fn estimate_attributes(cost: Option<(Cost, bool)>, context_window: Option<u64>) -> Vec<KeyValue> {
    let mut attributes = Vec::new();
    if let Some((cost, upper_bound)) = cost {
        attributes.push(KeyValue::new(ATTRIBUTE_COST_UPPER_BOUND, upper_bound));
        push_token_attribute(
            &mut attributes,
            ATTRIBUTE_COST_MICRO_USD,
            Some(cost.micro_usd),
        );
        attributes.push(KeyValue::new(
            ATTRIBUTE_COST_BASIS,
            match cost.pricing {
                PricingSource::BuiltIn => "list",
                PricingSource::Host => "host",
                PricingSource::Mixed => "mixed",
                PricingSource::Endpoint => "endpoint_reported",
            },
        ));
    }
    push_token_attribute(
        &mut attributes,
        ATTRIBUTE_CONTEXT_WINDOW_TOKENS,
        context_window,
    );

    attributes
}

fn push_token_attribute(attributes: &mut Vec<KeyValue>, key: &'static str, value: Option<u64>) {
    let Some(value) = value.and_then(|value| i64::try_from(value).ok()) else {
        return;
    };
    attributes.push(KeyValue::new(key, value));
}

#[cfg(test)]
#[path = "trace_test.rs"]
mod tests;
