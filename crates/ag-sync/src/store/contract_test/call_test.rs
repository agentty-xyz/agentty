//! `create_tasks`: a plan's tasks filed in one call, all or none, each
//! behind its own duplicate guard.

use ag_sync_types::model::{EventKind, TaskSummary};

use super::support_test::{
    TestResult, admin, cancellation, create_tasks, key, new_milestone, new_task, seed,
};
use crate::clock::test_support::TEST_NOW_MS;
use crate::domain::refusal::{CallDuplicates, Refusal, SyncError};
use crate::domain::task::Draft;
use crate::store::{NewTask, PlannedTask, Store};

/// Returns a task of a call titled `title`, guarded with `not_duplicates`,
/// depending on the existing tasks `depends_on` and on the earlier tasks of
/// the call at the positions `depends_on_new`.
fn planned(
    title: &str,
    depends_on: &[u64],
    depends_on_new: &[u64],
    not_duplicates: &[u64],
) -> TestResult<PlannedTask> {
    Ok(PlannedTask {
        depends_on_new: depends_on_new.to_vec(),
        task: NewTask {
            depends_on: depends_on.to_vec(),
            guard: Some(not_duplicates.to_vec()),
            session: Some("planner".to_owned()),
            ..new_task(title)?
        },
    })
}

/// Returns the message of an invalid-value refusal, if `outcome` is one.
fn invalid<T>(outcome: Result<T, SyncError>) -> Option<String> {
    match outcome {
        Err(SyncError::Refused(Refusal::Invalid(message))) => Some(message),
        _ => None,
    }
}

/// A blocked task of a call: its position, its title, and the numbers of
/// the tasks it was blocked by, named, and has the title of.
type Listed<'title> = (usize, &'title str, Vec<u64>, Vec<u64>, Vec<u64>);

/// Returns the tasks of `listed` by number.
fn numbers(listed: &[TaskSummary]) -> Vec<u64> {
    listed.iter().map(|task| task.number).collect()
}

pub(crate) async fn a_call_creates_its_tasks_in_order_with_their_dependencies(
    store: &dyn Store,
) -> TestResult {
    // Arrange
    seed(store).await?;
    create_tasks(store, &["Load the record"]).await?;
    let tasks = vec![
        planned("Draw the garden map", &[1], &[], &[])?,
        planned("Rank the ready tasks", &[], &[1], &[])?,
        planned("Write the overview", &[1], &[1, 2, 2], &[])?,
    ];

    // Act
    let created = store.create_tasks(&key()?, tasks).await?.value;
    let empty = store.create_tasks(&key()?, Vec::new()).await?.value;
    let last = store.task(&key()?, 4, None).await?;
    let changes = store.changes(&key()?, 2, 10).await?;
    let independent = store
        .create_tasks(
            &key()?,
            vec![planned("Count the open bugs", &[], &[], &[])?],
        )
        .await?
        .value;

    // Assert
    let created: Vec<(u64, &str)> = created
        .iter()
        .map(|entry| (entry.task.number, entry.task.title.as_str()))
        .collect();
    assert_eq!(
        created,
        [
            (2, "Draw the garden map"),
            (3, "Rank the ready tasks"),
            (4, "Write the overview")
        ]
    );
    assert_eq!(empty.len(), 0);
    assert_eq!(last.depends_on, [1, 2, 3]);
    assert_eq!(store.task(&key()?, 3, None).await?.depends_on, [2]);
    let events: Vec<(EventKind, Option<u64>, Option<&str>)> = changes
        .events
        .iter()
        .map(|event| (event.kind, event.task, event.session.as_deref()))
        .collect();
    assert_eq!(
        events,
        [
            (EventKind::TaskCreated, Some(2), Some("planner")),
            (EventKind::TaskCreated, Some(3), Some("planner")),
            (EventKind::TaskCreated, Some(4), Some("planner")),
        ]
    );
    assert_eq!(changes.latest_seq, 5);
    assert_eq!(
        independent
            .iter()
            .map(|entry| entry.task.number)
            .collect::<Vec<_>>(),
        [5]
    );

    Ok(())
}

pub(crate) async fn a_refused_call_creates_nothing(store: &dyn Store) -> TestResult {
    // Arrange
    seed(store).await?;
    create_tasks(store, &["Load the record", "Drop the old index"]).await?;
    store
        .cancel_task(&key()?, 2, &cancellation(), &admin(), TEST_NOW_MS)
        .await?;
    let milestone = store
        .create_milestone(&key()?, new_milestone("Roadmap")?)
        .await?;
    store
        .close_milestone(
            &key()?,
            milestone.number,
            (ag_sync_types::model::MilestoneStatus::Done, None),
            &admin(),
            TEST_NOW_MS,
        )
        .await?;
    let good = || planned("Draw the garden map", &[1], &[], &[]);
    let follows_open = PlannedTask {
        task: NewTask {
            follows_up: Some(1),
            ..good()?.task
        },
        ..planned("Follow the record", &[], &[], &[])?
    };
    let filed = PlannedTask {
        task: NewTask {
            draft: Draft::new("File it", "Brief", milestone.number)?,
            ..good()?.task
        },
        ..good()?
    };

    // Act
    let later = invalid(
        store
            .create_tasks(
                &key()?,
                vec![good()?, planned("Rank the tasks", &[], &[2], &[])?],
            )
            .await,
    );
    let canceled = invalid(
        store
            .create_tasks(
                &key()?,
                vec![good()?, planned("Rank the tasks", &[2], &[], &[])?],
            )
            .await,
    );
    let follow_up = invalid(
        store
            .create_tasks(&key()?, vec![good()?, follows_open])
            .await,
    );
    let unknown_named = invalid(
        store
            .create_tasks(
                &key()?,
                vec![good()?, planned("Rank the tasks", &[], &[], &[9])?],
            )
            .await,
    );
    let closed_milestone = invalid(store.create_tasks(&key()?, vec![filed]).await);
    let changes = store.changes(&key()?, 0, 50).await?;
    let next = store
        .create_task(&key()?, new_task("Next work")?)
        .await?
        .value;

    // Assert
    assert_eq!(
        later.as_deref(),
        Some("@2: depends_on_new names @2, which is no earlier task of this call")
    );
    assert_eq!(
        canceled.as_deref(),
        Some("@2: depends_on names #2, which is canceled: depend on the task that replaces it")
    );
    assert_eq!(
        follow_up.as_deref(),
        Some(
            "@2: follows_up must name a done or canceled task; #1 is still open: claim it, or \
             finish it, instead of following it up"
        )
    );
    assert_eq!(
        unknown_named.as_deref(),
        Some("@2: not_duplicates must name tasks of this project; there is no #9")
    );
    assert!(
        closed_milestone
            .as_deref()
            .is_some_and(|message| message.starts_with("milestone")),
        "{closed_milestone:?}"
    );
    assert_eq!(changes.latest_seq, 6);
    assert_eq!(next.task.number, 3);

    Ok(())
}

pub(crate) async fn two_sessions_filing_one_plan_are_refused_whole(
    store: &dyn Store,
) -> TestResult {
    // Arrange
    seed(store).await?;
    let plan = || -> TestResult<Vec<PlannedTask>> {
        Ok(vec![
            planned("Draw the garden map page", &[], &[], &[])?,
            planned("Rank ready tasks by chain", &[], &[1], &[])?,
        ])
    };
    store.create_tasks(&key()?, plan()?).await?;
    let mut again = plan()?;
    again.push(planned("Roadmap page drawing in rem", &[], &[], &[])?);
    again.push(planned("Count the open bugs", &[], &[], &[])?);

    // Act
    let refused = store.create_tasks(&key()?, again).await;
    let after = store.changes(&key()?, 0, 50).await?;

    // Assert
    let Err(SyncError::Refused(Refusal::PossibleDuplicatesInCall(blocked))) = refused else {
        return Err(SyncError::Internal(format!("{refused:?}").into()));
    };
    let listed: Vec<Listed<'_>> = blocked
        .iter()
        .map(
            |CallDuplicates {
                 blocking,
                 equal,
                 named,
                 position,
                 title,
             }| {
                (
                    *position,
                    title.as_str(),
                    numbers(blocking),
                    numbers(named),
                    numbers(equal),
                )
            },
        )
        .collect();
    assert_eq!(
        listed,
        [
            (1, "Draw the garden map page", vec![], vec![], vec![1]),
            (2, "Rank ready tasks by chain", vec![], vec![], vec![2]),
            (3, "Roadmap page drawing in rem", vec![1], vec![], vec![]),
        ]
    );
    assert_eq!(after.latest_seq, 3);

    Ok(())
}

pub(crate) async fn a_call_never_counts_a_task_one_depends_on_as_similar(
    store: &dyn Store,
) -> TestResult {
    // Arrange
    seed(store).await?;
    create_tasks(store, &["Add login rate limit", "Release notes"]).await?;

    // Act
    let refused = store
        .create_tasks(
            &key()?,
            vec![
                planned("Rate limits for login", &[], &[], &[])?,
                planned("release notes", &[2], &[], &[])?,
            ],
        )
        .await;
    let created = store
        .create_tasks(
            &key()?,
            vec![
                planned("Rate limits for login", &[1], &[], &[])?,
                planned("Test the rate limits for login", &[1], &[1], &[])?,
            ],
        )
        .await?
        .value;

    // Assert: a similar task it depends on lets it pass, and one whose
    // title equals its own is still named apart.
    let Err(SyncError::Refused(Refusal::PossibleDuplicatesInCall(blocked))) = refused else {
        return Err(SyncError::Internal(format!("{refused:?}").into()));
    };
    let listed: Vec<Listed<'_>> = blocked
        .iter()
        .map(|blocked| {
            (
                blocked.position,
                blocked.title.as_str(),
                numbers(&blocked.blocking),
                numbers(&blocked.named),
                numbers(&blocked.equal),
            )
        })
        .collect();
    assert_eq!(
        listed,
        [
            (1, "Rate limits for login", vec![1], vec![], vec![]),
            (2, "release notes", vec![], vec![], vec![2]),
        ]
    );
    let created: Vec<u64> = created.iter().map(|entry| entry.task.number).collect();
    assert_eq!(created, [3, 4]);

    Ok(())
}
