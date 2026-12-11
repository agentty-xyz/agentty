//! The secrets and identifiers Sync issues: access tokens (`ags_`), claim
//! ids (`clm_`), and token identifiers (`tok_`). Sync keeps only the
//! SHA-256 hash of a secret.

use sha2::{Digest, Sha256};

use crate::BoxError;
use crate::entropy::Entropy;

/// Prefix of every access token.
pub const TOKEN_PREFIX: &str = "ags_";

/// Prefix of every claim id.
pub const CLAIM_ID_PREFIX: &str = "clm_";

/// Prefix of every token identifier.
pub const TOKEN_ID_PREFIX: &str = "tok_";

/// Prefix of every invitation identifier.
pub const INVITATION_ID_PREFIX: &str = "inv_";

/// Prefix of every idea identifier.
pub const IDEA_ID_PREFIX: &str = "idea_";

/// Random bytes of an access token: 256 bits.
const TOKEN_BYTES: usize = 32;

/// Random bytes of a claim id: 128 bits, enough for a secret that also
/// needs its task's number.
const CLAIM_ID_BYTES: usize = 16;

/// Random bytes of a token identifier, which only names a token.
const TOKEN_ID_BYTES: usize = 12;

/// Random bytes of an invitation identifier, which only names an
/// invitation.
const INVITATION_ID_BYTES: usize = 12;

/// Random bytes of an idea identifier, which only names an idea.
const IDEA_ID_BYTES: usize = 12;

/// The SHA-256 hash of a secret, the only form a store keeps.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub struct SecretHash([u8; 32]);

impl SecretHash {
    /// Returns the hash of `secret`.
    pub fn of(secret: &str) -> Self {
        Self(Sha256::digest(secret.as_bytes()).into())
    }

    /// Returns the hash whose bytes a store kept.
    pub fn from_bytes(bytes: [u8; 32]) -> Self {
        Self(bytes)
    }

    /// Returns the hash's bytes, as a store keeps them.
    pub fn as_bytes(&self) -> &[u8; 32] {
        &self.0
    }
}

/// Returns a new access token.
///
/// # Errors
///
/// Returns an error when `entropy` fails.
pub fn token(entropy: &dyn Entropy) -> Result<String, BoxError> {
    random(entropy, TOKEN_PREFIX, TOKEN_BYTES)
}

/// Returns a new claim id.
///
/// # Errors
///
/// Returns an error when `entropy` fails.
pub fn claim_id(entropy: &dyn Entropy) -> Result<String, BoxError> {
    random(entropy, CLAIM_ID_PREFIX, CLAIM_ID_BYTES)
}

/// Returns a new token identifier, unrelated to the token it names.
///
/// # Errors
///
/// Returns an error when `entropy` fails.
pub fn token_id(entropy: &dyn Entropy) -> Result<String, BoxError> {
    random(entropy, TOKEN_ID_PREFIX, TOKEN_ID_BYTES)
}

/// Returns a new invitation identifier, unrelated to its project and
/// invitee.
///
/// # Errors
///
/// Returns an error when `entropy` fails.
pub fn invitation_id(entropy: &dyn Entropy) -> Result<String, BoxError> {
    random(entropy, INVITATION_ID_PREFIX, INVITATION_ID_BYTES)
}

/// Returns a new idea identifier, unrelated to its project and submitter.
///
/// # Errors
///
/// Returns an error when `entropy` fails.
pub fn idea_id(entropy: &dyn Entropy) -> Result<String, BoxError> {
    random(entropy, IDEA_ID_PREFIX, IDEA_ID_BYTES)
}

/// Returns whether `value` has the shape of an access token, so a malformed
/// credential is refused without a store lookup.
pub fn is_token_shaped(value: &str) -> bool {
    value.strip_prefix(TOKEN_PREFIX).is_some_and(|digits| {
        digits.len() == 2 * TOKEN_BYTES
            && digits
                .bytes()
                .all(|byte| byte.is_ascii_digit() || matches!(byte, b'a'..=b'f'))
    })
}

/// Returns `prefix` followed by `length` random bytes in lowercase
/// hexadecimal.
fn random(entropy: &dyn Entropy, prefix: &str, length: usize) -> Result<String, BoxError> {
    let mut bytes = vec![0; length];
    entropy.fill(&mut bytes)?;

    Ok(format!("{prefix}{}", hex::encode(bytes)))
}

#[cfg(test)]
#[path = "secret_test.rs"]
mod tests;
