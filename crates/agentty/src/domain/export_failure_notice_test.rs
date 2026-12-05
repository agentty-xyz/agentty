use ag_telemetry::otlp::{FailureReason, Signal};

use super::{ExportFailureNotice, grouped_text, short_text};

fn notice(signal: Signal, reason: FailureReason) -> ExportFailureNotice {
    ExportFailureNotice { reason, signal }
}

#[test]
fn grouped_text_lists_sorted_signals_before_a_shared_reason() {
    // Arrange
    let notices = [
        notice(Signal::Traces, FailureReason::Connection),
        notice(Signal::Logs, FailureReason::Connection),
        notice(Signal::Metrics, FailureReason::Connection),
    ];

    // Act
    let text = grouped_text(&notices);

    // Assert
    assert_eq!(
        text,
        "Telemetry: logs, metrics, traces are not being exported (connection failed)"
    );
}

#[test]
fn grouped_text_follows_each_signal_group_with_its_reason() {
    // Arrange
    let notices = [
        notice(Signal::Traces, FailureReason::HttpStatus(404)),
        notice(Signal::Metrics, FailureReason::PartialSuccess),
        notice(Signal::Logs, FailureReason::HttpStatus(404)),
        notice(Signal::Traces, FailureReason::Timeout),
    ];

    // Act
    let text = grouped_text(&notices);

    // Assert
    assert_eq!(
        text,
        "Telemetry: logs, traces (HTTP 404), some metrics (partial success), traces (timeout) are \
         not being exported"
    );
}

#[test]
fn short_text_counts_the_failures() {
    // Arrange, Act
    let texts = [short_text(1), short_text(3)];

    // Assert
    assert_eq!(
        texts,
        [
            "Telemetry: 1 export failure",
            "Telemetry: 3 export failures"
        ]
    );
}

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
