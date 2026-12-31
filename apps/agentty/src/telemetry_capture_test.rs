//! Local OTLP capture fixture for usage event tests, and in-memory span
//! capture for workflow trace tests.

use std::time::Duration;

use ag_telemetry::KeyValue;
use ag_telemetry::otlp::{OtlpExport, Service};
use opentelemetry::global;
use opentelemetry::trace::SpanId;
use opentelemetry_proto::tonic::collector::logs::v1::ExportLogsServiceRequest;
use opentelemetry_proto::tonic::common::v1::any_value;
use opentelemetry_sdk::trace::{InMemorySpanExporter, SdkTracerProvider, SpanData};
use prost::Message as _;
use serde_json::{Map, Value, json};
use tokio::sync::MutexGuard;
use wiremock::matchers::method;
use wiremock::{Mock, MockServer, ResponseTemplate};

use crate::analytics::Analytics;

/// Serializes tests that replace the process-global trace provider across
/// awaits.
pub(crate) static TRACER_PROVIDER_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

/// Installs an in-memory exporter as the process-global trace provider. The
/// returned guard holds [`TRACER_PROVIDER_LOCK`] for the test's duration.
pub(crate) async fn capture_spans() -> (MutexGuard<'static, ()>, InMemorySpanExporter) {
    let guard = TRACER_PROVIDER_LOCK.lock().await;
    let exporter = InMemorySpanExporter::default();
    global::set_tracer_provider(
        SdkTracerProvider::builder()
            .with_simple_exporter(exporter.clone())
            .build(),
    );

    (guard, exporter)
}

/// Returns the only finished span named `name` whose parent is `parent`.
pub(crate) fn finished_span(
    exporter: &InMemorySpanExporter,
    name: &str,
    parent: SpanId,
) -> SpanData {
    let spans = exporter
        .get_finished_spans()
        .expect("finished spans")
        .into_iter()
        .filter(|span| span.name == name && span.parent_span_id == parent)
        .collect::<Vec<_>>();
    assert_eq!(spans.len(), 1, "expected one `{name}` span: {spans:?}");

    spans.into_iter().next().expect("one span")
}

/// Waits for [`finished_span`] when the span ends in a background task after
/// its observable effects.
pub(crate) async fn wait_for_finished_span(
    exporter: &InMemorySpanExporter,
    name: &str,
    parent: SpanId,
) -> SpanData {
    tokio::time::timeout(Duration::from_secs(5), async {
        while !exporter
            .get_finished_spans()
            .expect("finished spans")
            .iter()
            .any(|span| span.name == name && span.parent_span_id == parent)
        {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("span must finish");

    finished_span(exporter, name, parent)
}

/// Asserts a span ended with `outcome` and records exactly the expected
/// attributes besides its terminal classification, so no content leaks.
pub(crate) fn assert_span_attributes(span: &SpanData, outcome: &str, expected: &[KeyValue]) {
    let mut attributes = span
        .attributes
        .iter()
        .filter(|attribute| {
            attribute.key.as_str() != "agentty.outcome" && attribute.key.as_str() != "error.type"
        })
        .cloned()
        .collect::<Vec<_>>();
    attributes.sort_by(|left, right| left.key.as_str().cmp(right.key.as_str()));
    let mut expected = expected.to_vec();
    expected.sort_by(|left, right| left.key.as_str().cmp(right.key.as_str()));

    assert!(
        span.attributes
            .contains(&KeyValue::new("agentty.outcome", outcome.to_string())),
        "`{}` outcome: {:?}",
        span.name,
        span.attributes
    );
    assert_eq!(attributes, expected, "`{}` attributes", span.name);
}

/// Local collector that receives the usage events of one [`Analytics`].
pub(crate) struct EventCapture {
    collector: MockServer,
    export: OtlpExport,
}

impl EventCapture {
    /// Flushes the export and returns every recorded event in order, as its
    /// `event` name and its `properties`.
    pub(crate) async fn finish(self) -> Vec<Value> {
        assert_eq!(self.export.shutdown().await, 0, "events are exported");

        self.collector
            .received_requests()
            .await
            .expect("collector requests")
            .iter()
            .filter(|request| request.url.path() == "/v1/logs")
            .flat_map(|request| {
                ExportLogsServiceRequest::decode(request.body.as_slice())
                    .expect("OTLP logs")
                    .resource_logs
            })
            .flat_map(|resource| resource.scope_logs)
            .flat_map(|scope| scope.log_records)
            .map(|record| {
                let properties = record
                    .attributes
                    .into_iter()
                    .filter_map(|attribute| match attribute.value?.value? {
                        any_value::Value::StringValue(value) => {
                            Some((attribute.key, Value::String(value)))
                        }
                        _ => None,
                    })
                    .collect::<Map<_, _>>();

                json!({ "event": record.event_name, "properties": properties })
            })
            .collect()
    }
}

/// Starts a local collector and a recorder that exports its events there.
pub(crate) async fn capture_events() -> (Analytics, EventCapture) {
    let collector = MockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(ResponseTemplate::new(200))
        .mount(&collector)
        .await;
    let export = OtlpExport::start_with_events(
        Some(&format!("{}/v1/traces", collector.uri())),
        Service {
            name: "agentty-test",
            user_id: None,
            version: "0.0.0",
        },
    )
    .await
    .expect("export starts")
    .expect("endpoint given");
    let analytics = Analytics::new(export.event_log().expect("event log"));

    (analytics, EventCapture { collector, export })
}
