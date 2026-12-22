use crate::block::{Change, Request, WaitInput, depart};
use crate::model::{Actor, Blocked, EventKind, Wait};

/// The time the requests are made at: 2026-12-21 00:00 UTC.
const NOW_MS: u64 = 1_797_811_200_000;

/// 2027-01-01 00:00 UTC.
const NEW_YEAR_MS: u64 = 1_798_761_600_000;

/// One day, in milliseconds.
const DAY_MS: u64 = 86_400_000;

/// The refusal of a wait name that is neither a kind nor a task.
const UNKNOWN_WAIT: &str = "waits_on must be person, outside, or date; a wait on another task is \
                            a dependency, which edit_task_dependencies adds";

fn blocked(reason: &str, since_ms: u64) -> Blocked {
    Blocked {
        reason: reason.to_owned(),
        since_ms,
        waits_on: Wait::Outside,
        check_at_ms: None,
    }
}

fn outside(reason: &str) -> Request {
    Request::Block {
        check_at_ms: None,
        reason: reason.to_owned(),
        wait: Wait::Outside,
    }
}

fn member() -> Actor {
    Actor {
        github_id: 7,
        github_login: "hubot".to_owned(),
    }
}

fn person() -> Wait {
    Wait::Person {
        github_id: 7,
        github_login: "hubot".to_owned(),
    }
}

fn waiting(waits_on: Option<&str>, check_at_ms: Option<u64>) -> WaitInput<'_> {
    WaitInput {
        check_at_ms,
        member: None,
        waits_on,
    }
}

#[test]
fn a_reason_blocks_and_none_unblocks_each_cleaned_and_in_its_limits() {
    // Arrange
    let reason_message = "reason must be 1 to 300 characters";
    let cases = [
        (
            Some("  waits\nfor the owner\u{200B}  "),
            None,
            Ok(outside("waits for the owner")),
        ),
        (Some(&*"r".repeat(300)), None, Ok(outside(&"r".repeat(300)))),
        (
            Some(&*"r".repeat(301)),
            None,
            Err(reason_message.to_owned()),
        ),
        (Some(" \u{200B} "), None, Err(reason_message.to_owned())),
        (
            Some("access"),
            Some("granted"),
            Err("note is taken only when unblocking, without a reason".to_owned()),
        ),
        (Some("access"), Some("  "), Ok(outside("access"))),
        (None, None, Ok(Request::Unblock(None))),
        (None, Some(" \n "), Ok(Request::Unblock(None))),
        (
            None,
            Some(" granted\non Monday "),
            Ok(Request::Unblock(Some("granted\non Monday".to_owned()))),
        ),
        (
            None,
            Some(&*"n".repeat(2_000)),
            Ok(Request::Unblock(Some("n".repeat(2_000)))),
        ),
        (
            None,
            Some(&*"n".repeat(2_001)),
            Err("note must be at most 2000 characters".to_owned()),
        ),
    ];

    for (reason, note, expected) in cases {
        // Act
        let request = Request::new(reason, note, &WaitInput::default(), NOW_MS);

        // Assert
        assert_eq!(request, expected, "{reason:?} {note:?}");
    }
}

#[test]
fn a_wait_names_person_outside_or_date_and_a_person_needs_a_member() {
    // Arrange
    let hubot = member();
    let with_member = |waits_on, check_at_ms| WaitInput {
        member: Some(&hubot),
        ..waiting(waits_on, check_at_ms)
    };
    let soon = NOW_MS + DAY_MS;
    let block = |wait, check_at_ms| {
        Ok(Request::Block {
            check_at_ms,
            reason: "review".to_owned(),
            wait,
        })
    };
    let member_only = "member is taken only when waits_on is person".to_owned();
    let cases = [
        (waiting(None, None), block(Wait::Outside, None)),
        (waiting(Some("outside"), None), block(Wait::Outside, None)),
        (
            waiting(Some(" Outside "), Some(soon)),
            block(Wait::Outside, Some(soon)),
        ),
        (
            waiting(Some("date"), Some(soon)),
            block(Wait::Date, Some(soon)),
        ),
        (
            with_member(Some("PERSON"), Some(soon)),
            block(person(), Some(soon)),
        ),
        (
            waiting(Some("person"), Some(soon)),
            Err("member is required when waits_on is person".to_owned()),
        ),
        (with_member(None, Some(soon)), Err(member_only.clone())),
        (with_member(Some("date"), Some(soon)), Err(member_only)),
        (waiting(Some("weather"), None), Err(UNKNOWN_WAIT.to_owned())),
        (waiting(Some(""), None), Err(UNKNOWN_WAIT.to_owned())),
    ];

    for (input, expected) in cases {
        // Act
        let request = Request::new(Some("review"), None, &input, NOW_MS);

        // Assert
        assert_eq!(request, expected, "{input:?}");
    }
}

#[test]
fn a_wait_on_a_task_is_refused_naming_the_dependencies_tool() {
    // Arrange
    let message = "waits_on cannot be a task: when the work waits on another task, add it with \
                   edit_task_dependencies";

    for name in ["task", "Task 12", "task#12", "#12", "12", "tasks"] {
        // Act
        let request = Request::new(Some("review"), None, &waiting(Some(name), None), NOW_MS);

        // Assert
        assert_eq!(request, Err(message.to_owned()), "{name}");
    }
}

#[test]
fn a_date_or_person_wait_needs_a_check_at_in_the_future_and_within_the_limit() {
    // Arrange
    let hubot = member();
    let limit = NOW_MS + 90 * DAY_MS;
    let past = Err(
        "check_at must be in the future: a date is the start of that day in UTC, so name a later \
         one, or an RFC 3339 time"
            .to_owned(),
    );
    let far = Err("check_at must be at most 90 days ahead".to_owned());
    let cases = [
        (
            "date",
            None,
            Err("check_at is required when waits_on is date".to_owned()),
        ),
        (
            "person",
            None,
            Err("check_at is required when waits_on is person".to_owned()),
        ),
        ("outside", None, Ok(())),
        ("date", Some(NOW_MS), past.clone()),
        ("person", Some(NOW_MS - 1), past.clone()),
        ("outside", Some(0), past),
        ("date", Some(NOW_MS + 1), Ok(())),
        ("person", Some(limit), Ok(())),
        ("outside", Some(limit), Ok(())),
        ("date", Some(limit + 1), far.clone()),
        ("outside", Some(u64::MAX), far),
    ];

    for (waits_on, check_at_ms, expected) in cases {
        let input = WaitInput {
            member: (waits_on == "person").then_some(&hubot),
            ..waiting(Some(waits_on), check_at_ms)
        };

        // Act
        let request = Request::new(Some("review"), None, &input, NOW_MS).map(|_| ());

        // Assert
        assert_eq!(request, expected, "{waits_on} {check_at_ms:?}");
    }
}

#[test]
fn a_wait_or_date_beside_no_reason_is_refused() {
    // Arrange
    let hubot = member();
    let message = "waits_on, member, and check_at are taken only when blocking, with a reason";
    let inputs = [
        waiting(Some("date"), None),
        waiting(None, Some(NOW_MS + DAY_MS)),
        WaitInput {
            member: Some(&hubot),
            ..WaitInput::default()
        },
    ];

    for input in inputs {
        // Act
        let request = Request::new(None, Some("granted"), &input, NOW_MS);

        // Assert
        assert_eq!(request, Err(message.to_owned()), "{input:?}");
    }
}

#[test]
fn a_block_keeps_its_first_time_and_a_request_that_changes_nothing_appends_nothing() {
    // Arrange
    let owner = blocked("the owner's decision", 10);
    let cases = [
        (
            outside("the owner's decision"),
            None,
            Some(Change {
                blocked: Some(blocked("the owner's decision", 50)),
                body: Some("the owner's decision".to_owned()),
                kind: EventKind::TaskBlocked,
            }),
        ),
        (outside("the owner's decision"), Some(&owner), None),
        (
            outside("access to the account"),
            Some(&owner),
            Some(Change {
                blocked: Some(blocked("access to the account", 10)),
                body: Some("access to the account".to_owned()),
                kind: EventKind::TaskBlocked,
            }),
        ),
        (Request::Unblock(Some("decided".to_owned())), None, None),
        (
            Request::Unblock(Some("decided".to_owned())),
            Some(&owner),
            Some(Change {
                blocked: None,
                body: Some("decided".to_owned()),
                kind: EventKind::TaskUnblocked,
            }),
        ),
        (
            Request::Unblock(None),
            Some(&owner),
            Some(Change {
                blocked: None,
                body: None,
                kind: EventKind::TaskUnblocked,
            }),
        ),
    ];

    for (request, current, expected) in cases {
        // Act
        let change = request.decide(current, 50);

        // Assert
        assert_eq!(change, expected, "{request:?} on {current:?}");
    }
}

#[test]
fn a_changed_wait_or_date_is_a_change_that_keeps_the_first_time_and_names_both() {
    // Arrange
    let request = |wait, check_at_ms| Request::Block {
        check_at_ms,
        reason: "review".to_owned(),
        wait,
    };
    let current = Blocked {
        reason: "review".to_owned(),
        since_ms: 10,
        waits_on: person(),
        check_at_ms: Some(NEW_YEAR_MS),
    };
    let cases = [
        (request(person(), Some(NEW_YEAR_MS)), Some(&current), None),
        (
            request(person(), Some(NEW_YEAR_MS)),
            None,
            Some((50, "review (waits on person hubot, check at 2027-01-01)")),
        ),
        (
            request(person(), Some(NEW_YEAR_MS + DAY_MS)),
            Some(&current),
            Some((10, "review (waits on person hubot, check at 2027-01-02)")),
        ),
        (
            request(Wait::Date, Some(NEW_YEAR_MS)),
            Some(&current),
            Some((10, "review (waits on date, check at 2027-01-01)")),
        ),
        (
            request(Wait::Outside, Some(NEW_YEAR_MS)),
            Some(&current),
            Some((10, "review (waits on outside, check at 2027-01-01)")),
        ),
        (
            request(Wait::Outside, None),
            Some(&current),
            Some((10, "review")),
        ),
        (
            request(Wait::Date, None),
            None,
            Some((50, "review (waits on date)")),
        ),
    ];

    for (request, current, expected) in cases {
        // Act
        let change = request.decide(current, 50);

        // Assert
        let summary = change.map(|change| {
            (
                change.blocked.map(|blocked| blocked.since_ms),
                change.body,
                change.kind,
            )
        });
        assert_eq!(
            summary,
            expected.map(|(since_ms, body)| (
                Some(since_ms),
                Some(body.to_owned()),
                EventKind::TaskBlocked
            )),
            "{request:?} on {current:?}"
        );
    }
}

#[test]
fn a_departing_members_wait_becomes_an_outside_wait_and_no_other_block_changes() {
    // Arrange
    let on_member = Blocked {
        waits_on: person(),
        check_at_ms: Some(NEW_YEAR_MS),
        ..blocked("review", 10)
    };
    let on_date = Blocked {
        waits_on: Wait::Date,
        ..on_member.clone()
    };

    // Act
    let change = depart(&on_member, member().github_id);
    let another = depart(&on_member, member().github_id + 1);
    let date = depart(&on_date, member().github_id);

    // Assert
    assert_eq!(
        change,
        Some(Change {
            blocked: Some(Blocked {
                waits_on: Wait::Outside,
                ..on_member
            }),
            body: Some(
                "review (waits on outside, check at 2027-01-01): hubot is no longer a member"
                    .to_owned()
            ),
            kind: EventKind::TaskBlocked,
        }),
        "it keeps its reason, its first time, and its date"
    );
    assert_eq!(another, None);
    assert_eq!(date, None);
}
