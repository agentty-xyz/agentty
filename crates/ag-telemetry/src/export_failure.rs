//! Per-signal OTLP export failure records with bounded, content-free reasons.

use std::collections::BTreeMap;
use std::fmt;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use tokio::sync::mpsc;

/// OTLP signal an export failure belongs to.
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
#[non_exhaustive]
pub enum Signal {
    /// Event-log records sent to the `/v1/logs` sibling URL.
    Logs,
    /// Metrics sent to the `/v1/metrics` sibling URL.
    Metrics,
    /// Spans sent to the traces URL.
    Traces,
}

impl fmt::Display for Signal {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(match self {
            Self::Logs => "logs",
            Self::Metrics => "metrics",
            Self::Traces => "traces",
        })
    }
}

/// Why an export failed, limited to a fixed vocabulary and the HTTP status
/// code. A reason never carries an endpoint, a header, a response body, or
/// exported content.
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
#[non_exhaustive]
pub enum FailureReason {
    /// The collector could not be reached, such as a refused connection.
    Connection,
    /// The collector answered with this non-success HTTP status code.
    HttpStatus(u16),
    /// A failure the exporter reports without a classifiable cause, such as a
    /// failed provider shutdown or a dropped batch.
    Other,
    /// The collector accepted the request and rejected part of it.
    PartialSuccess,
    /// The collector did not answer in time.
    Timeout,
}

impl fmt::Display for FailureReason {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Connection => formatter.write_str("connection failed"),
            Self::HttpStatus(status) => write!(formatter, "HTTP {status}"),
            Self::Other => formatter.write_str("other"),
            Self::PartialSuccess => formatter.write_str("partial success"),
            Self::Timeout => formatter.write_str("timeout"),
        }
    }
}

/// How often one signal failed for one reason.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[non_exhaustive]
pub struct ExportFailure {
    /// Failures recorded for this signal and reason so far.
    pub count: u64,
    /// Why the exports failed.
    pub reason: FailureReason,
    /// Items the collector reported as rejected across the partial successes
    /// counted here; zero for every other reason and when the collector gave
    /// no number.
    pub rejected_items: u64,
    /// The signal whose exports failed.
    pub signal: Signal,
}

impl fmt::Display for ExportFailure {
    /// Formats the record for a summary line, such as `logs (HTTP 404) ×3`.
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "{} ({}", self.signal, self.reason)?;
        if self.rejected_items > 0 {
            write!(formatter, ", {} rejected", self.rejected_items)?;
        }

        write!(formatter, ") ×{}", self.count)
    }
}

/// Shared view of the failures one [`OtlpExport`](crate::otlp::OtlpExport) recorded.
/// Clones observe the same records and stay readable after the export shut
/// down.
#[derive(Clone, Debug)]
pub struct ExportFailures(Arc<Mutex<Ledger>>);

impl ExportFailures {
    /// Failures a subscription can hold before its reader takes them.
    const SUBSCRIPTION_CAPACITY: usize = 64;

    /// Returns one record per failed signal and reason, ordered by signal and
    /// then reason.
    pub fn snapshot(&self) -> Vec<ExportFailure> {
        self.ledger().failures().collect()
    }

    /// Delivers each signal and reason once: those already recorded are queued
    /// immediately, later ones when they first happen. Repeats only raise the
    /// count that [`Self::snapshot`] reports. The queue is bounded; a failure
    /// that does not fit is dropped from the subscription and stays in the
    /// snapshot. A later subscription replaces this one and closes its
    /// receiver. The receiver ends after the failures of the export's
    /// shutdown; a subscription made after that replays the records and ends.
    pub fn subscribe(&self) -> mpsc::Receiver<ExportFailure> {
        let (sender, receiver) = mpsc::channel(Self::SUBSCRIPTION_CAPACITY);
        let mut ledger = self.ledger();
        for failure in ledger.failures() {
            let _ = sender.try_send(failure);
        }
        ledger.subscriber = (!ledger.closed).then_some(sender);

        receiver
    }

    /// Formats every record for a one-line report, such as
    /// `logs (HTTP 404) ×3, traces (timeout) ×1`, followed by the count from
    /// [`Self::unattributed_warnings`] when there is one. Returns `None` when
    /// nothing failed.
    pub fn summary(&self) -> Option<String> {
        let ledger = self.ledger();
        let mut parts = ledger
            .failures()
            .map(|failure| failure.to_string())
            .collect::<Vec<_>>();
        if ledger.unattributed > 0 {
            parts.push(format!("other SDK warnings ×{}", ledger.unattributed));
        }

        (!parts.is_empty()).then(|| parts.join(", "))
    }

    /// Returns the number of exporter warnings that name no signal. They are
    /// counted only, and never reach a subscription.
    pub fn unattributed_warnings(&self) -> u64 {
        self.ledger().unattributed
    }

    pub(crate) fn new() -> Self {
        Self(Arc::default())
    }

    /// Counts one failure and tells the subscriber about the first one for
    /// this signal and reason.
    pub(crate) fn record(&self, signal: Signal, reason: FailureReason, rejected_items: u64) {
        let mut ledger = self.ledger();
        let tally = ledger.records.entry((signal, reason)).or_default();
        tally.count += 1;
        tally.rejected_items = tally.rejected_items.saturating_add(rejected_items);
        let failure = ExportFailure {
            count: tally.count,
            reason,
            rejected_items: tally.rejected_items,
            signal,
        };
        if failure.count == 1
            && let Some(subscriber) = &ledger.subscriber
        {
            let _ = subscriber.try_send(failure);
        }
    }

    /// Ends the current subscription and every later one once the export
    /// has shut down. Records stay readable and countable.
    pub(crate) fn close(&self) {
        let mut ledger = self.ledger();
        ledger.closed = true;
        ledger.subscriber = None;
    }

    pub(crate) fn record_unattributed(&self) {
        self.ledger().unattributed += 1;
    }

    /// Returns how many exports of `signal` the collector did not accept,
    /// leaving out partial successes.
    pub(crate) fn rejections(&self, signal: Signal) -> u64 {
        self.ledger()
            .failures()
            .filter(|failure| {
                failure.signal == signal && failure.reason != FailureReason::PartialSuccess
            })
            .map(|failure| failure.count)
            .sum()
    }

    /// Returns every recorded failure and unattributed warning.
    pub(crate) fn total(&self) -> u64 {
        let ledger = self.ledger();

        ledger.unattributed + ledger.failures().map(|failure| failure.count).sum::<u64>()
    }

    /// Recording must survive a panic on another exporter thread.
    fn ledger(&self) -> MutexGuard<'_, Ledger> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

#[derive(Debug, Default)]
struct Ledger {
    closed: bool,
    records: BTreeMap<(Signal, FailureReason), Tally>,
    subscriber: Option<mpsc::Sender<ExportFailure>>,
    unattributed: u64,
}

impl Ledger {
    fn failures(&self) -> impl Iterator<Item = ExportFailure> + '_ {
        self.records
            .iter()
            .map(|(&(signal, reason), tally)| ExportFailure {
                count: tally.count,
                reason,
                rejected_items: tally.rejected_items,
                signal,
            })
    }
}

#[derive(Clone, Copy, Debug, Default)]
struct Tally {
    count: u64,
    rejected_items: u64,
}

#[cfg(test)]
#[path = "export_failure_test.rs"]
mod tests;
