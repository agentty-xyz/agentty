//! What board health reads of the work that was started and is unfinished,
//! derived from what every store reads.

use ag_sync_types::block::{Request as BlockRequest, WaitInput};
use ag_sync_types::edit::Request as EditRequest;
use ag_sync_types::health::{BoardHealth, HealthLevel, Signal};
use ag_sync_types::human_input::{Forecast, Kind, Level, When};
use ag_sync_types::model::MilestoneStatus;
use ag_sync_types::review::{Lens, Schedule};

use super::support_test::{
    TestResult, at, cancellation, claim, create_tasks, key, new_milestone, new_task_in, seed,
};
use crate::clock::test_support::TEST_NOW_MS;
use crate::domain::dependency::DependencyChange;
use crate::domain::refusal::{Refusal, SyncError};
use crate::domain::secret::SecretHash;
use crate::health;
use crate::service::ParallelWork;
use crate::service::test_support::{STALE_AFTER_MS, octocat};
use crate::store::{Releaser, Store};

/// Returns how the board reads `offset_ms` after [`TEST_NOW_MS`].
async fn read(store: &dyn Store, offset_ms: u64) -> TestResult<BoardHealth> {
    let overview = store.overview(&key()?, 0, 0, at(offset_ms)).await?;
    let schedules = store.review_schedules(&key()?).await?;

    Ok(health::of(
        &overview,
        at(offset_ms),
        &ParallelWork::Unread,
        &schedules,
        0,
    ))
}

/// Has `octocat` claim task `number`, `offset_ms` after [`TEST_NOW_MS`].
async fn hold(store: &dyn Store, number: u64, offset_ms: u64) -> TestResult {
    store
        .claim_task(
            &key()?,
            number,
            claim(octocat(), &format!("clm_{number}"), at(offset_ms), false)?,
        )
        .await?;

    Ok(())
}

/// Releases the claim [`hold`] took on task `number`, `offset_ms` after
/// [`TEST_NOW_MS`].
async fn release(store: &dyn Store, number: u64, offset_ms: u64) -> TestResult {
    store
        .release_task(
            &key()?,
            number,
            Releaser::Holder {
                note: None,
                proof: SecretHash::of(&format!("clm_{number}")),
            },
            &octocat(),
            TEST_NOW_MS + offset_ms,
        )
        .await?;

    Ok(())
}

/// Returns the change that adds the dependency on `number`.
fn depending_on(number: u64) -> DependencyChange {
    DependencyChange {
        add: vec![number],
        remove: Vec::new(),
    }
}

pub(crate) async fn a_release_lowers_the_stale_count_and_keeps_the_task_unfinished_at_its_age(
    store: &dyn Store,
) -> TestResult {
    // Arrange
    seed(store).await?;
    create_tasks(store, &["One", "Two"]).await?;
    let quiet_ms = 5_000 + STALE_AFTER_MS + 1;
    let untouched = read(store, 0).await?;
    hold(store, 1, 5_000).await?;

    // Act
    let held = read(store, 6_000).await?;
    let stale = read(store, quiet_ms).await?;
    release(store, 1, quiet_ms).await?;
    let released = read(store, quiet_ms).await?;

    // Assert
    assert_eq!(untouched.started_tasks, 0);
    assert_eq!(untouched.oldest_started_task_age_ms, None);
    assert_eq!(untouched.started_milestones, 0);
    assert_eq!(untouched.oldest_started_milestone_age_ms, None);
    assert_eq!(held.started_tasks, 1);
    assert_eq!(held.oldest_started_task_age_ms, Some(1_000));
    assert_eq!(held.unheld_started_tasks, 0);
    assert_eq!(held.level, HealthLevel::Ok);
    assert_eq!((stale.stale_claims, stale.unheld_started_tasks), (1, 0));
    assert_eq!(
        (released.stale_claims, released.unheld_started_tasks),
        (0, 1)
    );
    for health in [&stale, &released] {
        assert_eq!(health.started_tasks, 1);
        assert_eq!(health.oldest_started_task_age_ms, Some(STALE_AFTER_MS + 1));
        assert_eq!(health.started_milestones, 1);
        assert_eq!(
            health.oldest_started_milestone_age_ms,
            Some(STALE_AFTER_MS + 1)
        );
    }
    assert_eq!(
        released.raised(),
        [(Signal::UnheldTasks, HealthLevel::Watch)]
    );

    Ok(())
}

pub(crate) async fn a_released_task_that_waits_is_unfinished_and_raises_no_signal(
    store: &dyn Store,
) -> TestResult {
    // Arrange: every task is claimed and released, then one is blocked, one
    // depends on an open task, one depends on a canceled one, one is under a
    // milestone that waits, and one needs an answer first.
    seed(store).await?;
    store
        .create_milestone(&key()?, new_milestone("Later")?)
        .await?;
    create_tasks(
        store,
        &["Blocked", "Waits", "Broken", "Asks", "Open", "Gone"],
    )
    .await?;
    store
        .create_task(&key()?, new_task_in("In a waiting milestone", 2)?)
        .await?;
    for number in [1, 2, 3, 4, 7] {
        hold(store, number, 0).await?;
        release(store, number, 1).await?;
    }
    let free = read(store, 2).await?;

    // Act
    let block = BlockRequest::new(Some("the vendor"), None, &WaitInput::default(), TEST_NOW_MS)
        .map_err(Refusal::Invalid)?;
    store
        .set_task_blocked(&key()?, 1, block, &octocat(), None, TEST_NOW_MS + 2)
        .await?;
    for (number, depends_on) in [(2, 5), (3, 6)] {
        let change = depending_on(depends_on);
        store
            .change_task_dependencies(&key()?, number, change, &octocat(), None, TEST_NOW_MS + 2)
            .await?;
    }
    store
        .change_milestone_dependencies(
            &key()?,
            2,
            depending_on(1),
            &octocat(),
            None,
            TEST_NOW_MS + 2,
        )
        .await?;
    let asks = Forecast {
        kind: Some(Kind::Decision),
        level: Level::Required,
        topic: None,
        what: Some("pick the model".to_owned()),
        when: Some(When::BeforeStart),
    };
    store
        .edit_task(
            &key()?,
            4,
            EditRequest::new(None, None, None, Some(asks), None).map_err(Refusal::Invalid)?,
            &octocat(),
            None,
            TEST_NOW_MS + 2,
        )
        .await?;
    store
        .cancel_task(&key()?, 6, &cancellation(), &octocat(), TEST_NOW_MS + 2)
        .await?;
    let waiting = read(store, 2).await?;

    // Assert
    assert_eq!(free.unheld_started_tasks, 5);
    assert_eq!(free.signal_level(Signal::UnheldTasks), HealthLevel::Act);
    assert_eq!(waiting.started_tasks, 5);
    assert_eq!(waiting.unheld_started_tasks, 0);
    assert_eq!(waiting.raised(), Vec::new());

    Ok(())
}

pub(crate) async fn an_open_milestone_with_no_open_task_counts_unless_it_is_a_schedules_home(
    store: &dyn Store,
) -> TestResult {
    // Arrange: M1 has an open task, M2 only a canceled one, M3 none, M4 is the
    // home of a schedule, and M5 is closed.
    seed(store).await?;
    for title in ["Left over", "Empty", "Reviews", "Closed"] {
        store
            .create_milestone(&key()?, new_milestone(title)?)
            .await?;
    }
    create_tasks(store, &["One"]).await?;
    for title in ["Left", "Kept"] {
        store.create_task(&key()?, new_task_in(title, 2)?).await?;
    }
    hold(store, 2, 3_000).await?;
    store
        .cancel_task(&key()?, 2, &cancellation(), &octocat(), TEST_NOW_MS + 4_000)
        .await?;
    store
        .set_task_milestone(&key()?, 3, 1, &octocat(), TEST_NOW_MS + 5_000)
        .await?;
    store
        .close_milestone(
            &key()?,
            5,
            (MilestoneStatus::Canceled, None),
            &octocat(),
            TEST_NOW_MS + 5_000,
        )
        .await?;
    let schedule = |enabled| Schedule {
        enabled,
        every_days: 14,
        lens: Lens::Security,
        milestone: 4,
        next_due_at_ms: None,
        on_dependency_change: false,
        scope: "Advisories".to_owned(),
        time_box_hours: 4,
    };
    let set = |enabled| async move {
        store
            .set_review_schedule(&key()?, &schedule(enabled), &octocat(), TEST_NOW_MS + 5_000)
            .await?;

        Ok::<(), SyncError>(())
    };

    // Act
    let none_scheduled = read(store, 6_000).await?;
    set(true).await?;
    let scheduled = read(store, 6_000).await?;
    set(false).await?;
    let disabled = read(store, 6_000).await?;

    // Assert
    assert_eq!(none_scheduled.milestones_without_open_tasks, 3);
    assert_eq!(scheduled.milestones_without_open_tasks, 2);
    assert_eq!(disabled.milestones_without_open_tasks, 3);
    assert_eq!(scheduled.started_tasks, 0);
    assert_eq!(scheduled.started_milestones, 1);
    assert_eq!(scheduled.oldest_started_milestone_age_ms, Some(3_000));
    assert_eq!(scheduled.level, HealthLevel::Ok);

    Ok(())
}
