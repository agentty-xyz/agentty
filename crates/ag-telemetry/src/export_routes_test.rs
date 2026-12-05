//! Startup routes: which signals a traces URL exports, and redaction of the
//! destination it names.

use url::Url;

use super::ExportRoutes;
use crate::export_failure::Signal;

fn routes(traces: &str, logs: bool) -> ExportRoutes {
    ExportRoutes::new(&Url::parse(traces).expect("traces URL"), logs)
}

#[test]
fn startup_text_names_the_exported_signals_and_why_others_are_not() {
    // Arrange
    let table = [
        (
            "https://collector.example/v1/traces",
            true,
            "Telemetry: exporting traces, metrics and logs to https://collector.example/v1/…",
        ),
        (
            "http://localhost:4318/otlp/v1/traces",
            false,
            "Telemetry: exporting traces and metrics to http://localhost:4318/otlp/v1/…",
        ),
        (
            "https://collector.example/otlp",
            true,
            "Telemetry: exporting traces only to https://collector.example/otlp; logs and metrics \
             need an endpoint ending in /v1/traces",
        ),
        (
            "http://[::1]:4318/v1/traces/",
            false,
            "Telemetry: exporting traces only to http://[::1]:4318/v1/traces/; metrics need an \
             endpoint ending in /v1/traces",
        ),
        (
            "https://collector.example:443/v1/traces?tenant=private-tenant",
            true,
            "Telemetry: exporting traces, metrics and logs to https://collector.example/v1/…",
        ),
        (
            "https://user:private-secret@collector.example:8443/custom?key=private-key",
            true,
            "Telemetry: exporting traces only to https://collector.example:8443/custom; logs and \
             metrics need an endpoint ending in /v1/traces",
        ),
    ];

    // Act / Assert
    for (traces, logs, expected) in table {
        let text = routes(traces, logs).to_string();
        assert_eq!(text, expected);
        assert!(!text.contains("private"), "{text}");
        assert!(!text.contains("user"), "{text}");
        assert!(!text.contains('?'), "{text}");
    }
}

#[test]
fn routes_list_exported_signals_traces_first_and_unexported_sorted() {
    // Arrange / Act
    let standard = routes("http://host/v1/traces", true);
    let custom = routes("http://host/traces", true);

    // Assert
    assert_eq!(
        standard.exported(),
        [Signal::Traces, Signal::Metrics, Signal::Logs]
    );
    assert_eq!(standard.unexported(), []);
    assert_eq!(custom.exported(), [Signal::Traces]);
    assert_eq!(custom.unexported(), [Signal::Logs, Signal::Metrics]);
}
