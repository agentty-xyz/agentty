//! OTLP trace export unit tests for chat turn spans, rejected exports, and
//! invalid endpoints.

use std::io::Write as _;

use ag_telemetry::otlp::{FailureReason, OtlpError, Signal};
use opentelemetry_proto::tonic::collector::trace::v1::ExportTraceServiceRequest;
use prost::Message as _;
use tokio::io::BufReader;
use tokio::sync::Mutex;
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

use super::support::{parse_cli, provider_response};
use crate::{ChatMode, Cli, CliError, SharedWriter, execute_with_telemetry, export_failure_notice};

/// Serializes tests that install an export: the tracer provider is
/// process-wide, so concurrent exports in one test process would receive each
/// other's spans. Every test that calls `execute_with_telemetry` with an
/// endpoint must hold this lock for its whole run.
static EXPORT: Mutex<()> = Mutex::const_new(());

async fn model_server() -> MockServer {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/chat/completions"))
        .respond_with(provider_response("hello"))
        .mount(&server)
        .await;

    server
}

fn traced_cli(model_uri: &str, endpoint: &str, database: &std::path::Path) -> Cli {
    parse_cli([
        "ag-harness",
        "--otlp-endpoint",
        endpoint,
        "run",
        "muse-test",
        "Hello",
        "--base-url",
        model_uri,
        "--database",
        &database.to_string_lossy(),
    ])
    .expect("traced chat arguments should parse")
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn traced_chat_exports_the_turn_span() {
    // Arrange
    let _export = EXPORT.lock().await;
    let model = model_server().await;
    let collector = MockServer::start().await;
    for signal in ["traces", "metrics"] {
        Mock::given(method("POST"))
            .and(path(format!("/v1/{signal}")))
            .respond_with(ResponseTemplate::new(200))
            .mount(&collector)
            .await;
    }
    let storage = tempfile::tempdir().expect("temporary storage should exist");
    let endpoint = format!("{}/v1/traces", collector.uri());
    let cli = traced_cli(&model.uri(), &endpoint, &storage.path().join("harness.db"));
    let mut output = Vec::new();
    let mut warnings = Vec::new();

    // Act
    let result = execute_with_telemetry(
        cli,
        |_| Ok("test-key".to_string()),
        BufReader::new(&b""[..]),
        &mut output,
        ChatMode::OneShot,
        &mut warnings,
    )
    .await;

    // Assert
    assert!(result.is_ok());
    assert_eq!(
        String::from_utf8(warnings).expect("warning output should be UTF-8"),
        format!(
            "Telemetry: exporting traces and metrics to {}/v1/…\n",
            collector.uri()
        )
    );
    let span_names = collector
        .received_requests()
        .await
        .expect("requests")
        .iter()
        .filter(|request| request.url.path() == "/v1/traces")
        .map(|request| {
            ExportTraceServiceRequest::decode(request.body.as_slice()).expect("OTLP protobuf")
        })
        .flat_map(|payload| payload.resource_spans)
        .flat_map(|resource| resource.scope_spans)
        .flat_map(|scope| scope.spans)
        .map(|span| span.name)
        .collect::<Vec<_>>();
    assert!(span_names.iter().any(|name| name == "invoke_agent"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn rejected_export_warns_without_failing_the_chat() {
    // Arrange
    let _export = EXPORT.lock().await;
    let model = model_server().await;
    let collector = MockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(ResponseTemplate::new(503))
        .mount(&collector)
        .await;
    let storage = tempfile::tempdir().expect("temporary storage should exist");
    let endpoint = format!("{}/v1/traces", collector.uri());
    let cli = traced_cli(&model.uri(), &endpoint, &storage.path().join("harness.db"));
    let mut output = Vec::new();
    let mut warnings = Vec::new();

    // Act
    let result = execute_with_telemetry(
        cli,
        |_| Ok("test-key".to_string()),
        BufReader::new(&b""[..]),
        &mut output,
        ChatMode::OneShot,
        &mut warnings,
    )
    .await;

    // Assert
    assert!(result.is_ok());
    assert!(
        String::from_utf8(output)
            .expect("chat output should be UTF-8")
            .contains("assistant> hello\n")
    );
    // The collector rejects the trace and the metric export, so both signals
    // are named: once each when they first fail, in either order, then in the
    // summary. A batch that the exporter sends before the final flush is
    // rejected as well, so each count depends on timing.
    let warnings = String::from_utf8(warnings).expect("warning output should be UTF-8");
    let startup = format!(
        "Telemetry: exporting traces and metrics to {}/v1/…\n",
        collector.uri()
    );
    let failures = warnings
        .strip_prefix(&startup)
        .expect("the routes are stated first");
    let (notices, summary) = failures
        .trim_end_matches('\n')
        .rsplit_once('\n')
        .expect("notices precede the summary");
    let mut notices = notices.lines().collect::<Vec<_>>();
    notices.sort_unstable();
    assert_eq!(
        notices,
        [
            "Telemetry: metrics are not being exported (HTTP 503)",
            "Telemetry: traces are not being exported (HTTP 503)",
        ]
    );
    let summary = format!("{summary}\n");
    let reported = summary
        .strip_prefix("OTLP export failed: metrics (HTTP 503) ×")
        .and_then(|rest| rest.strip_suffix("; some traces or metrics may be missing.\n"))
        .and_then(|rest| rest.split_once(", traces (HTTP 503) ×"))
        .map(|(metrics, traces)| (metrics.parse::<u32>(), traces.parse::<u32>()));
    assert!(
        matches!(reported, Some((Ok(1..), Ok(1..)))),
        "unexpected warning: {warnings}"
    );
    assert!(!failures.contains(&collector.uri()));
}

#[test]
fn export_failure_notice_names_the_signal_the_reason_and_what_is_lost() {
    // Arrange
    let failures = [
        (Signal::Logs, FailureReason::HttpStatus(404)),
        (Signal::Traces, FailureReason::PartialSuccess),
    ];

    // Act
    let notices = failures.map(|(signal, reason)| export_failure_notice(signal, reason));

    // Assert
    assert_eq!(
        notices,
        [
            "Telemetry: logs are not being exported (HTTP 404)",
            "Telemetry: some traces are not being exported (partial success)",
        ]
    );
}

#[test]
fn shared_writer_writes_and_flushes_the_shared_output() {
    // Arrange
    let output = std::sync::Mutex::new(Vec::new());

    // Act
    let mut writer = SharedWriter(&output);
    writer.write_all(b"warning\n").expect("write");
    writer.flush().expect("flush");

    // Assert
    assert_eq!(output.into_inner().expect("output"), b"warning\n");
}

#[tokio::test]
async fn invalid_endpoint_fails_before_the_chat_starts() {
    // Arrange
    let storage = tempfile::tempdir().expect("temporary storage should exist");
    let cli = traced_cli(
        "http://127.0.0.1:9",
        "http://user:private@host/traces",
        &storage.path().join("harness.db"),
    );
    let mut output = Vec::new();
    let mut warnings = Vec::new();

    // Act
    let result = execute_with_telemetry(
        cli,
        |_| Ok("test-key".to_string()),
        BufReader::new(&b""[..]),
        &mut output,
        ChatMode::OneShot,
        &mut warnings,
    )
    .await;

    // Assert
    let error = result.expect_err("invalid endpoint should fail");
    assert!(matches!(error, CliError::Telemetry(OtlpError::Endpoint)));
    assert!(!error.to_string().contains("private"));
    assert_eq!(output, [] as [u8; 0]);
    assert_eq!(warnings, [] as [u8; 0]);
}
