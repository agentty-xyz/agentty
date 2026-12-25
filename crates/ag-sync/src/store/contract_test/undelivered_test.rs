//! The notices that never arrived: every kind counts once Sync gave up on it,
//! and the next one of any kind that is sent clears them all.

use super::closure_test::{finish, hold};
use super::invitation_test::as_member;
use super::recorded_decision_test::{approve, rule};
use super::stale_notice_test::{OTHER, seed_other};
use super::support_test::{
    OWNER, TestResult, create_tasks, key, new_milestone, new_task_in, owned, seed,
};
use super::wait_test::{admit_hubot, notice, record};
use crate::clock::test_support::TEST_NOW_MS;
use crate::domain::notice::{DigestKey, NoticeChange, NoticeEnding, NoticeKey, StaleKey};
use crate::domain::refusal::{Refusal, SyncError};
use crate::notice::NoticeOutcome;
use crate::store::Store;

/// The ending of a notice that was sent.
const SENT: NoticeEnding = NoticeEnding::Answered(NoticeOutcome::Sent);

/// A kind of notice a project keeps.
#[derive(Clone, Copy, Debug)]
enum Kind {
    Closure,
    Digest,
    Question,
    Stale,
    Wait,
}

/// Every kind of notice.
const KINDS: [Kind; 5] = [
    Kind::Question,
    Kind::Closure,
    Kind::Stale,
    Kind::Wait,
    Kind::Digest,
];

/// Creates the project [`key`] with a member to wait on, task 1 in M1, and one
/// task in each of M2 and M3. Tasks 2 and 3 are done, so each of the two has a
/// milestone-closed notice pending.
async fn seed_kinds(store: &dyn Store) -> TestResult {
    seed(store).await?;
    admit_hubot(store, &key()?, 1).await?;
    create_tasks(store, &["One"]).await?;
    for milestone in [2, 3] {
        store
            .create_milestone(&key()?, new_milestone(&format!("Milestone {milestone}"))?)
            .await?;
        store
            .create_task(
                &key()?,
                new_task_in(&format!("Task {milestone}"), milestone)?,
            )
            .await?;
        hold(store, milestone).await?;
        finish(store, milestone, 0, None).await?;
    }

    Ok(())
}

/// Ends the next notice of the kind `kind` as `ending`, `offset_ms` after
/// [`TEST_NOW_MS`]: the next pending one of a closed milestone, and for any
/// other kind a new one that `offset_ms` names.
async fn end(store: &dyn Store, kind: Kind, ending: NoticeEnding, offset_ms: u64) -> TestResult {
    let own = key()?;
    let now_ms = TEST_NOW_MS + offset_ms;
    let ended = match kind {
        Kind::Question => {
            let key = NoticeKey {
                task: 1,
                set_at_ms: offset_ms,
            };
            store.insert_notice(&own, key, now_ms, TEST_NOW_MS).await?;
            store.finish_notice(&own, key, ending, now_ms).await?
        }
        Kind::Closure => {
            let due = store.due_closures(now_ms, 1).await?;
            let key = due
                .first()
                .expect("a closed milestone is pending")
                .notice
                .key;
            store.finish_closure(&own, key, ending, now_ms).await?
        }
        Kind::Digest => {
            let key = DigestKey {
                through_seq: approve(store, rule("Prefer SQLite"), offset_ms).await?.seq,
            };
            store
                .insert_decision_digest(&own, key, now_ms, TEST_NOW_MS)
                .await?;
            store
                .change_decision_digest(&own, key, NoticeChange::End(ending), now_ms)
                .await?
        }
        Kind::Stale => {
            let key = StaleKey {
                task: 1,
                quiet_since_ms: offset_ms,
                reminder: false,
            };
            store
                .insert_stale_notice(&own, key, now_ms, TEST_NOW_MS)
                .await?;
            let change = NoticeChange::End(ending);
            let changed = store
                .change_stale_notices(&[(own.project.clone(), key)], change, now_ms)
                .await?;

            changed == 1
        }
        Kind::Wait => {
            let key = notice(1, now_ms);
            record(store, &own, key, TEST_NOW_MS).await?;
            store
                .change_wait_notice(&own, key, NoticeChange::End(ending), now_ms)
                .await?
        }
    };
    assert!(ended, "{kind:?} at {offset_ms}");

    Ok(())
}

/// Returns how many notices of the project [`key`] never arrived.
async fn undelivered(store: &dyn Store) -> TestResult<u64> {
    store.undelivered_notices(&key()?).await
}

pub(crate) async fn a_failed_notice_of_each_kind_counts_and_the_next_sent_one_of_any_kind_clears_them(
    store: &dyn Store,
) -> TestResult {
    // Arrange
    seed_kinds(store).await?;
    let none = undelivered(store).await?;

    // Act
    let mut failed = Vec::new();
    for (kind, offset_ms) in KINDS.into_iter().zip(10_u64..) {
        end(store, kind, NoticeEnding::Failed, offset_ms).await?;
        failed.push(undelivered(store).await?);
    }
    let mut cleared = Vec::new();
    for (kind, offset_ms) in KINDS.into_iter().zip((20_u64..).step_by(2)) {
        end(store, kind, SENT, offset_ms).await?;
        cleared.push(undelivered(store).await?);
        end(store, Kind::Stale, NoticeEnding::Failed, offset_ms + 1).await?;
        cleared.push(undelivered(store).await?);
    }

    // Assert
    assert_eq!(none, 0, "a pending notice is not a failure");
    assert_eq!(failed, [1, 2, 3, 4, 5], "each kind counts");
    assert_eq!(
        cleared,
        [0, 1, 0, 1, 0, 1, 0, 1, 0, 1],
        "a sent one of each kind clears what failed before it, and only that"
    );

    Ok(())
}

pub(crate) async fn a_retried_skipped_or_obsolete_notice_neither_counts_nor_clears_a_failed_one(
    store: &dyn Store,
) -> TestResult {
    // Arrange
    seed_kinds(store).await?;
    let retried = NoticeKey {
        task: 1,
        set_at_ms: 1,
    };
    let own = key()?;
    let quiet = [
        NoticeEnding::Answered(NoticeOutcome::NoAddress),
        NoticeEnding::Answered(NoticeOutcome::OptedOut),
        NoticeEnding::Answered(NoticeOutcome::NotEligible),
        NoticeEnding::Answered(NoticeOutcome::Unconfigured),
        NoticeEnding::Obsolete,
    ];

    // Act
    store
        .insert_notice(&own, retried, TEST_NOW_MS, TEST_NOW_MS)
        .await?;
    store
        .reschedule_notice(&own, retried, TEST_NOW_MS + 900, TEST_NOW_MS + 1)
        .await?;
    for (ending, offset_ms) in quiet.into_iter().zip(10_u64..) {
        end(store, Kind::Question, ending, offset_ms).await?;
    }
    let before = undelivered(store).await?;
    end(store, Kind::Question, NoticeEnding::Failed, 20).await?;
    for (ending, offset_ms) in quiet.into_iter().zip(30_u64..) {
        end(store, Kind::Stale, ending, offset_ms).await?;
    }
    let after = undelivered(store).await?;

    // Assert
    assert_eq!(before, 0);
    assert_eq!(after, 1);

    Ok(())
}

pub(crate) async fn undelivered_notices_are_those_of_the_project_a_member_asks_for(
    store: &dyn Store,
) -> TestResult {
    // Arrange: the other project sent one after this project's failed.
    seed_kinds(store).await?;
    seed_other(store).await?;
    end(store, Kind::Question, NoticeEnding::Failed, 10).await?;
    let other = owned(OTHER, OWNER)?;
    let elsewhere = NoticeKey {
        task: 1,
        set_at_ms: 1,
    };
    store
        .insert_notice(&other, elsewhere, TEST_NOW_MS, TEST_NOW_MS)
        .await?;
    store
        .finish_notice(&other, elsewhere, SENT, TEST_NOW_MS + 20)
        .await?;

    // Act
    let own = undelivered(store).await?;
    let others = store.undelivered_notices(&other).await?;
    let stranger = store.undelivered_notices(&as_member(77)?).await;

    // Assert
    assert_eq!((own, others), (1, 0));
    assert!(
        matches!(stranger, Err(SyncError::Refused(Refusal::ProjectNotFound))),
        "an account outside the project finds none"
    );

    Ok(())
}
