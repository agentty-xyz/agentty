//! Which OTLP signals one export sends, to which destination, and why the
//! others are not sent.

use std::fmt;

use url::Url;

use crate::export_failure::Signal;

/// Path that traces URLs must end in for their logs and metrics siblings.
const TRACES_SUFFIX: &str = "/v1/traces";

/// The signals one OTLP export sends and the destination they share, for a
/// host to state once at startup.
///
/// Its text names the exported signals and the destination, such as
/// `Telemetry: exporting traces, metrics and logs to
/// https://collector.example/v1/…`, and any signal the traces URL cannot
/// route, such as `Telemetry: exporting traces only to
/// https://collector.example/otlp; logs and metrics need an endpoint ending
/// in /v1/traces`. The destination keeps only the scheme, host, port, and
/// path: never a query, credentials, or a header.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ExportRoutes {
    destination: String,
    exported: Vec<Signal>,
    unexported: Vec<Signal>,
}

impl ExportRoutes {
    /// Routes traces to `traces` and, when its path ends in `/v1/traces`,
    /// metrics, and logs when `logs` is set, to its siblings; otherwise only
    /// traces are exported.
    pub(crate) fn new(traces: &Url, logs: bool) -> Self {
        let prefix = traces_prefix(traces);
        let siblings = [Some(Signal::Metrics), logs.then_some(Signal::Logs)]
            .into_iter()
            .flatten();
        let mut exported = vec![Signal::Traces];
        let mut unexported = Vec::new();
        let origin = format!(
            "{}://{}{}",
            traces.scheme(),
            traces.host_str().unwrap_or_default(),
            traces.port().map_or_default(|port| format!(":{port}"))
        );
        let destination = if let Some(prefix) = prefix {
            exported.extend(siblings);

            format!("{origin}{prefix}/v1/…")
        } else {
            unexported.extend(siblings);
            unexported.sort_unstable();

            format!("{origin}{}", traces.path())
        };

        Self {
            destination,
            exported,
            unexported,
        }
    }

    /// Returns the exported signals, traces first.
    pub fn exported(&self) -> &[Signal] {
        &self.exported
    }

    /// Returns the signals this host produces that are not exported because
    /// the traces URL path does not end in `/v1/traces`, in sorted order.
    pub fn unexported(&self) -> &[Signal] {
        &self.unexported
    }
}

impl fmt::Display for ExportRoutes {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        let exported = signal_list(&self.exported);
        if self.unexported.is_empty() {
            return write!(
                formatter,
                "Telemetry: exporting {exported} to {}",
                self.destination
            );
        }

        write!(
            formatter,
            "Telemetry: exporting {exported} only to {}; {} need an endpoint ending in \
             {TRACES_SUFFIX}",
            self.destination,
            signal_list(&self.unexported)
        )
    }
}

/// Returns the path before a trailing `/v1/traces`, which its signal
/// siblings share, or `None` when the path ends otherwise.
pub(crate) fn traces_prefix(traces: &Url) -> Option<&str> {
    traces.path().strip_suffix(TRACES_SUFFIX)
}

/// Joins `signals` as prose in the given order, such as `traces, metrics and
/// logs`, as the [`ExportRoutes`] text does, so hosts can word their own
/// notices the same way.
pub fn signal_list(signals: &[Signal]) -> String {
    let names = signals.iter().map(ToString::to_string).collect::<Vec<_>>();
    match names.split_last() {
        Some((last, rest)) if !rest.is_empty() => format!("{} and {last}", rest.join(", ")),
        _ => names.concat(),
    }
}

#[cfg(test)]
#[path = "export_routes_test.rs"]
mod tests;
