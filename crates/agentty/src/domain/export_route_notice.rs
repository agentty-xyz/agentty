//! Status-bar warning for OTLP signals that a launch never exports.

use ag_telemetry::otlp::{ExportRoutes, Signal};

/// Signals the `--otlp-endpoint` traces URL cannot route, shown as a warning
/// for the whole launch.
///
/// A launch that exports every signal has no notice: the status bar shows
/// only what needs attention. Its text never contains the endpoint.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ExportRouteNotice {
    /// The exported signals, traces first.
    pub exported: Vec<Signal>,
    /// The signals that are not exported, in sorted order.
    pub unexported: Vec<Signal>,
}

impl ExportRouteNotice {
    /// Returns the notice for `routes`, or `None` when every signal is
    /// exported.
    pub fn new(routes: &ExportRoutes) -> Option<Self> {
        if routes.unexported().is_empty() {
            return None;
        }

        Some(Self {
            exported: routes.exported().to_vec(),
            unexported: routes.unexported().to_vec(),
        })
    }

    /// Returns the full line, such as `Telemetry: logs, metrics are not
    /// being exported (endpoint must end in /v1/traces)`, worded like the
    /// export failure notices.
    pub fn text(&self) -> String {
        format!(
            "Telemetry: {} are not being exported (endpoint must end in /v1/traces)",
            signal_names(&self.unexported)
        )
    }

    /// Returns the short line, such as `Telemetry: traces only`, used when
    /// the full line does not fit.
    pub fn short_text(&self) -> String {
        format!("Telemetry: {} only", signal_names(&self.exported))
    }
}

/// Joins `signals` with commas, in the given order.
fn signal_names(signals: &[Signal]) -> String {
    signals
        .iter()
        .map(ToString::to_string)
        .collect::<Vec<_>>()
        .join(", ")
}

#[cfg(test)]
#[path = "export_route_notice_test.rs"]
mod tests;
