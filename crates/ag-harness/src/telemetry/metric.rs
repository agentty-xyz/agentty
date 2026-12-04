//! OpenTelemetry `GenAI` metrics for agent turns and tool calls, recorded
//! from harness lifecycle events, and the attribute names they share with
//! request metrics and lifecycle traces.

use std::sync::{Mutex, PoisonError};
use std::time::Duration;

use opentelemetry::metrics::Histogram;
use opentelemetry::{KeyValue, global};

use crate::lifecycle::{LifecycleEvent, LifecycleEventKind, LifecycleObserver};
use crate::telemetry::correlator::{Correlation, LifecycleCorrelator, TurnCalls};

pub(crate) const ATTRIBUTE_CONTEXT_OVERFLOW_ATTEMPT: &str = "ag_harness.context_overflow.attempt";
pub(crate) const ATTRIBUTE_ERROR_TYPE: &str = "error.type";
pub(crate) const ATTRIBUTE_OUTPUT_TYPE: &str = "gen_ai.output.type";
pub(crate) const ATTRIBUTE_OPERATION_NAME: &str = "gen_ai.operation.name";
pub(crate) const ATTRIBUTE_PROVIDER_NAME: &str = "gen_ai.provider.name";
pub(crate) const ATTRIBUTE_REQUEST_MODEL: &str = "gen_ai.request.model";
pub(crate) const ATTRIBUTE_RESPONSE_FINISH_REASONS: &str = "gen_ai.response.finish_reasons";
pub(crate) const ATTRIBUTE_RESPONSE_ID: &str = "gen_ai.response.id";
pub(crate) const ATTRIBUTE_RESPONSE_MODEL: &str = "gen_ai.response.model";
pub(crate) const ATTRIBUTE_TOOL_CALL_ID: &str = "gen_ai.tool.call.id";
pub(crate) const ATTRIBUTE_TOOL_NAME: &str = "gen_ai.tool.name";
pub(crate) const ATTRIBUTE_TOOL_TYPE: &str = "gen_ai.tool.type";
pub(crate) const ATTRIBUTE_USAGE_CACHE_CREATION_INPUT_TOKENS: &str =
    "gen_ai.usage.cache_creation.input_tokens";
pub(crate) const ATTRIBUTE_USAGE_CACHE_READ_INPUT_TOKENS: &str =
    "gen_ai.usage.cache_read.input_tokens";
pub(crate) const ATTRIBUTE_USAGE_INPUT_TOKENS: &str = "gen_ai.usage.input_tokens";
pub(crate) const ATTRIBUTE_USAGE_OUTPUT_TOKENS: &str = "gen_ai.usage.output_tokens";
pub(crate) const ATTRIBUTE_USAGE_REASONING_OUTPUT_TOKENS: &str =
    "gen_ai.usage.reasoning.output_tokens";
pub(crate) const DURATION_BOUNDARIES_SECONDS: [f64; 14] = [
    0.01, 0.02, 0.04, 0.08, 0.16, 0.32, 0.64, 1.28, 2.56, 5.12, 10.24, 20.48, 40.96, 81.92,
];
pub(crate) const DURATION_UNIT: &str = "s";
pub(crate) const ERROR_TOOL_UNAVAILABLE: &str = "tool_unavailable";
pub(crate) const EVENT_TOOL_CALLS_REPEATED: &str = "ag_harness.tool_calls.repeated";
pub(crate) const ATTRIBUTE_REPEATS: &str = "ag_harness.tool_calls.repeats";
pub(crate) const ATTRIBUTE_STOPPED: &str = "ag_harness.tool_calls.stopped";
pub(crate) const EVENT_CONTEXT_OVERFLOW_RETRY: &str = "ag_harness.context_overflow.retried";
pub(crate) const EVENT_STRUCTURED_OUTPUT_FALLBACK: &str = "ag_harness.structured_output.fell_back";
pub(crate) const ATTRIBUTE_STRUCTURED_OUTPUT_FALLBACK_FROM: &str =
    "ag_harness.structured_output.fallback.from";
pub(crate) const ATTRIBUTE_STRUCTURED_OUTPUT_FALLBACK_REASON: &str =
    "ag_harness.structured_output.fallback.reason";
pub(crate) const ATTRIBUTE_STRUCTURED_OUTPUT_FALLBACK_TO: &str =
    "ag_harness.structured_output.fallback.to";
pub(crate) const ATTRIBUTE_STRUCTURED_OUTPUT_MODE: &str = "ag_harness.structured_output.mode";
pub(crate) const INSTRUMENTATION_SCOPE: &str = "ag-harness";
pub(crate) const OPERATION_CHAT: &str = "chat";
pub(crate) const OPERATION_EXECUTE_TOOL: &str = "execute_tool";
pub(crate) const OPERATION_INVOKE_AGENT: &str = "invoke_agent";
pub(crate) const OUTPUT_JSON: &str = "json";
const AGENT_CALL_BOUNDARIES: [f64; 8] = [1.0, 2.0, 4.0, 8.0, 16.0, 32.0, 64.0, 128.0];
const AGENT_DURATION_BOUNDARIES_SECONDS: [f64; 13] = [
    0.1, 0.2, 0.4, 0.8, 1.6, 3.2, 6.4, 12.8, 25.6, 51.2, 102.4, 204.8, 409.6,
];
const AGENT_DURATION_DESCRIPTION: &str = "The end-to-end duration of a single in-process agent \
                                          invocation, from the moment the invocation starts until \
                                          the agent emits the last chunk of its final response or \
                                          terminates with an error.";
const AGENT_DURATION_METRIC: &str = "gen_ai.invoke_agent.duration";
const AGENT_INFERENCE_CALLS_DESCRIPTION: &str =
    "The number of inference (model) calls a GenAI agent makes during a single invocation.";
const AGENT_INFERENCE_CALLS_METRIC: &str = "gen_ai.invoke_agent.inference_calls";
const AGENT_INFERENCE_CALLS_UNIT: &str = "{inference_call}";
const AGENT_TOOL_CALLS_DESCRIPTION: &str =
    "The number of tool calls a GenAI agent makes during a single invocation.";
const AGENT_TOOL_CALLS_METRIC: &str = "gen_ai.invoke_agent.tool_calls";
const AGENT_TOOL_CALLS_UNIT: &str = "{tool_call}";
const TOOL_DURATION_DESCRIPTION: &str = "The duration of a single tool execution.";
const TOOL_DURATION_METRIC: &str = "gen_ai.execute_tool.duration";
pub(crate) const TOOL_TYPE_FUNCTION: &str = "function";

/// OpenTelemetry metric projection over ordered harness lifecycle events.
///
/// Applications install an OpenTelemetry meter provider before constructing
/// this observer and retain ownership of export, flushing, and shutdown.
pub struct LifecycleMetrics {
    agent_duration: Histogram<f64>,
    agent_inference_calls: Histogram<u64>,
    agent_tool_calls: Histogram<u64>,
    correlator: Mutex<LifecycleCorrelator>,
    tool_duration: Histogram<f64>,
}

impl LifecycleMetrics {
    /// Creates a lifecycle observer backed by the global meter provider.
    pub fn new() -> Self {
        let meter = global::meter(INSTRUMENTATION_SCOPE);

        Self {
            agent_duration: meter
                .f64_histogram(AGENT_DURATION_METRIC)
                .with_description(AGENT_DURATION_DESCRIPTION)
                .with_unit(DURATION_UNIT)
                .with_boundaries(AGENT_DURATION_BOUNDARIES_SECONDS.to_vec())
                .build(),
            agent_inference_calls: meter
                .u64_histogram(AGENT_INFERENCE_CALLS_METRIC)
                .with_description(AGENT_INFERENCE_CALLS_DESCRIPTION)
                .with_unit(AGENT_INFERENCE_CALLS_UNIT)
                .with_boundaries(AGENT_CALL_BOUNDARIES.to_vec())
                .build(),
            agent_tool_calls: meter
                .u64_histogram(AGENT_TOOL_CALLS_METRIC)
                .with_description(AGENT_TOOL_CALLS_DESCRIPTION)
                .with_unit(AGENT_TOOL_CALLS_UNIT)
                .with_boundaries(AGENT_CALL_BOUNDARIES.to_vec())
                .build(),
            correlator: Mutex::new(LifecycleCorrelator::default()),
            tool_duration: meter
                .f64_histogram(TOOL_DURATION_METRIC)
                .with_description(TOOL_DURATION_DESCRIPTION)
                .with_unit(DURATION_UNIT)
                .with_boundaries(DURATION_BOUNDARIES_SECONDS.to_vec())
                .build(),
        }
    }

    fn record(&self, measurement: MetricMeasurement) {
        match measurement {
            MetricMeasurement::Agent(measurement) => {
                let duration_attributes = measurement.error_type.map_or_default(|error_type| {
                    vec![KeyValue::new(ATTRIBUTE_ERROR_TYPE, error_type)]
                });
                self.agent_duration
                    .record(measurement.duration.as_secs_f64(), &duration_attributes);
                self.agent_inference_calls
                    .record(measurement.inference_calls, &[]);
                self.agent_tool_calls.record(measurement.tool_calls, &[]);
            }
            MetricMeasurement::Tool(measurement) => {
                let mut attributes = Vec::with_capacity(3);
                if let Some(error_type) = measurement.error_type {
                    attributes.push(KeyValue::new(ATTRIBUTE_ERROR_TYPE, error_type));
                }
                attributes.push(KeyValue::new(ATTRIBUTE_TOOL_NAME, measurement.name));
                attributes.push(KeyValue::new(ATTRIBUTE_TOOL_TYPE, TOOL_TYPE_FUNCTION));
                self.tool_duration
                    .record(measurement.duration.as_secs_f64(), &attributes);
            }
        }
    }
}

impl Default for LifecycleMetrics {
    fn default() -> Self {
        Self::new()
    }
}

impl LifecycleObserver for LifecycleMetrics {
    fn observe(&self, event: LifecycleEvent) {
        let correlation = self
            .correlator
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .observe(event.kind());
        let measurement =
            correlation.and_then(|correlation| MetricMeasurement::new(event.kind(), correlation));
        if let Some(measurement) = measurement {
            self.record(measurement);
        }
    }
}

struct AgentMeasurement {
    duration: Duration,
    error_type: Option<&'static str>,
    inference_calls: u64,
    tool_calls: u64,
}

enum MetricMeasurement {
    Agent(AgentMeasurement),
    Tool(ToolMeasurement),
}

impl MetricMeasurement {
    /// Returns what `event` measures given the turn or tool call it
    /// resolved to, or `None` when it ends neither.
    fn new(event: &LifecycleEventKind, correlation: Correlation) -> Option<Self> {
        match (event, correlation) {
            (LifecycleEventKind::TurnCompleted { duration, .. }, Correlation::TurnEnded(calls)) => {
                Some(Self::agent(*duration, None, &calls))
            }
            (
                LifecycleEventKind::TurnFailed {
                    duration,
                    error_type,
                    ..
                },
                Correlation::TurnEnded(calls),
            ) => Some(Self::agent(*duration, Some(error_type.as_str()), &calls)),
            (LifecycleEventKind::ToolCompleted { duration, .. }, Correlation::ToolEnded(tool)) => {
                tool.started
                    .then_some(Self::tool(*duration, None, tool.name))
            }
            (
                LifecycleEventKind::ToolFailed {
                    duration,
                    error_type,
                    ..
                },
                Correlation::ToolEnded(tool),
            ) => {
                tool.started
                    .then_some(Self::tool(*duration, Some(error_type.as_str()), tool.name))
            }
            // An unavailable tool never starts, but its call is still
            // measured so repeated unavailable calls stay visible.
            (LifecycleEventKind::ToolDenied { duration, .. }, Correlation::ToolEnded(tool)) => {
                Some(Self::tool(
                    *duration,
                    Some(ERROR_TOOL_UNAVAILABLE),
                    tool.name,
                ))
            }
            _ => None,
        }
    }

    fn agent(duration: Duration, error_type: Option<&'static str>, calls: &TurnCalls) -> Self {
        Self::Agent(AgentMeasurement {
            duration,
            error_type,
            inference_calls: calls.inference_calls,
            tool_calls: calls.tool_calls,
        })
    }

    fn tool(duration: Duration, error_type: Option<&'static str>, name: String) -> Self {
        Self::Tool(ToolMeasurement {
            duration,
            error_type,
            name,
        })
    }
}

struct ToolMeasurement {
    duration: Duration,
    error_type: Option<&'static str>,
    name: String,
}

#[cfg(test)]
#[cfg(any(feature = "providers-compat", feature = "providers-openai"))]
#[path = "metric_test.rs"]
mod tests;
