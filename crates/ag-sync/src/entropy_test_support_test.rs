//! Deterministic randomness for the sync unit suites.

use std::sync::atomic::{AtomicU8, Ordering};

use super::Entropy;
use crate::BoxError;

/// Fills every request with one byte value, starting at 1 and counting up
/// by one per request, so each issued secret is predictable and distinct.
#[derive(Default)]
pub(crate) struct CountingEntropy {
    requests: AtomicU8,
}

impl Entropy for CountingEntropy {
    fn fill(&self, bytes: &mut [u8]) -> Result<(), BoxError> {
        let value = self.requests.fetch_add(1, Ordering::SeqCst).wrapping_add(1);
        bytes.fill(value);

        Ok(())
    }
}

/// A source that always fails.
pub(crate) struct FailingEntropy;

impl Entropy for FailingEntropy {
    fn fill(&self, _bytes: &mut [u8]) -> Result<(), BoxError> {
        Err("entropy is unavailable".into())
    }
}
