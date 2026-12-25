//! Stale-claim notices: one per task and quiet however often it is
//! inserted, listed by when they are due, changed together over several
//! projects, and told apart by the account that held the claim.

use ag_sync_types::human_input::Topic;
use futures_util::future::join_all;

use super::support_test::{
    Noticed, OWNER, STRANGER, TestResult, at, claim, create_tasks, key, new_milestone, new_task,
    owned, project, seed,
};
use crate::clock::test_support::TEST_NOW_MS;
use crate::domain::notice::{
    DueNotice, Notice, NoticeChange, NoticeEnding, NoticeStatus, StaleKey,
};
use crate::domain::project::ProjectId;
use crate::domain::refusal::{Refusal, SyncError};
use crate::notice::NoticeOutcome;
use crate::service::test_support::{PROJECT_KEY, STALE_AFTER_MS, hubot, octocat};
use crate::store::{Seed, Store};

/// The key of the second project the scenarios use, which sorts before
/// [`PROJECT_KEY`].
pub(crate) const OTHER: &str = "abacus";

/// Returns the first notice of task `task`'s claim, quiet since
/// `quiet_since_ms`.
fn first(task: u64, quiet_since_ms: u64) -> StaleKey {
    StaleKey {
        task,
        quiet_since_ms,
        reminder: false,
    }
}

/// Returns the reminder of task `task`'s claim, quiet since
/// `quiet_since_ms`.
fn reminder(task: u64, quiet_since_ms: u64) -> StaleKey {
    StaleKey {
        reminder: true,
        ..first(task, quiet_since_ms)
    }
}

/// Returns the notice `notice` of the project [`key`] as a change names it.
fn named(notice: StaleKey) -> TestResult<(ProjectId, StaleKey)> {
    Ok((key()?.project, notice))
}

/// Changes the notice `notice` of the project [`key`] as `change` says at
/// `now_ms`, and returns how many that changed.
async fn change(
    store: &dyn Noticed,
    notice: StaleKey,
    change: NoticeChange,
    now_ms: u64,
) -> TestResult<u64> {
    store
        .change_stale_notices(&[named(notice)?], change, now_ms)
        .await
}

/// Returns whether `outcome` is the refusal `refusal`.
fn refused<Value>(outcome: &Result<Value, SyncError>, refusal: &Refusal) -> bool {
    matches!(outcome, Err(SyncError::Refused(found)) if found == refusal)
}

/// Creates the project [`key`] with tasks 1 and 2.
async fn seed_tasks(store: &dyn Store) -> TestResult {
    seed(store).await?;
    create_tasks(store, &["One", "Two"]).await
}

/// Creates the project [`OTHER`] with its task 1.
pub(crate) async fn seed_other(store: &dyn Store) -> TestResult {
    let other = owned(OTHER, OWNER)?;
    store
        .create_project(project(OTHER)?, Seed::default())
        .await?;
    store
        .create_milestone(&other, new_milestone("Ship")?)
        .await?;
    store.create_task(&other, new_task("Elsewhere")?).await?;

    Ok(())
}

/// Returns the project, task, start of the quiet, whether it is the reminder,
/// and due time of each notice due at `now_ms`, in the order the store lists
/// them, at most `limit`.
async fn due(
    store: &dyn Store,
    now_ms: u64,
    limit: usize,
) -> TestResult<Vec<(String, u64, u64, bool, u64)>> {
    Ok(store
        .due_stale_notices(now_ms, limit)
        .await?
        .into_iter()
        .map(|due| {
            (
                due.project.key.as_str().to_owned(),
                due.notice.key.task,
                due.notice.key.quiet_since_ms,
                due.notice.key.reminder,
                due.notice.due_at_ms,
            )
        })
        .collect())
}

/// Returns the stored notice `notice` of the project [`key`].
async fn stored(store: &dyn Noticed, notice: StaleKey) -> TestResult<Option<Notice<StaleKey>>> {
    store.stale_notice(&key()?.project, notice).await
}

pub(crate) async fn a_second_insert_for_one_claim_activity_and_kind_changes_nothing(
    store: &dyn Noticed,
) -> TestResult {
    // Arrange
    seed_tasks(store).await?;
    let inserted = store
        .insert_stale_notice(&key()?, first(1, 40), 700, 100)
        .await?;
    change(
        store,
        first(1, 40),
        NoticeChange::End(NoticeEnding::Answered(NoticeOutcome::Sent)),
        800,
    )
    .await?;
    let ended = stored(store, first(1, 40)).await?;

    // Act
    let again = store
        .insert_stale_notice(&key()?, first(1, 40), 9_000, 900)
        .await?;

    // Assert
    assert!(inserted, "the first insert inserts");
    assert!(!again, "the second insert of the key inserts nothing");
    assert_eq!(
        stored(store, first(1, 40)).await?,
        ended,
        "an ended notice stays as it ended, so a claim is told of once"
    );
    assert_eq!(due(store, 10_000, 10).await?, []);

    Ok(())
}

pub(crate) async fn the_reminder_new_activity_and_another_task_are_new_notices(
    store: &dyn Noticed,
) -> TestResult {
    // Arrange
    seed_tasks(store).await?;
    store
        .insert_stale_notice(&key()?, first(1, 40), 700, 100)
        .await?;

    // Act
    let reminded = store
        .insert_stale_notice(&key()?, reminder(1, 40), 900, 100)
        .await?;
    let active = store
        .insert_stale_notice(&key()?, first(1, 50), 750, 110)
        .await?;
    let other = store
        .insert_stale_notice(&key()?, first(2, 40), 720, 120)
        .await?;

    // Assert
    assert!(reminded && active && other);
    assert_eq!(
        due(store, 1_000, 10).await?,
        [
            (PROJECT_KEY.to_owned(), 1, 40, false, 700),
            (PROJECT_KEY.to_owned(), 2, 40, false, 720),
            (PROJECT_KEY.to_owned(), 1, 50, false, 750),
            (PROJECT_KEY.to_owned(), 1, 40, true, 900),
        ]
    );
    assert_eq!(
        stored(store, reminder(1, 40)).await?,
        Some(Notice::new(reminder(1, 40), 900, 100))
    );

    Ok(())
}

pub(crate) async fn due_stale_notices_list_the_pending_ones_that_are_due_by_time_across_projects(
    store: &dyn Noticed,
) -> TestResult {
    // Arrange: inserted out of order, two of them due together.
    seed_tasks(store).await?;
    seed_other(store).await?;
    let other = owned(OTHER, OWNER)?;
    store
        .insert_stale_notice(&key()?, first(2, 7), 500, 100)
        .await?;
    store
        .insert_stale_notice(&key()?, reminder(1, 9), 300, 100)
        .await?;
    store
        .insert_stale_notice(&key()?, first(1, 9), 300, 100)
        .await?;
    store
        .insert_stale_notice(&other, first(1, 5), 500, 100)
        .await?;
    store
        .insert_stale_notice(&key()?, first(1, 4), 900, 100)
        .await?;
    store
        .insert_stale_notice(&key()?, first(1, 8), 300, 100)
        .await?;
    change(
        store,
        first(1, 8),
        NoticeChange::End(NoticeEnding::Obsolete),
        200,
    )
    .await?;

    // Act
    let at_500 = due(store, 500, 10).await?;
    let limited = due(store, 500, 2).await?;
    let early = due(store, 299, 10).await?;
    let listed = store.due_stale_notices(500, 10).await?;

    // Assert
    assert_eq!(
        at_500,
        [
            (PROJECT_KEY.to_owned(), 1, 9, false, 300),
            (PROJECT_KEY.to_owned(), 1, 9, true, 300),
            (OTHER.to_owned(), 1, 5, false, 500),
            (PROJECT_KEY.to_owned(), 2, 7, false, 500),
        ],
        "earliest first, then by project key, and neither an ended nor a later notice"
    );
    assert_eq!(limited, at_500[..2]);
    assert_eq!(early, []);
    let owners: Vec<u64> = listed.iter().map(|due| due.project.owner).collect();
    assert_eq!(owners, [OWNER; 4], "each is listed with its project");

    Ok(())
}

pub(crate) async fn a_stale_notice_is_retried_and_ended_as_the_notifier_decides(
    store: &dyn Noticed,
) -> TestResult {
    // Arrange
    seed_tasks(store).await?;
    let outcomes = [
        (NoticeOutcome::Sent, NoticeStatus::Sent),
        (NoticeOutcome::NoAddress, NoticeStatus::Skipped),
        (NoticeOutcome::OptedOut, NoticeStatus::Skipped),
        (NoticeOutcome::NotEligible, NoticeStatus::Skipped),
        (NoticeOutcome::Unconfigured, NoticeStatus::Skipped),
    ];
    for (index, _) in outcomes.iter().enumerate() {
        store
            .insert_stale_notice(&key()?, first(1, index as u64), 700, 100)
            .await?;
    }
    for activity in 1..=3 {
        store
            .insert_stale_notice(&key()?, reminder(2, activity), 700, 100)
            .await?;
    }

    // Act: one failed attempt, and then each way to end.
    let rescheduled = change(
        store,
        first(1, 0),
        NoticeChange::Retry { due_at_ms: 1_000 },
        710,
    )
    .await?;
    let mut ended = Vec::new();
    for (index, (outcome, _)) in outcomes.iter().enumerate() {
        ended.push(
            change(
                store,
                first(1, index as u64),
                NoticeChange::End(NoticeEnding::Answered(*outcome)),
                800,
            )
            .await?,
        );
    }
    for (activity, step, now_ms) in [
        (1, NoticeChange::Retry { due_at_ms: 2_000 }, 720),
        (1, NoticeChange::End(NoticeEnding::Failed), 810),
        (2, NoticeChange::End(NoticeEnding::Obsolete), 820),
        (3, NoticeChange::Retry { due_at_ms: 3_000 }, 830),
    ] {
        change(store, reminder(2, activity), step, now_ms).await?;
    }

    // Assert
    assert_eq!(rescheduled, 1);
    assert_eq!(ended, [1; 5]);
    for (index, (outcome, status)) in outcomes.iter().enumerate() {
        let notice = stored(store, first(1, index as u64)).await?;
        let attempts = u64::from(index == 0) + 1;
        assert_eq!(
            notice.map(|notice| (notice.status, notice.outcome, notice.attempts)),
            Some((*status, Some(*outcome), attempts)),
            "{outcome:?}"
        );
    }
    let failed = stored(store, reminder(2, 1)).await?.expect("stored");
    assert_eq!(
        (
            failed.status,
            failed.outcome,
            failed.attempts,
            failed.updated_at_ms
        ),
        (NoticeStatus::Failed, None, 2, 810)
    );
    let obsolete = stored(store, reminder(2, 2)).await?.expect("stored");
    assert_eq!(
        (obsolete.status, obsolete.attempts, obsolete.updated_at_ms),
        (NoticeStatus::Obsolete, 0, 820),
        "no call was made, so none is counted"
    );
    let waiting = stored(store, reminder(2, 3)).await?.expect("stored");
    assert_eq!(
        (
            waiting.status,
            waiting.attempts,
            waiting.due_at_ms,
            waiting.created_at_ms
        ),
        (NoticeStatus::Pending, 1, 3_000, 100)
    );
    assert_eq!(
        due(store, 2_999, 10).await?,
        [],
        "a rescheduled notice is not due before its new time"
    );
    assert_eq!(
        due(store, 3_000, 10).await?,
        [(PROJECT_KEY.to_owned(), 2, 3, true, 3_000)]
    );

    Ok(())
}

pub(crate) async fn a_missing_or_ended_stale_notice_is_not_changed(
    store: &dyn Noticed,
) -> TestResult {
    // Arrange
    seed_tasks(store).await?;
    store
        .insert_stale_notice(&key()?, first(1, 1), 700, 100)
        .await?;
    change(
        store,
        first(1, 1),
        NoticeChange::End(NoticeEnding::Obsolete),
        200,
    )
    .await?;
    let ended = stored(store, first(1, 1)).await?;

    // Act
    let finished = change(
        store,
        first(1, 1),
        NoticeChange::End(NoticeEnding::Failed),
        300,
    )
    .await?;
    let rescheduled = change(
        store,
        first(1, 1),
        NoticeChange::Retry { due_at_ms: 900 },
        300,
    )
    .await?;
    let missing_finish = change(
        store,
        first(1, 2),
        NoticeChange::End(NoticeEnding::Failed),
        300,
    )
    .await?;
    let missing_reminder = change(
        store,
        reminder(1, 1),
        NoticeChange::Retry { due_at_ms: 900 },
        300,
    )
    .await?;
    let missing_task = change(
        store,
        first(2, 1),
        NoticeChange::Retry { due_at_ms: 900 },
        300,
    )
    .await?;

    // Assert
    assert_eq!(
        [
            finished,
            rescheduled,
            missing_finish,
            missing_reminder,
            missing_task
        ],
        [0; 5]
    );
    assert_eq!(stored(store, first(1, 1)).await?, ended);
    assert_eq!(stored(store, first(1, 2)).await?, None);
    assert_eq!(stored(store, reminder(1, 1)).await?, None);
    assert_eq!(stored(store, first(2, 1)).await?, None);

    Ok(())
}

pub(crate) async fn a_stale_notice_needs_a_task_of_the_project_and_a_member_asking(
    store: &dyn Noticed,
) -> TestResult {
    // Arrange
    seed_tasks(store).await?;
    store
        .insert_stale_notice(&key()?, first(1, 1), 700, 100)
        .await?;
    let stranger = owned(PROJECT_KEY, STRANGER)?;

    // Act
    let no_task = store
        .insert_stale_notice(&key()?, first(3, 1), 700, 100)
        .await;
    let no_member_insert = store
        .insert_stale_notice(&stranger, first(1, 2), 700, 100)
        .await;

    // Assert
    assert!(refused(&no_task, &Refusal::TaskNotFound(3)), "{no_task:?}");
    assert!(
        refused(&no_member_insert, &Refusal::ProjectNotFound),
        "{no_member_insert:?}"
    );
    assert_eq!(stored(store, first(3, 1)).await?, None);
    assert_eq!(stored(store, first(1, 2)).await?, None);
    assert_eq!(
        stored(store, first(1, 1)).await?,
        Some(Notice::new(first(1, 1), 700, 100)),
        "a refused change changes nothing"
    );

    Ok(())
}

pub(crate) async fn simultaneous_inserts_of_one_stale_notice_insert_it_once(
    store: &dyn Noticed,
) -> TestResult {
    // Arrange
    seed_tasks(store).await?;
    let access = key()?;

    // Act
    let outcomes =
        join_all((0..8).map(|due_at_ms| {
            store.insert_stale_notice(&access, first(1, 1), 700 + due_at_ms, 100)
        }))
        .await;

    // Assert
    let inserted: Vec<bool> = outcomes.into_iter().collect::<Result<_, _>>()?;
    assert_eq!(inserted.iter().filter(|inserted| **inserted).count(), 1);
    assert_eq!(due(store, 10_000, 10).await?.len(), 1);

    Ok(())
}

pub(crate) async fn the_stale_notices_of_several_projects_change_together(
    store: &dyn Noticed,
) -> TestResult {
    // Arrange: three pending ones, one that ended, and one nobody recorded.
    seed_tasks(store).await?;
    seed_other(store).await?;
    let other = owned(OTHER, OWNER)?;
    for quiet in [first(1, 4), first(2, 5), first(1, 9)] {
        store.insert_stale_notice(&key()?, quiet, 500, 100).await?;
    }
    store
        .insert_stale_notice(&other, first(1, 5), 500, 100)
        .await?;
    change(
        store,
        first(1, 9),
        NoticeChange::End(NoticeEnding::Obsolete),
        200,
    )
    .await?;
    // The project is found by its key, whoever owns it by now.
    let moved = ProjectId {
        owner: STRANGER,
        ..other.project.clone()
    };
    let unknown = owned("nowhere", OWNER)?.project;
    let keys = [
        named(first(2, 5))?,
        (moved, first(1, 5)),
        named(first(1, 9))?,
        named(first(1, 77))?,
        (unknown, first(1, 5)),
        named(first(1, 4))?,
    ];

    // Act
    let none = store
        .change_stale_notices(&[], NoticeChange::Defer { due_at_ms: 1 }, 600)
        .await?;
    let deferred = store
        .change_stale_notices(&keys, NoticeChange::Defer { due_at_ms: 900 }, 600)
        .await?;
    let waiting = due(store, 900, 10).await?;
    let sent = store
        .change_stale_notices(
            &keys,
            NoticeChange::End(NoticeEnding::Answered(NoticeOutcome::Sent)),
            950,
        )
        .await?;

    // Assert
    assert_eq!((none, deferred, sent), (0, 3, 3));
    assert_eq!(
        waiting,
        [
            (OTHER.to_owned(), 1, 5, false, 900),
            (PROJECT_KEY.to_owned(), 1, 4, false, 900),
            (PROJECT_KEY.to_owned(), 2, 5, false, 900),
        ]
    );
    assert_eq!(due(store, 10_000, 10).await?, []);
    let elsewhere = store
        .stale_notice(&other.project, first(1, 5))
        .await?
        .expect("stored");
    assert_eq!(
        (
            elsewhere.status,
            elsewhere.attempts,
            elsewhere.due_at_ms,
            elsewhere.updated_at_ms
        ),
        (NoticeStatus::Sent, 1, 900, 950),
        "putting it off counts no attempt"
    );

    Ok(())
}

pub(crate) async fn an_account_is_known_by_the_claim_it_held_through_the_quiet(
    store: &dyn Noticed,
) -> TestResult {
    // Arrange: octocat's quiet claim of task 1 was told of, after which hubot
    // took the task over; hubot's of task 2 was skipped, and its claim in the
    // other project was told of last.
    seed_tasks(store).await?;
    seed_other(store).await?;
    let own = key()?;
    let other = owned(OTHER, OWNER)?;
    let quiet_since_ms = TEST_NOW_MS;
    for (access, number, account, id) in [
        (&own, 1, octocat(), "clm_1"),
        (&own, 2, hubot(), "clm_2"),
        (&other, 1, hubot(), "clm_3"),
    ] {
        store
            .claim_task(access, number, claim(account, id, at(0), false)?)
            .await?;
        store
            .insert_stale_notice(access, first(number, quiet_since_ms), TEST_NOW_MS, 100)
            .await?;
    }
    for (project, number, outcome, offset_ms) in [
        (&own.project, 1, NoticeOutcome::Sent, 10),
        (&own.project, 2, NoticeOutcome::OptedOut, 40),
        (&other.project, 1, NoticeOutcome::Sent, 30),
    ] {
        store
            .change_stale_notices(
                &[(project.clone(), first(number, quiet_since_ms))],
                NoticeChange::End(NoticeEnding::Answered(outcome)),
                TEST_NOW_MS + offset_ms,
            )
            .await?;
    }
    let stale = at(STALE_AFTER_MS + 1);
    let mut taking = claim(hubot(), "clm_4", stale, true)?;
    taking.takeover_decision = true;
    store
        .set_decision(
            &own,
            (Topic::Takeover, "Take stale claims over"),
            &octocat(),
            TEST_NOW_MS,
        )
        .await?;
    store.claim_task(&own, 1, taking).await?;

    // Act
    let octocat_at = store.stale_notice_sent_ms("OctoCat", TEST_NOW_MS).await?;
    let octocat_later = store
        .stale_notice_sent_ms("octocat", TEST_NOW_MS + 10)
        .await?;
    let hubot_at = store.stale_notice_sent_ms("hubot", TEST_NOW_MS).await?;
    let stranger_at = store.stale_notice_sent_ms("monalisa", 0).await?;

    // Assert
    assert_eq!(octocat_at, Some(TEST_NOW_MS + 10));
    assert_eq!(octocat_later, None, "only what was sent after the time");
    assert_eq!(
        hubot_at,
        Some(TEST_NOW_MS + 30),
        "a skip was not sent, and the other project counts"
    );
    assert_eq!(stranger_at, None);

    Ok(())
}

/// Creates two projects with a pending notice each and returns the notices as
/// the store lists them.
async fn seed_pending(store: &dyn Noticed) -> TestResult<Vec<DueNotice<StaleKey>>> {
    seed_tasks(store).await?;
    seed_other(store).await?;
    for (access, quiet) in [(key()?, first(2, 4)), (owned(OTHER, OWNER)?, first(1, 5))] {
        store.insert_stale_notice(&access, quiet, 500, 100).await?;
    }

    store.due_stale_notices(500, 10).await
}

/// Returns the attempts and due time of each pending notice.
async fn attempts(store: &dyn Noticed) -> TestResult<Vec<(u64, u64)>> {
    Ok(store
        .due_stale_notices(u64::MAX, 10)
        .await?
        .into_iter()
        .map(|due| (due.notice.attempts, due.notice.due_at_ms))
        .collect())
}

pub(crate) async fn overlapping_changes_of_the_same_stale_notices_wait_for_each_other(
    store: &dyn Noticed,
) -> TestResult {
    // Arrange: the same two notices, named in both orders.
    let forward: Vec<(ProjectId, StaleKey)> = seed_pending(store)
        .await?
        .into_iter()
        .map(|due| (due.project, due.notice.key))
        .collect();
    let backward: Vec<(ProjectId, StaleKey)> = forward.iter().rev().cloned().collect();
    let retry = NoticeChange::Retry { due_at_ms: 900 };

    // Act
    let outcomes = join_all((0..8).map(|index| {
        let keys = if index % 2 == 0 { &forward } else { &backward };

        store.change_stale_notices(keys, retry, 600)
    }))
    .await;

    // Assert
    let changed: Vec<u64> = outcomes.into_iter().collect::<Result<_, _>>()?;
    assert_eq!(changed, [2; 8]);
    assert_eq!(
        attempts(store).await?,
        [(8, 900); 2],
        "no change is lost to another"
    );

    Ok(())
}

pub(crate) async fn one_of_several_overlapping_calls_for_the_same_stale_notices_starts(
    store: &dyn Noticed,
) -> TestResult {
    // Arrange: what eight processes read, in both orders.
    let forward = seed_pending(store).await?;
    let backward: Vec<DueNotice<StaleKey>> = forward.iter().rev().cloned().collect();

    // Act
    let outcomes = join_all((0..8).map(|index| {
        let read = if index % 2 == 0 { &forward } else { &backward };

        store.start_stale_notices(read, 900, 600)
    }))
    .await;

    // Assert
    let started: Vec<bool> = outcomes.into_iter().collect::<Result<_, _>>()?;
    assert_eq!(started.iter().filter(|started| **started).count(), 1);
    assert_eq!(attempts(store).await?, [(1, 900); 2]);

    Ok(())
}

pub(crate) async fn a_call_starts_for_all_of_its_stale_notices_or_for_none(
    store: &dyn Noticed,
) -> TestResult {
    // Arrange: the second notice changed after it was read, and others that
    // the store does not have.
    let read = seed_pending(store).await?;
    let own = read[1].notice.key;
    change(store, own, NoticeChange::Defer { due_at_ms: 700 }, 550).await?;
    let missing = DueNotice {
        notice: Notice::new(first(2, 77), 500, 100),
        ..read[0].clone()
    };
    let nowhere = DueNotice {
        project: owned("nowhere", OWNER)?.project,
        ..read[0].clone()
    };

    // Act
    let changed = store.start_stale_notices(&read, 900, 600).await?;
    let unknown = store
        .start_stale_notices(&[read[0].clone(), missing], 900, 600)
        .await?;
    let no_project = store.start_stale_notices(&[nowhere], 900, 600).await?;
    let untouched = attempts(store).await?;
    let current = store.due_stale_notices(700, 10).await?;
    let started = store.start_stale_notices(&current, 900, 600).await?;
    let settled = change(
        store,
        own,
        NoticeChange::Settle(NoticeEnding::Answered(NoticeOutcome::Sent)),
        620,
    )
    .await?;

    // Assert
    assert_eq!([changed, unknown, no_project], [false; 3]);
    assert_eq!(untouched, [(0, 500), (0, 700)]);
    assert!(started);
    assert_eq!(settled, 1);
    let sent = stored(store, own).await?.expect("stored");
    assert_eq!(
        (sent.status, sent.attempts, sent.due_at_ms),
        (NoticeStatus::Sent, 1, 620),
        "the call is counted once"
    );

    Ok(())
}
