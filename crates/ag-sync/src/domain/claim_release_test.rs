use ag_sync_types::limit::{
    CLAIM_RELEASE_BLOCK_MS, CLAIM_RELEASE_MS, CLAIM_WARNING_MS, CLAIM_WARNING_NOTICE_MS,
};
use ag_sync_types::model::{Blocked, EventKind, Wait};

use crate::clock::test_support::TEST_NOW_MS;
use crate::domain::claim::{
    ClaimRelease, NextRelease, QuietClaim, ReleaseEvent, ReleaseStep, earliest_releases,
};
use crate::domain::project::{ProjectId, ProjectKey};
use crate::domain::refusal::Refusal;
use crate::domain::task::test_support::{held, open_task, unheld};
use crate::domain::task::{Hold, TaskEntry};
use crate::service::test_support::{STALE_AFTER_MS, octocat};

/// When the claim of the suite, taken at [`TEST_NOW_MS`], turns stale.
const STALE_AT_MS: u64 = TEST_NOW_MS + STALE_AFTER_MS + 1;

/// Returns the claim of `octocat` taken at [`TEST_NOW_MS`].
fn hold() -> Hold {
    Hold {
        account: octocat(),
        claimed_at_ms: TEST_NOW_MS,
        held_until_ms: None,
        last_activity_at_ms: TEST_NOW_MS,
        session: Some("api".to_owned()),
        worker: None,
    }
}

/// Returns `hold` as the rule reads it, warned of at `warned_at_ms`.
fn quiet(hold: &Hold, warned_at_ms: Option<u64>) -> QuietClaim<'_> {
    QuietClaim {
        blocked: None,
        hold,
        stale_after_ms: STALE_AFTER_MS,
        warned_at_ms,
    }
}

/// Returns a block that started at `since_ms` and is checked at
/// `check_at_ms`.
fn block(since_ms: u64, check_at_ms: Option<u64>) -> Blocked {
    Blocked {
        check_at_ms,
        reason: "the vendor".to_owned(),
        since_ms,
        waits_on: Wait::Outside,
    }
}

#[test]
fn a_program_releases_no_claim_until_it_turns_the_release_on() {
    // Act
    let default = ClaimRelease::default();

    // Assert
    assert_eq!(default, ClaimRelease::Off);
}

#[test]
fn a_claim_is_warned_of_a_day_after_it_turned_stale_and_released_two_days_later() {
    // Arrange
    let hold = hold();
    let warned_at_ms = STALE_AT_MS + CLAIM_WARNING_MS;

    // Act
    let unwarned = quiet(&hold, None);
    let warned = quiet(&hold, Some(warned_at_ms));

    // Assert
    assert_eq!(unwarned.next(), (warned_at_ms, ReleaseStep::Warn));
    assert_eq!(unwarned.due(warned_at_ms - 1), None);
    assert_eq!(
        unwarned.due(warned_at_ms),
        Some(ReleaseEvent {
            actor: "octocat".to_owned(),
            body: "Automatically noted: this claim has been quiet since 2026-11-24T10:00:00Z. \
                   Sync releases it, not before 2026-11-27, unless its holder adds a note, with \
                   held_until when the work waits on purpose."
                .to_owned(),
            kind: EventKind::NoteAdded,
            step: ReleaseStep::Warn,
        })
    );
    let released_at_ms = STALE_AT_MS + CLAIM_RELEASE_MS;
    assert_eq!(warned.next(), (released_at_ms, ReleaseStep::Release));
    assert_eq!(warned.due(released_at_ms - 1), None);
    assert_eq!(
        warned.due(released_at_ms),
        Some(ReleaseEvent {
            actor: "octocat".to_owned(),
            body: "Released automatically: the claim was quiet since 2026-11-24T10:00:00Z. The \
                   task's notes, links, and branch are kept."
                .to_owned(),
            kind: EventKind::ClaimReleased,
            step: ReleaseStep::Release,
        })
    );
}

#[test]
fn a_late_warning_leaves_its_holder_two_days() {
    // Arrange: nothing ran for a week.
    let hold = hold();
    let late_ms = STALE_AT_MS + 7 * CLAIM_WARNING_MS;

    // Act
    let unwarned = quiet(&hold, None);
    let warned = quiet(&hold, Some(late_ms));

    // Assert
    assert_eq!(
        unwarned.due(late_ms).map(|event| event.step),
        Some(ReleaseStep::Warn),
        "no claim is released without a warning"
    );
    assert_eq!(
        warned.next(),
        (late_ms + CLAIM_WARNING_NOTICE_MS, ReleaseStep::Release)
    );
}

#[test]
fn the_date_shown_is_one_the_release_never_comes_before() {
    // Arrange
    let hold = hold();
    let on_time_ms = STALE_AT_MS + CLAIM_RELEASE_MS;
    let late_ms = STALE_AT_MS + 7 * CLAIM_WARNING_MS;

    // Act
    let unwarned = quiet(&hold, None);
    let warned = quiet(&hold, Some(late_ms));

    // Assert
    assert_eq!(unwarned.not_before_ms(STALE_AT_MS), on_time_ms);
    assert_eq!(
        unwarned.not_before_ms(late_ms),
        late_ms + CLAIM_WARNING_NOTICE_MS,
        "a claim not warned of yet still gets its two days"
    );
    assert_eq!(
        warned.not_before_ms(late_ms + 1),
        late_ms + CLAIM_WARNING_NOTICE_MS,
        "the warning, not the read, sets the date"
    );
}

#[test]
fn a_warning_from_before_the_last_activity_does_not_count() {
    // Arrange: a holder's own note carries the time of its activity.
    let hold = hold();

    // Act
    let earlier = quiet(&hold, Some(TEST_NOW_MS - 1)).next();
    let own_note = quiet(&hold, Some(TEST_NOW_MS)).next();
    let since = quiet(&hold, Some(TEST_NOW_MS + 1)).next();

    // Assert
    assert_eq!(earlier.1, ReleaseStep::Warn);
    assert_eq!(own_note.1, ReleaseStep::Warn);
    assert_eq!(since.1, ReleaseStep::Release);
}

#[test]
fn the_hours_of_a_held_claim_count_from_its_date() {
    // Arrange
    let until_ms = STALE_AT_MS + 10 * CLAIM_WARNING_MS;
    let hold = Hold {
        held_until_ms: Some(until_ms),
        ..hold()
    };

    // Act
    let next = quiet(&hold, None).next();
    let after_a_warning_before_the_mark = quiet(&hold, Some(until_ms - 1)).next();

    // Assert
    let warned = (until_ms + CLAIM_WARNING_MS, ReleaseStep::Warn);
    assert_eq!(next, warned);
    assert_eq!(after_a_warning_before_the_mark, warned);
}

#[test]
fn a_block_puts_the_release_off_to_its_date_or_for_seven_days_without_one() {
    // Arrange
    let hold = hold();
    let since_ms = STALE_AT_MS - 1;
    let check_at_ms = STALE_AT_MS + 20 * CLAIM_WARNING_MS;
    let dated = block(since_ms, Some(check_at_ms));
    let undated = block(since_ms, None);
    let passed = block(since_ms, Some(STALE_AT_MS - 1));
    let warned_at = |blocked| {
        QuietClaim {
            blocked: Some(blocked),
            ..quiet(&hold, None)
        }
        .next()
        .0
    };

    // Act
    let until_its_date = warned_at(&dated);
    let for_seven_days = warned_at(&undated);
    let not_at_all = warned_at(&passed);

    // Assert
    assert_eq!(until_its_date, check_at_ms + CLAIM_WARNING_MS);
    assert_eq!(
        for_seven_days,
        since_ms + CLAIM_RELEASE_BLOCK_MS + CLAIM_WARNING_MS
    );
    assert_eq!(not_at_all, STALE_AT_MS + CLAIM_WARNING_MS);
}

#[test]
fn only_a_held_task_has_a_claim_to_release() {
    // Arrange
    let blocked = block(1, None);
    let mut task = open_task(3, "Held");
    task.blocked = Some(blocked.clone());
    let entry: TaskEntry = held(task, octocat(), TEST_NOW_MS);
    let free = unheld(open_task(4, "Free"));

    // Act
    let claim = QuietClaim::of(&entry, Some(7), STALE_AFTER_MS);
    let none = QuietClaim::of(&free, Some(7), STALE_AFTER_MS);

    // Assert
    let claim = claim.expect("the task is held");
    assert_eq!(claim.blocked, Some(&blocked));
    assert_eq!(Some(claim.hold), entry.hold.as_ref());
    assert_eq!(
        (claim.stale_after_ms, claim.warned_at_ms),
        (STALE_AFTER_MS, Some(7))
    );
    assert!(none.is_none());
}

#[test]
fn releases_come_earliest_first_then_by_project_and_task() -> Result<(), Refusal> {
    // Arrange
    let next = |at_ms, key: &str, task| {
        Ok::<_, Refusal>(NextRelease {
            at_ms,
            project: ProjectId {
                key: ProjectKey::parse(key)?,
                owner: 1,
            },
            task,
        })
    };
    let releases = vec![
        next(9, "abacus", 1)?,
        next(5, "acme", 2)?,
        next(5, "acme", 1)?,
        next(5, "abacus", 3)?,
    ];

    // Act
    let earliest = earliest_releases(releases, 3);

    // Assert
    assert_eq!(
        earliest,
        [
            next(5, "abacus", 3)?,
            next(5, "acme", 1)?,
            next(5, "acme", 2)?
        ]
    );

    Ok(())
}
