//! When a task and a milestone were first claimed, which every store reads
//! from the log of `task_claimed` events and stores nowhere.

use super::support_test::{
    TestResult, at, claim, create_tasks, key, new_milestone, new_task_in, seed,
};
use crate::clock::test_support::TEST_NOW_MS;
use crate::domain::secret::SecretHash;
use crate::domain::task::Finish;
use crate::service::test_support::{hubot, octocat};
use crate::store::{MilestoneLimits, Releaser, Store};

pub(crate) async fn a_task_and_its_milestone_read_the_first_claim_from_the_log(
    store: &dyn Store,
) -> TestResult {
    // Arrange
    seed(store).await?;
    create_tasks(store, &["One", "Two"]).await?;
    let before = store.task(&key()?, 1, None).await?;
    let before_milestone = store
        .milestone(&key()?, 1, MilestoneLimits::ANSWER, at(0))
        .await?;

    // Act
    store
        .claim_task(&key()?, 1, claim(octocat(), "clm_1", at(5_000), false)?)
        .await?;
    store
        .release_task(
            &key()?,
            1,
            Releaser::Holder {
                note: None,
                proof: SecretHash::of("clm_1"),
            },
            &octocat(),
            TEST_NOW_MS + 6_000,
        )
        .await?;
    store
        .claim_task(&key()?, 1, claim(hubot(), "clm_2", at(9_000), false)?)
        .await?;
    store
        .claim_task(&key()?, 2, claim(octocat(), "clm_3", at(7_000), false)?)
        .await?;
    store
        .finish_task(
            &key()?,
            1,
            SecretHash::of("clm_2"),
            &hubot(),
            Finish::new("Done", None)?,
            TEST_NOW_MS + 20_000,
        )
        .await?;
    let first = store.task(&key()?, 1, None).await?;
    let second = store.task(&key()?, 2, None).await?;
    let milestone = store
        .milestone(&key()?, 1, MilestoneLimits::ANSWER, at(30_000))
        .await?;
    let summaries: Vec<_> = milestone
        .tasks
        .iter()
        .map(|entry| entry.to_summary(at(30_000)))
        .collect();

    // Assert
    assert_eq!(before.entry.task.first_claimed_at_ms, None);
    assert_eq!(before_milestone.entry.milestone.first_claimed_at_ms, None);
    assert_eq!(
        first.entry.task.first_claimed_at_ms,
        Some(TEST_NOW_MS + 5_000)
    );
    assert_eq!(first.entry.task.closed_at_ms, Some(TEST_NOW_MS + 20_000));
    assert_eq!(
        second.entry.task.first_claimed_at_ms,
        Some(TEST_NOW_MS + 7_000)
    );
    assert_eq!(
        milestone.entry.milestone.first_claimed_at_ms,
        Some(TEST_NOW_MS + 5_000)
    );
    assert_eq!(
        summaries
            .iter()
            .map(|task| (task.number, task.first_claimed_at_ms, task.closed_at_ms))
            .collect::<Vec<_>>(),
        [
            (2, Some(TEST_NOW_MS + 7_000), None),
            (1, Some(TEST_NOW_MS + 5_000), Some(TEST_NOW_MS + 20_000)),
        ]
    );

    Ok(())
}

pub(crate) async fn a_milestone_follows_its_tasks_when_one_is_filed_elsewhere(
    store: &dyn Store,
) -> TestResult {
    // Arrange
    seed(store).await?;
    store
        .create_milestone(&key()?, new_milestone("Sync")?)
        .await?;
    store.create_task(&key()?, new_task_in("Early", 1)?).await?;
    store.create_task(&key()?, new_task_in("Late", 1)?).await?;
    store
        .claim_task(&key()?, 1, claim(octocat(), "clm_1", at(2_000), false)?)
        .await?;
    store
        .claim_task(&key()?, 2, claim(octocat(), "clm_2", at(8_000), false)?)
        .await?;

    // Act
    store
        .set_task_milestone(&key()?, 1, 2, &octocat(), TEST_NOW_MS + 9_000)
        .await?;
    let ship = store
        .milestone(&key()?, 1, MilestoneLimits::ANSWER, at(10_000))
        .await?;
    let sync = store
        .milestone(&key()?, 2, MilestoneLimits::ANSWER, at(10_000))
        .await?;

    // Assert
    assert_eq!(
        ship.entry.milestone.first_claimed_at_ms,
        Some(TEST_NOW_MS + 8_000)
    );
    assert_eq!(
        sync.entry.milestone.first_claimed_at_ms,
        Some(TEST_NOW_MS + 2_000)
    );

    Ok(())
}

pub(crate) async fn a_task_read_by_its_earliest_claim_not_its_latest_entry_in_the_log(
    store: &dyn Store,
) -> TestResult {
    // Arrange
    seed(store).await?;
    create_tasks(store, &["One"]).await?;
    store
        .claim_task(&key()?, 1, claim(octocat(), "clm_1", at(9_000), false)?)
        .await?;
    store
        .release_task(
            &key()?,
            1,
            Releaser::Holder {
                note: None,
                proof: SecretHash::of("clm_1"),
            },
            &octocat(),
            TEST_NOW_MS + 10_000,
        )
        .await?;

    // Act
    store
        .claim_task(&key()?, 1, claim(hubot(), "clm_2", at(3_000), false)?)
        .await?;
    let task = store.task(&key()?, 1, None).await?;
    let milestone = store
        .milestone(&key()?, 1, MilestoneLimits::ANSWER, at(20_000))
        .await?;

    // Assert
    assert_eq!(
        task.entry.task.first_claimed_at_ms,
        Some(TEST_NOW_MS + 3_000)
    );
    assert_eq!(
        milestone.entry.milestone.first_claimed_at_ms,
        Some(TEST_NOW_MS + 3_000)
    );

    Ok(())
}
