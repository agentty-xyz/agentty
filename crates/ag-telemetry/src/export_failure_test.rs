//! Failure ledger tests for counting, ordering, formatting, and subscription.

use std::sync::PoisonError;

use tokio::sync::mpsc::error::TryRecvError;

use super::{ExportFailure, ExportFailures, FailureReason, Signal};

fn failure(
    signal: Signal,
    reason: FailureReason,
    count: u64,
    rejected_items: u64,
) -> ExportFailure {
    ExportFailure {
        count,
        reason,
        rejected_items,
        signal,
    }
}

#[test]
fn snapshot_counts_each_signal_and_reason_ordered_by_signal() {
    // Arrange
    let failures = ExportFailures::new();

    // Act
    failures.record(Signal::Traces, FailureReason::Timeout, 0);
    for _ in 0..3 {
        failures.record(Signal::Logs, FailureReason::HttpStatus(404), 0);
    }
    failures.record(Signal::Metrics, FailureReason::PartialSuccess, 2);
    failures.record(Signal::Metrics, FailureReason::PartialSuccess, 5);
    failures.record(Signal::Metrics, FailureReason::Connection, 0);

    // Assert
    assert_eq!(
        failures.snapshot(),
        [
            failure(Signal::Logs, FailureReason::HttpStatus(404), 3, 0),
            failure(Signal::Metrics, FailureReason::Connection, 1, 0),
            failure(Signal::Metrics, FailureReason::PartialSuccess, 2, 7),
            failure(Signal::Traces, FailureReason::Timeout, 1, 0),
        ]
    );
    assert_eq!(failures.total(), 7);
    assert_eq!(failures.rejections(Signal::Metrics), 1);
    assert_eq!(failures.rejections(Signal::Logs), 3);
}

#[test]
fn summary_names_signals_reasons_and_unattributed_warnings() {
    // Arrange
    let failures = ExportFailures::new();
    let empty = failures.summary();

    // Act
    for _ in 0..3 {
        failures.record(Signal::Logs, FailureReason::HttpStatus(404), 0);
    }
    failures.record(Signal::Traces, FailureReason::Timeout, 0);
    let attributed = failures.summary();
    failures.record(Signal::Metrics, FailureReason::Connection, 0);
    failures.record(Signal::Metrics, FailureReason::Other, 0);
    failures.record(Signal::Metrics, FailureReason::PartialSuccess, 4);
    failures.record_unattributed();
    failures.record_unattributed();

    // Assert
    assert_eq!(empty, None);
    assert_eq!(
        attributed.as_deref(),
        Some("logs (HTTP 404) ×3, traces (timeout) ×1")
    );
    assert_eq!(
        failures.summary().as_deref(),
        Some(
            "logs (HTTP 404) ×3, metrics (connection failed) ×1, metrics (other) ×1, metrics \
             (partial success, 4 rejected) ×1, traces (timeout) ×1, other SDK warnings ×2"
        )
    );
    assert_eq!(failures.unattributed_warnings(), 2);
    assert_eq!(failures.total(), 9);
}

#[test]
fn unattributed_warnings_alone_are_summarized() {
    // Arrange
    let failures = ExportFailures::new();

    // Act
    failures.record_unattributed();

    // Assert
    assert_eq!(failures.summary().as_deref(), Some("other SDK warnings ×1"));
    assert_eq!(failures.snapshot(), []);
}

#[test]
fn subscription_delivers_the_first_failure_of_each_kind_once() {
    // Arrange
    let failures = ExportFailures::new();
    failures.record(Signal::Traces, FailureReason::Timeout, 0);
    failures.record(Signal::Traces, FailureReason::Timeout, 0);

    // Act
    let mut subscription = failures.subscribe();
    let replayed = subscription.try_recv();
    failures.record(Signal::Logs, FailureReason::HttpStatus(404), 0);
    failures.record(Signal::Logs, FailureReason::HttpStatus(404), 0);
    failures.record(Signal::Traces, FailureReason::Timeout, 0);
    failures.record_unattributed();
    let first = subscription.try_recv();
    let repeat = subscription.try_recv();

    // Assert
    assert_eq!(
        replayed,
        Ok(failure(Signal::Traces, FailureReason::Timeout, 2, 0))
    );
    assert_eq!(
        first,
        Ok(failure(Signal::Logs, FailureReason::HttpStatus(404), 1, 0))
    );
    assert_eq!(repeat, Err(TryRecvError::Empty));
}

#[test]
fn full_or_replaced_subscription_never_blocks_recording() {
    // Arrange
    let failures = ExportFailures::new();
    let mut replaced = failures.subscribe();
    let mut subscription = failures.subscribe();
    let kinds = u16::try_from(ExportFailures::SUBSCRIPTION_CAPACITY).expect("capacity") + 5;

    // Act
    for status in 0..kinds {
        failures.record(Signal::Traces, FailureReason::HttpStatus(400 + status), 0);
    }
    let mut delivered = 0;
    while subscription.try_recv().is_ok() {
        delivered += 1;
    }

    // Assert
    assert_eq!(replaced.try_recv(), Err(TryRecvError::Disconnected));
    assert_eq!(delivered, ExportFailures::SUBSCRIPTION_CAPACITY);
    assert_eq!(failures.snapshot().len(), usize::from(kinds));
    drop(subscription);
    failures.record(Signal::Logs, FailureReason::Other, 0);
    assert_eq!(failures.total(), u64::from(kinds) + 1);
}

#[test]
fn closing_ends_the_subscription_and_keeps_the_records_readable() {
    // Arrange
    let failures = ExportFailures::new();
    let mut subscription = failures.subscribe();
    failures.record(Signal::Traces, FailureReason::Timeout, 0);

    // Act
    failures.close();
    failures.record(Signal::Logs, FailureReason::Other, 0);
    let delivered = [subscription.try_recv(), subscription.try_recv()];
    let mut late = failures.subscribe();
    let replayed = [late.try_recv(), late.try_recv(), late.try_recv()];

    // Assert
    let timeout = failure(Signal::Traces, FailureReason::Timeout, 1, 0);
    let other = failure(Signal::Logs, FailureReason::Other, 1, 0);
    assert_eq!(delivered, [Ok(timeout), Err(TryRecvError::Disconnected)]);
    assert_eq!(
        replayed,
        [Ok(other), Ok(timeout), Err(TryRecvError::Disconnected)]
    );
    assert_eq!(failures.snapshot(), [other, timeout]);
    assert_eq!(
        failures.summary().as_deref(),
        Some("logs (other) ×1, traces (timeout) ×1")
    );
}

#[test]
fn recording_survives_a_poisoned_ledger() {
    // Arrange
    let failures = ExportFailures::new();
    let poisoned = failures.clone();
    let _ = std::thread::spawn(move || {
        let _ledger = poisoned.0.lock().unwrap_or_else(PoisonError::into_inner);
        std::panic::resume_unwind(Box::new("exporter thread"));
    })
    .join();

    // Act
    failures.record(Signal::Traces, FailureReason::Other, 0);

    // Assert
    assert!(failures.0.is_poisoned());
    assert_eq!(failures.total(), 1);
}
