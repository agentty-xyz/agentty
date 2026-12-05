//! Fingerprints of the instructions an evaluation case covers.

use sha2::{Digest, Sha256};

/// Returns the lowercase hexadecimal SHA-256 over `instructions`, in order.
///
/// Each text is length-prefixed, so moving text from one instruction to its
/// neighbor changes the fingerprint. A case records it to show whether the
/// instructions it covers changed since a baseline run.
#[must_use]
pub fn fingerprint(instructions: &[&str]) -> String {
    let mut digest = Sha256::new();
    for instruction in instructions {
        let length = u64::try_from(instruction.len()).unwrap_or(u64::MAX);
        digest.update(length.to_be_bytes());
        digest.update(instruction.as_bytes());
    }

    hex::encode(digest.finalize())
}

#[cfg(test)]
#[path = "fingerprint_test.rs"]
mod tests;
