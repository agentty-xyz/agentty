//! Claims, takeovers, notes, finishing, and releasing.

use ag_sync_types::human_input::Topic;
use ag_sync_types::model::{EventKind, RoadmapScope, TaskState};
use ag_sync_types::roadmap::{OpenRead, RoadmapLimits};

use super::support_test::{
    TestResult, admin, at, cancellation, claim, create_tasks, hold_first_task, key, seed,
};
use crate::clock::test_support::TEST_NOW_MS;
use crate::domain::claim::{HeldChange, Note};
use crate::domain::refusal::{Refusal, SyncError};
use crate::domain::secret::SecretHash;
use crate::domain::task::{Finish, TaskStatus};
use crate::service::test_support::{STALE_AFTER_MS, hubot, octocat};
use crate::store::{Releaser, StatusLimits, Store};

pub(crate) async fn a_fresh_claim_holds_the_task_and_replaces_nothing(
    store: &dyn Store,
) -> TestResult {
    // Arrange
    seed(store).await?;
    create_tasks(store, &["One"]).await?;

    // Act
    let claimed = store
        .claim_task(&key()?, 1, claim(octocat(), "clm_1", at(0), false)?)
        .await?;

    // Assert
    assert_eq!(claimed.replaced, None);
    assert_eq!(claimed.entry.state(at(0)), TaskState::InProgress);

    Ok(())
}

pub(crate) async fn another_claim_is_refused_until_a_stale_takeover_with_a_decision(
    store: &dyn Store,
) -> TestResult {
    // Arrange
    hold_first_task(store).await?;
    let later = at(STALE_AFTER_MS + 1);

    // Act
    let refused = store
        .claim_task(&key()?, 1, claim(hubot(), "clm_h", at(0), false)?)
        .await;
    let undecided = store
        .claim_task(&key()?, 1, claim(hubot(), "clm_h", later, true)?)
        .await;
    store
        .set_decision(
            &key()?,
            (Topic::Takeover, "Agents may take over"),
            &octocat(),
            5,
        )
        .await?;
    let live = store
        .claim_task(&key()?, 1, claim(hubot(), "clm_h", at(1), true)?)
        .await;
    let taken = store
        .claim_task(&key()?, 1, claim(hubot(), "clm_h", later, true)?)
        .await?;
    let old_note = store
        .add_note(
            &key()?,
            1,
            SecretHash::of("clm_1"),
            &octocat(),
            Note::new("Still here"),
            later.now_ms,
        )
        .await;
    let changes = store.changes(&key()?, 4, 10).await?;

    // Assert
    assert!(matches!(
        refused,
        Err(SyncError::Refused(Refusal::TaskHeld { number: 1, .. }))
    ));
    assert!(matches!(
        undecided,
        Err(SyncError::Refused(Refusal::TaskHeld {
            number: 1,
            state: TaskState::Stale,
            takeover_refused: true,
            needs_decision: true,
            ..
        }))
    ));
    assert!(matches!(
        live,
        Err(SyncError::Refused(Refusal::TaskHeld {
            state: TaskState::InProgress,
            needs_decision: false,
            ..
        }))
    ));
    assert_eq!(taken.replaced.map(|hold| hold.account), Some(octocat()));
    assert_eq!(taken.entry.hold.map(|hold| hold.account), Some(hubot()));
    assert!(matches!(
        old_note,
        Err(SyncError::Refused(Refusal::NotYourClaim { number: 1, .. }))
    ));
    assert_eq!(
        changes.events.last().map(|event| event.kind),
        Some(EventKind::ClaimTakenOver)
    );
    assert_eq!(
        changes.events.last().map(|event| event.actor.as_str()),
        Some("hubot")
    );

    Ok(())
}

pub(crate) async fn a_revoked_takeover_decision_refuses_another_accounts_stale_claim(
    store: &dyn Store,
) -> TestResult {
    // Arrange
    hold_first_task(store).await?;
    let later = at(STALE_AFTER_MS + 1);
    store
        .set_decision(
            &key()?,
            (Topic::Takeover, "Agents may take over"),
            &octocat(),
            5,
        )
        .await?;
    store
        .revoke_decision(&key()?, Topic::Takeover, &octocat(), 6)
        .await?;

    // Act
    let refused = store
        .claim_task(&key()?, 1, claim(hubot(), "clm_h", later, true)?)
        .await;

    // Assert
    assert!(matches!(
        refused,
        Err(SyncError::Refused(Refusal::TaskHeld {
            needs_decision: true,
            ..
        }))
    ));

    Ok(())
}

pub(crate) async fn the_holding_accounts_own_claims_are_taken_over_without_a_decision(
    store: &dyn Store,
) -> TestResult {
    // Arrange
    hold_first_task(store).await?;

    // Act
    let live = store
        .claim_task(&key()?, 1, claim(octocat(), "clm_2", at(1), true)?)
        .await?;
    let stale = store
        .claim_task(
            &key()?,
            1,
            claim(octocat(), "clm_3", at(STALE_AFTER_MS + 2), true)?,
        )
        .await?;

    // Assert
    assert_eq!(live.replaced.map(|hold| hold.account), Some(octocat()));
    assert_eq!(stale.replaced.map(|hold| hold.account), Some(octocat()));
    assert_eq!(stale.entry.hold.map(|hold| hold.account), Some(octocat()));

    Ok(())
}

pub(crate) async fn claims_refuse_a_missing_or_closed_task(store: &dyn Store) -> TestResult {
    // Arrange
    hold_first_task(store).await?;
    store
        .cancel_task(&key()?, 2, &cancellation(), &admin(), TEST_NOW_MS)
        .await?;

    // Act
    let missing = store
        .claim_task(&key()?, 3, claim(hubot(), "clm_h", at(0), false)?)
        .await;
    let closed = store
        .claim_task(&key()?, 2, claim(hubot(), "clm_h", at(0), false)?)
        .await;

    // Assert
    assert!(matches!(
        missing,
        Err(SyncError::Refused(Refusal::TaskNotFound(3)))
    ));
    assert!(matches!(
        closed,
        Err(SyncError::Refused(Refusal::TaskClosed { number: 2, .. }))
    ));

    Ok(())
}

pub(crate) async fn a_note_needs_the_live_claim_and_counts_as_activity(
    store: &dyn Store,
) -> TestResult {
    // Arrange
    hold_first_task(store).await?;
    let noted_at = TEST_NOW_MS + 60_000;

    // Act
    let seq = store
        .add_note(
            &key()?,
            1,
            SecretHash::of("clm_1"),
            &hubot(),
            Note::new("Halfway"),
            noted_at,
        )
        .await?;
    let wrong = store
        .add_note(
            &key()?,
            1,
            SecretHash::of("clm_x"),
            &octocat(),
            Note::new("Nope"),
            noted_at,
        )
        .await;
    let unheld = store
        .add_note(
            &key()?,
            2,
            SecretHash::of("clm_1"),
            &octocat(),
            Note::new("Nope"),
            noted_at,
        )
        .await;
    let view = store.task(&key()?, 1, None).await?;

    // Assert
    assert_eq!(seq.seq, 5);
    assert!(matches!(
        wrong,
        Err(SyncError::Refused(Refusal::NotYourClaim { number: 1, .. }))
    ));
    assert!(matches!(
        unheld,
        Err(SyncError::Refused(Refusal::NotYourClaim { number: 2, .. }))
    ));
    assert_eq!(
        view.entry.hold.map(|hold| hold.last_activity_at_ms),
        Some(noted_at)
    );
    let note = &view.events[2];
    assert_eq!(note.kind, EventKind::NoteAdded);
    assert_eq!(note.body.as_deref(), Some("Halfway"));
    assert_eq!(note.actor, "hubot");
    assert_eq!(note.session.as_deref(), Some("api"));

    Ok(())
}

pub(crate) async fn finishing_records_the_outcome_and_ends_the_claim(
    store: &dyn Store,
) -> TestResult {
    // Arrange
    hold_first_task(store).await?;
    let finish = Finish::new("Added it", Some("https://example.com/pull/1"))?;

    // Act
    let wrong = store
        .finish_task(
            &key()?,
            1,
            SecretHash::of("clm_x"),
            &octocat(),
            finish.clone(),
            TEST_NOW_MS,
        )
        .await;
    let finished = store
        .finish_task(
            &key()?,
            1,
            SecretHash::of("clm_1"),
            &octocat(),
            finish.clone(),
            TEST_NOW_MS + 9,
        )
        .await?;
    let again = store
        .finish_task(
            &key()?,
            1,
            SecretHash::of("clm_1"),
            &octocat(),
            finish,
            TEST_NOW_MS + 10,
        )
        .await;
    let changes = store.changes(&key()?, 4, 10).await?;

    // Assert
    assert!(matches!(
        wrong,
        Err(SyncError::Refused(Refusal::NotYourClaim { number: 1, .. }))
    ));
    assert_eq!(finished.entry.task.status, TaskStatus::Done);
    assert_eq!(finished.entry.task.summary.as_deref(), Some("Added it"));
    assert_eq!(
        finished.entry.task.result_url.as_deref(),
        Some("https://example.com/pull/1")
    );
    assert_eq!(finished.entry.task.closed_at_ms, Some(TEST_NOW_MS + 9));
    assert_eq!(finished.entry.hold, None);
    assert!(matches!(
        again,
        Err(SyncError::Refused(Refusal::TaskClosed {
            by_merge: false,
            number: 1,
            status: TaskStatus::Done
        }))
    ));
    assert_eq!(changes.events.len(), 1);
    assert_eq!(changes.events[0].kind, EventKind::TaskFinished);
    assert_eq!(changes.events[0].body.as_deref(), Some("Added it"));

    Ok(())
}

pub(crate) async fn the_holder_releases_with_its_claim_and_a_note(store: &dyn Store) -> TestResult {
    // Arrange
    hold_first_task(store).await?;

    // Act
    let wrong = store
        .release_task(
            &key()?,
            1,
            Releaser::Holder {
                note: None,
                proof: SecretHash::of("clm_x"),
            },
            &octocat(),
            TEST_NOW_MS,
        )
        .await;
    let released = store
        .release_task(
            &key()?,
            1,
            Releaser::Holder {
                note: Some("Stopped at the parser".to_owned()),
                proof: SecretHash::of("clm_1"),
            },
            &octocat(),
            TEST_NOW_MS,
        )
        .await?;
    let changes = store.changes(&key()?, 4, 10).await?;

    // Assert
    assert!(matches!(
        wrong,
        Err(SyncError::Refused(Refusal::NotYourClaim { number: 1, .. }))
    ));
    assert_eq!(released.hold, None);
    assert_eq!(released.task.status, TaskStatus::Open);
    let event = &changes.events[0];
    assert_eq!(event.kind, EventKind::ClaimReleased);
    assert_eq!(event.body.as_deref(), Some("Stopped at the parser"));
    assert_eq!(event.session.as_deref(), Some("api"));

    Ok(())
}

pub(crate) async fn an_administrator_releases_any_live_claim(store: &dyn Store) -> TestResult {
    // Arrange
    hold_first_task(store).await?;

    // Act
    let released = store
        .release_task(&key()?, 1, Releaser::Administrator, &admin(), TEST_NOW_MS)
        .await?;
    let unclaimed = store
        .release_task(&key()?, 2, Releaser::Administrator, &admin(), TEST_NOW_MS)
        .await;
    let missing = store
        .release_task(&key()?, 3, Releaser::Administrator, &admin(), TEST_NOW_MS)
        .await;
    let changes = store.changes(&key()?, 4, 10).await?;

    // Assert
    assert_eq!(released.hold, None);
    assert!(matches!(
        unclaimed,
        Err(SyncError::Refused(Refusal::TaskUnclaimed(2)))
    ));
    assert!(matches!(
        missing,
        Err(SyncError::Refused(Refusal::TaskNotFound(3)))
    ));
    let event = &changes.events[0];
    assert_eq!(
        (
            event.kind,
            event.actor.as_str(),
            event.session.as_deref(),
            event.body.as_deref()
        ),
        (EventKind::ClaimReleased, "admin", None, None)
    );

    Ok(())
}

/// Adds a note to task 1 with the claim `claim_id` that changes until when
/// the claim is marked held as `held` says, `offset_ms` after
/// [`TEST_NOW_MS`].
async fn mark(
    store: &dyn Store,
    claim_id: &str,
    held: HeldChange,
    offset_ms: u64,
) -> Result<(), SyncError> {
    let note = Note {
        held,
        ..Note::new("Waits for the review")
    };
    store
        .add_note(
            &key()?,
            1,
            SecretHash::of(claim_id),
            &octocat(),
            note,
            TEST_NOW_MS + offset_ms,
        )
        .await?;

    Ok(())
}

/// Returns whether task 1 is held, and until when its claim is marked so.
async fn held_until(store: &dyn Store) -> TestResult<Option<Option<u64>>> {
    let entry = store.task(&key()?, 1, None).await?.entry;

    Ok(entry.hold.map(|hold| hold.held_until_ms))
}

pub(crate) async fn a_note_marks_its_claim_held_and_a_later_one_keeps_moves_or_clears_the_mark(
    store: &dyn Store,
) -> TestResult {
    // Arrange
    hold_first_task(store).await?;
    let until_ms = TEST_NOW_MS + 5 * STALE_AFTER_MS;

    // Act
    let unmarked = held_until(store).await?;
    mark(store, "clm_1", HeldChange::Until(until_ms), 1).await?;
    let marked = held_until(store).await?;
    let status = store.status(&key()?, StatusLimits::ANSWER, at(1)).await?;
    let roadmap = store
        .roadmap(
            &key()?,
            RoadmapScope::All,
            None,
            RoadmapLimits::ANSWER,
            at(1),
        )
        .await?;
    mark(store, "clm_1", HeldChange::Keep, 2).await?;
    store
        .report_activity(&key()?, 1, SecretHash::of("clm_1"), TEST_NOW_MS + 3)
        .await?;
    let kept = held_until(store).await?;
    let refused = mark(store, "clm_x", HeldChange::Clear, 4).await;
    let after_refusal = held_until(store).await?;
    mark(store, "clm_1", HeldChange::Until(until_ms + 1), 5).await?;
    let moved = held_until(store).await?;
    mark(store, "clm_1", HeldChange::Clear, 6).await?;
    let cleared = held_until(store).await?;

    // Assert
    assert_eq!(unmarked, Some(None));
    assert_eq!(marked, Some(Some(until_ms)));
    let listed: Vec<Option<u64>> = status
        .active
        .iter()
        .filter_map(|entry| entry.hold.as_ref())
        .map(|hold| hold.held_until_ms)
        .collect();
    assert_eq!(listed, [Some(until_ms)]);
    let OpenRead::Tasks(open) = roadmap.open else {
        return Err(SyncError::Internal("the open tasks were counted".into()));
    };
    let holders: Vec<Option<u64>> = open
        .into_iter()
        .filter_map(|task| task.holder)
        .map(|holder| holder.held_until_ms)
        .collect();
    assert_eq!(holders, [Some(until_ms)]);
    assert_eq!(kept, marked, "a note or a report without a mark keeps it");
    assert!(matches!(
        refused,
        Err(SyncError::Refused(Refusal::NotYourClaim { number: 1, .. }))
    ));
    assert_eq!(after_refusal, marked);
    assert_eq!(moved, Some(Some(until_ms + 1)));
    assert_eq!(cleared, Some(None));

    Ok(())
}

pub(crate) async fn a_held_claim_is_neither_stale_nor_taken_over_until_its_date_passes(
    store: &dyn Store,
) -> TestResult {
    // Arrange: a project that allows taking over another account's stale
    // claim, and a claim quiet for far longer than the threshold.
    hold_first_task(store).await?;
    store
        .set_decision(
            &key()?,
            (Topic::Takeover, "Agents may take over"),
            &octocat(),
            5,
        )
        .await?;
    let held_ms = 5 * STALE_AFTER_MS;
    mark(store, "clm_1", HeldChange::Until(TEST_NOW_MS + held_ms), 1).await?;
    let (ahead, passed) = (at(held_ms - 1), at(held_ms));

    // Act
    let refused = store
        .claim_task(&key()?, 1, claim(hubot(), "clm_h", ahead, true)?)
        .await;
    let while_held = store.status(&key()?, StatusLimits::ANSWER, ahead).await?;
    let once_passed = store.status(&key()?, StatusLimits::ANSWER, passed).await?;
    let taken = store
        .claim_task(&key()?, 1, claim(hubot(), "clm_h", passed, true)?)
        .await?;

    // Assert
    assert!(matches!(
        refused,
        Err(SyncError::Refused(Refusal::TaskHeld {
            state: TaskState::InProgress,
            takeover_refused: true,
            needs_decision: false,
            ..
        }))
    ));
    assert_eq!((while_held.stale.len(), while_held.active.len()), (0, 1));
    assert_eq!((once_passed.stale.len(), once_passed.active.len()), (1, 0));
    assert_eq!(taken.replaced.map(|hold| hold.account), Some(octocat()));

    Ok(())
}

pub(crate) async fn a_release_and_a_takeover_drop_the_time_a_claim_was_held_until(
    store: &dyn Store,
) -> TestResult {
    // Arrange
    hold_first_task(store).await?;
    let until_ms = TEST_NOW_MS + 5 * STALE_AFTER_MS;

    // Act
    mark(store, "clm_1", HeldChange::Until(until_ms), 1).await?;
    let taken = store
        .claim_task(&key()?, 1, claim(octocat(), "clm_2", at(2), true)?)
        .await?;
    let after_takeover = held_until(store).await?;
    mark(store, "clm_2", HeldChange::Until(until_ms), 3).await?;
    store
        .release_task(
            &key()?,
            1,
            Releaser::Holder {
                note: None,
                proof: SecretHash::of("clm_2"),
            },
            &octocat(),
            TEST_NOW_MS + 4,
        )
        .await?;
    let after_release = held_until(store).await?;
    store
        .claim_task(&key()?, 1, claim(octocat(), "clm_3", at(5), false)?)
        .await?;
    let claimed_again = held_until(store).await?;

    // Assert
    assert_eq!(
        taken.replaced.map(|hold| hold.held_until_ms),
        Some(Some(until_ms)),
        "the takeover answers the claim it ended as it was"
    );
    assert_eq!(after_takeover, Some(None));
    assert_eq!(after_release, None);
    assert_eq!(claimed_again, Some(None));

    Ok(())
}
