use crate::block::{Change, Request};
use crate::model::{Blocked, EventKind};

fn blocked(reason: &str, since_ms: u64) -> Blocked {
    Blocked {
        reason: reason.to_owned(),
        since_ms,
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
            Ok(Request::Block("waits for the owner".to_owned())),
        ),
        (
            Some(&*"r".repeat(300)),
            None,
            Ok(Request::Block("r".repeat(300))),
        ),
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
        (
            Some("access"),
            Some("  "),
            Ok(Request::Block("access".to_owned())),
        ),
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
        let request = Request::new(reason, note);

        // Assert
        assert_eq!(request, expected, "{reason:?} {note:?}");
    }
}

#[test]
fn a_block_keeps_its_first_time_and_a_request_that_changes_nothing_appends_nothing() {
    // Arrange
    let owner = blocked("the owner's decision", 10);
    let cases = [
        (
            Request::Block("the owner's decision".to_owned()),
            None,
            Some(Change {
                blocked: Some(blocked("the owner's decision", 50)),
                body: Some("the owner's decision".to_owned()),
                kind: EventKind::TaskBlocked,
            }),
        ),
        (
            Request::Block("the owner's decision".to_owned()),
            Some(&owner),
            None,
        ),
        (
            Request::Block("access to the account".to_owned()),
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
