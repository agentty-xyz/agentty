//! User-facing notice for an OTLP signal whose exports fail.

use std::fmt;

use crate::export_failure::{ExportFailure, FailureReason, Signal};

/// The first export failure of one signal for one reason, shown to the user
/// while a host runs.
///
/// Its text names the signal, the reason, and what is lost, such as
/// `Telemetry: logs are not being exported (HTTP 404)`, and never an
/// endpoint, a header, or a response body. A host that shows several
/// notices in one line combines them with [`grouped_text`] or
/// [`short_text`].
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ExportFailureNotice {
    /// Why the exports failed.
    pub reason: FailureReason,
    /// The signal whose exports failed.
    pub signal: Signal,
}

impl From<&ExportFailure> for ExportFailureNotice {
    fn from(failure: &ExportFailure) -> Self {
        Self {
            reason: failure.reason,
            signal: failure.signal,
        }
    }
}

impl fmt::Display for ExportFailureNotice {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&grouped_text(std::slice::from_ref(self)))
    }
}

/// Returns one line for all `notices`, with the signals that fail for the
/// same reason grouped together.
///
/// A single reason reads like one notice, such as
/// `Telemetry: logs, metrics, traces are not being exported (connection
/// failed)`; several reasons follow their signals, such as
/// `Telemetry: logs (HTTP 404), traces (timeout) are not being exported`.
/// Reasons keep the order they first happened in, and signals within a
/// reason are sorted.
pub fn grouped_text(notices: &[ExportFailureNotice]) -> String {
    let mut groups: Vec<(FailureReason, Vec<Signal>)> = Vec::new();
    for notice in notices {
        match groups
            .iter_mut()
            .find(|(reason, _)| *reason == notice.reason)
        {
            Some((_, signals)) => signals.push(notice.signal),
            None => groups.push((notice.reason, vec![notice.signal])),
        }
    }

    if let [(reason, signals)] = groups.as_slice() {
        return format!(
            "Telemetry: {} are not being exported ({reason})",
            signal_list(*reason, signals)
        );
    }

    let parts = groups
        .iter()
        .map(|(reason, signals)| format!("{} ({reason})", signal_list(*reason, signals)))
        .collect::<Vec<_>>()
        .join(", ");

    format!("Telemetry: {parts} are not being exported")
}

/// Returns the short line for `notice_count` failures, such as
/// `Telemetry: 3 export failures`, used when the grouped line does not fit.
pub fn short_text(notice_count: usize) -> String {
    let suffix = if notice_count == 1 { "" } else { "s" };

    format!("Telemetry: {notice_count} export failure{suffix}")
}

/// Joins `signals` in sorted order. A partial success loses only the items
/// the collector rejected, so its list starts with `some`.
fn signal_list(reason: FailureReason, signals: &[Signal]) -> String {
    let mut signals = signals.to_vec();
    signals.sort_unstable();
    let share = if reason == FailureReason::PartialSuccess {
        "some "
    } else {
        ""
    };
    let names = signals
        .iter()
        .map(ToString::to_string)
        .collect::<Vec<_>>()
        .join(", ");

    format!("{share}{names}")
}

#[cfg(test)]
#[path = "export_failure_notice_test.rs"]
mod tests;
