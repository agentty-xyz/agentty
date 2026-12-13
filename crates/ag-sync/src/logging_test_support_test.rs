//! Log capture for the suites whose code under test logs.

use std::cell::RefCell;

thread_local! {
    /// Every message the current thread logged since its last
    /// [`capture_logs`], rendered.
    ///
    /// A test runs on one thread, so each test sees only its own messages,
    /// also when many tests share a process.
    static LOGGED: RefCell<Vec<String>> = const { RefCell::new(Vec::new()) };
}

/// Process-wide `log` sink that keeps tracing's `log` fallback enabled.
struct LogFallbackSink;

impl tracing::log::Log for LogFallbackSink {
    fn enabled(&self, _metadata: &tracing::log::Metadata<'_>) -> bool {
        true
    }

    fn log(&self, record: &tracing::log::Record<'_>) {
        let line = record.args().to_string();
        LOGGED.with_borrow_mut(|lines| lines.push(line));
    }

    fn flush(&self) {}
}

/// Routes tracing events through a process-wide `log` sink, so logging paths
/// render their messages and fields under source coverage, and starts an
/// empty capture for the current thread.
///
/// Tracing uses its `log` fallback only while no tracing dispatcher is set
/// in the process, so unit tests never install a tracing subscriber.
pub(crate) fn capture_logs() {
    static SINK: LogFallbackSink = LogFallbackSink;
    let _ = tracing::log::set_logger(&SINK);
    tracing::log::set_max_level(tracing::log::LevelFilter::Trace);
    LOGGED.with_borrow_mut(Vec::clear);
}

/// Returns every message the current thread logged since [`capture_logs`],
/// each as rendered with its fields.
pub(crate) fn logged() -> Vec<String> {
    LOGGED.with_borrow(Clone::clone)
}
