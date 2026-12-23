use ag_sync_types::limit::UNSETTLED_CLAIM_MS;
use ag_sync_types::model::{Blocked, Wait};

use crate::clock::test_support::TEST_NOW_MS;
use crate::domain::account::Account;
use crate::domain::claim::{ClaimRequest, check_settled, unsettled};
use crate::domain::refusal::Refusal;
use crate::domain::secret::SecretHash;
use crate::domain::task::TaskEntry;
use crate::domain::task::test_support::{held, held_by_worker, now, open_task, unheld};
use crate::service::test_support::{STALE_AFTER_MS, hubot, octocat};

/// The latest activity of a claim that has to be settled now.
const ABANDONED_AT_MS: u64 = TEST_NOW_MS - STALE_AFTER_MS - 1 - UNSETTLED_CLAIM_MS;

/// Returns task `number` abandoned by `account`.
fn abandoned(number: u64, account: Account) -> TaskEntry {
    held(open_task(number, "Abandoned"), account, ABANDONED_AT_MS)
}

/// Returns the numbers of the claims `octocat` settles among `entries` before
/// a claim for `worker`.
fn numbers(entries: &[TaskEntry], worker: Option<&str>) -> Vec<u64> {
    unsettled(entries, octocat().github_id, worker, now())
        .map_or_default(|found| found.claims.iter().map(|claim| claim.task.number).collect())
}

#[test]
fn a_claim_counts_from_a_day_after_it_went_stale() {
    // Arrange
    let just_due = abandoned(1, octocat());
    let not_yet = held(open_task(2, "Later"), octocat(), ABANDONED_AT_MS + 1);
    let mut marked = abandoned(3, octocat());
    let mut mark_passed = abandoned(4, octocat());
    if let (Some(marked), Some(passed)) = (&mut marked.hold, &mut mark_passed.hold) {
        marked.held_until_ms = Some(TEST_NOW_MS - UNSETTLED_CLAIM_MS + 1);
        passed.held_until_ms = Some(TEST_NOW_MS - UNSETTLED_CLAIM_MS);
    }

    // Act
    let found = numbers(&[just_due, not_yet, marked, mark_passed], None);

    // Assert
    assert_eq!(found, [1, 4]);
}

#[test]
fn only_the_accounts_own_unblocked_claims_of_the_same_worker_count() {
    // Arrange
    let mut blocked = abandoned(3, octocat());
    blocked.task.blocked = Some(Blocked {
        check_at_ms: None,
        reason: "The vendor answers".to_owned(),
        since_ms: 1,
        waits_on: Wait::Outside,
    });
    let entries = [
        abandoned(1, octocat()),
        abandoned(2, hubot()),
        blocked,
        held_by_worker(open_task(4, "Four"), octocat(), "Studio", ABANDONED_AT_MS),
        unheld(open_task(5, "Free")),
    ];

    // Act
    let by_worker = [None, Some("studio"), Some("laptop")].map(|worker| numbers(&entries, worker));

    // Assert
    assert_eq!(by_worker, [vec![1], vec![4], vec![]]);
}

#[test]
fn only_a_takeover_of_an_own_claim_passes_while_claims_wait_to_be_settled() -> Result<(), Refusal> {
    // Arrange
    let entries = [abandoned(1, octocat()), abandoned(2, hubot())];
    let request = ClaimRequest::new(octocat(), SecretHash::of("clm_new"), None, now(), true)?;
    let refuses =
        |claiming: Option<&TaskEntry>| match check_settled(&entries, &request, claiming, None) {
            Err(Refusal::UnsettledClaims { claims, creating }) => {
                Some((claims.claims.len(), creating))
            }
            _ => None,
        };

    // Act
    let own = refuses(entries.first());
    let another_accounts = refuses(entries.last());
    let unclaimed = refuses(Some(&unheld(open_task(3, "Free"))));
    let new = refuses(None);
    let settled = check_settled(&[], &request, None, None);

    // Assert
    assert_eq!(own, None);
    assert_eq!(another_accounts, Some((1, false)));
    assert_eq!(unclaimed, Some((1, false)));
    assert_eq!(new, Some((1, true)));
    assert_eq!(settled, Ok(()));

    Ok(())
}
