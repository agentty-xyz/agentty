//! Creating and reading tasks, the duplicate guard, and canceling.

use ag_sync_types::model::{EventKind, TaskState, TaskSummary};

use super::support_test::{
    TestResult, admin, at, cancellation, claim, create_tasks, key, new_task, seed,
};
use crate::clock::test_support::TEST_NOW_MS;
use crate::domain::event::Event;
use crate::domain::refusal::{Refusal, SyncError};
use crate::domain::task::{Cancellation, TaskStatus};
use crate::service::test_support::{OWNER, STRANGER, hubot, octocat};
use crate::store::{NewTask, Store};

pub(crate) async fn tasks_are_numbered_from_one_and_logged(store: &dyn Store) -> TestResult {
    // Arrange
    seed(store).await?;

    // Act
    let first = store.create_task(&key()?, new_task("First")?).await?.value;
    let second = store.create_task(&key()?, new_task("Second")?).await?.value;
    let changes = store.changes(&key()?, 0, 10).await?;

    // Assert
    assert_eq!((first.task.number, second.task.number), (1, 2));
    assert_eq!(first.hold, None);
    assert_eq!(first.task.status, TaskStatus::Open);
    assert_eq!(first.task.created_by, "octocat");
    assert_eq!(first.task.brief, "Brief of First");
    let kinds: Vec<(Option<u64>, Option<u64>, EventKind)> = changes
        .events
        .iter()
        .map(|event| (event.task, event.milestone, event.kind))
        .collect();
    assert_eq!(
        kinds,
        [
            (None, Some(1), EventKind::MilestoneCreated),
            (Some(1), Some(1), EventKind::TaskCreated),
            (Some(2), Some(1), EventKind::TaskCreated)
        ]
    );

    Ok(())
}

pub(crate) async fn a_task_created_with_a_claim_is_held_at_once(store: &dyn Store) -> TestResult {
    // Arrange
    seed(store).await?;
    let task = NewTask {
        claim: Some(claim(hubot(), "clm_1", at(0), false)?),
        creator: hubot(),
        ..new_task("Claimed")?
    };

    // Act
    let created = store.create_task(&key()?, task).await?.value;
    let changes = store.changes(&key()?, 1, 10).await?;

    // Assert
    assert_eq!(created.state(at(0)), TaskState::InProgress);
    assert_eq!(
        created.hold.as_ref().map(|hold| hold.account.clone()),
        Some(hubot())
    );
    let logged: Vec<(EventKind, Option<&str>)> = changes
        .events
        .iter()
        .map(|event| (event.kind, event.session.as_deref()))
        .collect();
    assert_eq!(
        logged,
        [
            (EventKind::TaskCreated, Some("api")),
            (EventKind::TaskClaimed, Some("api"))
        ]
    );

    Ok(())
}

pub(crate) async fn a_task_stores_the_account_identifier_of_its_creator(
    store: &dyn Store,
) -> TestResult {
    // Arrange
    seed(store).await?;
    let by_hubot = NewTask {
        creator: hubot(),
        ..new_task("By hubot")?
    };

    // Act
    let by_octocat = store
        .create_task(&key()?, new_task("By octocat")?)
        .await?
        .value;
    let by_hubot = store.create_task(&key()?, by_hubot).await?.value;
    let read = store.task(&key()?, by_hubot.task.number, None).await?;

    // Assert
    assert_eq!(by_octocat.task.created_by_github_id, Some(OWNER));
    assert_eq!(by_hubot.task.created_by_github_id, Some(STRANGER));
    assert_eq!(read.entry.task.created_by, "hubot");
    assert_eq!(read.entry.task.created_by_github_id, Some(STRANGER));

    Ok(())
}

pub(crate) async fn a_created_event_carries_the_session_label_a_caller_gives(
    store: &dyn Store,
) -> TestResult {
    // Arrange
    seed(store).await?;
    let labeled = NewTask {
        session: Some("sync sonnet".to_owned()),
        ..new_task("Labeled")?
    };
    let claimed = NewTask {
        claim: Some(claim(hubot(), "clm_1", at(0), false)?),
        creator: hubot(),
        session: Some("ignored".to_owned()),
        ..new_task("Claimed")?
    };

    // Act
    store.create_task(&key()?, labeled).await?;
    store.create_task(&key()?, new_task("Unlabeled")?).await?;
    store.create_task(&key()?, claimed).await?;
    let changes = store.changes(&key()?, 0, 10).await?;

    // Assert
    let created: Vec<(Option<u64>, Option<&str>)> = changes
        .events
        .iter()
        .filter(|event| event.kind == EventKind::TaskCreated)
        .map(|event| (event.task, event.session.as_deref()))
        .collect();
    assert_eq!(
        created,
        [
            (Some(1), Some("sync sonnet")),
            (Some(2), None),
            (Some(3), Some("api"))
        ]
    );

    Ok(())
}

pub(crate) async fn the_guard_refuses_similar_open_tasks_until_each_is_named(
    store: &dyn Store,
) -> TestResult {
    // Arrange
    seed(store).await?;
    create_tasks(
        store,
        &[
            "Add login rate limit",
            "Rate limit login attempts",
            "Release notes",
        ],
    )
    .await?;
    store
        .claim_task(&key()?, 2, claim(octocat(), "clm_2", at(0), false)?)
        .await?;
    store
        .cancel_task(&key()?, 1, &cancellation(), &admin(), TEST_NOW_MS)
        .await?;
    create_tasks(store, &["Login rate limits"]).await?;
    let guarded = |not_duplicates: Vec<u64>| -> TestResult<NewTask> {
        Ok(NewTask {
            guard: Some(not_duplicates),
            ..new_task("Rate limits for login")?
        })
    };

    // Act
    let refused = store.create_task(&key()?, guarded(vec![4])?).await;
    let created = store
        .create_task(&key()?, guarded(vec![2, 4])?)
        .await?
        .value;
    let unguarded = store
        .create_task(&key()?, new_task("Rate limits for login")?)
        .await?
        .value;

    // Assert
    let Err(SyncError::Refused(Refusal::PossibleDuplicates { blocking, named })) = refused else {
        return Err(SyncError::Internal(format!("{refused:?}").into()));
    };
    let numbers = |tasks: &[TaskSummary]| -> Vec<(u64, TaskState)> {
        tasks.iter().map(|task| (task.number, task.state)).collect()
    };
    assert_eq!(numbers(&blocking), [(2, TaskState::InProgress)]);
    assert_eq!(numbers(&named), [(4, TaskState::Unclaimed)]);
    assert_eq!(
        blocking[0]
            .holder
            .as_ref()
            .map(|holder| holder.github_login.as_str()),
        Some("octocat")
    );
    assert_eq!(created.task.number, 5);
    assert_eq!(unguarded.task.number, 6);

    Ok(())
}

pub(crate) async fn the_guard_never_counts_a_task_the_new_one_depends_on(
    store: &dyn Store,
) -> TestResult {
    // Arrange
    seed(store).await?;
    create_tasks(store, &["Research the cell-level model"]).await?;
    let checkpoint = |depends_on: Vec<u64>| -> TestResult<NewTask> {
        Ok(NewTask {
            depends_on,
            guard: Some(Vec::new()),
            ..new_task("Plan the cell-level stage from the model research")?
        })
    };

    // Act
    let refused = store.create_task(&key()?, checkpoint(Vec::new())?).await;
    let created = store
        .create_task(&key()?, checkpoint(vec![1])?)
        .await?
        .value;

    // Assert
    let Err(SyncError::Refused(Refusal::PossibleDuplicates { blocking, named })) = refused else {
        return Err(SyncError::Internal(format!("{refused:?}").into()));
    };
    let numbers: Vec<u64> = blocking.iter().map(|task| task.number).collect();
    assert_eq!(numbers, [1]);
    assert_eq!(named, [] as [TaskSummary; 0]);
    assert_eq!(created.task.number, 2);

    Ok(())
}

pub(crate) async fn a_retry_with_the_printed_list_passes_unless_new_work_appeared(
    store: &dyn Store,
) -> TestResult {
    // Arrange
    seed(store).await?;
    create_tasks(
        store,
        &["Add login rate limit", "Rate limit login attempts"],
    )
    .await?;
    let guarded = |not_duplicates: Vec<u64>| -> TestResult<NewTask> {
        Ok(NewTask {
            guard: Some(not_duplicates),
            ..new_task("Rate limits for login")?
        })
    };
    let numbers = |outcome: &Result<_, SyncError>| -> Option<(Vec<u64>, Vec<u64>)> {
        match outcome {
            Err(SyncError::Refused(Refusal::PossibleDuplicates { blocking, named })) => Some((
                blocking.iter().map(|task| task.number).collect(),
                named.iter().map(|task| task.number).collect(),
            )),
            _ => None,
        }
    };

    // Act
    let unknown = store.create_task(&key()?, guarded(vec![1, 9])?).await;
    let first = store.create_task(&key()?, guarded(Vec::new())?).await;
    create_tasks(store, &["Login rate limits"]).await?;
    let retried = store.create_task(&key()?, guarded(vec![2, 1])?).await;
    store
        .cancel_task(&key()?, 3, &cancellation(), &admin(), TEST_NOW_MS)
        .await?;
    let created = store
        .create_task(&key()?, guarded(vec![2, 1, 3])?)
        .await?
        .value;

    // Assert
    assert!(
        matches!(
            &unknown,
            Err(SyncError::Refused(Refusal::Invalid(message)))
                if message == "not_duplicates must name tasks of this project; there is no #9"
        ),
        "{unknown:?}"
    );
    assert_eq!(numbers(&first), Some((vec![2, 1], Vec::new())));
    assert_eq!(numbers(&retried), Some((vec![3], vec![2, 1])));
    assert_eq!(created.task.number, 4);

    Ok(())
}

pub(crate) async fn the_guard_ignores_the_words_a_projects_open_titles_share(
    store: &dyn Store,
) -> TestResult {
    // Arrange
    seed(store).await?;
    create_tasks(
        store,
        &[
            "Plan PR 1: restack a node branch",
            "Plan PR 2: open a node draft",
            "Plan PR 3: poll node checks",
            "Plan PR 4: fix node conflicts",
            "Plan PR 5: free a node worktree",
            "Plan PR 6: name node commits",
            "Plan PR 7: show node labels",
            "Plan PR 8: link node stacks",
            "Plan PR 9: read node notes",
            "Plan PR 10: retry node turns",
        ],
    )
    .await?;
    let guarded = |title: &str| -> TestResult<NewTask> {
        Ok(NewTask {
            guard: Some(Vec::new()),
            ..new_task(title)?
        })
    };

    // Act
    let distinct = store
        .create_task(&key()?, guarded("Plan PR 11: order node reviews")?)
        .await?
        .value;
    let same_work = store
        .create_task(&key()?, guarded("Plan PR 12: restack the node branch")?)
        .await;

    // Assert
    assert_eq!(distinct.task.number, 11);
    let Err(SyncError::Refused(Refusal::PossibleDuplicates { blocking, named })) = same_work else {
        return Err(SyncError::Internal(format!("{same_work:?}").into()));
    };
    let numbers: Vec<u64> = blocking.iter().map(|task| task.number).collect();
    assert_eq!(numbers, [1]);
    assert_eq!(named, Vec::<TaskSummary>::new());

    Ok(())
}

pub(crate) async fn a_task_view_answers_its_latest_events_or_all_of_them(
    store: &dyn Store,
) -> TestResult {
    // Arrange
    seed(store).await?;
    create_tasks(store, &["One", "Two"]).await?;
    store
        .claim_task(&key()?, 1, claim(octocat(), "clm_1", at(0), false)?)
        .await?;
    store
        .claim_task(&key()?, 1, claim(octocat(), "clm_1b", at(1), true)?)
        .await?;

    // Act
    let all = store.task(&key()?, 1, None).await?;
    let latest = store.task(&key()?, 1, Some(2)).await?;
    let zero = store.task(&key()?, 0, None).await;
    let missing = store.task(&key()?, 3, None).await;

    // Assert
    let kinds =
        |events: &[Event]| -> Vec<EventKind> { events.iter().map(|event| event.kind).collect() };
    assert_eq!(
        kinds(&all.events),
        [
            EventKind::TaskCreated,
            EventKind::TaskClaimed,
            EventKind::ClaimTakenOver
        ]
    );
    assert_eq!(
        kinds(&latest.events),
        [EventKind::TaskClaimed, EventKind::ClaimTakenOver]
    );
    assert_eq!(all.entry.task.updated_at_ms, TEST_NOW_MS + 1);
    assert_eq!(all.milestone.number, 1);
    assert!(matches!(
        zero,
        Err(SyncError::Refused(Refusal::TaskNotFound(0)))
    ));
    assert!(matches!(
        missing,
        Err(SyncError::Refused(Refusal::TaskNotFound(3)))
    ));

    Ok(())
}

pub(crate) async fn numbers_beyond_any_task_are_not_found(store: &dyn Store) -> TestResult {
    // Arrange
    seed(store).await?;
    create_tasks(store, &["One"]).await?;

    // Act
    let view = store.task(&key()?, u64::MAX, None).await;
    let claimed = store
        .claim_task(&key()?, u64::MAX, claim(octocat(), "clm_1", at(0), false)?)
        .await;
    let canceled = store
        .cancel_task(&key()?, u64::MAX, &cancellation(), &admin(), TEST_NOW_MS)
        .await;
    let changes = store.changes(&key()?, u64::MAX, usize::MAX).await?;
    let everything = store.changes(&key()?, 0, usize::MAX).await?;

    // Assert
    for refused in [view.err(), claimed.err(), canceled.err()] {
        assert!(
            matches!(
                refused,
                Some(SyncError::Refused(Refusal::TaskNotFound(u64::MAX)))
            ),
            "{refused:?}"
        );
    }
    assert_eq!(changes.events, Vec::new());
    assert_eq!(changes.latest_seq, 2);
    assert_eq!(everything.events.len(), 2);

    Ok(())
}

pub(crate) async fn canceling_closes_an_open_task_and_ends_its_claim(
    store: &dyn Store,
) -> TestResult {
    // Arrange
    seed(store).await?;
    create_tasks(store, &["One"]).await?;
    store
        .claim_task(&key()?, 1, claim(octocat(), "clm_1", at(0), false)?)
        .await?;

    let reason = Cancellation::new("Superseded\nby #2", Some("triage"))?;

    // Act
    let canceled = store
        .cancel_task(&key()?, 1, &reason, &admin(), TEST_NOW_MS + 7)
        .await?;
    let again = store
        .cancel_task(&key()?, 1, &cancellation(), &admin(), TEST_NOW_MS + 8)
        .await;
    let missing = store
        .cancel_task(&key()?, 2, &cancellation(), &admin(), TEST_NOW_MS)
        .await;
    let changes = store.changes(&key()?, 3, 10).await?;

    // Assert
    assert_eq!(canceled.entry.task.status, TaskStatus::Canceled);
    assert_eq!(canceled.entry.task.closed_at_ms, Some(TEST_NOW_MS + 7));
    assert_eq!(canceled.entry.hold, None);
    assert_eq!(
        canceled.entry.task.summary.as_deref(),
        Some("Superseded\nby #2")
    );
    assert_eq!(canceled.entry.task.result_url, None);
    assert_eq!(
        store.task(&key()?, 1, None).await?.entry.task.summary,
        canceled.entry.task.summary
    );
    assert!(matches!(
        again,
        Err(SyncError::Refused(Refusal::TaskClosed {
            by_merge: false,
            number: 1,
            status: TaskStatus::Canceled
        }))
    ));
    assert!(matches!(
        missing,
        Err(SyncError::Refused(Refusal::TaskNotFound(2)))
    ));
    assert_eq!(
        changes.events.len(),
        2,
        "the cancellation and the milestone it closed"
    );
    assert_eq!(changes.events[0].kind, EventKind::TaskCanceled);
    assert_eq!(changes.events[0].actor, "admin");
    assert_eq!(changes.events[0].session.as_deref(), Some("triage"));
    assert_eq!(changes.events[0].body.as_deref(), Some("Superseded\nby #2"));

    Ok(())
}
