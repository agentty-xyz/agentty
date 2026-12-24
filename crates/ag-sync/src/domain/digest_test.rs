use ag_sync_types::limit::DECISION_DIGEST_INTERVAL_MS;

use super::{covered_through, due_at_ms, put_off_until_ms, told_before};
use crate::domain::notice::{DigestKey, Notice, NoticeStatus};

/// Returns the digest through `through_seq` with `status` since `at_ms`.
fn digest(through_seq: u64, status: NoticeStatus, at_ms: u64) -> Notice<DigestKey> {
    Notice {
        status,
        updated_at_ms: at_ms,
        ..Notice::new(DigestKey { through_seq }, 1, 1)
    }
}

/// Returns the key of the digest through `through_seq`.
fn key(through_seq: u64) -> DigestKey {
    DigestKey { through_seq }
}

#[test]
fn only_a_failed_or_pending_digest_leaves_its_decisions_untold() {
    // Arrange
    let cases = [
        (NoticeStatus::Sent, 7),
        (NoticeStatus::Skipped, 7),
        (NoticeStatus::Obsolete, 7),
        (NoticeStatus::Failed, 3),
        (NoticeStatus::Pending, 3),
    ];

    for (status, expected) in cases {
        let digests = [digest(3, NoticeStatus::Sent, 10), digest(7, status, 20)];

        // Act
        let told = told_before(&digests, key(9));
        let told_before_itself = told_before(&digests, key(7));
        let covered = covered_through(&digests);

        // Assert
        assert_eq!(told, expected, "{status:?}");
        assert_eq!(told_before_itself, 3, "{status:?}");
        assert_eq!(covered, 7, "{status:?}");
    }
    assert_eq!((covered_through(&[]), told_before(&[], key(9))), (0, 0));
}

#[test]
fn a_digest_is_due_a_day_after_its_first_decision_and_after_the_last_one_sent() {
    // Arrange: a skipped one told nobody, so it holds nothing back.
    let sent = [
        digest(3, NoticeStatus::Sent, 500),
        digest(4, NoticeStatus::Skipped, 900),
    ];

    // Act
    let first = due_at_ms(&[], 100);
    let soon_after = due_at_ms(&sent, 400);
    let later = due_at_ms(&sent, 600);

    // Assert
    assert_eq!(first, 100 + DECISION_DIGEST_INTERVAL_MS);
    assert_eq!(soon_after, 500 + DECISION_DIGEST_INTERVAL_MS);
    assert_eq!(later, 600 + DECISION_DIGEST_INTERVAL_MS);
}

#[test]
fn a_due_digest_waits_for_an_earlier_one_and_for_a_day_after_the_last_one_sent() {
    // Arrange
    let racing = [
        digest(3, NoticeStatus::Pending, 1),
        digest(4, NoticeStatus::Pending, 1),
    ];
    let after_sent = [
        digest(3, NoticeStatus::Sent, 500),
        digest(4, NoticeStatus::Pending, 1),
    ];
    let allowed_at_ms = 500 + DECISION_DIGEST_INTERVAL_MS;

    // Act
    let earlier = put_off_until_ms(&racing, key(3), 700);
    let later = put_off_until_ms(&racing, key(4), 700);
    let too_soon = put_off_until_ms(&after_sent, key(4), allowed_at_ms - 1);
    let in_time = put_off_until_ms(&after_sent, key(4), allowed_at_ms);

    // Assert
    assert_eq!(earlier, None);
    assert_eq!(later, Some(60_700));
    assert_eq!(too_soon, Some(allowed_at_ms));
    assert_eq!(in_time, None);
}
