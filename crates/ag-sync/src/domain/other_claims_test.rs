use ag_sync_types::model::TaskState;

use crate::clock::test_support::TEST_NOW_MS;
use crate::domain::claim::OtherClaims;
use crate::domain::task::TaskEntry;
use crate::domain::task::test_support::{held, now, open_task, unheld};
use crate::service::test_support::{STALE_AFTER_MS, hubot, octocat};

/// Returns task `number` that a session of `octocat` labeled `session` holds,
/// quiet for `quiet_ms`.
fn entry(number: u64, session: Option<&str>, quiet_ms: u64) -> TaskEntry {
    let mut entry = held(open_task(number, "Held"), octocat(), TEST_NOW_MS - quiet_ms);
    if let Some(hold) = &mut entry.hold {
        hold.session = session.map(str::to_owned);
    }

    entry
}

/// Returns the claims of `octocat` among `held` once a session labeled
/// `session` handled #1, at most `limit`.
fn others(held: &[TaskEntry], session: Option<&str>, limit: usize) -> (Vec<u64>, usize) {
    let found = OtherClaims::of(held, octocat().github_id, (1, session), now(), limit);

    (
        found.claims.iter().map(|task| task.number).collect(),
        found.more,
    )
}

#[test]
fn the_same_label_comes_first_then_the_stale_then_the_longest_quiet() {
    // Arrange
    let held = [
        entry(1, Some("api"), 9),
        entry(2, Some("web"), 1),
        entry(3, Some("web"), 2),
        entry(4, None, STALE_AFTER_MS + 1),
        entry(5, Some("web"), STALE_AFTER_MS + 2),
        entry(6, Some("api"), 0),
        entry(7, Some("api"), 5),
        entry(8, Some("web"), 2),
    ];

    // Act
    let all = others(&held, Some("api"), 10);
    let cut = others(&held, Some("api"), 3);

    // Assert
    assert_eq!(all, (vec![7, 6, 5, 4, 3, 8, 2], 0));
    assert_eq!(cut, (vec![7, 6, 5], 4));
}

#[test]
fn a_session_without_a_label_shares_none_with_a_claim_without_one() {
    // Arrange
    let held = [entry(2, Some("web"), 5), entry(3, None, 1)];

    // Act
    let found = others(&held, None, 10);

    // Assert
    assert_eq!(found, (vec![2, 3], 0));
}

#[test]
fn only_the_live_claims_of_the_account_count_and_a_held_one_keeps_its_date() {
    // Arrange
    let mut marked = entry(4, Some("web"), STALE_AFTER_MS + 1);
    if let Some(hold) = &mut marked.hold {
        hold.held_until_ms = Some(TEST_NOW_MS + 1);
    }
    let held = [
        held(open_task(2, "Another's"), hubot(), TEST_NOW_MS),
        unheld(open_task(3, "Free")),
        marked,
    ];

    // Act
    let found = OtherClaims::of(&held, octocat().github_id, (1, None), now(), 10);

    // Assert
    let read: Vec<_> = found
        .claims
        .iter()
        .map(|task| {
            (
                task.number,
                task.state,
                task.holder.as_ref().and_then(|holder| holder.held_until_ms),
            )
        })
        .collect();
    assert_eq!(read, [(4, TaskState::InProgress, Some(TEST_NOW_MS + 1))]);
}
