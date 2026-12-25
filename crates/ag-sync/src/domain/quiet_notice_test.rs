use ag_sync_types::limit::{QUIET_CLAIM_NOTICE_INTERVAL_MS, QUIET_CLAIM_NOTICE_MS};

use super::{allowed_at_ms, batch, due_at_ms, id};
use crate::domain::notice::{DueNotice, Notice, StaleKey};
use crate::domain::project::ProjectId;
use crate::domain::task::Hold;
use crate::service::test_support::{octocat, own};

/// Returns a claim that `octocat` took at 1,000 and never touched since.
fn hold() -> Hold {
    Hold {
        account: octocat(),
        claimed_at_ms: 1_000,
        held_until_ms: None,
        last_activity_at_ms: 2_000,
        session: None,
        worker: None,
    }
}

/// Returns the project `key` of octocat's.
fn project(key: &str) -> ProjectId {
    own(key).expect("a valid key").project
}

/// Returns the pending notice of the quiet of task `task` of the project
/// `key` that began at `quiet_since_ms`, after `attempts` failed attempts.
fn pending(key: &str, task: u64, quiet_since_ms: u64, attempts: u64) -> DueNotice<StaleKey> {
    let stale = StaleKey {
        quiet_since_ms,
        reminder: false,
        task,
    };

    DueNotice {
        notice: Notice {
            attempts,
            ..Notice::new(stale, 10, 10)
        },
        project: project(key),
    }
}

/// Returns the project and task of each of `notices`, in order.
fn named(notices: &[DueNotice<StaleKey>]) -> Vec<(&str, u64)> {
    notices
        .iter()
        .map(|due| (due.project.key.as_str(), due.notice.key.task))
        .collect()
}

#[test]
fn a_notice_is_due_three_days_into_the_quiet_and_never_before_the_claim_is_stale() {
    // Arrange
    let quiet = hold();
    let mut held = hold();
    held.held_until_ms = Some(9_000);
    let long_ms = 2 * QUIET_CLAIM_NOTICE_MS;

    // Act
    let due = [
        due_at_ms(&quiet, 100),
        due_at_ms(&held, 100),
        due_at_ms(&quiet, long_ms),
        due_at_ms(&quiet, u64::MAX),
    ];

    // Assert
    assert_eq!(
        due,
        [
            2_000 + QUIET_CLAIM_NOTICE_MS,
            9_000 + QUIET_CLAIM_NOTICE_MS,
            2_000 + long_ms + 1,
            u64::MAX,
        ]
    );
}

#[test]
fn an_account_may_be_told_again_a_day_after_the_last_notice() {
    // Act
    let allowed = allowed_at_ms(5);

    // Assert
    assert_eq!(allowed, 5 + QUIET_CLAIM_NOTICE_INTERVAL_MS);
}

#[test]
fn a_notice_is_named_by_its_account_and_first_claim() {
    // Arrange
    let first = pending("acme", 1, 40, 0).notice.key;
    let acme = project("acme");

    // Act
    let name = id(7, &acme, first);
    let same = id(7, &acme, first);
    let others = [
        id(8, &acme, first),
        id(7, &project("beta"), first),
        id(7, &acme, StaleKey { task: 2, ..first }),
        id(
            7,
            &acme,
            StaleKey {
                quiet_since_ms: 41,
                ..first
            },
        ),
    ];

    // Assert
    assert_eq!(name.len(), 64);
    assert_eq!(name, same);
    assert!(!others.contains(&name), "{others:?}");
}

#[test]
fn a_new_notice_lists_every_claim_with_the_longest_quiet_first() {
    // Arrange
    let claims = vec![
        pending("beta", 1, 40, 0),
        pending("acme", 2, 40, 0),
        pending("acme", 1, 40, 0),
        pending("beta", 9, 30, 0),
    ];

    // Act
    let (next, waiting) = batch(claims);

    // Assert
    assert_eq!(
        named(&next),
        [("beta", 9), ("acme", 1), ("acme", 2), ("beta", 1)]
    );
    assert_eq!(waiting, []);
}

#[test]
fn a_retry_lists_only_the_claims_of_the_failed_attempt() {
    // Arrange
    let claims = vec![
        pending("acme", 1, 50, 0),
        pending("acme", 2, 40, 2),
        pending("beta", 3, 30, 2),
    ];

    // Act
    let (next, waiting) = batch(claims);

    // Assert
    assert_eq!(named(&next), [("beta", 3), ("acme", 2)]);
    assert_eq!(named(&waiting), [("acme", 1)]);
}
