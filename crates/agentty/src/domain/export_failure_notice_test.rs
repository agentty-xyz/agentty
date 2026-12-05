use ag_telemetry::otlp::{FailureReason, Signal};

use super::ExportFailureNotice;

#[test]
fn notice_names_the_signal_the_reason_and_what_is_lost() {
    // Arrange
    let notices = [
        (Signal::Logs, FailureReason::HttpStatus(404)),
        (Signal::Metrics, FailureReason::Timeout),
        (Signal::Traces, FailureReason::Connection),
        (Signal::Traces, FailureReason::PartialSuccess),
    ]
    .map(|(signal, reason)| ExportFailureNotice { reason, signal });

    // Act
    let texts = notices.map(|notice| notice.to_string());

    // Assert
    assert_eq!(
        texts,
        [
            "Telemetry: logs are not being exported (HTTP 404)",
            "Telemetry: metrics are not being exported (timeout)",
            "Telemetry: traces are not being exported (connection failed)",
            "Telemetry: some traces are not being exported (partial success)",
        ]
    );
}
