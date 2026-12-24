//! When a project's owner is told what agents decided, and which decisions a
//! digest covers, read from the digests the project keeps. A digest that
//! failed told the owner nothing, so the next one covers its decisions too;
//! every other ending counts as told.

use ag_sync_types::limit::DECISION_DIGEST_INTERVAL_MS;

use crate::domain::notice::{DigestKey, Notice, NoticeStatus};

/// How long a digest waits for an earlier one that is still pending: the
/// earlier one decides which decisions are left.
const EARLIER_PENDING_MS: u64 = 60_000;

/// A digest as the store keeps it.
type Digest = Notice<DigestKey>;

/// Returns the `seq` of the last decision that a digest covers, whatever came
/// of the digest, or 0 before the first: a later decision starts the next one.
pub fn covered_through(digests: &[Digest]) -> u64 {
    last_seq(digests.iter())
}

/// Returns the `seq` of the last decision the owner was told of by a digest
/// before `key`, or 0 when there is none: `key` lists the later ones.
pub fn told_before(digests: &[Digest], key: DigestKey) -> u64 {
    last_seq(digests.iter().filter(|digest| {
        digest.key < key
            && matches!(
                digest.status,
                NoticeStatus::Sent | NoticeStatus::Skipped | NoticeStatus::Obsolete
            )
    }))
}

/// Returns when the digest that a decision made at `decided_at_ms` starts is
/// due: one interval later, and no sooner than [`allowed_at_ms`].
pub fn due_at_ms(digests: &[Digest], decided_at_ms: u64) -> u64 {
    allowed_at_ms(digests).max(decided_at_ms + DECISION_DIGEST_INTERVAL_MS)
}

/// Returns until when the due digest `key` is put off at `now_ms`, or `None`
/// when it may go out. Two processes that record a digest at once can leave
/// two pending: the later one waits for the earlier one to end, and then for
/// the interval after it. The store takes no digest before one it has, so
/// none appears behind a digest that is on its way.
pub fn put_off_until_ms(digests: &[Digest], key: DigestKey, now_ms: u64) -> Option<u64> {
    let earlier_pending = digests
        .iter()
        .any(|digest| digest.key < key && digest.status == NoticeStatus::Pending);
    let until_ms = if earlier_pending {
        now_ms + EARLIER_PENDING_MS
    } else {
        allowed_at_ms(digests)
    };

    (until_ms > now_ms).then_some(until_ms)
}

/// Returns the first moment another digest may be sent: one interval after the
/// latest one that was, and 0 when none was.
fn allowed_at_ms(digests: &[Digest]) -> u64 {
    digests
        .iter()
        .filter(|digest| digest.status == NoticeStatus::Sent)
        .map(|digest| digest.updated_at_ms + DECISION_DIGEST_INTERVAL_MS)
        .max()
        .unwrap_or(0)
}

/// Returns the `seq` of the last decision `digests` cover, or 0 for none.
fn last_seq<'digest>(digests: impl Iterator<Item = &'digest Digest>) -> u64 {
    digests
        .map(|digest| digest.key.through_seq)
        .max()
        .unwrap_or(0)
}

#[cfg(test)]
#[path = "digest_test.rs"]
mod tests;
