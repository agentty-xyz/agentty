//! Opt-in OTLP HTTP/protobuf trace, metric, and event-log export for host
//! composition roots.

use std::io;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, SystemTime};

use ag_router::is_direct_url;
use async_trait::async_trait;
use opentelemetry::logs::{AnyValue, LogRecord as _, Logger as _, LoggerProvider as _, Severity};
use opentelemetry::{KeyValue, global};
use opentelemetry_http::{Bytes, HttpClient, HttpError, Request, Response};
use opentelemetry_otlp::{
    LogExporter, MetricExporter, Protocol, SpanExporter, WithExportConfig, WithHttpConfig,
};
use opentelemetry_proto::tonic::collector::logs::v1::ExportLogsServiceResponse;
use opentelemetry_proto::tonic::collector::metrics::v1::ExportMetricsServiceResponse;
use opentelemetry_proto::tonic::collector::trace::v1::ExportTraceServiceResponse;
use opentelemetry_sdk::Resource;
use opentelemetry_sdk::error::{OTelSdkError, OTelSdkResult};
use opentelemetry_sdk::logs::{
    LogBatch, LogExporter as SdkLogExporter, SdkLogger, SdkLoggerProvider,
};
use opentelemetry_sdk::metrics::data::ResourceMetrics;
use opentelemetry_sdk::metrics::exporter::PushMetricExporter;
use opentelemetry_sdk::metrics::{SdkMeterProvider, Temporality};
use opentelemetry_sdk::trace::{
    BatchConfigBuilder, BatchSpanProcessor, Sampler, SdkTracerProvider, SpanData,
    SpanExporter as SdkSpanExporter,
};
use prost::Message as _;
use reqwest::redirect::Policy;
use thiserror::Error;
use tokio::task::JoinError;
use tracing::{Event, Level, Subscriber};
use tracing_subscriber::layer::{Context, SubscriberExt};
use tracing_subscriber::util::SubscriberInitExt;
use tracing_subscriber::{Layer, Registry};
use url::Url;

pub use crate::export_failure::{ExportFailure, ExportFailures, FailureReason, Signal};
pub use crate::export_failure_notice::{ExportFailureNotice, grouped_text, short_text};
pub use crate::export_routes::{ExportRoutes, signal_list};

/// Resource identity attached to every exported span and event.
#[derive(Clone, Debug)]
pub struct Service {
    /// Exported as `service.name`.
    pub name: &'static str,
    /// Exported as `user.id` when present, such as a pseudonymous
    /// installation ID shared with the host's product analytics.
    pub user_id: Option<String>,
    /// Exported as `service.version`.
    pub version: &'static str,
}

/// Bounded export setup failures that never echo the endpoint or credentials.
#[derive(Clone, Copy, Debug, Eq, Error, PartialEq)]
pub enum OtlpError {
    /// The exporter rejected the validated endpoint.
    #[error("Could not configure OTLP HTTP/protobuf export")]
    Configuration,
    /// The endpoint is not a complete HTTP(S) traces URL.
    #[error(
        "--otlp-endpoint requires a complete HTTP(S) traces URL, such as \
         http://localhost:4318/v1/traces"
    )]
    Endpoint,
    /// The blocking exporter construction worker failed.
    #[error("OTLP exporter initialization failed")]
    Initialization,
}

/// Emits content-free host events as OTLP log records.
#[derive(Clone)]
pub struct EventLog(SdkLogger);

impl EventLog {
    /// Emits one named event at the current time, with the name as both the
    /// record's event name and body. Values must be static strings, which
    /// limits callers to fixed vocabularies rather than runtime text such as
    /// prompts, paths or error messages.
    pub fn emit(&self, name: &'static str, attributes: &[(&'static str, &'static str)]) {
        let mut record = self.0.create_log_record();
        record.set_event_name(name);
        record.set_body(AnyValue::from(name));
        record.set_severity_number(Severity::Info);
        record.set_severity_text("INFO");
        record.set_timestamp(SystemTime::now());
        record.add_attributes(attributes.iter().copied());
        self.0.emit(record);
    }
}

/// Owns the exporters and their diagnostics until host work has stopped.
pub struct OtlpExport {
    events: Option<SdkLoggerProvider>,
    failures: ExportFailures,
    metrics: Option<SdkMeterProvider>,
    provider: SdkTracerProvider,
    routes: ExportRoutes,
}

impl OtlpExport {
    /// Bounds one export request and the retries of one batch.
    const EXPORT_TIMEOUT: Duration = Duration::from_secs(2);

    /// Starts export only when the host supplied an endpoint. Environment
    /// variables alone never enable tracing or override the endpoint;
    /// `OTEL_EXPORTER_OTLP_TRACES_HEADERS` and `OTEL_EXPORTER_OTLP_HEADERS`
    /// still supply authentication headers. Per-signal endpoint variables,
    /// such as `OTEL_EXPORTER_OTLP_METRICS_ENDPOINT`, are ignored too;
    /// [`Self::routes`] says which signals are exported and where.
    ///
    /// When the traces URL path ends in `/v1/traces`, metrics recorded through
    /// the installed global meter provider are also exported to the sibling
    /// `/v1/metrics` path with the same resource identity. Their
    /// authentication headers come from `OTEL_EXPORTER_OTLP_METRICS_HEADERS`
    /// or `OTEL_EXPORTER_OTLP_HEADERS`.
    ///
    /// # Errors
    /// Returns a bounded error for an invalid endpoint or exporter setup.
    pub async fn start(
        endpoint: Option<&str>,
        service: Service,
    ) -> Result<Option<Self>, OtlpError> {
        Self::start_signals(endpoint, service, false).await
    }

    /// Starts trace and metric export like [`Self::start`] and, when the
    /// traces URL path ends in `/v1/traces`, also exports [`EventLog`] records
    /// to the sibling `/v1/logs` path with the same resource identity. Other
    /// traces URLs export traces only. Event-log authentication headers come
    /// from `OTEL_EXPORTER_OTLP_LOGS_HEADERS` or `OTEL_EXPORTER_OTLP_HEADERS`.
    ///
    /// # Errors
    /// Returns a bounded error for an invalid endpoint or exporter setup.
    pub async fn start_with_events(
        endpoint: Option<&str>,
        service: Service,
    ) -> Result<Option<Self>, OtlpError> {
        Self::start_signals(endpoint, service, true).await
    }

    /// Validates `endpoint` like [`Self::start`] without constructing an
    /// exporter, so hosts can reject it before startup work that must precede
    /// export, such as loading the [`Service`] identity.
    ///
    /// # Errors
    /// Returns [`OtlpError::Endpoint`] for an incomplete or credentialed URL.
    pub fn validate(endpoint: &str) -> Result<(), OtlpError> {
        Self::validate_endpoint(endpoint).map(|_| ())
    }

    /// Returns the event log when this export includes one.
    pub fn event_log(&self) -> Option<EventLog> {
        self.events
            .as_ref()
            .map(|events| EventLog(events.logger("ag-telemetry")))
    }

    /// Returns the failures this export records per signal and reason, while
    /// it runs and during [`Self::shutdown`]. Take it before shutting down to
    /// read or report them afterwards.
    pub fn failures(&self) -> ExportFailures {
        self.failures.clone()
    }

    /// Returns which signals this export sends and where, and which it does
    /// not send because the traces URL path does not end in `/v1/traces`.
    /// Endpoint environment variables, including per-signal ones such as
    /// `OTEL_EXPORTER_OTLP_LOGS_ENDPOINT`, never change these routes.
    pub fn routes(&self) -> &ExportRoutes {
        &self.routes
    }

    /// Installs the process-wide tracer and meter providers and, when no
    /// subscriber exists yet, a diagnostic subscriber that counts exporter
    /// warnings without retaining their text. Repeated installs replace the
    /// providers and never fail. Rejected export batches, partial successes,
    /// and shutdown failures are always recorded by this export itself. The
    /// subscriber adds only other SDK warnings and errors, such as dropped
    /// spans, and only for the first export installed in the process.
    pub fn install(&self) {
        let _ = Registry::default()
            .with(Diagnostics(self.failures.clone()))
            .try_init();
        global::set_tracer_provider(self.provider.clone());
        if let Some(metrics) = &self.metrics {
            global::set_meter_provider(metrics.clone());
        }
    }

    /// Flushes finished spans, events, and metrics concurrently. Export
    /// failure never changes the host result. Returns the number of rejected
    /// export batches and partial successes, plus one per signal provider
    /// whose shutdown failed, plus the other SDK warnings and errors described
    /// on [`Self::install`]. Each failure is counted once; zero means every
    /// export succeeded. [`Self::failures`] names their signals and reasons;
    /// its subscription ends once the final flush has been recorded.
    pub async fn shutdown(self) -> u64 {
        let provider = self.provider;
        let traces = tokio::task::spawn_blocking(move || {
            provider.shutdown_with_timeout(Duration::from_secs(3))
        });
        let events = self.events.map(|events| {
            tokio::task::spawn_blocking(move || {
                events.shutdown_with_timeout(Duration::from_secs(3))
            })
        });
        let failures = self.failures;
        let rejected_before_flush = failures.rejections(Signal::Metrics);
        let metrics = self.metrics.map(|metrics| {
            tokio::task::spawn_blocking(move || {
                metrics.shutdown_with_timeout(Duration::from_secs(3))
            })
        });
        Self::record_shutdown(&failures, Signal::Traces, traces.await);
        if let Some(events) = events {
            Self::record_shutdown(&failures, Signal::Logs, events.await);
        }
        if let Some(metrics) = metrics {
            let shutdown = metrics.await;
            // A rejected final flush also fails the meter provider's shutdown;
            // count that failure once, as the rejected export.
            if failures.rejections(Signal::Metrics) == rejected_before_flush {
                Self::record_shutdown(&failures, Signal::Metrics, shutdown);
            }
        }

        // Every failure of the final flush is recorded by now, so a reader
        // of the subscription drains them and then sees it end.
        failures.close();

        failures.total()
    }

    /// Records a signal provider's failed shutdown; a shutdown worker that
    /// did not finish counts like any other unclassified failure.
    fn record_shutdown(
        failures: &ExportFailures,
        signal: Signal,
        shutdown: Result<OTelSdkResult, JoinError>,
    ) {
        let shutdown = shutdown.unwrap_or(Err(OTelSdkError::InternalFailure(String::new())));
        if let Err(error) = shutdown {
            failures.record(signal, FailureReason::from(&error), 0);
        }
    }

    async fn start_signals(
        endpoint: Option<&str>,
        service: Service,
        events: bool,
    ) -> Result<Option<Self>, OtlpError> {
        let Some(endpoint) = endpoint else {
            return Ok(None);
        };
        let endpoint = Self::validate_endpoint(endpoint)?;
        let routes = ExportRoutes::new(&endpoint, events);
        let events_endpoint = events
            .then(|| Self::signal_endpoint(&endpoint, "logs"))
            .flatten();
        let metrics_endpoint = Self::signal_endpoint(&endpoint, "metrics");
        let endpoint = endpoint.to_string();

        Self::initialize(move || {
            Self::build(
                &endpoint,
                events_endpoint.as_ref().map(Url::as_str),
                metrics_endpoint.as_ref().map(Url::as_str),
                service,
                routes,
            )
        })
        .await
        .map(Some)
    }

    /// Isolates blocking exporter construction from the async runtime.
    async fn initialize(
        build: impl FnOnce() -> Result<Self, OtlpError> + Send + 'static,
    ) -> Result<Self, OtlpError> {
        tokio::task::spawn_blocking(build)
            .await
            .map_err(|_| OtlpError::Initialization)?
    }

    fn validate_endpoint(endpoint: &str) -> Result<Url, OtlpError> {
        let url = Url::parse(endpoint).map_err(|_| OtlpError::Endpoint)?;
        if !matches!(url.scheme(), "http" | "https")
            || url.host_str().is_none()
            || url.path() == "/"
            || !url.username().is_empty()
            || url.password().is_some()
            || url.fragment().is_some()
        {
            return Err(OtlpError::Endpoint);
        }

        Ok(url)
    }

    /// Maps a standard traces path to its `signal` sibling, such as `logs` or
    /// `metrics`, keeping any prefix and query; other paths have no
    /// unambiguous sibling URL.
    fn signal_endpoint(traces: &Url, signal: &str) -> Option<Url> {
        let prefix = crate::export_routes::traces_prefix(traces)?;
        let mut sibling = traces.clone();
        sibling.set_path(&format!("{prefix}/v1/{signal}"));

        Some(sibling)
    }

    /// Builds the client of the collector at `endpoint` from `builder`. A
    /// collector over plain `http` on this machine is reached without a
    /// proxy.
    fn client(
        endpoint: &str,
        builder: reqwest::blocking::ClientBuilder,
    ) -> Result<reqwest::blocking::Client, OtlpError> {
        let mut builder = builder.timeout(Self::EXPORT_TIMEOUT);
        if is_direct_url(endpoint) {
            builder = builder.no_proxy().redirect(Self::direct_redirects());
        }

        builder.build().map_err(|_| OtlpError::Configuration)
    }

    /// Returns the redirect policy of a client without a proxy: it stops at a
    /// redirect to a URL that a configured proxy would serve.
    fn direct_redirects() -> Policy {
        Policy::custom(|attempt| {
            if is_direct_url(attempt.url().as_str()) {
                Policy::default().redirect(attempt)
            } else {
                attempt.stop()
            }
        })
    }

    fn build(
        endpoint: &str,
        events_endpoint: Option<&str>,
        metrics_endpoint: Option<&str>,
        service: Service,
        routes: ExportRoutes,
    ) -> Result<Self, OtlpError> {
        let _ = rustls::crypto::aws_lc_rs::default_provider().install_default();
        let failures = ExportFailures::new();
        // One client serves every signal, since their endpoints share a host;
        // each signal observes its own responses through an `ObservedClient`.
        let client = Self::client(endpoint, reqwest::blocking::Client::builder())?;
        let recorder = SignalRecorder::new(&failures, Signal::Traces);
        let exporter = SpanExporter::builder()
            .with_http()
            .with_http_client(ObservedClient {
                client: client.clone(),
                recorder: recorder.clone(),
            })
            .with_protocol(Protocol::HttpBinary)
            .with_endpoint(endpoint)
            .with_timeout(Self::EXPORT_TIMEOUT)
            .build()
            .map_err(|_| OtlpError::Configuration)?;
        let exporter = CountedExporter { exporter, recorder };
        let processor = BatchSpanProcessor::builder(exporter)
            .with_batch_config(
                BatchConfigBuilder::default()
                    .with_max_queue_size(2048)
                    .with_max_export_batch_size(512)
                    .with_scheduled_delay(Duration::from_secs(1))
                    .build(),
            )
            .build();
        let resource = Resource::builder_empty()
            .with_service_name(service.name)
            .with_attributes([
                KeyValue::new("service.version", service.version),
                KeyValue::new("service.instance.id", uuid::Uuid::new_v4().to_string()),
            ])
            .with_attributes(
                service
                    .user_id
                    .map(|user_id| KeyValue::new("user.id", user_id)),
            )
            .build();
        let recorder = SignalRecorder::new(&failures, Signal::Logs);
        let events = events_endpoint
            .map(|events_endpoint| {
                LogExporter::builder()
                    .with_http()
                    .with_http_client(ObservedClient {
                        client: client.clone(),
                        recorder: recorder.clone(),
                    })
                    .with_protocol(Protocol::HttpBinary)
                    .with_endpoint(events_endpoint)
                    .with_timeout(Self::EXPORT_TIMEOUT)
                    .build()
            })
            .transpose()
            .map_err(|_| OtlpError::Configuration)?
            .map(|exporter| {
                SdkLoggerProvider::builder()
                    .with_resource(resource.clone())
                    .with_batch_exporter(CountedExporter { exporter, recorder })
                    .build()
            });
        let recorder = SignalRecorder::new(&failures, Signal::Metrics);
        let metrics = metrics_endpoint
            .map(|metrics_endpoint| {
                MetricExporter::builder()
                    .with_http()
                    .with_http_client(ObservedClient {
                        client: client.clone(),
                        recorder: recorder.clone(),
                    })
                    .with_protocol(Protocol::HttpBinary)
                    .with_endpoint(metrics_endpoint)
                    .with_timeout(Self::EXPORT_TIMEOUT)
                    .build()
            })
            .transpose()
            .map_err(|_| OtlpError::Configuration)?
            .map(|exporter| {
                SdkMeterProvider::builder()
                    .with_resource(resource.clone())
                    .with_periodic_exporter(CountedExporter { exporter, recorder })
                    .build()
            });

        Ok(Self {
            events,
            failures,
            metrics,
            provider: SdkTracerProvider::builder()
                .with_resource(resource)
                .with_sampler(Sampler::AlwaysOn)
                .with_span_processor(processor)
                .build(),
            routes,
        })
    }
}

/// The SDK reports only fixed text for a failed operation, so its timeout is
/// the one cause that can be told apart; the text itself is never read.
impl From<&OTelSdkError> for FailureReason {
    fn from(error: &OTelSdkError) -> Self {
        match error {
            OTelSdkError::Timeout(_) => Self::Timeout,
            _ => Self::Other,
        }
    }
}

struct Diagnostics(ExportFailures);

impl Diagnostics {
    /// Name fragments of the SDK components that serve one signal, such as
    /// `BatchSpanProcessor`, `TracerProvider`, and `PeriodicReader`.
    const COMPONENTS: [(&str, Signal); 7] = [
        ("Span", Signal::Traces),
        ("Trace", Signal::Traces),
        ("Log", Signal::Logs),
        ("Meter", Signal::Metrics),
        ("Metric", Signal::Metrics),
        ("Period", Signal::Metrics),
        ("Instrument", Signal::Metrics),
    ];

    /// Matches SDK events that report an export result, such as
    /// `Export.Failed.NonRetryable`, `BatchSpanProcessor.ExportError`, and
    /// `HttpLogsClient.PartialSuccess`. [`CountedExporter`] already records
    /// those once per batch.
    fn reports_export_result(name: &str) -> bool {
        name.starts_with("Export.Failed.")
            || name.ends_with(".ExportError")
            || name.ends_with(".PartialSuccess")
    }

    /// Maps an SDK event to the signal its component serves. Only the event's
    /// static name is read, never its fields.
    fn signal(name: &str) -> Option<Signal> {
        Self::COMPONENTS
            .iter()
            .find(|(component, _)| name.contains(component))
            .map(|&(_, signal)| signal)
    }
}

impl<S: Subscriber> Layer<S> for Diagnostics {
    fn on_event(&self, event: &Event<'_>, _context: Context<'_, S>) {
        let metadata = event.metadata();
        if metadata.target().starts_with("opentelemetry")
            && matches!(*metadata.level(), Level::WARN | Level::ERROR)
            && !Self::reports_export_result(metadata.name())
        {
            match Self::signal(metadata.name()) {
                Some(signal) => self.0.record(signal, FailureReason::Other, 0),
                None => self.0.record_unattributed(),
            }
        }
    }
}

/// Carries what one signal's HTTP client observed to the exporter wrapper that
/// knows whether the batch was lost, so a batch that succeeds on a retry
/// records nothing and a lost batch is recorded once.
#[derive(Clone, Debug)]
struct SignalRecorder {
    /// Outcome of the latest HTTP attempt: a failure reason with the rejected
    /// item count, or `None` after a full success.
    attempt: Arc<Mutex<Option<(FailureReason, u64)>>>,
    failures: ExportFailures,
    signal: Signal,
}

impl SignalRecorder {
    fn new(failures: &ExportFailures, signal: Signal) -> Self {
        Self {
            attempt: Arc::default(),
            failures: failures.clone(),
            signal,
        }
    }

    /// Forgets the outcome of an earlier batch, so a batch that fails before
    /// any request is sent is not given a stale reason.
    fn begin(&self) {
        self.observe(None);
    }

    /// Replaces the latest attempt's outcome and returns the previous one.
    fn observe(&self, outcome: Option<(FailureReason, u64)>) -> Option<(FailureReason, u64)> {
        let mut attempt = self.attempt.lock().unwrap_or_else(PoisonError::into_inner);

        std::mem::replace(&mut attempt, outcome)
    }

    /// Records the finished export of one batch: a failed result with the
    /// reason its last HTTP attempt observed, or with the SDK's own when no
    /// request was sent, and a successful one only for a partial success.
    fn finish(&self, result: OTelSdkResult) -> OTelSdkResult {
        let observed = self.observe(None);
        let failure = match &result {
            Ok(()) => observed,
            Err(error) => observed.or(Some((FailureReason::from(error), 0))),
        };
        if let Some((reason, rejected_items)) = failure {
            self.failures.record(self.signal, reason, rejected_items);
        }

        result
    }
}

/// Reads each response's status and partial-success count, and each transport
/// error's kind, before the exporter reduces them to text. The response body,
/// the request, and the error's own text are never retained.
#[derive(Debug)]
struct ObservedClient<Client> {
    client: Client,
    recorder: SignalRecorder,
}

impl<Client> ObservedClient<Client> {
    /// Decodes the collector's partial-success report for this signal: the
    /// rejected item count when the response rejects items or carries a
    /// warning, whose text is dropped.
    fn partial_success(&self, body: &[u8]) -> Option<(FailureReason, u64)> {
        let (rejected, warned) = match self.recorder.signal {
            Signal::Logs => {
                let partial = ExportLogsServiceResponse::decode(body)
                    .ok()?
                    .partial_success?;

                (
                    partial.rejected_log_records,
                    !partial.error_message.is_empty(),
                )
            }
            Signal::Metrics => {
                let partial = ExportMetricsServiceResponse::decode(body)
                    .ok()?
                    .partial_success?;

                (
                    partial.rejected_data_points,
                    !partial.error_message.is_empty(),
                )
            }
            Signal::Traces => {
                let partial = ExportTraceServiceResponse::decode(body)
                    .ok()?
                    .partial_success?;

                (partial.rejected_spans, !partial.error_message.is_empty())
            }
        };

        (rejected > 0 || warned).then(|| {
            (
                FailureReason::PartialSuccess,
                u64::try_from(rejected).unwrap_or(0),
            )
        })
    }

    /// Classifies a transport error by its kind alone; its text can name the
    /// endpoint and is never read. A failure while reading the response body,
    /// such as a collector that stalls after its headers, arrives as an I/O
    /// error wrapping the client's own.
    fn transport_reason(error: &HttpError) -> FailureReason {
        let transport = error.downcast_ref::<reqwest::Error>().or_else(|| {
            error
                .downcast_ref::<io::Error>()
                .and_then(io::Error::get_ref)
                .and_then(|inner| inner.downcast_ref::<reqwest::Error>())
        });
        if transport.is_some_and(reqwest::Error::is_timeout) {
            return FailureReason::Timeout;
        }
        if transport.is_some_and(reqwest::Error::is_connect) {
            return FailureReason::Connection;
        }

        FailureReason::Other
    }
}

#[async_trait]
impl<Client: HttpClient> HttpClient for ObservedClient<Client> {
    async fn send_bytes(&self, request: Request<Bytes>) -> Result<Response<Bytes>, HttpError> {
        let result = self.client.send_bytes(request).await;
        let outcome = match &result {
            Ok(response) if response.status().is_success() => self.partial_success(response.body()),
            Ok(response) => Some((FailureReason::HttpStatus(response.status().as_u16()), 0)),
            Err(error) => Some((Self::transport_reason(error), 0)),
        };
        self.recorder.observe(outcome);

        result
    }
}

/// Records lost batches and partial successes from the exporter's own result.
/// The batch processors discard export results during flush and shutdown, and
/// the diagnostic subscriber only sees them when it is the process-wide
/// subscriber bound to this export, so this keeps failure reporting
/// deterministic. Every other exporter method is forwarded unchanged.
#[derive(Debug)]
struct CountedExporter<Exporter> {
    exporter: Exporter,
    recorder: SignalRecorder,
}

impl<Exporter: SdkSpanExporter> SdkSpanExporter for CountedExporter<Exporter> {
    async fn export(&self, batch: Vec<SpanData>) -> OTelSdkResult {
        self.recorder.begin();
        self.recorder.finish(self.exporter.export(batch).await)
    }

    fn shutdown_with_timeout(&self, timeout: Duration) -> OTelSdkResult {
        self.exporter.shutdown_with_timeout(timeout)
    }

    fn shutdown(&self) -> OTelSdkResult {
        self.exporter.shutdown()
    }

    fn force_flush(&self) -> OTelSdkResult {
        self.exporter.force_flush()
    }

    fn set_resource(&mut self, resource: &Resource) {
        self.exporter.set_resource(resource);
    }
}

impl<Exporter: SdkLogExporter> SdkLogExporter for CountedExporter<Exporter> {
    async fn export(&self, batch: LogBatch<'_>) -> OTelSdkResult {
        self.recorder.begin();
        self.recorder.finish(self.exporter.export(batch).await)
    }

    fn shutdown_with_timeout(&self, timeout: Duration) -> OTelSdkResult {
        self.exporter.shutdown_with_timeout(timeout)
    }

    fn shutdown(&self) -> OTelSdkResult {
        self.exporter.shutdown()
    }

    fn event_enabled(&self, level: Severity, target: &str, name: Option<&str>) -> bool {
        self.exporter.event_enabled(level, target, name)
    }

    fn set_resource(&mut self, resource: &Resource) {
        self.exporter.set_resource(resource);
    }
}

impl<Exporter: PushMetricExporter> PushMetricExporter for CountedExporter<Exporter> {
    async fn export(&self, metrics: &ResourceMetrics) -> OTelSdkResult {
        self.recorder.begin();
        self.recorder.finish(self.exporter.export(metrics).await)
    }

    fn force_flush(&self) -> OTelSdkResult {
        self.exporter.force_flush()
    }

    fn shutdown_with_timeout(&self, timeout: Duration) -> OTelSdkResult {
        self.exporter.shutdown_with_timeout(timeout)
    }

    fn shutdown(&self) -> OTelSdkResult {
        self.exporter.shutdown()
    }

    fn temporality(&self) -> Temporality {
        self.exporter.temporality()
    }
}

#[cfg(test)]
#[path = "otlp_proxy_test.rs"]
mod proxy_tests;

#[cfg(test)]
#[path = "otlp_test.rs"]
mod tests;
