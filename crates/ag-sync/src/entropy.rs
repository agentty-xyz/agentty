//! The randomness boundary: the source every secret and identifier Sync
//! issues draws its bytes from.

use crate::BoxError;

/// Source of unpredictable bytes.
pub trait Entropy: Send + Sync {
    /// Fills `bytes` with unpredictable bytes.
    ///
    /// # Errors
    ///
    /// Returns an error when the source cannot produce them.
    fn fill(&self, bytes: &mut [u8]) -> Result<(), BoxError>;
}

/// The operating system's random source.
pub struct OsEntropy;

impl Entropy for OsEntropy {
    fn fill(&self, bytes: &mut [u8]) -> Result<(), BoxError> {
        getrandom::fill(bytes)?;

        Ok(())
    }
}

#[cfg(test)]
#[path = "entropy_test_support_test.rs"]
pub(crate) mod test_support;

#[cfg(test)]
#[path = "entropy_test.rs"]
mod tests;
