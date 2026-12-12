//! Structured JSON logs, on standard output for the service and on standard
//! error for every other command, whose standard output holds its answer
//! alone. The service logs only what it
//! decides to, without task text, tokens, claim ids, or secrets, so the MCP
//! SDK, which may log the messages it handles, is limited to errors.

use tracing::level_filters::LevelFilter;
use tracing_subscriber::filter::Targets;
use tracing_subscriber::fmt::writer::BoxMakeWriter;
use tracing_subscriber::layer::SubscriberExt;
use tracing_subscriber::util::SubscriberInitExt;

/// Installs the process's log subscriber, writing to standard error when
/// `to_stderr` is set and to standard output otherwise.
pub(crate) fn init(to_stderr: bool) {
    let writer = if to_stderr {
        BoxMakeWriter::new(std::io::stderr)
    } else {
        BoxMakeWriter::new(std::io::stdout)
    };
    tracing_subscriber::registry()
        .with(tracing_subscriber::fmt::layer().json().with_writer(writer))
        .with(filter())
        .init();
}

/// Returns which events are logged: this program's and the core's from
/// `INFO`, the MCP SDK's errors, and everything else from `WARN`.
fn filter() -> Targets {
    Targets::new()
        .with_target(env!("CARGO_CRATE_NAME"), LevelFilter::INFO)
        .with_target("ag_sync", LevelFilter::INFO)
        .with_target("rmcp", LevelFilter::ERROR)
        .with_default(LevelFilter::WARN)
}
