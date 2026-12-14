//! Milestones: creating, listing, and reading them with their counts,
//! filing tasks under them, and editing their text, closing, and reopening
//! them.

use ag_sync_types::milestone::Placement;
use ag_sync_types::model::{EventKind, MilestoneStatus};

use super::support_test::{
    TestResult, admin, at, cancellation, claim, close_as, create_tasks, key, new_milestone,
    new_task, new_task_in, owned, seed_project,
};
use crate::clock::test_support::TEST_NOW_MS;
use crate::domain::event::Event;
use crate::domain::milestone::{Milestone, MilestoneEdit};
use crate::domain::refusal::{Refusal, SyncError};
use crate::domain::secret::SecretHash;
use crate::domain::task::Finish;
use crate::service::test_support::{OWNER, STALE_AFTER_MS, octocat};
use crate::store::{Counts, MilestoneLimits, NewMilestone, Seed, Store};

/// Returns what each of `events` names and records.
fn logged(events: &[Event]) -> Vec<(Option<u64>, Option<u64>, EventKind)> {
    events
        .iter()
        .map(|event| (event.task, event.milestone, event.kind))
        .collect()
}

pub(crate) async fn milestones_are_numbered_from_one_logged_and_counted(
    store: &dyn Store,
) -> TestResult {
    // Arrange
    seed_project(store).await?;

    // Act
    let first = store
        .create_milestone(&key()?, new_milestone("Oven")?)
        .await?;
    let second = store
        .create_milestone(&key()?, new_milestone("Sync")?)
        .await?;
    store.create_task(&key()?, new_task_in("Later", 2)?).await?;
    for title in ["Held", "Stale", "Waiting", "Finished", "Dropped"] {
        store.create_task(&key()?, new_task_in(title, 1)?).await?;
    }
    store
        .claim_task(
            &key()?,
            2,
            claim(octocat(), "clm_2", at(STALE_AFTER_MS), false)?,
        )
        .await?;
    store
        .claim_task(&key()?, 3, claim(octocat(), "clm_3", at(0), false)?)
        .await?;
    store
        .claim_task(&key()?, 5, claim(octocat(), "clm_5", at(0), false)?)
        .await?;
    store
        .finish_task(
            &key()?,
            5,
            SecretHash::of("clm_5"),
            &octocat(),
            Finish::new("Done", None)?,
            TEST_NOW_MS,
        )
        .await?;
    store
        .cancel_task(&key()?, 6, &cancellation(), &admin(), TEST_NOW_MS)
        .await?;
    let staleness = at(STALE_AFTER_MS + 1);
    let listed = store.milestones(&key()?).await?;
    let overview = store.overview(&key()?, 10, 10, staleness).await?;
    let changes = store.changes(&key()?, 0, 3).await?;

    // Assert
    assert_eq!((first.number, second.number), (1, 2));
    assert_eq!(first.title, "Oven");
    assert_eq!(first.goal, "Goal of Oven");
    assert_eq!(first.status, MilestoneStatus::Open);
    assert_eq!(first.created_by, "octocat");
    assert_eq!(first.closed_at_ms, None);
    let numbers: Vec<u64> = listed.iter().map(|milestone| milestone.number).collect();
    assert_eq!(numbers, [1, 2]);
    let counted = &overview.milestones;
    assert_eq!(
        counted[0].counts,
        Counts {
            open_bugs: 0,
            owner_queue: 0,
            canceled: 1,
            closed: 2,
            done: 1,
            in_progress: 1,
            stale: 1,
            unclaimed: 1,
        }
    );
    assert_eq!(
        counted[1].counts,
        Counts {
            unclaimed: 1,
            ..Counts::default()
        }
    );
    let counted_numbers: Vec<&Milestone> = counted.iter().map(|entry| &entry.milestone).collect();
    assert_eq!(counted_numbers, listed.iter().collect::<Vec<_>>());
    assert_eq!(
        logged(&changes.events),
        [
            (None, Some(1), EventKind::MilestoneCreated),
            (None, Some(2), EventKind::MilestoneCreated),
            (Some(1), Some(2), EventKind::TaskCreated),
        ]
    );

    Ok(())
}

pub(crate) async fn a_task_is_created_only_under_an_open_milestone(
    store: &dyn Store,
) -> TestResult {
    // Arrange
    seed_project(store).await?;
    store
        .create_milestone(&key()?, new_milestone("Oven")?)
        .await?;
    store
        .create_milestone(&key()?, new_milestone("Done")?)
        .await?;
    close_as(store, 2, MilestoneStatus::Done, TEST_NOW_MS).await?;

    // Act
    let created = store
        .create_task(&key()?, new_task_in("Filed", 1)?)
        .await?
        .value;
    let closed = store.create_task(&key()?, new_task_in("Late", 2)?).await;
    let missing = store.create_task(&key()?, new_task_in("Lost", 9)?).await;
    let view = store.task(&key()?, 1, None).await?;
    let changes = store.changes(&key()?, 3, 10).await?;

    // Assert
    assert_eq!(created.task.milestone, 1);
    assert!(
        matches!(
            &closed,
            Err(SyncError::Refused(Refusal::Invalid(message)))
                if message == "milestone must be the number of an open milestone of this project; \
                               M2 is done"
        ),
        "{closed:?}"
    );
    assert!(
        matches!(
            &missing,
            Err(SyncError::Refused(Refusal::Invalid(message)))
                if message.ends_with("there is no M9")
        ),
        "{missing:?}"
    );
    assert_eq!(view.milestone.title, "Oven");
    assert_eq!(
        logged(&changes.events),
        [(Some(1), Some(1), EventKind::TaskCreated)]
    );
    let oven = store
        .milestone(&key()?, 1, MilestoneLimits::ANSWER, at(0))
        .await?;
    assert_eq!(oven.entry.milestone.updated_at_ms, TEST_NOW_MS);

    Ok(())
}

pub(crate) async fn a_tasks_milestone_changes_and_is_logged(store: &dyn Store) -> TestResult {
    // Arrange
    seed_project(store).await?;
    for title in ["Oven", "Sync", "Closed"] {
        store
            .create_milestone(&key()?, new_milestone(title)?)
            .await?;
    }
    close_as(store, 3, MilestoneStatus::Canceled, TEST_NOW_MS).await?;
    create_tasks(store, &["Task"]).await?;
    store
        .cancel_task(&key()?, 1, &cancellation(), &admin(), TEST_NOW_MS)
        .await?;
    let after = store.changes(&key()?, 0, 1).await?.latest_seq;

    // Act
    let same = store
        .set_task_milestone(&key()?, 1, 1, &admin(), TEST_NOW_MS + 1)
        .await?;
    let moved = store
        .set_task_milestone(&key()?, 1, 2, &admin(), TEST_NOW_MS + 2)
        .await?;
    let still = store
        .set_task_milestone(&key()?, 1, 2, &admin(), TEST_NOW_MS + 3)
        .await?;
    let into_closed = store
        .set_task_milestone(&key()?, 1, 3, &admin(), TEST_NOW_MS)
        .await;
    let into_missing = store
        .set_task_milestone(&key()?, 1, 9, &admin(), TEST_NOW_MS)
        .await;
    let unknown_task = store
        .set_task_milestone(&key()?, 9, 1, &admin(), TEST_NOW_MS)
        .await;
    let changes = store.changes(&key()?, after, 10).await?;
    let sync = store
        .milestone(&key()?, 2, MilestoneLimits::ANSWER, at(0))
        .await?;

    // Assert
    assert_eq!(same.task.milestone, 1);
    assert_eq!(same.task.updated_at_ms, TEST_NOW_MS);
    assert_eq!(moved.task.milestone, 2);
    assert_eq!(still.task.updated_at_ms, TEST_NOW_MS + 2);
    assert!(
        matches!(&into_closed, Err(SyncError::Refused(Refusal::Invalid(message)))
            if message.ends_with("M3 is canceled")),
        "{into_closed:?}"
    );
    assert!(
        matches!(&into_missing, Err(SyncError::Refused(Refusal::Invalid(_)))),
        "{into_missing:?}"
    );
    assert!(
        matches!(
            unknown_task,
            Err(SyncError::Refused(Refusal::TaskNotFound(9)))
        ),
        "{unknown_task:?}"
    );
    assert_eq!(
        logged(&changes.events),
        [(Some(1), Some(2), EventKind::TaskMilestoneSet)]
    );
    assert_eq!(sync.entry.milestone.updated_at_ms, TEST_NOW_MS + 2);
    let tasks: Vec<u64> = sync.tasks.iter().map(|entry| entry.task.number).collect();
    assert_eq!(tasks, [1]);
    assert_eq!(
        logged(&sync.events),
        [
            (None, Some(2), EventKind::MilestoneCreated),
            (Some(1), Some(2), EventKind::TaskMilestoneSet),
        ]
    );

    Ok(())
}

pub(crate) async fn editing_closing_and_reopening_follow_the_status(
    store: &dyn Store,
) -> TestResult {
    // Arrange
    seed_project(store).await?;
    store
        .create_milestone(&key()?, new_milestone("Oven")?)
        .await?;
    store.create_task(&key()?, new_task_in("Filed", 1)?).await?;
    let edit = |title: Option<&str>, goal: Option<&str>| MilestoneEdit::new((title, goal, None));

    // Act
    let edited = store
        .edit_milestone(
            &key()?,
            1,
            edit(Some("Oven reliability"), None)?,
            &admin(),
            TEST_NOW_MS + 1,
        )
        .await?;
    let unchanged = store
        .edit_milestone(
            &key()?,
            1,
            edit(None, Some("Goal of Oven"))?,
            &admin(),
            TEST_NOW_MS + 2,
        )
        .await?;
    let open_reopened = store
        .reopen_milestone(&key()?, 1, &admin(), TEST_NOW_MS)
        .await;
    let done = close_as(store, 1, MilestoneStatus::Done, TEST_NOW_MS + 3).await?;
    let closed_edit = store
        .edit_milestone(&key()?, 1, edit(Some("Late"), None)?, &admin(), TEST_NOW_MS)
        .await;
    let closed_close = close_as(store, 1, MilestoneStatus::Canceled, TEST_NOW_MS).await;
    let task_after_close = store.task(&key()?, 1, None).await?;
    let reopened = store
        .reopen_milestone(&key()?, 1, &admin(), TEST_NOW_MS + 4)
        .await?;

    // Assert
    assert_eq!(edited.title, "Oven reliability");
    assert_eq!(edited.goal, "Goal of Oven");
    assert_eq!(edited.updated_at_ms, TEST_NOW_MS + 1);
    assert_eq!(unchanged.updated_at_ms, TEST_NOW_MS + 1);
    assert!(
        matches!(
            open_reopened,
            Err(SyncError::Refused(Refusal::MilestoneOpen(1)))
        ),
        "{open_reopened:?}"
    );
    assert_eq!(done.status, MilestoneStatus::Done);
    assert_eq!(done.closed_at_ms, Some(TEST_NOW_MS + 3));
    for refusal in [closed_edit.err(), closed_close.err()] {
        assert!(
            matches!(
                refusal,
                Some(SyncError::Refused(Refusal::MilestoneClosed {
                    number: 1,
                    status: MilestoneStatus::Done,
                }))
            ),
            "{refusal:?}"
        );
    }
    assert_eq!(task_after_close.entry.task.milestone, 1);
    assert_eq!(task_after_close.entry.task.updated_at_ms, TEST_NOW_MS);
    assert_eq!(reopened.status, MilestoneStatus::Open);
    assert_eq!(reopened.closed_at_ms, None);
    assert_eq!(reopened.updated_at_ms, TEST_NOW_MS + 4);
    let all = store
        .milestone(&key()?, 1, MilestoneLimits::ANSWER, at(0))
        .await?;
    let tasks: Vec<u64> = all.tasks.iter().map(|entry| entry.task.number).collect();
    assert_eq!(tasks, [1]);
    assert_eq!(
        logged(&all.events),
        [
            (None, Some(1), EventKind::MilestoneCreated),
            (Some(1), Some(1), EventKind::TaskCreated),
            (None, Some(1), EventKind::MilestoneEdited),
            (None, Some(1), EventKind::MilestoneDone),
            (None, Some(1), EventKind::MilestoneReopened),
        ]
    );

    Ok(())
}

pub(crate) async fn unknown_milestones_are_not_found(store: &dyn Store) -> TestResult {
    // Arrange
    seed_project(store).await?;
    store
        .create_milestone(&key()?, new_milestone("Oven")?)
        .await?;

    // Act
    let missing = [
        store
            .edit_milestone(
                &key()?,
                9,
                MilestoneEdit::new((Some("Gone"), None, None))?,
                &admin(),
                TEST_NOW_MS,
            )
            .await
            .err(),
        close_as(store, 9, MilestoneStatus::Done, TEST_NOW_MS)
            .await
            .err(),
        store
            .reopen_milestone(&key()?, 9, &admin(), TEST_NOW_MS)
            .await
            .err(),
        store
            .milestone(&key()?, 9, MilestoneLimits::ANSWER, at(0))
            .await
            .err(),
        store
            .milestone(&key()?, 0, MilestoneLimits::ANSWER, at(0))
            .await
            .err(),
    ];
    let invalid = close_as(store, 1, MilestoneStatus::Open, TEST_NOW_MS).await;

    // Assert
    assert!(
        matches!(&invalid, Err(SyncError::Refused(Refusal::Invalid(_)))),
        "{invalid:?}"
    );
    assert!(
        matches!(
            &missing,
            [
                Some(SyncError::Refused(Refusal::MilestoneNotFound(9))),
                Some(SyncError::Refused(Refusal::MilestoneNotFound(9))),
                Some(SyncError::Refused(Refusal::MilestoneNotFound(9))),
                Some(SyncError::Refused(Refusal::MilestoneNotFound(9))),
                Some(SyncError::Refused(Refusal::MilestoneNotFound(0))),
            ]
        ),
        "{missing:?}"
    );

    Ok(())
}

pub(crate) async fn a_canceled_milestone_reopens_and_milestones_stay_in_their_project(
    store: &dyn Store,
) -> TestResult {
    // Arrange
    seed_project(store).await?;
    store
        .create_project(super::support_test::project("other")?, Seed::default())
        .await?;
    for title in ["Oven", "Sync"] {
        store
            .create_milestone(&key()?, new_milestone(title)?)
            .await?;
    }
    let other = owned("other", OWNER)?;
    store
        .create_milestone(&other, new_milestone("Theirs")?)
        .await?;
    store.create_task(&other, new_task("Elsewhere")?).await?;

    // Act
    let canceled = close_as(store, 1, MilestoneStatus::Canceled, TEST_NOW_MS).await?;
    let reopened = store
        .reopen_milestone(&key()?, 1, &admin(), TEST_NOW_MS)
        .await?;
    let foreign = store
        .set_task_milestone(&other, 1, 2, &admin(), TEST_NOW_MS)
        .await;
    let listed_elsewhere = store.milestones(&other).await?;

    // Assert
    assert_eq!(canceled.status, MilestoneStatus::Canceled);
    assert_eq!(reopened.status, MilestoneStatus::Open);
    assert!(
        matches!(&foreign, Err(SyncError::Refused(Refusal::Invalid(_)))),
        "{foreign:?}"
    );
    let titles: Vec<&str> = listed_elsewhere
        .iter()
        .map(|milestone| milestone.title.as_str())
        .collect();
    assert_eq!(titles, ["Theirs"]);

    Ok(())
}

pub(crate) async fn each_project_files_under_its_own_milestone_of_a_shared_number(
    store: &dyn Store,
) -> TestResult {
    // Arrange: two projects, each with its own M1, the older one first.
    seed_project(store).await?;
    store
        .create_project(super::support_test::project("other")?, Seed::default())
        .await?;
    let other = owned("other", OWNER)?;
    store
        .create_milestone(&key()?, new_milestone("Ours")?)
        .await?;
    for title in ["Theirs", "Later"] {
        store
            .create_milestone(&other, new_milestone(title)?)
            .await?;
    }
    create_tasks(store, &["Ours"]).await?;

    // Act: each write that names M1 in `other` must name `other`'s M1.
    let created = store
        .create_task(&other, new_task_in("Filed", 1)?)
        .await?
        .value;
    store.create_task(&other, new_task_in("Moved", 2)?).await?;
    let moved = store
        .set_task_milestone(&other, 2, 1, &admin(), TEST_NOW_MS + 1)
        .await?;
    store
        .edit_milestone(
            &other,
            1,
            MilestoneEdit::new((None, Some("Their goal"), None))?,
            &admin(),
            TEST_NOW_MS + 2,
        )
        .await?;
    let theirs = store
        .milestone(&other, 1, MilestoneLimits::ANSWER, at(0))
        .await?;
    let ours = store
        .milestone(&key()?, 1, MilestoneLimits::ANSWER, at(0))
        .await?;
    let created_view = store.task(&other, 1, None).await?;

    // Assert
    assert_eq!(created.task.milestone, 1);
    assert_eq!(moved.task.milestone, 1);
    assert_eq!(created_view.milestone.title, "Theirs");
    let tasks: Vec<u64> = theirs.tasks.iter().map(|entry| entry.task.number).collect();
    assert_eq!(tasks, [1, 2]);
    assert_eq!(
        logged(&theirs.events),
        [
            (None, Some(1), EventKind::MilestoneCreated),
            (Some(1), Some(1), EventKind::TaskCreated),
            (Some(2), Some(1), EventKind::TaskMilestoneSet),
            (None, Some(1), EventKind::MilestoneEdited),
        ]
    );
    assert_eq!(theirs.entry.milestone.updated_at_ms, TEST_NOW_MS + 2);
    let tasks: Vec<u64> = ours.tasks.iter().map(|entry| entry.task.number).collect();
    assert_eq!(tasks, [1]);
    assert_eq!(ours.tasks[0].task.title, "Ours");
    assert_eq!(
        logged(&ours.events),
        [
            (None, Some(1), EventKind::MilestoneCreated),
            (Some(1), Some(1), EventKind::TaskCreated),
        ]
    );
    assert_eq!(ours.entry.milestone.updated_at_ms, TEST_NOW_MS);
    assert_eq!(ours.entry.milestone.goal, "Goal of Ours");

    Ok(())
}

pub(crate) async fn a_milestone_read_shows_open_tasks_first_and_counts_the_rest(
    store: &dyn Store,
) -> TestResult {
    // Arrange
    seed_project(store).await?;
    store
        .create_milestone(&key()?, new_milestone("Oven")?)
        .await?;
    for title in ["One", "Two", "Three", "Four", "Five"] {
        store.create_task(&key()?, new_task_in(title, 1)?).await?;
    }
    for (number, offset) in [(1, 3), (4, 5), (2, 4)] {
        store
            .cancel_task(
                &key()?,
                number,
                &cancellation(),
                &admin(),
                TEST_NOW_MS + offset,
            )
            .await?;
    }
    let limits = |tasks: usize, events: usize| MilestoneLimits {
        events,
        tasks,
        closed_tasks: 0,
    };

    // Act
    let all = store.milestone(&key()?, 1, limits(10, 3), at(0)).await?;
    let some = store.milestone(&key()?, 1, limits(3, 0), at(0)).await?;
    let open_only = store.milestone(&key()?, 1, limits(1, 1), at(0)).await?;
    let floored = store
        .milestone(
            &key()?,
            1,
            MilestoneLimits {
                events: 0,
                tasks: 1,
                closed_tasks: 2,
            },
            at(0),
        )
        .await?;

    // Assert
    let numbers = |view: &crate::store::MilestoneView| -> Vec<u64> {
        view.tasks.iter().map(|entry| entry.task.number).collect()
    };
    assert_eq!(numbers(&all), [3, 5, 4, 2, 1]);
    assert_eq!(all.more_tasks, 0);
    assert_eq!(all.events.len(), 3);
    assert_eq!(all.entry.counts.canceled, 3);
    assert_eq!(numbers(&some), [3, 5, 4]);
    assert_eq!(some.more_tasks, 2);
    assert_eq!(some.events, Vec::new());
    assert_eq!(numbers(&open_only), [3]);
    assert_eq!(open_only.more_tasks, 4);
    assert_eq!(
        numbers(&floored),
        [3, 4, 2],
        "the floor keeps the latest closed tasks when the open ones fill the limit"
    );
    assert_eq!(floored.more_tasks, 2);
    assert_eq!(
        open_only.entry.counts, all.entry.counts,
        "counts cover every task"
    );

    Ok(())
}

pub(crate) async fn refiling_under_a_closed_current_milestone_changes_nothing(
    store: &dyn Store,
) -> TestResult {
    // Arrange
    seed_project(store).await?;
    store
        .create_milestone(&key()?, new_milestone("Oven")?)
        .await?;
    store.create_task(&key()?, new_task_in("Filed", 1)?).await?;
    close_as(store, 1, MilestoneStatus::Done, TEST_NOW_MS + 1).await?;
    let before = store.changes(&key()?, 0, 10).await?.latest_seq;

    // Act
    let kept = store
        .set_task_milestone(&key()?, 1, 1, &admin(), TEST_NOW_MS + 2)
        .await?;
    let after = store.changes(&key()?, 0, 10).await?.latest_seq;

    // Assert
    assert_eq!(kept.task.milestone, 1);
    assert_eq!(kept.task.updated_at_ms, TEST_NOW_MS);
    assert_eq!(after, before);

    Ok(())
}

pub(crate) async fn milestones_go_last_or_before_or_after_an_open_milestone(
    store: &dyn Store,
) -> TestResult {
    // Arrange
    seed_project(store).await?;
    let first = store
        .create_milestone(&key()?, new_milestone("First")?)
        .await?;
    let second = store
        .create_milestone(&key()?, new_milestone("Second")?)
        .await?;
    close_as(store, 1, MilestoneStatus::Done, TEST_NOW_MS + 1).await?;

    // Act
    let third_last = store
        .create_milestone(&key()?, new_milestone("Third")?)
        .await?;
    let fourth_before = store
        .create_milestone(
            &key()?,
            NewMilestone {
                placement: Some(Placement::Before(2)),
                ..new_milestone("Fourth before M2")?
            },
        )
        .await?;
    let fifth_after = store
        .create_milestone(
            &key()?,
            NewMilestone {
                placement: Some(Placement::After(4)),
                ..new_milestone("Fifth after M4")?
            },
        )
        .await?;
    let missing_target = store
        .create_milestone(
            &key()?,
            NewMilestone {
                placement: Some(Placement::Before(99)),
                ..new_milestone("Missing")?
            },
        )
        .await;
    let closed_target = store
        .create_milestone(
            &key()?,
            NewMilestone {
                placement: Some(Placement::After(1)),
                ..new_milestone("Closed")?
            },
        )
        .await;
    let listed = store.milestones(&key()?).await?;
    let changes = store.changes(&key()?, 0, 20).await?;

    // Assert
    assert_eq!((first.position, second.position), (1, 2));
    assert_eq!(third_last.position, 3);
    assert_eq!(fourth_before.position, 2);
    assert_eq!(fifth_after.position, 3);
    assert!(matches!(
        missing_target,
        Err(SyncError::Refused(Refusal::Invalid(_)))
    ));
    assert!(matches!(
        closed_target,
        Err(SyncError::Refused(Refusal::Invalid(_)))
    ));
    let positions: Vec<(u64, u64)> = listed
        .iter()
        .map(|milestone| (milestone.number, milestone.position))
        .collect();
    assert_eq!(positions, vec![(1, 1), (2, 4), (3, 5), (4, 2), (5, 3)]);
    let events: Vec<(Option<u64>, EventKind, Option<&str>)> = changes
        .events
        .iter()
        .map(|event| (event.milestone, event.kind, event.body.as_deref()))
        .collect();
    assert_eq!(
        events,
        vec![
            (Some(1), EventKind::MilestoneCreated, None),
            (Some(2), EventKind::MilestoneCreated, None),
            (Some(1), EventKind::MilestoneDone, None),
            (Some(3), EventKind::MilestoneCreated, None),
            (Some(4), EventKind::MilestoneCreated, None),
            (Some(4), EventKind::MilestoneMoved, Some("before M2")),
            (Some(5), EventKind::MilestoneCreated, None),
            (Some(5), EventKind::MilestoneMoved, Some("after M4")),
        ]
    );

    Ok(())
}

/// Moving a milestone places it before or after another open milestone,
/// logs `milestone_moved`, and skips no-ops cleanly.
pub(crate) async fn move_milestone_places_before_or_after_and_skips_noops(
    store: &dyn Store,
) -> TestResult {
    // Arrange: milestones M1..=M4 at positions 1..=4.
    seed_project(store).await?;
    for title in ["One", "Two", "Three", "Four"] {
        store
            .create_milestone(&key()?, new_milestone(title)?)
            .await?;
    }

    // Act
    let up = store
        .move_milestone(
            &key()?,
            4,
            Placement::Before(2),
            &octocat(),
            None,
            TEST_NOW_MS,
        )
        .await?;
    let down = store
        .move_milestone(
            &key()?,
            1,
            Placement::After(3),
            &octocat(),
            None,
            TEST_NOW_MS,
        )
        .await?;
    let noop = store
        .move_milestone(
            &key()?,
            1,
            Placement::After(3),
            &octocat(),
            None,
            TEST_NOW_MS,
        )
        .await?;
    let listed = store.milestones(&key()?).await?;
    let changes = store.changes(&key()?, 4, 20).await?;

    // Assert
    assert_eq!((up.position, down.position, noop.position), (2, 4, 4));
    let positions: Vec<(u64, u64)> = listed
        .iter()
        .map(|milestone| (milestone.number, milestone.position))
        .collect();
    assert_eq!(positions, vec![(1, 4), (2, 2), (3, 3), (4, 1)]);
    let events: Vec<(Option<u64>, EventKind, Option<&str>)> = changes
        .events
        .iter()
        .map(|event| (event.milestone, event.kind, event.body.as_deref()))
        .collect();
    assert_eq!(
        events,
        vec![
            (
                Some(4),
                EventKind::MilestoneMoved,
                Some("before M2, was 4th"),
            ),
            (
                Some(1),
                EventKind::MilestoneMoved,
                Some("after M3, was 1st"),
            ),
        ]
    );

    Ok(())
}

/// Moving a closed milestone, a milestone relative to itself or an unknown
/// or closed target, or an unknown milestone is refused cleanly.
pub(crate) async fn move_milestone_refuses_closed_self_and_missing(
    store: &dyn Store,
) -> TestResult {
    // Arrange
    seed_project(store).await?;
    for title in ["One", "Two", "Done"] {
        store
            .create_milestone(&key()?, new_milestone(title)?)
            .await?;
    }
    close_as(store, 3, MilestoneStatus::Done, TEST_NOW_MS).await?;

    // Act
    let closed = store
        .move_milestone(
            &key()?,
            3,
            Placement::Before(1),
            &octocat(),
            None,
            TEST_NOW_MS,
        )
        .await;
    let self_move = store
        .move_milestone(
            &key()?,
            2,
            Placement::Before(2),
            &octocat(),
            None,
            TEST_NOW_MS,
        )
        .await;
    let missing = store
        .move_milestone(
            &key()?,
            9,
            Placement::Before(1),
            &octocat(),
            None,
            TEST_NOW_MS,
        )
        .await;
    let closed_target = store
        .move_milestone(
            &key()?,
            2,
            Placement::After(3),
            &octocat(),
            None,
            TEST_NOW_MS,
        )
        .await;
    let missing_target = store
        .move_milestone(
            &key()?,
            2,
            Placement::After(9),
            &octocat(),
            None,
            TEST_NOW_MS,
        )
        .await;

    // Assert
    assert!(matches!(
        closed,
        Err(SyncError::Refused(Refusal::MilestoneClosed {
            number: 3,
            status: MilestoneStatus::Done,
        }))
    ));
    assert!(matches!(
        self_move,
        Err(SyncError::Refused(Refusal::Invalid(_)))
    ));
    assert!(matches!(
        missing,
        Err(SyncError::Refused(Refusal::MilestoneNotFound(9)))
    ));
    assert!(matches!(
        closed_target,
        Err(SyncError::Refused(Refusal::Invalid(_)))
    ));
    assert!(matches!(
        missing_target,
        Err(SyncError::Refused(Refusal::Invalid(_)))
    ));

    Ok(())
}

/// A milestone that a higher-placed open milestone waits on is lifted
/// above it on a roadmap, and closing the first milestone advances the next.
pub(crate) async fn effective_position_lifts_dependency_and_closing_first_advances_next(
    store: &dyn Store,
) -> TestResult {
    // Arrange: M1 (pos 1) waits on M3 (pos 3), M2 sits at pos 2.
    seed_project(store).await?;
    for title in ["One", "Two", "Three"] {
        store
            .create_milestone(&key()?, new_milestone(title)?)
            .await?;
    }
    store
        .change_milestone_dependencies(
            &key()?,
            1,
            crate::domain::dependency::DependencyChange {
                add: vec![3],
                remove: Vec::new(),
            },
            &octocat(),
            None,
            TEST_NOW_MS,
        )
        .await?;

    // Act
    let roadmap_before = store
        .roadmap(
            &key()?,
            ag_sync_types::model::RoadmapScope::All,
            None,
            ag_sync_types::roadmap::RoadmapLimits::ANSWER,
            at(0),
        )
        .await?;
    let order_before = ag_sync_types::milestone::work_order(&roadmap_before.milestones);
    close_as(store, 3, MilestoneStatus::Done, TEST_NOW_MS).await?;
    let roadmap_after = store
        .roadmap(
            &key()?,
            ag_sync_types::model::RoadmapScope::All,
            None,
            ag_sync_types::roadmap::RoadmapLimits::ANSWER,
            at(0),
        )
        .await?;
    let order_after = ag_sync_types::milestone::work_order(&roadmap_after.milestones);
    let status_after = store
        .status(&key()?, crate::store::StatusLimits::ANSWER, at(0))
        .await?;

    // Assert
    assert_eq!(order_before, vec![3, 1, 2]);
    assert_eq!(order_after, vec![1, 2]);
    assert_eq!(status_after.milestones[0].milestone.number, 1);

    Ok(())
}
