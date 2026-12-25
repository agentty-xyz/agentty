//! The release of claims whose work was abandoned: each is warned of once,
//! released days later while nothing touches it, and leaves the rest of its
//! task as it was.

use ag_sync_types::block::Request;
use ag_sync_types::limit::{CLAIM_RELEASE_MS, CLAIM_WARNING_MS, CLAIM_WARNING_NOTICE_MS};
use ag_sync_types::model::{EventKind, TaskLink, Wait};
use futures_util::future::join_all;

use super::support_test::{
    OWNER, TestResult, admin, at, claim, create_tasks, hold_first_task, key, new_milestone,
    new_task, owned, project, seed,
};
use crate::clock::test_support::TEST_NOW_MS;
use crate::domain::claim::{HeldChange, NextRelease, Note, RELEASE_SESSION, ReleaseStep, Told};
use crate::domain::event::Event;
use crate::domain::link::LinkChange;
use crate::domain::notice::{Notice, NoticeChange, NoticeEnding, StaleKey};
use crate::domain::project::ProjectAccess;
use crate::domain::refusal::{Refusal, SyncError};
use crate::domain::secret::SecretHash;
use crate::domain::task::{Finish, TaskStatus};
use crate::notice::NoticeOutcome;
use crate::service::test_support::{PROJECT_KEY, STALE_AFTER_MS, octocat};
use crate::store::{Seed, Store};

/// How long after [`TEST_NOW_MS`] a claim taken then turns stale.
const STALE_MS: u64 = STALE_AFTER_MS + 1;

/// How long after [`TEST_NOW_MS`] a claim taken then is warned of.
const WARNED_MS: u64 = STALE_MS + CLAIM_WARNING_MS;

/// How long after [`TEST_NOW_MS`] a claim taken then is released.
const RELEASED_MS: u64 = CLAIM_RELEASE_MS;

/// The key of the second project the scenarios use, which sorts before
/// [`PROJECT_KEY`].
const OTHER: &str = "abacus";

/// Takes the step that is due on the claim of task `number` of [`key`]
/// `offset_ms` after [`TEST_NOW_MS`], if one is.
async fn step(store: &dyn Store, number: u64, offset_ms: u64) -> TestResult<Option<ReleaseStep>> {
    store
        .advance_claim_release(&key()?, number, at(offset_ms))
        .await
}

/// Adds a note to task 1 with the claim `clm_1`, with `held` for its mark,
/// `offset_ms` after [`TEST_NOW_MS`].
async fn note(store: &dyn Store, held: HeldChange, offset_ms: u64) -> TestResult {
    let note = Note {
        held,
        text: "Still at it".to_owned(),
    };
    store
        .add_note(
            &key()?,
            1,
            SecretHash::of("clm_1"),
            &octocat(),
            note,
            TEST_NOW_MS + offset_ms,
        )
        .await?;

    Ok(())
}

/// Changes the block of task 1 as `request` asks, `offset_ms` after
/// [`TEST_NOW_MS`].
async fn block(store: &dyn Store, request: Request, offset_ms: u64) -> TestResult {
    store
        .set_task_blocked(&key()?, 1, request, &admin(), None, TEST_NOW_MS + offset_ms)
        .await?;

    Ok(())
}

/// Returns the request that blocks a task on `wait` until `offset_ms` after
/// [`TEST_NOW_MS`], when it names a date.
fn blocking(wait: Wait, offset_ms: Option<u64>) -> Request {
    Request::Block {
        check_at_ms: offset_ms.map(|offset_ms| TEST_NOW_MS + offset_ms),
        reason: "a wait".to_owned(),
        wait,
    }
}

/// Returns the events of task 1 that carry [`RELEASE_SESSION`], in order.
async fn steps(store: &dyn Store) -> TestResult<Vec<Event>> {
    let view = store.task(&key()?, 1, None).await?;

    Ok(view
        .events
        .into_iter()
        .filter(|event| event.session.as_deref() == Some(RELEASE_SESSION))
        .collect())
}

pub(crate) async fn a_quiet_claim_is_warned_of_once_and_the_warning_is_no_activity(
    store: &dyn Store,
) -> TestResult {
    // Arrange
    hold_first_task(store).await?;

    // Act
    let early = step(store, 1, WARNED_MS - 1).await?;
    let none_yet = store.told_claims(&key()?).await?;
    let warned = step(store, 1, WARNED_MS).await?;
    let again = step(store, 1, WARNED_MS + 1).await?;

    // Assert
    assert_eq!(
        (early, warned, again),
        (None, Some(ReleaseStep::Warn), None)
    );
    assert!(none_yet.is_empty());
    assert_eq!(
        store.told_claims(&key()?).await?,
        [(
            1,
            Told {
                notice: None,
                warned_at_ms: Some(TEST_NOW_MS + WARNED_MS),
            }
        )]
        .into()
    );
    let steps = steps(store).await?;
    assert_eq!(steps.len(), 1);
    assert_eq!(steps[0].kind, EventKind::NoteAdded);
    assert_eq!(steps[0].actor, octocat().github_login);
    assert_eq!(steps[0].at_ms, TEST_NOW_MS + WARNED_MS);
    let body = steps[0].body.as_deref().unwrap_or_default();
    assert!(body.contains("not before 2026-11-29"), "{body}");
    let hold = store.task(&key()?, 1, None).await?.entry.hold;
    assert_eq!(
        hold.map(|hold| hold.last_activity_at_ms),
        Some(TEST_NOW_MS),
        "the warning does not renew the claim"
    );

    Ok(())
}

pub(crate) async fn a_warned_claim_is_released_and_its_task_keeps_all_but_the_claim(
    store: &dyn Store,
) -> TestResult {
    // Arrange: a noted, linked, and blocked task whose block's date is long
    // past, and a warning that came three days late.
    hold_first_task(store).await?;
    note(store, HeldChange::Keep, 0).await?;
    let link = TaskLink {
        label: Some("branch".to_owned()),
        target: "retry-backoff".to_owned(),
    };
    let change = LinkChange {
        add: vec![link.clone()],
        remove: Vec::new(),
    };
    store
        .change_task_links(&key()?, 1, change, &octocat(), None, TEST_NOW_MS)
        .await?;
    block(store, blocking(Wait::Outside, Some(1)), 0).await?;
    let warned_ms = WARNED_MS + 3 * CLAIM_WARNING_MS;
    let release_ms = warned_ms + CLAIM_WARNING_NOTICE_MS;

    // Act
    let warned = step(store, 1, warned_ms).await?;
    let at_five_days = step(store, 1, RELEASED_MS).await?;
    let early = step(store, 1, release_ms - 1).await?;
    let released = step(store, 1, release_ms).await?;
    let again = step(store, 1, release_ms + 1).await?;
    let view = store.task(&key()?, 1, None).await?;
    let old_claim = note(store, HeldChange::Keep, release_ms + 1).await;
    let taken = store
        .claim_task(&key()?, 1, claim(admin(), "clm_2", at(release_ms), false)?)
        .await;

    // Assert
    assert_eq!(warned, Some(ReleaseStep::Warn));
    assert_eq!(
        (at_five_days, early),
        (None, None),
        "two days follow the warning"
    );
    assert_eq!(released, Some(ReleaseStep::Release));
    assert_eq!(again, None);
    assert_eq!(view.entry.hold, None);
    assert_eq!(view.entry.task.status, TaskStatus::Open);
    assert!(view.entry.task.blocked.is_some(), "the block stays");
    assert_eq!(view.links, [link]);
    assert_eq!(
        view.events
            .iter()
            .filter(|event| event.kind == EventKind::NoteAdded)
            .count(),
        2
    );
    let last = view.events.last().expect("the release");
    assert_eq!(last.kind, EventKind::ClaimReleased);
    assert_eq!(last.actor, octocat().github_login);
    assert_eq!(last.session.as_deref(), Some(RELEASE_SESSION));
    assert_eq!(
        last.body.as_deref(),
        Some(
            "Released automatically: the claim was quiet since 2026-11-24T10:00:00Z. The task's \
             notes, links, and branch are kept."
        )
    );
    assert!(matches!(
        old_claim,
        Err(SyncError::Refused(Refusal::NotYourClaim { number: 1, .. }))
    ));
    assert!(taken.is_ok(), "any member takes it without a decision");

    Ok(())
}

pub(crate) async fn a_note_or_a_finish_before_the_release_wins(store: &dyn Store) -> TestResult {
    // Arrange: both tasks are held and warned of.
    hold_first_task(store).await?;
    store
        .claim_task(&key()?, 2, claim(octocat(), "clm_2", at(0), false)?)
        .await?;
    step(store, 1, WARNED_MS).await?;
    step(store, 2, WARNED_MS).await?;
    let finish = Finish {
        criteria_met: None,
        nothing_needed: false,
        outcome: None,
        result_url: None,
        review: None,
        summary: "Done after all".to_owned(),
        work_follows_change: false,
    };

    // Act
    note(store, HeldChange::Keep, RELEASED_MS).await?;
    store
        .finish_task(
            &key()?,
            2,
            SecretHash::of("clm_2"),
            &octocat(),
            finish,
            TEST_NOW_MS + RELEASED_MS,
        )
        .await?;
    let noted = step(store, 1, RELEASED_MS).await?;
    let finished = step(store, 2, RELEASED_MS).await?;
    let warned_anew = step(store, 1, RELEASED_MS + WARNED_MS).await?;
    let missing = step(store, 9, RELEASED_MS).await;

    // Assert
    assert_eq!((noted, finished), (None, None));
    assert!(store.task(&key()?, 1, None).await?.entry.hold.is_some());
    assert_eq!(
        warned_anew,
        Some(ReleaseStep::Warn),
        "a new quiet is warned of again before it ends the claim"
    );
    assert!(matches!(
        missing,
        Err(SyncError::Refused(Refusal::TaskNotFound(9)))
    ));

    Ok(())
}

pub(crate) async fn a_mark_and_a_block_put_the_release_off(store: &dyn Store) -> TestResult {
    // Arrange: held until twenty days on, then blocked until forty.
    hold_first_task(store).await?;
    let held_ms = 20 * CLAIM_WARNING_MS;
    let check_ms = 40 * CLAIM_WARNING_MS;
    note(store, HeldChange::Until(TEST_NOW_MS + held_ms), 0).await?;

    // Act
    let while_held = step(store, 1, held_ms).await?;
    let warned = step(store, 1, held_ms + CLAIM_WARNING_MS).await?;
    block(
        store,
        blocking(Wait::Outside, Some(check_ms)),
        held_ms + CLAIM_WARNING_MS,
    )
    .await?;
    let while_blocked = step(store, 1, check_ms + CLAIM_RELEASE_MS - 1).await?;
    let released = step(store, 1, check_ms + CLAIM_RELEASE_MS).await?;

    // Assert
    assert_eq!(while_held, None);
    assert_eq!(warned, Some(ReleaseStep::Warn));
    assert_eq!(while_blocked, None);
    assert_eq!(released, Some(ReleaseStep::Release));

    Ok(())
}

pub(crate) async fn the_end_of_a_block_is_activity_of_the_claim(store: &dyn Store) -> TestResult {
    // Arrange
    hold_first_task(store).await?;
    let active_at = async || -> TestResult<Option<u64>> {
        let hold = store.task(&key()?, 1, None).await?.entry.hold;

        Ok(hold.map(|hold| hold.last_activity_at_ms - TEST_NOW_MS))
    };

    // Act
    block(store, blocking(Wait::Outside, None), 10).await?;
    let when_blocked = active_at().await?;
    block(store, Request::Unblock(None), 20).await?;
    let when_unblocked = active_at().await?;
    block(store, blocking(Wait::Date, Some(40)), 30).await?;
    let ended = store.end_date_wait(&key()?, 1, TEST_NOW_MS + 40).await?;
    let when_its_date_passed = active_at().await?;

    // Assert
    assert_eq!(when_blocked, Some(0), "a block is no activity");
    assert_eq!(when_unblocked, Some(20));
    assert!(ended);
    assert_eq!(when_its_date_passed, Some(40));

    Ok(())
}

pub(crate) async fn simultaneous_steps_warn_and_release_once(store: &dyn Store) -> TestResult {
    // Arrange
    hold_first_task(store).await?;

    // Act
    let warnings = join_all((0..8).map(|_| step(store, 1, WARNED_MS))).await;
    let releases = join_all((0..8).map(|_| step(store, 1, RELEASED_MS))).await;

    // Assert
    let taken = |outcomes: Vec<TestResult<Option<ReleaseStep>>>| {
        outcomes
            .into_iter()
            .filter_map(Result::transpose)
            .collect::<TestResult<Vec<_>>>()
    };
    assert_eq!(taken(warnings)?, [ReleaseStep::Warn]);
    assert_eq!(taken(releases)?, [ReleaseStep::Release]);
    assert_eq!(steps(store).await?.len(), 2);

    Ok(())
}

pub(crate) async fn the_next_releases_are_listed_across_projects_earliest_first(
    store: &dyn Store,
) -> TestResult {
    // Arrange: a blocked claim, a warned one, and a free task, and a claim of
    // another project taken with the warned one.
    seed(store).await?;
    create_tasks(store, &["Blocked", "Warned", "Free"]).await?;
    let own = key()?;
    let other: ProjectAccess = owned(OTHER, OWNER)?;
    store
        .create_project(project(OTHER)?, Seed::default())
        .await?;
    store
        .create_milestone(&other, new_milestone("Ship")?)
        .await?;
    store.create_task(&other, new_task("Elsewhere")?).await?;
    for (access, number, id) in [(&own, 1, "clm_1"), (&own, 2, "clm_2"), (&other, 1, "clm_3")] {
        store
            .claim_task(access, number, claim(octocat(), id, at(0), false)?)
            .await?;
    }
    let check_ms = 30 * CLAIM_WARNING_MS;
    block(store, blocking(Wait::Outside, Some(check_ms)), 0).await?;
    let listed = |releases: Vec<NextRelease>| -> Vec<(String, u64, u64)> {
        releases
            .into_iter()
            .map(|next| {
                (
                    next.project.key.as_str().to_owned(),
                    next.task,
                    next.at_ms - TEST_NOW_MS,
                )
            })
            .collect()
    };

    // Act
    let before = listed(store.next_claim_releases(STALE_AFTER_MS, 10).await?);
    step(store, 2, WARNED_MS).await?;
    let after = listed(store.next_claim_releases(STALE_AFTER_MS, 10).await?);
    let limited = listed(store.next_claim_releases(STALE_AFTER_MS, 1).await?);

    // Assert
    let elsewhere = (OTHER.to_owned(), 1, WARNED_MS);
    let blocked = (PROJECT_KEY.to_owned(), 1, check_ms + CLAIM_WARNING_MS);
    assert_eq!(
        before,
        [
            elsewhere.clone(),
            (PROJECT_KEY.to_owned(), 2, WARNED_MS),
            blocked.clone(),
        ]
    );
    assert_eq!(
        after,
        [
            elsewhere.clone(),
            (PROJECT_KEY.to_owned(), 2, RELEASED_MS),
            blocked,
        ]
    );
    assert_eq!(limited, [elsewhere]);
    assert!(store.told_claims(&other).await?.is_empty());

    Ok(())
}

pub(crate) async fn a_notice_that_is_due_late_puts_the_release_off(
    store: &dyn Store,
) -> TestResult {
    // Arrange: a warned claim, whose first quiet was told of long ago and
    // whose latest is to be told of on the fourth day, and a free task with a
    // notice of its former claim.
    hold_first_task(store).await?;
    note(store, HeldChange::Keep, 5).await?;
    let quiet = |task, offset_ms, reminder| StaleKey {
        quiet_since_ms: TEST_NOW_MS + offset_ms,
        reminder,
        task,
    };
    let late_ms = TEST_NOW_MS + 4 * CLAIM_WARNING_MS;
    for (kept, due_at_ms) in [
        (quiet(1, 0, false), TEST_NOW_MS),
        (quiet(1, 5, false), late_ms),
        (quiet(1, 5, true), 2 * late_ms),
        (quiet(2, 0, false), late_ms),
    ] {
        store
            .insert_stale_notice(&key()?, kept, due_at_ms, TEST_NOW_MS)
            .await?;
    }
    let warned = step(store, 1, 5 + WARNED_MS).await?;
    let next = async || -> TestResult<Vec<u64>> {
        let releases = store.next_claim_releases(STALE_AFTER_MS, 10).await?;

        Ok(releases.into_iter().map(|next| next.at_ms).collect())
    };

    // Act
    let told = store.told_claims(&key()?).await?;
    let while_pending = next().await?;
    let sent_ms = late_ms + 7;
    store
        .change_stale_notices(
            &[(key()?.project, quiet(1, 5, false))],
            NoticeChange::End(NoticeEnding::Answered(NoticeOutcome::Sent)),
            sent_ms,
        )
        .await?;
    let once_sent = next().await?;
    let release_ms = sent_ms + CLAIM_WARNING_NOTICE_MS - TEST_NOW_MS;
    let early = step(store, 1, release_ms - 1).await?;
    let released = step(store, 1, release_ms).await?;

    // Assert
    assert_eq!(warned, Some(ReleaseStep::Warn));
    assert_eq!(
        told,
        [(
            1,
            Told {
                notice: Some(Notice::new(quiet(1, 5, false), late_ms, TEST_NOW_MS)),
                warned_at_ms: Some(TEST_NOW_MS + 5 + WARNED_MS),
            }
        )]
        .into(),
        "the latest quiet of a held task, and no reminder"
    );
    assert_eq!(while_pending, [late_ms + CLAIM_WARNING_NOTICE_MS]);
    assert_eq!(once_sent, [sent_ms + CLAIM_WARNING_NOTICE_MS]);
    assert_eq!(early, None);
    assert_eq!(released, Some(ReleaseStep::Release));

    Ok(())
}
