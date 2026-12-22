//! A task's block: kept with the time it was first blocked, logged, left
//! out of a claim, cleared by closing the task, and answered by the status
//! and the roadmap.

use ag_sync_types::block::{Request, WaitInput};
use ag_sync_types::model::{Actor, Blocked, EventKind, RoadmapScope, TaskLink, Wait};
use ag_sync_types::roadmap::{OpenRead, RoadmapLimits};

use super::support_test::{TestResult, admin, at, cancellation, claim, create_tasks, key, seed};
use crate::clock::test_support::TEST_NOW_MS;
use crate::domain::link::LinkChange;
use crate::domain::refusal::{Refusal, SyncError};
use crate::domain::secret::SecretHash;
use crate::domain::task::{Finish, TaskStatus};
use crate::service::test_support::octocat;
use crate::store::{StatusLimits, Store};

/// Blocks task `number` for `reason`, or unblocks it with `note` when there
/// is no reason, as `admin` with the label `triage`, `offset_ms` after
/// [`TEST_NOW_MS`], and returns whether it changed the task.
async fn set(
    store: &dyn Store,
    number: u64,
    (reason, note): (Option<&str>, Option<&str>),
    offset_ms: u64,
) -> Result<bool, SyncError> {
    let request =
        Request::new(reason, note, &WaitInput::default(), TEST_NOW_MS).map_err(Refusal::Invalid)?;
    let (_, changed) = store
        .set_task_blocked(
            &key()?,
            number,
            request,
            &admin(),
            Some("triage".to_owned()),
            TEST_NOW_MS + offset_ms,
        )
        .await?;

    Ok(changed)
}

/// Returns the block of task `number`.
async fn block_of(store: &dyn Store, number: u64) -> TestResult<Option<Blocked>> {
    Ok(store.task(&key()?, number, None).await?.entry.task.blocked)
}

/// Returns a block for `reason` since `offset_ms` after [`TEST_NOW_MS`].
fn blocked(reason: &str, offset_ms: u64) -> Blocked {
    Blocked {
        reason: reason.to_owned(),
        since_ms: TEST_NOW_MS + offset_ms,
        waits_on: Wait::Outside,
        check_at_ms: None,
    }
}

pub(crate) async fn a_block_keeps_its_first_time_and_each_change_is_logged(
    store: &dyn Store,
) -> TestResult {
    // Arrange
    seed(store).await?;
    create_tasks(store, &["Sign the app"]).await?;
    store
        .claim_task(&key()?, 1, claim(octocat(), "clm_1", at(0), false)?)
        .await?;

    // Act
    let first = set(store, 1, (Some("the owner's decision"), None), 0).await?;
    let first_block = block_of(store, 1).await?;
    let same = set(store, 1, (Some("the owner's decision"), None), 10).await?;
    let other = set(store, 1, (Some("access to the account"), None), 20).await?;
    let replaced = block_of(store, 1).await?;
    let unblocked = set(store, 1, (None, Some("granted")), 30).await?;
    let again = set(store, 1, (None, None), 40).await?;
    let view = store.task(&key()?, 1, None).await?;

    // Assert
    assert_eq!(
        (first, same, other, unblocked, again),
        (true, false, true, true, false)
    );
    assert_eq!(first_block, Some(blocked("the owner's decision", 0)));
    assert_eq!(
        replaced,
        Some(blocked("access to the account", 0)),
        "another reason keeps the time it was first blocked"
    );
    assert_eq!(view.entry.task.blocked, None);
    assert!(view.entry.hold.is_some(), "a block changes no claim");
    let changes: Vec<(EventKind, Option<&str>, Option<&str>)> = view
        .events
        .iter()
        .skip(2)
        .map(|event| (event.kind, event.body.as_deref(), event.session.as_deref()))
        .collect();
    assert_eq!(
        changes,
        [
            (
                EventKind::TaskBlocked,
                Some("the owner's decision"),
                Some("triage")
            ),
            (
                EventKind::TaskBlocked,
                Some("access to the account"),
                Some("triage")
            ),
            (EventKind::TaskUnblocked, Some("granted"), Some("triage")),
        ],
        "a request that changes nothing appends nothing"
    );

    Ok(())
}

pub(crate) async fn closing_a_blocked_task_clears_its_block_without_an_unblocking(
    store: &dyn Store,
) -> TestResult {
    // Arrange
    seed(store).await?;
    create_tasks(store, &["Finished", "Canceled"]).await?;
    set(store, 1, (Some("a review"), None), 0).await?;
    set(store, 2, (Some("a decision"), None), 0).await?;
    store
        .claim_task(&key()?, 1, claim(octocat(), "clm_1", at(0), false)?)
        .await?;

    // Act
    store
        .finish_task(
            &key()?,
            1,
            SecretHash::of("clm_1"),
            &octocat(),
            Finish::new("Done", None)?,
            TEST_NOW_MS + 10,
        )
        .await?;
    store
        .cancel_task(&key()?, 2, &cancellation(), &admin(), TEST_NOW_MS + 10)
        .await?;
    let blocking = set(store, 2, (Some("a decision"), None), 20).await;
    let unblocking = set(store, 1, (None, None), 20).await;
    let missing = set(store, 9, (None, None), 20).await;
    let finished = store.task(&key()?, 1, None).await?;
    let canceled = store.task(&key()?, 2, None).await?;

    // Assert
    assert_eq!(finished.entry.task.blocked, None);
    assert_eq!(canceled.entry.task.blocked, None);
    let kinds = |events: &[crate::domain::event::Event]| -> Vec<EventKind> {
        events.iter().map(|event| event.kind).collect()
    };
    assert_eq!(
        kinds(&finished.events),
        [
            EventKind::TaskCreated,
            EventKind::TaskBlocked,
            EventKind::TaskClaimed,
            EventKind::TaskFinished
        ],
        "closing a blocked task appends no unblocking"
    );
    assert_eq!(
        kinds(&canceled.events),
        [
            EventKind::TaskCreated,
            EventKind::TaskBlocked,
            EventKind::TaskCanceled
        ]
    );
    assert!(
        matches!(
            blocking,
            Err(SyncError::Refused(Refusal::TaskClosed {
                number: 2,
                status: TaskStatus::Canceled
            }))
        ),
        "{blocking:?}"
    );
    assert!(
        matches!(
            unblocking,
            Err(SyncError::Refused(Refusal::TaskClosed {
                number: 1,
                status: TaskStatus::Done
            }))
        ),
        "{unblocking:?}"
    );
    assert!(
        matches!(missing, Err(SyncError::Refused(Refusal::TaskNotFound(9)))),
        "{missing:?}"
    );

    Ok(())
}

pub(crate) async fn the_status_and_the_roadmap_answer_blocked_tasks(
    store: &dyn Store,
) -> TestResult {
    // Arrange
    seed(store).await?;
    create_tasks(store, &["One", "Two", "Three", "Four"]).await?;
    set(store, 3, (Some("first"), None), 0).await?;
    set(store, 2, (Some("held"), None), 10).await?;
    set(store, 1, (Some("second"), None), 10).await?;
    store
        .claim_task(&key()?, 2, claim(octocat(), "clm_2", at(0), false)?)
        .await?;
    let link = TaskLink {
        label: Some("branch".to_owned()),
        target: "sync-blocks".to_owned(),
    };
    store
        .change_task_links(
            &key()?,
            2,
            LinkChange {
                add: vec![link.clone()],
                remove: Vec::new(),
            },
            &admin(),
            None,
            TEST_NOW_MS,
        )
        .await?;
    let cut = StatusLimits {
        blocked: 2,
        ..StatusLimits::ANSWER
    };

    // Act
    let status = store.status(&key()?, StatusLimits::ANSWER, at(0)).await?;
    let bounded = store.status(&key()?, cut, at(0)).await?;
    let roadmap = store
        .roadmap(
            &key()?,
            RoadmapScope::All,
            None,
            RoadmapLimits::ANSWER,
            at(0),
        )
        .await?;

    // Assert
    let numbers = |entries: &[crate::domain::task::TaskEntry]| -> Vec<u64> {
        entries.iter().map(|entry| entry.task.number).collect()
    };
    assert_eq!(
        numbers(&status.blocked),
        [3, 1, 2],
        "the longest blocked first, the lower number among equals"
    );
    assert_eq!(numbers(&bounded.blocked), [3, 1]);
    assert_eq!(status.blocked[0].task.brief, "", "a status shows no brief");
    assert_eq!(status.active.len(), 1, "a blocked held task stays held");
    let open = match roadmap.open {
        OpenRead::Tasks(open) => open,
        OpenRead::Counted(_) => Vec::new(),
    };
    let read: Vec<(u64, Option<Blocked>, Option<TaskLink>)> = open
        .into_iter()
        .map(|task| (task.number, task.blocked, task.link))
        .collect();
    assert_eq!(
        read,
        [
            (1, Some(blocked("second", 10)), None),
            (2, Some(blocked("held", 10)), Some(link)),
            (3, Some(blocked("first", 0)), None),
            (4, None, None),
        ]
    );

    Ok(())
}

/// A day, in milliseconds.
const DAY_MS: u64 = 24 * 60 * 60 * 1_000;

/// Blocks task `number` for `reason` as `admin` on the wait named
/// `waits_on`, which for `person` is `octocat`, to be checked `check_in_ms`
/// after [`TEST_NOW_MS`], and returns the block the store answered.
async fn wait(
    store: &dyn Store,
    number: u64,
    reason: &str,
    waits_on: &str,
    check_in_ms: Option<u64>,
) -> TestResult<Option<Blocked>> {
    let member = Actor {
        github_id: octocat().github_id,
        github_login: octocat().github_login,
    };
    let input = WaitInput {
        check_at_ms: check_in_ms.map(|check_in_ms| TEST_NOW_MS + check_in_ms),
        member: (waits_on == "person").then_some(&member),
        waits_on: Some(waits_on),
    };
    let request =
        Request::new(Some(reason), None, &input, TEST_NOW_MS).map_err(Refusal::Invalid)?;
    let (entry, _) = store
        .set_task_blocked(&key()?, number, request, &admin(), None, TEST_NOW_MS)
        .await?;

    Ok(entry.task.blocked)
}

/// Returns the wait on `octocat`.
fn on_octocat() -> Wait {
    Wait::Person {
        github_id: octocat().github_id,
        github_login: octocat().github_login,
    }
}

pub(crate) async fn a_block_keeps_its_wait_and_check_date_and_every_read_answers_them(
    store: &dyn Store,
) -> TestResult {
    // Arrange
    seed(store).await?;
    create_tasks(store, &["Review", "Embargo", "Vendor", "Answer"]).await?;
    store
        .claim_task(&key()?, 1, claim(octocat(), "clm_1", at(0), false)?)
        .await?;
    let expected = |reason: &str, waits_on: Wait, check_in_ms: Option<u64>| Blocked {
        check_at_ms: check_in_ms.map(|check_in_ms| TEST_NOW_MS + check_in_ms),
        waits_on,
        ..blocked(reason, 0)
    };
    let blocks = [
        expected("the review", on_octocat(), Some(DAY_MS)),
        expected("the embargo", Wait::Date, Some(2 * DAY_MS)),
        expected("the vendor", Wait::Outside, Some(3 * DAY_MS)),
        expected("an answer", Wait::Outside, None),
    ];

    // Act
    let answered = [
        wait(store, 1, "the review", "person", Some(DAY_MS)).await?,
        wait(store, 2, "the embargo", "date", Some(2 * DAY_MS)).await?,
        wait(store, 3, "the vendor", "outside", Some(3 * DAY_MS)).await?,
        wait(store, 4, "an answer", "outside", None).await?,
    ];
    let mut read = Vec::new();
    for number in 1..=4 {
        read.push(block_of(store, number).await?);
    }
    let status = store.status(&key()?, StatusLimits::ANSWER, at(0)).await?;
    let roadmap = store
        .roadmap(
            &key()?,
            RoadmapScope::All,
            None,
            RoadmapLimits::ANSWER,
            at(0),
        )
        .await?;

    // Assert
    let blocks = blocks.map(Some);
    assert_eq!(answered, blocks);
    assert_eq!(read, blocks);
    let listed: Vec<Option<Blocked>> = status
        .blocked
        .iter()
        .map(|entry| entry.task.blocked.clone())
        .collect();
    assert_eq!(listed, blocks);
    let held: Vec<Option<Blocked>> = status
        .active
        .iter()
        .map(|entry| entry.task.blocked.clone())
        .collect();
    assert_eq!(held, blocks[..1]);
    let OpenRead::Tasks(open) = roadmap.open else {
        return Err(SyncError::Internal("the open tasks were counted".into()));
    };
    let open: Vec<Option<Blocked>> = open.into_iter().map(|task| task.blocked).collect();
    assert_eq!(open, blocks);

    Ok(())
}

pub(crate) async fn another_wait_replaces_the_one_before_and_unblocking_clears_it(
    store: &dyn Store,
) -> TestResult {
    // Arrange
    seed(store).await?;
    create_tasks(store, &["Review"]).await?;

    // Act
    let mut read = Vec::new();
    for (waits_on, check_in_ms) in [
        ("person", Some(DAY_MS)),
        ("person", Some(2 * DAY_MS)),
        ("date", Some(2 * DAY_MS)),
        ("person", Some(DAY_MS)),
        ("outside", None),
        ("date", Some(DAY_MS)),
    ] {
        wait(store, 1, "the review", waits_on, check_in_ms).await?;
        read.push(
            block_of(store, 1)
                .await?
                .map(|blocked| (blocked.waits_on, blocked.check_at_ms)),
        );
    }
    let unblocked = set(store, 1, (None, None), 10).await?;
    let cleared = block_of(store, 1).await?;
    set(store, 1, (Some("the review"), None), 20).await?;
    let again = block_of(store, 1).await?;

    // Assert
    let (day, two_days) = (Some(TEST_NOW_MS + DAY_MS), Some(TEST_NOW_MS + 2 * DAY_MS));
    assert_eq!(
        read,
        [
            Some((on_octocat(), day)),
            Some((on_octocat(), two_days)),
            Some((Wait::Date, two_days)),
            Some((on_octocat(), day)),
            Some((Wait::Outside, None)),
            Some((Wait::Date, day)),
        ]
    );
    assert!(unblocked);
    assert_eq!(cleared, None);
    assert_eq!(
        again,
        Some(blocked("the review", 20)),
        "a later block keeps nothing of the wait before it"
    );

    Ok(())
}

pub(crate) async fn closing_a_task_clears_what_its_block_waits_on(store: &dyn Store) -> TestResult {
    // Arrange: a task to finish and one to cancel for each wait.
    seed(store).await?;
    create_tasks(store, &["One", "Two", "Three", "Four", "Five", "Six"]).await?;
    for (number, waits_on) in [
        (1, "person"),
        (2, "person"),
        (3, "date"),
        (4, "date"),
        (5, "outside"),
        (6, "outside"),
    ] {
        wait(store, number, "a wait", waits_on, Some(DAY_MS)).await?;
    }

    // Act
    for number in [1, 3, 5] {
        let claim_id = format!("clm_{number}");
        store
            .claim_task(&key()?, number, claim(octocat(), &claim_id, at(0), false)?)
            .await?;
        store
            .finish_task(
                &key()?,
                number,
                SecretHash::of(&claim_id),
                &octocat(),
                Finish::new("Done", None)?,
                TEST_NOW_MS + 10,
            )
            .await?;
        store
            .cancel_task(
                &key()?,
                number + 1,
                &cancellation(),
                &admin(),
                TEST_NOW_MS + 10,
            )
            .await?;
    }

    // Assert
    for number in 1..=6 {
        let task = store.task(&key()?, number, None).await?.entry.task;
        let closed = if number % 2 == 1 {
            TaskStatus::Done
        } else {
            TaskStatus::Canceled
        };
        assert_eq!((task.status, task.blocked), (closed, None), "#{number}");
    }

    Ok(())
}
