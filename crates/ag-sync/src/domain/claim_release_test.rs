use ag_sync_types::limit::{
    CLAIM_RELEASE_BLOCK_MS, CLAIM_RELEASE_MS, CLAIM_WARNING_MS, CLAIM_WARNING_NOTICE_MS,
    QUIET_CLAIM_NOTICE_MS,
};
use ag_sync_types::model::{Blocked, EventKind, Wait};

use crate::clock::test_support::TEST_NOW_MS;
use crate::domain::claim::{
    ClaimRelease, NextRelease, QuietClaim, ReleaseEvent, ReleaseStep, Told, earliest_releases,
};
use crate::domain::notice::{Notice, NoticeEnding, StaleKey};
use crate::domain::project::{ProjectId, ProjectKey};
use crate::domain::refusal::Refusal;
use crate::domain::task::test_support::{held, open_task, unheld};
use crate::domain::task::{Hold, TaskEntry};
use crate::notice::NoticeOutcome;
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
        told: Told {
            notice: None,
            warned_at_ms,
        },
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
fn a_claim_is_warned_of_a_day_after_it_turned_stale_and_released_after_five_quiet_days() {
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
                   Sync releases it, not before 2026-11-29, unless its holder adds a note, with \
                   held_until when the work waits on purpose."
                .to_owned(),
            kind: EventKind::NoteAdded,
            step: ReleaseStep::Warn,
        })
    );
    let released_at_ms = TEST_NOW_MS + CLAIM_RELEASE_MS;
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
    let on_time_ms = TEST_NOW_MS + CLAIM_RELEASE_MS;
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
    let told = Told {
        notice: None,
        warned_at_ms: Some(7),
    };
    let claim = QuietClaim::of(&entry, told, STALE_AFTER_MS);
    let none = QuietClaim::of(&free, told, STALE_AFTER_MS);

    // Assert
    let claim = claim.expect("the task is held");
    assert_eq!(claim.blocked, Some(&blocked));
    assert_eq!(Some(claim.hold), entry.hold.as_ref());
    assert_eq!((claim.stale_after_ms, claim.told), (STALE_AFTER_MS, told));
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

/// Returns the notice of the quiet that began at `quiet_since_ms`, due at
/// `due_at_ms`.
fn notice(quiet_since_ms: u64, due_at_ms: u64) -> Notice<StaleKey> {
    let key = StaleKey {
        quiet_since_ms,
        reminder: false,
        task: 1,
    };

    Notice::new(key, due_at_ms, due_at_ms)
}

#[test]
fn the_release_waits_two_days_for_a_notice_that_was_put_off_or_sent_late() {
    // Arrange: the notice is due a day late, and sent an hour after that.
    let hold = hold();
    let warned_at_ms = STALE_AT_MS + CLAIM_WARNING_MS;
    let late_ms = TEST_NOW_MS + QUIET_CLAIM_NOTICE_MS + CLAIM_WARNING_MS;
    let sent_ms = late_ms + 3_600_000;
    let pending = notice(TEST_NOW_MS, late_ms);
    let sent = pending
        .ended(NoticeEnding::Answered(NoticeOutcome::Sent), sent_ms)
        .expect("a pending notice");
    let skipped = pending
        .ended(NoticeEnding::Answered(NoticeOutcome::OptedOut), sent_ms)
        .expect("a pending notice");
    let of_another_quiet = notice(TEST_NOW_MS - 1, late_ms);
    let released_at = |notice| {
        QuietClaim {
            told: Told {
                notice: Some(notice),
                warned_at_ms: Some(warned_at_ms),
            },
            ..quiet(&hold, None)
        }
        .next()
    };

    // Act
    let steps = [pending, sent, skipped, of_another_quiet].map(released_at);

    // Assert
    assert_eq!(
        steps,
        [
            late_ms + CLAIM_WARNING_NOTICE_MS,
            sent_ms + CLAIM_WARNING_NOTICE_MS,
            late_ms + CLAIM_WARNING_NOTICE_MS,
            TEST_NOW_MS + CLAIM_RELEASE_MS,
        ]
        .map(|at_ms| (at_ms, ReleaseStep::Release))
    );
}

#[test]
fn an_overdue_notice_keeps_no_claim_after_an_outage_that_followed_the_warning() {
    // Arrange: nothing ran from before the notice was due until two days after.
    let hold = hold();
    let due_ms = TEST_NOW_MS + QUIET_CLAIM_NOTICE_MS;
    let restart_ms = due_ms + CLAIM_WARNING_NOTICE_MS;
    let step_at = |notice, now_ms| {
        let claim = QuietClaim {
            told: Told {
                notice,
                warned_at_ms: Some(STALE_AT_MS + CLAIM_WARNING_MS),
            },
            ..quiet(&hold, None)
        };

        claim.due(now_ms).map(|event| event.step)
    };

    // Act
    let steps = [None, Some(notice(TEST_NOW_MS, due_ms))]
        .map(|notice| [restart_ms - 1, restart_ms].map(|now_ms| step_at(notice, now_ms)));

    // Assert
    assert_eq!(steps, [[None, Some(ReleaseStep::Release)]; 2]);
}

#[test]
fn a_claim_that_turns_stale_after_days_is_released_two_days_after_its_notice() {
    // Arrange: stale after six days, later than the release of other claims.
    let hold = hold();
    let stale_after_ms = 6 * CLAIM_WARNING_MS;
    let stale_at_ms = TEST_NOW_MS + stale_after_ms + 1;
    let claim = QuietClaim {
        stale_after_ms,
        ..quiet(&hold, None)
    };

    // Act
    let next = claim.next();
    let not_before_ms = claim.not_before_ms(TEST_NOW_MS);

    // Assert
    assert_eq!(next, (stale_at_ms + CLAIM_WARNING_MS, ReleaseStep::Warn));
    assert_eq!(not_before_ms, stale_at_ms + CLAIM_WARNING_NOTICE_MS);
}

#[test]
fn a_notice_names_a_date_at_least_two_days_after_it_goes_out() {
    // Arrange
    let hold = hold();
    let claim = quiet(&hold, Some(STALE_AT_MS + CLAIM_WARNING_MS));
    let on_time_ms = TEST_NOW_MS + QUIET_CLAIM_NOTICE_MS;
    let late_ms = on_time_ms + CLAIM_WARNING_MS;

    // Act
    let on_time = claim.noticed_not_before_ms(on_time_ms);
    let late = claim.noticed_not_before_ms(late_ms);

    // Assert
    assert_eq!(on_time, TEST_NOW_MS + CLAIM_RELEASE_MS);
    assert_eq!(late, late_ms + CLAIM_WARNING_NOTICE_MS);
}
