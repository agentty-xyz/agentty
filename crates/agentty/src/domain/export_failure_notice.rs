//! User-facing notice for an OTLP signal whose exports fail.

use std::fmt;

use ag_telemetry::otlp::{ExportFailure, FailureReason, Signal};

/// The first export failure of one signal for one reason, shown while
/// Agentty runs.
///
/// Its text names the signal, the reason, and what is lost, such as
/// `Telemetry: logs are not being exported (HTTP 404)`, and never an
/// endpoint, a header, or a response body.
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
    /// A partial success loses only the items the collector rejected, so
    /// its notice says `some`.
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        let share = if self.reason == FailureReason::PartialSuccess {
            "some "
        } else {
            ""
        };

        write!(
            formatter,
            "Telemetry: {share}{} are not being exported ({})",
            self.signal, self.reason
        )
    }
}

#[cfg(test)]
#[path = "export_failure_notice_test.rs"]
mod tests;
