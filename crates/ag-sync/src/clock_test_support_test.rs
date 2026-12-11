//! A settable clock shared by the sync unit suites.

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use super::Clock;

/// 2026-11-24T10:00:00Z, the time every suite starts at.
pub(crate) const TEST_NOW_MS: u64 = 1_795_514_400_000;

/// A clock that stands still until a test moves it.
#[derive(Clone)]
pub(crate) struct ManualClock {
    now_ms: Arc<AtomicU64>,
}

impl ManualClock {
    /// Returns a clock that reads [`TEST_NOW_MS`].
    pub(crate) fn new() -> Self {
        Self {
            now_ms: Arc::new(AtomicU64::new(TEST_NOW_MS)),
        }
    }

    /// Moves the clock forward by `elapsed_ms`.
    pub(crate) fn advance(&self, elapsed_ms: u64) {
        self.now_ms.fetch_add(elapsed_ms, Ordering::SeqCst);
    }
}

impl Clock for ManualClock {
    fn now_ms(&self) -> u64 {
        self.now_ms.load(Ordering::SeqCst)
    }
}
