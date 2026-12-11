//! Log capture for the suites whose code under test logs.

use std::sync::{Mutex, PoisonError};

/// Every message the process logged since the sink was installed, rendered.
static LOGGED: Mutex<Vec<String>> = Mutex::new(Vec::new());

/// Process-wide `log` sink that keeps tracing's `log` fallback enabled.
struct LogFallbackSink;

impl tracing::log::Log for LogFallbackSink {
    fn enabled(&self, _metadata: &tracing::log::Metadata<'_>) -> bool {
        true
    }

    fn log(&self, record: &tracing::log::Record<'_>) {
        LOGGED
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(record.args().to_string());
    }

    fn flush(&self) {}
}

/// Routes tracing events through a process-wide `log` sink, so logging paths
/// render their messages and fields under source coverage.
///
/// Tracing uses its `log` fallback only while no tracing dispatcher is set
/// in the process, so unit tests never install a tracing subscriber.
pub(crate) fn capture_logs() {
    static SINK: LogFallbackSink = LogFallbackSink;
    let _ = tracing::log::set_logger(&SINK);
    tracing::log::set_max_level(tracing::log::LevelFilter::Trace);
}

/// Returns every message the process logged since [`capture_logs`], each as
/// rendered with its fields.
pub(crate) fn logged() -> Vec<String> {
    LOGGED
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .clone()
}
