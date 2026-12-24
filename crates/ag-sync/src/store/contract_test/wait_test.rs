//! The waits of blocks: listed until Sync acted on their date, ended once
//! when they wait on a date alone, and told once per task and date to the
//! member they wait on.

use ag_sync_types::block::Request;
use ag_sync_types::model::{EventKind, Wait};

use super::invitation_test::{invitation, invitation_id};
use super::support_test::{
    Noticed, OWNER, STRANGER, TestResult, admin, cancellation, create_tasks, key, new_milestone,
    new_task, owned, project, seed,
};
use crate::clock::test_support::TEST_NOW_MS;
use crate::domain::notice::{Notice, NoticeChange, NoticeEnding, NoticeStatus, WaitKey};
use crate::domain::project::ProjectAccess;
use crate::domain::refusal::{Refusal, SyncError};
use crate::domain::wait::{DATE_PASSED_BODY, NextWait, SESSION, SentWait};
use crate::notice::NoticeOutcome;
use crate::service::test_support::{PROJECT_KEY, hubot};
use crate::store::{Seed, Store};

/// The key of the second project the scenarios use, which sorts before
/// [`PROJECT_KEY`].
const OTHER: &str = "abacus";

/// Returns the wait on `hubot`.
fn on_hubot() -> Wait {
    Wait::Person {
        github_id: STRANGER,
        github_login: hubot().github_login,
    }
}

/// Returns the notice that tells [`STRANGER`] of task `task`'s date
/// `check_at_ms`.
pub(super) fn notice(task: u64, check_at_ms: u64) -> WaitKey {
    WaitKey {
        task,
        check_at_ms,
        recipient_github_id: STRANGER,
    }
}

/// Makes [`STRANGER`] a member of the project `access` names, through the
/// invitation numbered `number`.
pub(super) async fn admit_hubot(
    store: &dyn Store,
    access: &ProjectAccess,
    number: u64,
) -> TestResult {
    store
        .invite(access, invitation(number, STRANGER, 0)?)
        .await?;
    store
        .accept_invitation(STRANGER, &invitation_id(number)?, TEST_NOW_MS)
        .await?;

    Ok(())
}

/// Blocks task `number` of the project `access` names as `admin` on
/// `waits_on` until `check_at_ms`.
async fn block(
    store: &dyn Store,
    access: &ProjectAccess,
    number: u64,
    waits_on: Wait,
    check_at_ms: Option<u64>,
) -> TestResult {
    let request = Request::Block {
        check_at_ms,
        reason: "a wait".to_owned(),
        wait: waits_on,
    };
    store
        .set_task_blocked(access, number, request, &admin(), None, TEST_NOW_MS)
        .await?;

    Ok(())
}

/// Has task `key.task` of the project `access` names wait on the member of
/// `key` until its date, records the notice, and returns whether it was new.
pub(super) async fn record(
    store: &dyn Store,
    access: &ProjectAccess,
    key: WaitKey,
    now_ms: u64,
) -> TestResult<bool> {
    let on_the_member = Wait::Person {
        github_id: key.recipient_github_id,
        github_login: "member".to_owned(),
    };
    block(
        store,
        access,
        key.task,
        on_the_member,
        Some(key.check_at_ms),
    )
    .await?;

    store.insert_wait_notice(access, key, now_ms).await
}

/// Creates the project [`OTHER`] with its task 1 and [`STRANGER`] as a member,
/// and returns it as its owner
/// asks for it.
async fn seed_other(store: &dyn Store) -> TestResult<ProjectAccess> {
    let other = owned(OTHER, OWNER)?;
    store
        .create_project(project(OTHER)?, Seed::default())
        .await?;
    store
        .create_milestone(&other, new_milestone("Ship")?)
        .await?;
    store.create_task(&other, new_task("Elsewhere")?).await?;
    admit_hubot(store, &other, 2).await?;

    Ok(other)
}

/// Returns the project, task, date, and member of each of `waits`.
fn listed(waits: &[NextWait]) -> Vec<(&str, u64, u64, Option<u64>)> {
    waits
        .iter()
        .map(|wait| {
            (
                wait.project.key.as_str(),
                wait.task,
                wait.check_at_ms,
                wait.recipient_github_id,
            )
        })
        .collect()
}

pub(crate) async fn the_next_waits_are_the_dates_and_the_members_not_yet_told_by_date_across_projects(
    store: &dyn Noticed,
) -> TestResult {
    // Arrange: a wait of each kind, a told member, and a closed task.
    seed(store).await?;
    admit_hubot(store, &key()?, 1).await?;
    create_tasks(
        store,
        &["Date", "Person", "Vendor", "Told", "Closed", "Free"],
    )
    .await?;
    let other = seed_other(store).await?;
    let own = key()?;
    block(store, &own, 1, Wait::Date, Some(500)).await?;
    block(store, &own, 2, on_hubot(), Some(300)).await?;
    block(store, &own, 3, Wait::Outside, Some(100)).await?;
    block(store, &own, 4, on_hubot(), Some(200)).await?;
    block(store, &own, 5, Wait::Date, Some(100)).await?;
    block(store, &other, 1, Wait::Date, Some(500)).await?;
    store.insert_wait_notice(&own, notice(4, 200), 250).await?;
    store
        .cancel_task(&own, 5, &cancellation(), &admin(), TEST_NOW_MS)
        .await?;

    // Act
    let all = store.next_waits(10).await?;
    let limited = store.next_waits(1).await?;
    block(store, &own, 4, on_hubot(), Some(900)).await?;
    let moved = store.next_waits(10).await?;

    // Assert
    assert_eq!(
        listed(&all),
        [
            (PROJECT_KEY, 2, 300, Some(STRANGER)),
            (OTHER, 1, 500, None),
            (PROJECT_KEY, 1, 500, None),
        ],
        "the earliest first, then by project key"
    );
    assert_eq!(all[0].project, own.project);
    assert_eq!(limited, all[..1]);
    assert_eq!(
        listed(&moved).last(),
        Some(&(PROJECT_KEY, 4, 900, Some(STRANGER))),
        "a date that moves is one the member was not told of"
    );

    Ok(())
}

pub(crate) async fn a_block_whose_date_passed_ends_once_as_the_account_that_set_it(
    store: &dyn Noticed,
) -> TestResult {
    // Arrange
    seed(store).await?;
    create_tasks(store, &["Publish"]).await?;
    let date = TEST_NOW_MS + 100;
    block(store, &key()?, 1, Wait::Date, Some(date)).await?;

    // Act
    let early = store.end_date_wait(&key()?, 1, date - 1).await?;
    let ended = store.end_date_wait(&key()?, 1, date).await?;
    let again = store.end_date_wait(&key()?, 1, date + 1).await?;
    let view = store.task(&key()?, 1, None).await?;

    // Assert
    assert_eq!((early, ended, again), (false, true, false));
    assert_eq!(view.entry.task.blocked, None);
    assert_eq!(view.entry.task.updated_at_ms, date);
    let unblocked: Vec<(&str, Option<&str>, Option<&str>, u64)> = view
        .events
        .iter()
        .filter(|event| event.kind == EventKind::TaskUnblocked)
        .map(|event| {
            (
                event.actor.as_str(),
                event.session.as_deref(),
                event.body.as_deref(),
                event.at_ms,
            )
        })
        .collect();
    assert_eq!(
        unblocked,
        [(
            admin().github_login.as_str(),
            Some(SESSION),
            Some(DATE_PASSED_BODY),
            date
        )]
    );
    assert_eq!(store.next_waits(10).await?, []);

    Ok(())
}

pub(crate) async fn a_block_that_was_cleared_or_changed_or_waits_for_no_date_is_left_alone(
    store: &dyn Noticed,
) -> TestResult {
    // Arrange
    seed(store).await?;
    admit_hubot(store, &key()?, 1).await?;
    create_tasks(store, &["Cleared", "Moved", "Outside", "Person", "Closed"]).await?;
    let own = key()?;
    let date = TEST_NOW_MS + 100;
    for number in 1..=5 {
        block(store, &own, number, Wait::Date, Some(date)).await?;
    }
    store
        .set_task_blocked(&own, 1, Request::Unblock(None), &admin(), None, TEST_NOW_MS)
        .await?;
    block(store, &own, 2, Wait::Date, Some(date + 100)).await?;
    block(store, &own, 3, Wait::Outside, Some(date)).await?;
    block(store, &own, 4, on_hubot(), Some(date)).await?;
    store
        .cancel_task(&own, 5, &cancellation(), &admin(), TEST_NOW_MS)
        .await?;
    let before = store.changes(&own, 0, 100).await?;
    let mut blocks = Vec::new();
    for number in 1..=5 {
        blocks.push(store.task(&own, number, None).await?.entry.task.blocked);
    }

    // Act
    let mut ended = Vec::new();
    for number in 1..=5 {
        ended.push(store.end_date_wait(&own, number, date).await?);
    }

    // Assert
    assert_eq!(ended, [false; 5]);
    assert_eq!(store.changes(&own, 0, 100).await?, before);
    for (number, blocked) in (1..=5).zip(blocks) {
        let after = store.task(&own, number, None).await?.entry.task.blocked;
        assert_eq!(after, blocked, "#{number}");
    }

    Ok(())
}

pub(crate) async fn a_wait_notice_is_recorded_once_per_task_and_date_whoever_it_tells(
    store: &dyn Noticed,
) -> TestResult {
    // Arrange
    seed(store).await?;
    admit_hubot(store, &key()?, 1).await?;
    create_tasks(store, &["One", "Two"]).await?;
    let own = key()?;
    let to_owner = WaitKey {
        recipient_github_id: OWNER,
        ..notice(1, 40)
    };

    // Act
    let first = record(store, &own, notice(1, 40), 100).await?;
    let again = record(store, &own, notice(1, 40), 200).await?;
    let another_member = record(store, &own, to_owner, 200).await?;
    let another_date = record(store, &own, notice(1, 50), 90).await?;
    let another_task = record(store, &own, notice(2, 40), 100).await?;
    let next = store.next_wait_notices(10).await?;
    let limited = store.next_wait_notices(1).await?;

    // Assert
    assert_eq!(
        [first, again, another_member, another_date, another_task],
        [true, false, false, true, true]
    );
    assert_eq!(
        store.wait_notice(&own.project, notice(1, 40)).await?,
        Some(Notice::new(notice(1, 40), 100, 100)),
        "it is due at once"
    );
    assert_eq!(store.wait_notice(&own.project, to_owner).await?, None);
    let keys: Vec<WaitKey> = next.iter().map(|due| due.notice.key).collect();
    assert_eq!(keys, [notice(1, 50), notice(1, 40), notice(2, 40)]);
    assert!(next.iter().all(|due| due.project == own.project));
    assert_eq!(limited, next[..1]);

    Ok(())
}

pub(crate) async fn a_wait_notice_is_recorded_only_while_the_block_waits_on_the_member_until_the_date(
    store: &dyn Noticed,
) -> TestResult {
    // Arrange
    seed(store).await?;
    admit_hubot(store, &key()?, 1).await?;
    create_tasks(store, &["Free", "Member", "Date", "Closed"]).await?;
    let own = key()?;
    for number in [2, 4] {
        block(store, &own, number, on_hubot(), Some(40)).await?;
    }
    block(store, &own, 3, Wait::Date, Some(40)).await?;
    store
        .cancel_task(&own, 4, &cancellation(), &admin(), TEST_NOW_MS)
        .await?;
    let to_owner = WaitKey {
        recipient_github_id: OWNER,
        ..notice(2, 40)
    };

    // Act
    let mut refused = Vec::new();
    for key in [
        notice(1, 40),
        to_owner,
        notice(2, 50),
        notice(3, 40),
        notice(4, 40),
    ] {
        refused.push(store.insert_wait_notice(&own, key, 100).await?);
    }
    let none = store.next_wait_notices(10).await?;
    let current = store.insert_wait_notice(&own, notice(2, 40), 100).await?;

    // Assert
    assert_eq!(refused, [false; 5]);
    assert_eq!(none, []);
    assert!(current, "a refused one takes no place");

    Ok(())
}

pub(crate) async fn a_wait_notice_is_put_off_retried_and_ended_as_the_worker_decides(
    store: &dyn Noticed,
) -> TestResult {
    // Arrange
    seed(store).await?;
    admit_hubot(store, &key()?, 1).await?;
    create_tasks(store, &["One"]).await?;
    let own = key()?;
    let changes = [
        NoticeChange::Defer { due_at_ms: 900 },
        NoticeChange::Retry { due_at_ms: 800 },
        NoticeChange::End(NoticeEnding::Answered(NoticeOutcome::Sent)),
        NoticeChange::End(NoticeEnding::Answered(NoticeOutcome::Unconfigured)),
        NoticeChange::End(NoticeEnding::Obsolete),
        NoticeChange::End(NoticeEnding::Failed),
    ];
    for date in 0..6 {
        record(store, &own, notice(1, date), 100).await?;
    }

    // Act
    let mut outcomes = Vec::new();
    for (date, change) in (0..).zip(changes) {
        outcomes.push(
            store
                .change_wait_notice(&own, notice(1, date), change, 200)
                .await?,
        );
    }
    let ended_again = store
        .change_wait_notice(&own, notice(1, 2), changes[1], 300)
        .await?;
    let missing = store
        .change_wait_notice(&own, notice(1, 9), changes[1], 300)
        .await?;
    let mut kept = Vec::new();
    for date in 0..6 {
        kept.push(store.wait_notice(&own.project, notice(1, date)).await?);
    }
    let pending = store.next_wait_notices(10).await?;

    // Assert
    assert_eq!(outcomes, [true; 6]);
    assert_eq!((ended_again, missing), (false, false));
    let states: Vec<_> = kept
        .iter()
        .flatten()
        .map(|kept| (kept.status, kept.outcome, kept.attempts, kept.due_at_ms))
        .collect();
    assert_eq!(
        states,
        [
            (NoticeStatus::Pending, None, 0, 900),
            (NoticeStatus::Pending, None, 1, 800),
            (NoticeStatus::Sent, Some(NoticeOutcome::Sent), 1, 100),
            (
                NoticeStatus::Skipped,
                Some(NoticeOutcome::Unconfigured),
                1,
                100
            ),
            (NoticeStatus::Obsolete, None, 0, 100),
            (NoticeStatus::Failed, None, 1, 100),
        ]
    );
    assert!(
        kept.iter()
            .flatten()
            .all(|kept| (kept.created_at_ms, kept.updated_at_ms) == (100, 200))
    );
    let keys: Vec<WaitKey> = pending.iter().map(|due| due.notice.key).collect();
    assert_eq!(
        keys,
        [notice(1, 1), notice(1, 0)],
        "the pending ones, the earliest due first"
    );

    Ok(())
}

pub(crate) async fn the_sent_wait_notices_of_a_member_are_read_across_projects_latest_first(
    store: &dyn Noticed,
) -> TestResult {
    // Arrange: sent at 200, 300, and 300, one to the owner, and one skipped.
    seed(store).await?;
    admit_hubot(store, &key()?, 1).await?;
    create_tasks(store, &["One", "Two"]).await?;
    let own = key()?;
    let other = seed_other(store).await?;
    let to_owner = WaitKey {
        recipient_github_id: OWNER,
        ..notice(1, 3)
    };
    let sent = NoticeOutcome::Sent;
    for (access, key, outcome, at_ms) in [
        (&own, notice(1, 1), sent, 200),
        (&own, notice(2, 1), sent, 300),
        (&other, notice(1, 1), sent, 300),
        (&own, notice(1, 2), NoticeOutcome::OptedOut, 300),
        (&own, to_owner, sent, 300),
    ] {
        record(store, access, key, 100).await?;
        let change = NoticeChange::End(NoticeEnding::Answered(outcome));
        store.change_wait_notice(access, key, change, at_ms).await?;
    }
    record(store, &own, notice(2, 9), 100).await?;

    // Act
    let all = store.sent_wait_notices(STRANGER, 199).await?;
    let later = store.sent_wait_notices(STRANGER, 200).await?;

    // Assert
    let expected = |access: &ProjectAccess, task, sent_at_ms| SentWait {
        project: access.project.key.clone(),
        sent_at_ms,
        task,
    };
    assert_eq!(
        all,
        [
            expected(&other, 1, 300),
            expected(&own, 2, 300),
            expected(&own, 1, 200),
        ]
    );
    assert_eq!(later, all[..2], "only those after the time");

    Ok(())
}

pub(crate) async fn a_wait_needs_a_task_of_the_project_and_a_member_asking(
    store: &dyn Noticed,
) -> TestResult {
    // Arrange
    seed(store).await?;
    create_tasks(store, &["One"]).await?;
    let own = key()?;
    let stranger = owned(PROJECT_KEY, STRANGER)?;
    let change = NoticeChange::End(NoticeEnding::Failed);

    // Act
    let no_task = [
        store.insert_wait_notice(&own, notice(3, 1), 100).await,
        store.end_date_wait(&own, 3, 100).await,
    ];
    let no_member = [
        store.insert_wait_notice(&stranger, notice(1, 1), 100).await,
        store.end_date_wait(&stranger, 1, 100).await,
        store
            .change_wait_notice(&stranger, notice(1, 1), change, 100)
            .await,
    ];

    // Assert
    for outcome in no_task {
        assert!(
            matches!(outcome, Err(SyncError::Refused(Refusal::TaskNotFound(3)))),
            "{outcome:?}"
        );
    }
    for outcome in no_member {
        assert!(
            matches!(outcome, Err(SyncError::Refused(Refusal::ProjectNotFound))),
            "{outcome:?}"
        );
    }

    Ok(())
}
