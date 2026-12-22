use ag_sync_types::limit::{
    WAIT_NOTICE_MIN_GAP_HOURS, WAIT_NOTICE_MIN_GAP_MS, WAIT_NOTICES_PER_RECIPIENT_DAY,
};
use ag_sync_types::model::{Blocked, EventKind, Wait};

use super::{
    DATE_PASSED_BODY, NextWait, SENT_WINDOW_MS, SentWait, allowed_at, awaited_block, date_passed,
};
use crate::domain::notice::WaitKey;
use crate::domain::project::{ProjectId, ProjectKey};
use crate::domain::task::test_support::open_task;
use crate::domain::task::{Task, TaskStatus};

/// The time the suites decide at: ten days after the epoch.
const NOW_MS: u64 = 10 * SENT_WINDOW_MS;

/// Returns the key `key`.
fn project(key: &str) -> ProjectKey {
    ProjectKey::parse(key).expect("a key")
}

/// Returns open task 3 blocked on `waits_on` until `check_at_ms`.
fn blocked(waits_on: Wait, check_at_ms: Option<u64>) -> Task {
    Task {
        blocked: Some(Blocked {
            check_at_ms,
            reason: "the embargo".to_owned(),
            since_ms: 5,
            waits_on,
        }),
        ..open_task(3, "Publish")
    }
}

/// Returns the wait on the account 7.
fn on_mona() -> Wait {
    Wait::Person {
        github_id: 7,
        github_login: "mona".to_owned(),
    }
}

/// Returns a notice about task `task` of the project `key` sent `ago_ms`
/// before [`NOW_MS`].
fn sent(key: &str, task: u64, ago_ms: u64) -> SentWait {
    SentWait {
        project: project(key),
        sent_at_ms: NOW_MS - ago_ms,
        task,
    }
}

#[test]
fn a_block_that_waits_on_a_date_ends_from_that_date_on() {
    // Arrange
    let task = blocked(Wait::Date, Some(NOW_MS));

    // Act
    let early = date_passed(&task, NOW_MS - 1);
    let ended = date_passed(&task, NOW_MS).expect("the date passed");

    // Assert
    assert_eq!(early, None);
    assert_eq!(ended.blocked, None);
    assert_eq!(ended.kind, EventKind::TaskUnblocked);
    assert_eq!(ended.body.as_deref(), Some(DATE_PASSED_BODY));
}

#[test]
fn a_notice_applies_while_the_open_task_waits_on_that_member_until_that_date() {
    // Arrange
    let key = WaitKey {
        task: 3,
        check_at_ms: 40,
        recipient_github_id: 7,
    };
    let task = blocked(on_mona(), Some(40));
    let closed = Task {
        status: TaskStatus::Done,
        ..task.clone()
    };
    let to_another = WaitKey {
        recipient_github_id: 8,
        ..key
    };
    let others = [
        closed,
        open_task(3, "Publish"),
        blocked(on_mona(), Some(41)),
        blocked(on_mona(), None),
        blocked(Wait::Date, Some(40)),
        blocked(Wait::Outside, Some(40)),
    ];

    // Act
    let applies = awaited_block(&task, key);
    let of_another = awaited_block(&task, to_another);
    let of_others: Vec<Option<&Blocked>> = others
        .iter()
        .map(|other| awaited_block(other, key))
        .collect();

    // Assert
    assert_eq!(applies, task.blocked.as_ref());
    assert_eq!(of_another, None);
    assert_eq!(of_others, [None; 6]);
}

#[test]
fn no_other_block_and_no_closed_task_ends_by_itself_or_is_acted_on_without_a_date() {
    // Arrange
    let id = ProjectId {
        key: project("acme"),
        owner: 1,
    };
    let closed = Task {
        status: TaskStatus::Done,
        ..blocked(Wait::Date, Some(1))
    };
    let tasks = [
        open_task(3, "Publish"),
        closed,
        blocked(Wait::Outside, Some(1)),
        blocked(Wait::Date, None),
    ];

    // Act
    let ended = tasks.each_ref().map(|task| date_passed(task, NOW_MS));
    let next = tasks.each_ref().map(|task| NextWait::of(&id, task));
    let person = blocked(on_mona(), Some(1));

    // Assert
    assert_eq!(ended, [None, None, None, None]);
    assert_eq!(next, [None, None, None, None]);
    assert_eq!(date_passed(&person, NOW_MS), None);
    assert_eq!(
        NextWait::of(&id, &person),
        Some(NextWait {
            check_at_ms: 1,
            project: id,
            recipient_github_id: Some(7),
            task: 3,
        })
    );
}

#[test]
fn a_task_is_told_of_again_only_after_the_minimum_gap() {
    // Arrange: the other task and the other project's task 3 do not count.
    let notices = [
        sent("acme", 3, 1_000),
        sent("acme", 4, 10),
        sent("oven", 3, 20),
        sent("acme", 3, 5_000),
    ];

    // Act
    let same = allowed_at(&notices, &project("acme"), 3, NOW_MS);
    let once_passed = allowed_at(&notices, &project("acme"), 3, same);
    let another = allowed_at(&notices, &project("acme"), 5, NOW_MS);

    // Assert
    assert_eq!(WAIT_NOTICE_MIN_GAP_HOURS, 24);
    assert_eq!(WAIT_NOTICE_MIN_GAP_MS, 24 * 60 * 60 * 1_000);
    assert_eq!(same, NOW_MS - 1_000 + WAIT_NOTICE_MIN_GAP_MS);
    assert_eq!(once_passed, same, "the gap has passed at its end");
    assert_eq!(another, NOW_MS);
}

#[test]
fn a_member_is_told_at_most_the_daily_number_over_every_project() {
    // Arrange: one notice an hour, the oldest first, in two projects.
    let hour_ms = 60 * 60 * 1_000;
    let notices: Vec<SentWait> = (1..=WAIT_NOTICES_PER_RECIPIENT_DAY)
        .rev()
        .map(|hours| {
            let key = if hours % 2 == 0 { "acme" } else { "oven" };

            sent(key, hours, hours * hour_ms)
        })
        .collect();

    // Act
    let full = allowed_at(&notices, &project("acme"), 99, NOW_MS);
    let with_room = allowed_at(&notices[1..], &project("acme"), 99, NOW_MS);

    // Assert
    assert_eq!(WAIT_NOTICES_PER_RECIPIENT_DAY, 10);
    assert_eq!(
        full,
        NOW_MS - 10 * hour_ms + SENT_WINDOW_MS,
        "a day after the tenth latest"
    );
    assert_eq!(with_room, NOW_MS);
}
