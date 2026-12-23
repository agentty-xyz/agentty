//! The work to resume: which tasks an automatic release left unclaimed, what
//! a call with the released claim's id is told, and who claims such a task
//! while other claims wait to be settled.

use ag_sync_types::limit::{CLAIM_RELEASE_MS, CLAIM_WARNING_MS};
use ag_sync_types::model::TaskLink;

use super::support_test::{TestResult, at, cancellation, claim, create_tasks, key, seed};
use crate::clock::test_support::TEST_NOW_MS;
use crate::domain::account::Account;
use crate::domain::automatic_release::{AutomaticRelease, LostClaim, ReleasedTask};
use crate::domain::claim::{Note, ReleaseStep};
use crate::domain::link::LinkChange;
use crate::domain::refusal::{Refusal, SyncError};
use crate::domain::secret::SecretHash;
use crate::service::test_support::{STALE_AFTER_MS, hubot, octocat};
use crate::store::{Releaser, Store};

/// How long after [`TEST_NOW_MS`] a claim taken then is warned of.
const WARNED_MS: u64 = STALE_AFTER_MS + 1 + CLAIM_WARNING_MS;

/// How long after [`TEST_NOW_MS`] a claim taken then is released.
const RELEASED_MS: u64 = STALE_AFTER_MS + 1 + CLAIM_RELEASE_MS;

/// Gives task `number` to `account` with `claim_id`, `offset_ms` after
/// [`TEST_NOW_MS`].
async fn hold(
    store: &dyn Store,
    number: u64,
    (account, claim_id): (Account, &str),
    offset_ms: u64,
) -> TestResult<Option<AutomaticRelease>> {
    let request = claim(account, claim_id, at(offset_ms), false)?;

    Ok(store.claim_task(&key()?, number, request).await?.released)
}

/// Lets Sync warn of the claim of task `number` and release it.
async fn release(store: &dyn Store, number: u64) -> TestResult {
    for (offset_ms, step) in [
        (WARNED_MS, ReleaseStep::Warn),
        (RELEASED_MS, ReleaseStep::Release),
    ] {
        let taken = store
            .advance_claim_release(&key()?, number, at(offset_ms))
            .await?;
        assert_eq!(taken, Some(step));
    }

    Ok(())
}

/// Returns the release of a claim of `octocat` taken at [`TEST_NOW_MS`].
fn released() -> AutomaticRelease {
    AutomaticRelease {
        at_ms: TEST_NOW_MS + RELEASED_MS,
        holder: octocat().github_login,
        quiet_since_ms: TEST_NOW_MS,
    }
}

/// Returns why a note with the claim `clm_1` on task 1 is refused.
async fn lost(store: &dyn Store) -> TestResult<Option<LostClaim>> {
    let noted = store
        .add_note(
            &key()?,
            1,
            SecretHash::of("clm_1"),
            &octocat(),
            Note::new("Still at it"),
            TEST_NOW_MS + RELEASED_MS + 1,
        )
        .await;

    Ok(match noted {
        Err(SyncError::Refused(Refusal::NotYourClaim { lost, number: 1 })) => Some(lost),
        _ => None,
    })
}

pub(crate) async fn only_open_tasks_that_an_automatic_release_left_unclaimed_wait_to_be_resumed(
    store: &dyn Store,
) -> TestResult {
    // Arrange: 1 stays released, 2 is claimed again, 3 is released by its
    // holder, 4 is canceled, 5 is still held, and 6 was never claimed.
    seed(store).await?;
    create_tasks(store, &["One", "Two", "Three", "Four", "Five", "Six"]).await?;
    let nothing_yet = store.released_tasks(&key()?).await?;
    for (number, claim_id) in [(1, "clm_1"), (2, "clm_2"), (3, "clm_3"), (4, "clm_4")] {
        hold(store, number, (octocat(), claim_id), 0).await?;
    }
    for number in [1, 2, 4] {
        release(store, number).await?;
    }
    store
        .release_task(
            &key()?,
            3,
            Releaser::Holder {
                note: Some("Stopped".to_owned()),
                proof: SecretHash::of("clm_3"),
            },
            &octocat(),
            TEST_NOW_MS,
        )
        .await?;
    store
        .cancel_task(
            &key()?,
            4,
            &cancellation(),
            &octocat(),
            TEST_NOW_MS + RELEASED_MS,
        )
        .await?;
    hold(store, 5, (octocat(), "clm_5"), RELEASED_MS).await?;

    let links = ["left-work", "https://github.com/octo/widgets/pull/7"].map(|target| TaskLink {
        label: None,
        target: target.to_owned(),
    });
    let change = LinkChange {
        add: links.to_vec(),
        remove: Vec::new(),
    };
    store
        .change_task_links(&key()?, 1, change, &octocat(), None, TEST_NOW_MS)
        .await?;

    // Act
    let resumed = hold(store, 2, (hubot(), "clm_6"), RELEASED_MS).await?;
    let given_up = hold(store, 3, (hubot(), "clm_7"), RELEASED_MS).await?;
    let waiting = store.released_tasks(&key()?).await?;

    // Assert
    assert!(nothing_yet.is_empty());
    assert_eq!(resumed, Some(released()));
    assert_eq!(given_up, None);
    let left = ReleasedTask {
        link: links.last().cloned(),
        release: released(),
    };
    assert_eq!(waiting, [(1, left)].into());

    Ok(())
}

pub(crate) async fn a_call_with_a_released_claim_is_told_of_the_release_and_records_nothing(
    store: &dyn Store,
) -> TestResult {
    // Arrange
    seed(store).await?;
    create_tasks(store, &["One"]).await?;
    hold(store, 1, (octocat(), "clm_1"), 0).await?;
    release(store, 1).await?;
    let before = store.task(&key()?, 1, None).await?.events.len();

    // Act
    let unclaimed = lost(store).await?;
    let after = store.task(&key()?, 1, None).await?.events.len();
    hold(store, 1, (hubot(), "clm_2"), RELEASED_MS).await?;
    let claimed_since = lost(store).await?;
    store
        .release_task(
            &key()?,
            1,
            Releaser::Holder {
                note: None,
                proof: SecretHash::of("clm_2"),
            },
            &hubot(),
            TEST_NOW_MS + RELEASED_MS,
        )
        .await?;
    let given_up = lost(store).await?;

    // Assert
    assert_eq!(unclaimed, Some(LostClaim::Released(released())));
    assert_eq!(after, before);
    assert_eq!(
        claimed_since,
        Some(LostClaim::ClaimedSince {
            holder: hubot().github_login,
            release: released(),
            session: Some("api".to_owned()),
        })
    );
    assert_eq!(given_up, Some(LostClaim::Other));

    Ok(())
}

pub(crate) async fn the_former_holder_claims_a_released_task_back_while_its_other_claims_are_old(
    store: &dyn Store,
) -> TestResult {
    // Arrange: octocat holds 2, and another account 3, as long as 1 was held.
    seed(store).await?;
    create_tasks(store, &["One", "Two", "Three", "Four"]).await?;
    for (number, holder) in [
        (1, (octocat(), "clm_1")),
        (2, (octocat(), "clm_2")),
        (3, (hubot(), "clm_3")),
    ] {
        hold(store, number, holder, 0).await?;
    }
    release(store, 1).await?;

    // Act
    let by_another = hold(store, 1, (hubot(), "clm_4"), RELEASED_MS).await;
    let other_work = hold(store, 4, (octocat(), "clm_5"), RELEASED_MS).await;
    let back = hold(store, 1, (octocat(), "clm_6"), RELEASED_MS).await?;

    // Assert
    for refused in [by_another, other_work] {
        assert!(
            matches!(
                refused,
                Err(SyncError::Refused(Refusal::UnsettledClaims { .. }))
            ),
            "{refused:?}"
        );
    }
    assert_eq!(back, Some(released()));

    Ok(())
}
