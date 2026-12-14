//! Follow-ups: a task that continues the work of a done or canceled one,
//! which never reopens.

use ag_sync_types::limit::TASK_FOLLOW_UPS;
use ag_sync_types::model::EventKind;

use super::support_test::{
    TestResult, admin, at, cancellation, claim, create_tasks, key, new_task, seed,
};
use crate::clock::test_support::TEST_NOW_MS;
use crate::domain::refusal::{Refusal, SyncError};
use crate::domain::secret::SecretHash;
use crate::domain::task::Finish;
use crate::service::test_support::octocat;
use crate::store::{NewTask, Store};

/// Returns a new task titled `title` that follows up task `follows_up`,
/// behind the duplicate guard.
fn follow_up(title: &str, follows_up: u64) -> TestResult<NewTask> {
    Ok(NewTask {
        follows_up: Some(follows_up),
        guard: Some(Vec::new()),
        ..new_task(title)?
    })
}

/// Returns the message of an invalid-value refusal, if `outcome` is one.
fn invalid<T>(outcome: Result<T, SyncError>) -> Option<String> {
    match outcome {
        Err(SyncError::Refused(Refusal::Invalid(message))) => Some(message),
        _ => None,
    }
}

pub(crate) async fn a_follow_up_names_a_done_or_canceled_task_and_may_be_followed_up(
    store: &dyn Store,
) -> TestResult {
    // Arrange
    seed(store).await?;
    create_tasks(store, &["Draw the board", "Rank the search", "Open work"]).await?;
    store
        .claim_task(&key()?, 1, claim(octocat(), "clm_1", at(0), false)?)
        .await?;
    store
        .finish_task(
            &key()?,
            1,
            SecretHash::of("clm_1"),
            &octocat(),
            Finish::new("Drawn", None)?,
            TEST_NOW_MS,
        )
        .await?;
    store
        .cancel_task(&key()?, 2, &cancellation(), &admin(), TEST_NOW_MS)
        .await?;

    // Act
    let open = invalid(store.create_task(&key()?, follow_up("Again", 3)?).await);
    let unknown = invalid(store.create_task(&key()?, follow_up("Again", 99)?).await);
    let of_done = store
        .create_task(&key()?, follow_up("Draw the board", 1)?)
        .await?
        .value;
    let of_canceled = store
        .create_task(&key()?, follow_up("Rank it again", 2)?)
        .await?
        .value;
    store
        .cancel_task(&key()?, 4, &cancellation(), &admin(), TEST_NOW_MS)
        .await?;
    let chained = store
        .create_task(&key()?, follow_up("Draw it once more", 4)?)
        .await?
        .value;
    let second = store
        .create_task(&key()?, follow_up("Board columns", 1)?)
        .await?
        .value;
    let followed = store.task(&key()?, 1, None).await?;
    let first = store.task(&key()?, 4, None).await?;
    let plain = store.task(&key()?, 3, None).await?;

    // Assert
    assert_eq!(
        open.as_deref(),
        Some(
            "follows_up must name a done or canceled task; #3 is still open: claim it, or finish \
             it, instead of following it up"
        )
    );
    assert_eq!(
        unknown.as_deref(),
        Some("follows_up must name a task of this project; there is no #99")
    );
    assert_eq!(
        (of_done.task.number, of_done.task.follows_up),
        (4, Some(1)),
        "a follow-up's closed task is never its duplicate"
    );
    assert_eq!(of_canceled.task.follows_up, Some(2));
    assert_eq!((chained.task.number, chained.task.follows_up), (6, Some(4)));
    assert_eq!(second.task.number, 7);
    let numbers = |entries: &[crate::domain::task::TaskEntry]| -> Vec<u64> {
        entries.iter().map(|entry| entry.task.number).collect()
    };
    assert_eq!(numbers(&followed.follow_ups), [7, 4], "open ones first");
    assert_eq!(followed.more_follow_ups, 0);
    assert_eq!(followed.follows_up, None);
    assert_eq!(
        first.follows_up.map(|entry| entry.task.number),
        Some(1),
        "a follow-up names what it follows up"
    );
    assert_eq!(numbers(&first.follow_ups), [6]);
    assert_eq!(
        first
            .events
            .first()
            .map(|event| (event.kind, event.body.as_deref())),
        Some((EventKind::TaskCreated, Some("follows up #1")))
    );
    assert_eq!(numbers(&plain.follow_ups), Vec::<u64>::new());
    assert_eq!(
        plain.events.first().map(|event| event.body.as_deref()),
        Some(None)
    );

    Ok(())
}

pub(crate) async fn a_task_answers_its_first_follow_ups_and_how_many_more(
    store: &dyn Store,
) -> TestResult {
    // Arrange
    seed(store).await?;
    create_tasks(store, &["Root", "Keeper"]).await?;
    store
        .cancel_task(&key()?, 1, &cancellation(), &admin(), TEST_NOW_MS)
        .await?;
    let count = u64::try_from(TASK_FOLLOW_UPS).unwrap_or_default() + 2;
    for number in 0..count {
        store
            .create_task(
                &key()?,
                NewTask {
                    follows_up: Some(1),
                    ..new_task(&format!("Follow-up {number}"))?
                },
            )
            .await?;
    }
    store
        .cancel_task(&key()?, 3, &cancellation(), &admin(), TEST_NOW_MS)
        .await?;

    // Act
    let view = store.task(&key()?, 1, Some(1)).await?;

    // Assert
    let numbers: Vec<u64> = view
        .follow_ups
        .iter()
        .map(|entry| entry.task.number)
        .collect();
    assert_eq!(numbers, (4..=23).collect::<Vec<u64>>());
    assert_eq!(view.more_follow_ups, 2);

    Ok(())
}
