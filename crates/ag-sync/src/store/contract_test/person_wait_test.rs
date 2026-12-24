//! The blocks that wait on a member: read for the member they wait on and for
//! the account that set them, and, like every block with a check date, silent
//! in the board's health until the date passes.

use ag_sync_types::block::Request;
use ag_sync_types::model::Wait;

use super::invitation_test::{admit, as_member};
use super::support_test::{STRANGER, TestResult, admin, at, cancellation, create_tasks, key, seed};
use crate::clock::test_support::TEST_NOW_MS;
use crate::domain::account::Account;
use crate::domain::refusal::{Refusal, SyncError};
use crate::domain::wait::{AccountWaits, PersonWait, PersonWaits};
use crate::health;
use crate::service::ParallelWork;
use crate::service::test_support::{hubot, octocat};
use crate::store::Store;

/// The GitHub identifier of the third member of the scenarios.
const THIRD: u64 = 88;

/// Returns the third member's account.
fn third() -> Account {
    Account {
        github_id: THIRD,
        github_login: "monalisa".to_owned(),
    }
}

/// Returns the wait on `member`.
fn on(member: Account) -> Wait {
    Wait::Person {
        github_id: member.github_id,
        github_login: member.github_login,
    }
}

/// Blocks task `number` as `actor` on `waits_on` until `check_at_ms`, at
/// [`TEST_NOW_MS`].
async fn block(
    store: &dyn Store,
    number: u64,
    actor: &Account,
    waits_on: Wait,
    check_at_ms: Option<u64>,
) -> TestResult {
    let request = Request::Block {
        check_at_ms,
        reason: format!("reason {number}"),
        wait: waits_on,
    };
    store
        .set_task_blocked(&key()?, number, request, actor, None, TEST_NOW_MS)
        .await?;

    Ok(())
}

/// Returns the numbers of the tasks of `waits`, in their order, with how many
/// more there are.
fn numbers(waits: &PersonWaits) -> (Vec<u64>, usize) {
    (
        waits.waits.iter().map(|wait| wait.task).collect(),
        waits.more,
    )
}

pub(crate) async fn the_waits_of_an_account_are_those_on_it_and_those_it_set_for_others(
    store: &dyn Store,
) -> TestResult {
    // Arrange: #6 waits on no member, #7 is closed, and `hubot` blocked #8
    // last.
    seed(store).await?;
    admit(store, &[STRANGER, THIRD], 1).await?;
    create_tasks(
        store,
        &[
            "One", "Two", "Three", "Four", "Five", "Six", "Seven", "Eight",
        ],
    )
    .await?;
    let empty = store.account_waits(&key()?, "octocat", 10).await?;
    block(store, 1, &octocat(), on(hubot()), Some(300)).await?;
    block(store, 2, &hubot(), on(octocat()), Some(200)).await?;
    block(store, 3, &hubot(), on(octocat()), Some(100)).await?;
    block(store, 4, &octocat(), on(octocat()), Some(200)).await?;
    block(store, 5, &hubot(), on(third()), Some(400)).await?;
    block(store, 6, &octocat(), Wait::Outside, Some(50)).await?;
    block(store, 7, &hubot(), on(octocat()), Some(50)).await?;
    block(store, 8, &octocat(), on(third()), Some(500)).await?;
    block(store, 8, &hubot(), on(third()), Some(600)).await?;
    store
        .cancel_task(&key()?, 7, &cancellation(), &admin(), TEST_NOW_MS)
        .await?;

    // Act
    let owner = store.account_waits(&key()?, "OctoCat", 10).await?;
    let cut = store.account_waits(&key()?, "octocat", 1).await?;
    let other = store
        .account_waits(&as_member(STRANGER)?, "hubot", 10)
        .await?;
    let third = store
        .account_waits(&as_member(THIRD)?, "monalisa", 10)
        .await?;
    let outsider = store.account_waits(&as_member(77)?, "ghost", 10).await;

    // Assert
    assert_eq!(empty, AccountWaits::default());
    assert_eq!(
        numbers(&owner.on_account),
        (vec![3, 2, 4], 0),
        "the earliest check date first, then by number"
    );
    assert_eq!(numbers(&owner.on_others), (vec![1], 0));
    let blocked = store.task(&key()?, 3, None).await?.entry.task.blocked;
    assert_eq!(
        owner.on_account.waits.first().cloned(),
        blocked.map(|blocked| PersonWait {
            blocked,
            blocked_by: "hubot".to_owned(),
            task: 3,
        })
    );
    assert_eq!(numbers(&cut.on_account), (vec![3], 2));
    assert_eq!(numbers(&cut.on_others), (vec![1], 0));
    assert_eq!(numbers(&other.on_account), (vec![1], 0));
    assert_eq!(numbers(&other.on_others), (vec![3, 2, 5, 8], 0));
    assert_eq!(numbers(&third.on_account), (vec![5, 8], 0));
    assert_eq!(numbers(&third.on_others), (Vec::new(), 0));
    assert!(
        matches!(outsider, Err(SyncError::Refused(Refusal::ProjectNotFound))),
        "an account outside the project finds none"
    );

    Ok(())
}

/// Returns the age of the oldest block in the health of the project, read
/// `offset_ms` after [`TEST_NOW_MS`].
async fn oldest_block_age_ms(store: &dyn Store, offset_ms: u64) -> TestResult<Option<u64>> {
    let overview = store.overview(&key()?, 0, 0, at(offset_ms)).await?;

    Ok(health::of(&overview, at(offset_ms), &ParallelWork::Unread, &[], 0).oldest_block_age_ms)
}

pub(crate) async fn a_block_put_off_ages_only_from_its_check_date_in_the_board_health(
    store: &dyn Store,
) -> TestResult {
    // Arrange
    seed(store).await?;
    create_tasks(store, &["Review", "Vendor"]).await?;
    let check_at_ms = TEST_NOW_MS + 100;
    block(store, 1, &octocat(), on(octocat()), Some(check_at_ms)).await?;

    // Act
    let ahead = oldest_block_age_ms(store, 99).await?;
    let due = oldest_block_age_ms(store, 100).await?;
    let past = oldest_block_age_ms(store, 130).await?;
    block(store, 2, &octocat(), Wait::Outside, None).await?;
    let dateless = oldest_block_age_ms(store, 130).await?;

    // Assert
    assert_eq!(ahead, None, "a check date still ahead puts the block off");
    assert_eq!(due, Some(0));
    assert_eq!(past, Some(30));
    assert_eq!(
        dateless,
        Some(130),
        "a block without one ages from its start"
    );

    Ok(())
}
