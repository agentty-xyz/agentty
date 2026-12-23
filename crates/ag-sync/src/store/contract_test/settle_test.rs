//! Claims to settle: an account whose own claim has been stale for a day
//! starts no other work in the project, in whichever way it would, while every
//! call that settles the claim passes.

use ag_sync_types::block::{Request, WaitInput};
use ag_sync_types::human_input::{Level, Topic, When};
use ag_sync_types::limit::{UNSETTLED_CLAIM_MS, UNSETTLED_CLAIMS_LISTED};
use ag_sync_types::model::TaskLink;

use super::claim_worker_test::report_workers;
use super::human_input_test::{forecast, record, set};
use super::support_test::{
    TestResult, at, claim, create_tasks, hold_first_task, key, new_task, seed, seed_repository,
    start,
};
use crate::body::UnsettledClaims;
use crate::clock::test_support::TEST_NOW_MS;
use crate::domain::account::Account;
use crate::domain::claim::{ClaimRequest, HeldChange, Note};
use crate::domain::refusal::{Refusal, SyncError};
use crate::domain::secret::SecretHash;
use crate::domain::task::Finish;
use crate::service::test_support::{STALE_AFTER_MS, hubot, octocat};
use crate::store::{NewTask, Releaser, Store};

/// The offset at which a claim taken at the start has to be settled: a day
/// after it reads as stale.
const DUE_MS: u64 = STALE_AFTER_MS + 1 + UNSETTLED_CLAIM_MS;

/// Returns `account`'s request for a claim `claim_id` at `offset_ms`.
fn asks(account: Account, claim_id: &str, offset_ms: u64) -> TestResult<ClaimRequest> {
    claim(account, claim_id, at(offset_ms), false)
}

/// Returns the claims a refusal names and whether it refused a creation.
fn named<Value>(outcome: &Result<Value, SyncError>) -> Option<(&UnsettledClaims, bool)> {
    match outcome {
        Err(SyncError::Refused(Refusal::UnsettledClaims { claims, creating })) => {
            Some((claims.as_ref(), *creating))
        }
        _ => None,
    }
}

/// Returns the numbers of the tasks a refusal names, how many more it counts,
/// and whether it refused a creation.
fn refused<Value>(outcome: &Result<Value, SyncError>) -> Option<(Vec<u64>, usize, bool)> {
    let (unsettled, creating) = named(outcome)?;
    let numbers = unsettled
        .claims
        .iter()
        .map(|claim| claim.task.number)
        .collect();

    Some((numbers, unsettled.more, creating))
}

/// Creates the task `title` that `octocat` claims with `claim_id` at
/// `offset_ms`.
fn claiming(title: &str, claim_id: &str, offset_ms: u64) -> TestResult<NewTask> {
    Ok(NewTask {
        claim: Some(asks(octocat(), claim_id, offset_ms)?),
        staleness: at(offset_ms),
        ..new_task(title)?
    })
}

/// Blocks task `number` on something outside.
async fn block(store: &dyn Store, number: u64) -> TestResult {
    let request = Request::new(
        Some("The vendor answers"),
        None,
        &WaitInput::default(),
        TEST_NOW_MS,
    )
    .map_err(Refusal::Invalid)?;
    store
        .set_task_blocked(&key()?, number, request, &octocat(), None, TEST_NOW_MS)
        .await?;

    Ok(())
}

pub(crate) async fn an_own_claim_stale_for_a_day_refuses_a_new_claim_and_writes_nothing(
    store: &dyn Store,
) -> TestResult {
    // Arrange
    hold_first_task(store).await?;
    let before = store.changes(&key()?, 0, 100).await?;

    // Act
    let claimed = store
        .claim_task(&key()?, 2, asks(octocat(), "clm_2", DUE_MS)?)
        .await;
    let created = store
        .create_task(&key()?, claiming("Three", "clm_3", DUE_MS)?)
        .await;
    let after = store.changes(&key()?, 0, 100).await?;
    let second = store.task(&key()?, 2, None).await?;
    let third = store.task(&key()?, 3, None).await;
    let unclaimed = store.create_task(&key()?, new_task("Three")?).await?;
    let in_time = store
        .claim_task(&key()?, 2, asks(octocat(), "clm_2", DUE_MS - 1)?)
        .await?;

    // Assert
    assert_eq!(refused(&claimed), Some((vec![1], 0, false)));
    assert_eq!(refused(&created), Some((vec![1], 0, true)));
    assert_eq!(after, before);
    assert_eq!(second.entry.hold, None);
    assert!(matches!(
        third,
        Err(SyncError::Refused(Refusal::TaskNotFound(3)))
    ));
    assert_eq!(unclaimed.value.task.number, 3);
    assert!(in_time.entry.hold.is_some());

    Ok(())
}

pub(crate) async fn the_claims_to_settle_carry_the_latest_link_and_are_capped(
    store: &dyn Store,
) -> TestResult {
    // Arrange: one claim more than a refusal names, the last one the longest
    // quiet and linked, and one free task.
    seed(store).await?;
    let link = |target: &str| TaskLink {
        label: None,
        target: target.to_owned(),
    };
    let total = u64::try_from(UNSETTLED_CLAIMS_LISTED).unwrap_or(u64::MAX) + 1;
    for number in 1..=total {
        store
            .create_task(
                &key()?,
                NewTask {
                    links: if number == total {
                        vec![link("feature/first"), link("feature/latest")]
                    } else {
                        Vec::new()
                    },
                    ..claiming(
                        &format!("Held {number}"),
                        &format!("clm_{number}"),
                        total - number,
                    )?
                },
            )
            .await?;
    }
    create_tasks(store, &["Free"]).await?;

    // Act
    let outcome = store
        .claim_task(
            &key()?,
            total + 1,
            asks(octocat(), "clm_f", DUE_MS + total)?,
        )
        .await;

    // Assert
    let expected: Vec<u64> = (2..=total).rev().collect();
    assert_eq!(refused(&outcome), Some((expected, 1, false)));
    let latest = named(&outcome)
        .and_then(|(unsettled, _)| unsettled.claims.first())
        .and_then(|claim| claim.task.link.clone());
    assert_eq!(latest, Some(link("feature/latest")));

    Ok(())
}

pub(crate) async fn settling_calls_pass_and_let_the_account_claim_again(
    store: &dyn Store,
) -> TestResult {
    // Arrange: five abandoned claims, the fifth of a task that a person's
    // answer gates since it was claimed.
    seed(store).await?;
    for number in 1..=5 {
        store
            .create_task(
                &key()?,
                claiming(&format!("Held {number}"), &format!("clm_{number}"), 0)?,
            )
            .await?;
    }
    create_tasks(store, &["Free"]).await?;
    let gate = forecast(Level::Required, When::BeforeStart, "pick the policy");
    set(store, 5, (None, gate), 1).await?;
    let now_ms = TEST_NOW_MS + DUE_MS;
    let next = || asks(octocat(), "clm_next", DUE_MS);

    // Act
    let gated = store
        .claim_task(&key()?, 5, claim(octocat(), "clm_g", at(DUE_MS), true)?)
        .await;
    let all = store.claim_task(&key()?, 6, next()?).await;
    for number in 1..=3 {
        store
            .claim_task(
                &key()?,
                number,
                claim(octocat(), &format!("clm_t{number}"), at(DUE_MS), true)?,
            )
            .await?;
    }
    store
        .finish_task(
            &key()?,
            1,
            SecretHash::of("clm_t1"),
            &octocat(),
            Finish::new("Done", None)?,
            now_ms,
        )
        .await?;
    store
        .release_task(
            &key()?,
            2,
            Releaser::Holder {
                note: Some("Half of it is on the branch".to_owned()),
                proof: SecretHash::of("clm_t2"),
            },
            &octocat(),
            now_ms,
        )
        .await?;
    store
        .add_note(
            &key()?,
            3,
            SecretHash::of("clm_t3"),
            &octocat(),
            Note {
                held: HeldChange::Until(now_ms + 1),
                text: "Waits for its review".to_owned(),
            },
            now_ms,
        )
        .await?;
    block(store, 4).await?;
    let one_left = store.claim_task(&key()?, 6, next()?).await;
    record(store, 5, "Retry three times", DUE_MS).await?;
    let answered = store.claim_task(&key()?, 6, next()?).await;
    store
        .claim_task(&key()?, 5, claim(octocat(), "clm_g", at(DUE_MS), true)?)
        .await?;
    let settled = store.claim_task(&key()?, 6, next()?).await?;

    // Assert
    assert!(matches!(
        gated,
        Err(SyncError::Refused(Refusal::HumanInputRequired(_)))
    ));
    assert_eq!(refused(&all), Some((vec![1, 2, 3, 4, 5], 0, false)));
    let awaits = |outcome| -> Vec<bool> {
        named(outcome).map_or_default(|(unsettled, _)| {
            unsettled
                .claims
                .iter()
                .map(|claim| claim.awaits_input)
                .collect()
        })
    };
    assert_eq!(awaits(&all), [false, false, false, false, true]);
    assert_eq!(refused(&one_left), Some((vec![5], 0, false)));
    assert_eq!(awaits(&answered), [false]);
    assert!(settled.entry.hold.is_some());

    Ok(())
}

pub(crate) async fn a_held_a_blocked_and_another_accounts_claim_never_refuse(
    store: &dyn Store,
) -> TestResult {
    // Arrange: #1 is held until the claim, #2 is blocked, and #3 is another
    // account's.
    seed(store).await?;
    create_tasks(store, &["One", "Two", "Three", "Four"]).await?;
    for (account, claim_id, number) in [
        (octocat(), "clm_1", 1),
        (octocat(), "clm_2", 2),
        (hubot(), "clm_3", 3),
    ] {
        store
            .claim_task(&key()?, number, asks(account, claim_id, 0)?)
            .await?;
    }
    store
        .add_note(
            &key()?,
            1,
            SecretHash::of("clm_1"),
            &octocat(),
            Note {
                held: HeldChange::Until(TEST_NOW_MS + DUE_MS),
                text: "Waits for its review".to_owned(),
            },
            TEST_NOW_MS,
        )
        .await?;
    block(store, 2).await?;

    // Act
    let after_a_day = store
        .claim_task(
            &key()?,
            4,
            asks(octocat(), "clm_late", DUE_MS + UNSETTLED_CLAIM_MS)?,
        )
        .await;
    let claimed = store
        .claim_task(
            &key()?,
            4,
            asks(octocat(), "clm_4", DUE_MS + UNSETTLED_CLAIM_MS - 1)?,
        )
        .await?;

    // Assert
    assert_eq!(
        refused(&after_a_day),
        Some((vec![1], 0, false)),
        "the held-until date itself starts the day"
    );
    assert!(claimed.entry.hold.is_some());

    Ok(())
}

pub(crate) async fn a_claim_counts_only_for_its_own_worker(store: &dyn Store) -> TestResult {
    // Arrange: #1 is held for no worker and #2 for `Studio`.
    seed(store).await?;
    create_tasks(store, &["One", "Two", "Three", "Four"]).await?;
    report_workers(store).await?;
    store
        .claim_task(&key()?, 1, asks(octocat(), "clm_1", 0)?)
        .await?;
    store
        .claim_task(
            &key()?,
            2,
            asks(octocat(), "clm_2", 0)?.for_worker(Some("Studio")),
        )
        .await?;
    let next = |worker| -> TestResult<ClaimRequest> {
        Ok(asks(octocat(), "clm_3", DUE_MS)?.for_worker(worker))
    };

    // Act
    let without = store.claim_task(&key()?, 3, next(None)?).await;
    let same = store.claim_task(&key()?, 3, next(Some("studio"))?).await;
    let other = store.claim_task(&key()?, 3, next(Some("laptop"))?).await?;

    // Assert
    assert_eq!(refused(&without), Some((vec![1], 0, false)));
    assert_eq!(refused(&same), Some((vec![2], 0, false)));
    assert_eq!(
        other.entry.hold.and_then(|hold| hold.worker).as_deref(),
        Some("laptop")
    );

    Ok(())
}

pub(crate) async fn taking_over_another_accounts_claim_is_checked_and_a_start_of_work_is_not(
    store: &dyn Store,
) -> TestResult {
    // Arrange: `octocat` left #1 and `hubot` left #2, which the project's
    // decision allows to take over.
    seed_repository(store, "Fix the oven reconnect").await?;
    create_tasks(store, &["One", "Two"]).await?;
    for (account, claim_id, number) in [(octocat(), "clm_1", 1), (hubot(), "clm_2", 2)] {
        store
            .claim_task(&key()?, number, asks(account, claim_id, 0)?)
            .await?;
    }
    store
        .set_decision(
            &key()?,
            (Topic::Takeover, "Agents may take over"),
            &octocat(),
            5,
        )
        .await?;

    // Act
    let taken = store
        .claim_task(&key()?, 2, claim(octocat(), "clm_t", at(DUE_MS), true)?)
        .await;
    let started = store
        .start_work(
            &key()?,
            start(&octocat(), "clm_s", "Fix the oven reconnect", at(DUE_MS))?,
        )
        .await?;

    // Assert
    assert_eq!(refused(&taken), Some((vec![1], 0, false)));
    assert!(started.created);

    Ok(())
}
