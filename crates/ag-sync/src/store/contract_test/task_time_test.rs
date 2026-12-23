//! A task's own times, which every store reads from the task's whole history,
//! however few of its latest events the read answers.

use ag_sync_types::block::{Request, WaitInput};
use ag_sync_types::timing::TaskTiming;

use super::support_test::{
    TestResult, at, cancellation, claim, create_tasks, hold_first_task, key, seed,
};
use crate::clock::test_support::TEST_NOW_MS;
use crate::domain::claim::Note;
use crate::domain::refusal::Refusal;
use crate::domain::secret::SecretHash;
use crate::domain::task::Finish;
use crate::service::TASK_EVENTS;
use crate::service::test_support::octocat;
use crate::store::{Releaser, Store, TaskView};

/// Blocks task `number` for `reason`, or unblocks it without one,
/// `offset_ms` after [`TEST_NOW_MS`].
async fn block(store: &dyn Store, number: u64, reason: Option<&str>, offset_ms: u64) -> TestResult {
    let request =
        Request::new(reason, None, &WaitInput::default(), TEST_NOW_MS).map_err(Refusal::Invalid)?;
    store
        .set_task_blocked(
            &key()?,
            number,
            request,
            &octocat(),
            None,
            TEST_NOW_MS + offset_ms,
        )
        .await?;

    Ok(())
}

/// Returns task `number` with its latest events alone, after checking that its
/// times `offset_ms` after [`TEST_NOW_MS`] are the ones of every event of its
/// history.
async fn read(
    store: &dyn Store,
    number: u64,
    offset_ms: u64,
) -> TestResult<(TaskView, TaskTiming)> {
    let now_ms = TEST_NOW_MS + offset_ms;
    let view = store.task(&key()?, number, Some(TASK_EVENTS)).await?;
    let whole = store.task(&key()?, number, None).await?;
    let task = &whole.entry.task;
    let timing = view.timing(now_ms);
    assert_eq!(
        timing,
        TaskTiming::of(
            task.created_at_ms,
            task.closed_at_ms,
            now_ms,
            whole.events.iter().map(|event| (event.kind, event.at_ms)),
        )
    );

    Ok((view, timing))
}

pub(crate) async fn a_task_with_more_events_than_a_read_answers_has_the_times_of_its_whole_history(
    store: &dyn Store,
) -> TestResult {
    // Arrange: task 2 has marks of its own, which are none of task 1's.
    seed(store).await?;
    create_tasks(store, &["One", "Two"]).await?;
    block(store, 2, Some("Its own wait"), 100).await?;
    store
        .claim_task(&key()?, 1, claim(octocat(), "clm_1", at(2_000), false)?)
        .await?;
    block(store, 1, Some("The vendor's key"), 3_000).await?;
    block(store, 1, None, 6_000).await?;
    store
        .release_task(
            &key()?,
            1,
            Releaser::Holder {
                note: None,
                proof: SecretHash::of("clm_1"),
            },
            &octocat(),
            TEST_NOW_MS + 7_000,
        )
        .await?;
    store
        .claim_task(&key()?, 1, claim(octocat(), "clm_2", at(8_000), false)?)
        .await?;
    for index in 0..=TASK_EVENTS {
        store
            .add_note(
                &key()?,
                1,
                SecretHash::of("clm_2"),
                &octocat(),
                Note::new(format!("Step {index}")),
                TEST_NOW_MS + 9_000,
            )
            .await?;
    }

    // Act
    let (open, open_times) = read(store, 1, 10_000).await?;
    store
        .finish_task(
            &key()?,
            1,
            SecretHash::of("clm_2"),
            &octocat(),
            Finish::new("Done", None)?,
            TEST_NOW_MS + 20_000,
        )
        .await?;
    let (done, done_times) = read(store, 1, 90_000).await?;

    // Assert
    let times = |end_ms: u64| TaskTiming {
        blocked_ms: 3_000,
        churn: 1,
        cycle_ms: Some(end_ms - 2_000),
        lead_ms: end_ms,
        waiting_ms: Some(2_000),
    };
    assert_eq!(open.events.len(), TASK_EVENTS);
    assert_eq!(open_times, times(10_000));
    assert_eq!(done.events.len(), TASK_EVENTS);
    assert_eq!(done_times, times(20_000));

    Ok(())
}

pub(crate) async fn a_canceled_task_and_one_never_claimed_have_their_times(
    store: &dyn Store,
) -> TestResult {
    // Arrange
    hold_first_task(store).await?;
    block(store, 2, Some("The vendor's key"), 1_000).await?;

    // Act
    let (_, waiting) = read(store, 2, 4_000).await?;
    for number in [1, 2] {
        store
            .cancel_task(
                &key()?,
                number,
                &cancellation(),
                &octocat(),
                TEST_NOW_MS + 5_000,
            )
            .await?;
    }
    let (_, claimed) = read(store, 1, 60_000).await?;
    let (_, never_claimed) = read(store, 2, 60_000).await?;

    // Assert
    let unclaimed = |end_ms: u64| TaskTiming {
        blocked_ms: end_ms - 1_000,
        churn: 0,
        cycle_ms: None,
        lead_ms: end_ms,
        waiting_ms: None,
    };
    assert_eq!(waiting, unclaimed(4_000));
    assert_eq!(never_claimed, unclaimed(5_000));
    assert_eq!(
        claimed,
        TaskTiming {
            blocked_ms: 0,
            churn: 0,
            cycle_ms: Some(5_000),
            lead_ms: 5_000,
            waiting_ms: Some(0),
        }
    );

    Ok(())
}
