use ag_sync_types::model::{Research, TaskKind};
use ag_sync_types::review::{Lens, ReviewTask};

use crate::domain::task::test_support::{held, open_task, unheld};
use crate::domain::task::{Task, TaskEntry, TaskStatus};
use crate::domain::time_box::{Passed, due};
use crate::service::test_support::{OWNER, STRANGER, hubot, octocat};

/// One hour, in milliseconds.
const HOUR_MS: u64 = 60 * 60 * 1_000;

/// When the suite's research task was first claimed.
const CLAIMED_MS: u64 = 1_000_000;

/// Returns a research task with a time box of `hours` first claimed at
/// [`CLAIMED_MS`].
fn research(hours: u64) -> Task {
    Task {
        first_claimed_at_ms: Some(CLAIMED_MS),
        kind: TaskKind::Research,
        research: Some(Research {
            hypothesis: "A pool halves the build".to_owned(),
            out_of_scope: Vec::new(),
            signal: "Under ten minutes".to_owned(),
            time_box_hours: hours,
        }),
        ..open_task(1, "Try the pool")
    }
}

/// Returns `task` held by `octocat`.
fn held_by_owner(task: Task) -> TaskEntry {
    held(task, octocat(), CLAIMED_MS)
}

#[test]
fn a_box_that_has_ended_is_due_for_its_holder_with_how_long_ago() {
    // Arrange
    let entry = held_by_owner(research(4));
    let ends_at_ms = CLAIMED_MS + 4 * HOUR_MS;

    // Act
    let at_the_end = due(&entry, OWNER, None, ends_at_ms);
    let later = due(&entry, OWNER, None, ends_at_ms + 80 * 60_000);

    // Assert
    assert_eq!(
        at_the_end,
        Some(Passed {
            ends_at_ms,
            kind: TaskKind::Research,
            noticed_at_ms: ends_at_ms
        })
    );
    assert_eq!(later.map(Passed::over_ms), Some(80 * 60_000));
}

#[test]
fn a_box_still_running_is_not_due() {
    // Arrange
    let entry = held_by_owner(research(4));

    // Act
    let inside = due(&entry, OWNER, None, CLAIMED_MS + 4 * HOUR_MS - 1);

    // Assert
    assert_eq!(inside, None);
}

#[test]
fn a_task_without_a_time_box_or_a_first_claim_is_never_due() {
    // Arrange
    let plain = held_by_owner(open_task(1, "Plain"));
    let never_claimed = held_by_owner(Task {
        first_claimed_at_ms: None,
        ..research(1)
    });
    let far_future = CLAIMED_MS + 1_000 * HOUR_MS;

    // Act
    let outcomes = [
        due(&plain, OWNER, None, far_future),
        due(&never_claimed, OWNER, None, far_future),
    ];

    // Assert
    assert_eq!(outcomes, [None, None]);
}

#[test]
fn only_the_holders_own_write_on_an_open_task_is_due() {
    // Arrange
    let entry = held_by_owner(research(1));
    let unclaimed = unheld(research(1));
    let closed = held_by_owner(Task {
        status: TaskStatus::Done,
        ..research(1)
    });
    let now = CLAIMED_MS + 2 * HOUR_MS;

    // Act
    let by_another = due(&entry, STRANGER, None, now);
    let by_nobody = due(&unclaimed, OWNER, None, now);
    let when_closed = due(&closed, OWNER, None, now);
    let by_a_member = due(&held(research(1), hubot(), CLAIMED_MS), OWNER, None, now);

    // Assert
    assert_eq!(
        [by_another, by_nobody, when_closed, by_a_member],
        [None, None, None, None]
    );
}

#[test]
fn a_box_is_noticed_once_until_it_is_raised_and_passes_again() {
    // Arrange
    let entry = held_by_owner(research(4));
    let ends_at_ms = CLAIMED_MS + 4 * HOUR_MS;
    let noticed_at_ms = ends_at_ms + HOUR_MS;
    let raised = held_by_owner(research(8));
    let raised_ends_at_ms = CLAIMED_MS + 8 * HOUR_MS;

    // Act
    let again = due(&entry, OWNER, Some(noticed_at_ms), noticed_at_ms + HOUR_MS);
    let inside_the_raise = due(&raised, OWNER, Some(noticed_at_ms), raised_ends_at_ms - 1);
    let past_the_raise = due(&raised, OWNER, Some(noticed_at_ms), raised_ends_at_ms);

    // Assert
    assert_eq!(again, None);
    assert_eq!(inside_the_raise, None);
    assert_eq!(
        past_the_raise.map(|passed| passed.ends_at_ms),
        Some(raised_ends_at_ms)
    );
}

#[test]
fn a_review_is_noticed_like_a_research_task_by_its_own_box() {
    // Arrange
    let task = Task {
        first_claimed_at_ms: Some(CLAIMED_MS),
        kind: TaskKind::Review,
        review: Some(ReviewTask {
            lens: Lens::Security,
            since_ms: 0,
            since_seq: 0,
            time_box_hours: 2,
        }),
        ..open_task(1, "Security review")
    };
    let entry = held_by_owner(task);
    let ends_at_ms = CLAIMED_MS + 2 * HOUR_MS;

    // Act
    let inside = due(&entry, OWNER, None, ends_at_ms - 1);
    let past = due(&entry, OWNER, None, ends_at_ms + 5);

    // Assert
    assert_eq!(inside, None);
    assert_eq!(
        past,
        Some(Passed {
            ends_at_ms,
            kind: TaskKind::Review,
            noticed_at_ms: ends_at_ms + 5
        })
    );
}
