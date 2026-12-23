//! The other claims of an account: what the read after a claim, a finish, or
//! a release finds, and in which order.

use super::claim_worker_test::report_workers;
use super::invitation_test::as_member;
use super::support_test::{TestResult, at, create_tasks, key, seed};
use crate::clock::test_support::TEST_NOW_MS;
use crate::domain::account::Account;
use crate::domain::claim::{ClaimRequest, OtherClaims};
use crate::domain::refusal::{Refusal, SyncError};
use crate::domain::secret::SecretHash;
use crate::domain::task::Finish;
use crate::service::test_support::{STALE_AFTER_MS, hubot, octocat};
use crate::store::{Releaser, Store};

/// Claims task `number` for a session of `account` labeled `session` at
/// `offset_ms`, with the claim `clm_<number>`.
async fn hold(
    store: &dyn Store,
    account: Account,
    number: u64,
    (session, worker): (Option<&str>, Option<&str>),
    offset_ms: u64,
) -> TestResult {
    let request = ClaimRequest::new(
        account,
        SecretHash::of(&format!("clm_{number}")),
        session,
        at(offset_ms),
        false,
    )?
    .for_worker(worker);
    store.claim_task(&key()?, number, request).await?;

    Ok(())
}

/// Returns the numbers `others` lists and how many more it counts.
fn numbers(others: &OtherClaims) -> (Vec<u64>, usize) {
    (
        others.claims.iter().map(|task| task.number).collect(),
        others.more,
    )
}

pub(crate) async fn the_other_claims_follow_the_label_of_the_task_just_handled(
    store: &dyn Store,
) -> TestResult {
    // Arrange: `api` holds #1, #3 and #6, `web` holds #2 and #4, which is
    // stale at the read, and another account holds #5.
    let late = STALE_AFTER_MS + 1;
    seed(store).await?;
    create_tasks(
        store,
        &["One", "Two", "Three", "Four", "Five", "Six", "Seven"],
    )
    .await?;
    hold(store, octocat(), 4, (Some("web"), None), 0).await?;
    hold(store, octocat(), 1, (Some("api"), None), late).await?;
    hold(store, octocat(), 2, (Some("web"), None), late).await?;
    hold(store, octocat(), 3, (Some("api"), None), late).await?;
    hold(store, hubot(), 5, (Some("api"), None), late).await?;
    hold(store, octocat(), 6, (Some("api"), None), late).await?;

    // Act
    let claimed = store.other_claims(&key()?, 1, at(late), 10).await?;
    store
        .finish_task(
            &key()?,
            1,
            SecretHash::of("clm_1"),
            &octocat(),
            Finish::new("Done", None)?,
            TEST_NOW_MS + late,
        )
        .await?;
    let finished = store.other_claims(&key()?, 1, at(late), 2).await?;
    store
        .release_task(
            &key()?,
            2,
            Releaser::Holder {
                note: None,
                proof: SecretHash::of("clm_2"),
            },
            &octocat(),
            TEST_NOW_MS + late,
        )
        .await?;
    let released = store.other_claims(&key()?, 2, at(late), 10).await?;
    let unhandled = store.other_claims(&key()?, 7, at(late), 10).await?;

    // Assert
    assert_eq!(numbers(&claimed), (vec![3, 6, 4, 2], 0));
    assert_eq!(numbers(&finished), (vec![3, 6], 2));
    assert_eq!(numbers(&released), (vec![4, 3, 6], 0));
    assert_eq!(numbers(&unhandled), (vec![4, 3, 6], 0));

    Ok(())
}

pub(crate) async fn the_other_claims_name_their_holder_and_are_a_members_alone(
    store: &dyn Store,
) -> TestResult {
    // Arrange
    seed(store).await?;
    report_workers(store).await?;
    create_tasks(store, &["One", "Two"]).await?;
    hold(store, octocat(), 1, (None, None), 0).await?;
    hold(store, octocat(), 2, (Some("web"), Some("Studio")), 0).await?;

    // Act
    let others = store.other_claims(&key()?, 1, at(0), 10).await?;
    let outsider = store.other_claims(&as_member(77)?, 1, at(0), 10).await;

    // Assert
    let holder = others
        .claims
        .first()
        .and_then(|task| task.holder.as_ref())
        .map(|holder| {
            (
                holder.session.as_deref(),
                holder.worker.as_deref(),
                holder.last_activity_at_ms,
            )
        });
    assert_eq!(numbers(&others), (vec![2], 0));
    assert_eq!(holder, Some((Some("web"), Some("Studio"), TEST_NOW_MS)));
    assert!(matches!(
        outsider,
        Err(SyncError::Refused(Refusal::ProjectNotFound))
    ));

    Ok(())
}
