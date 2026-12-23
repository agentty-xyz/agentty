use ag_sync_types::limit::UNSETTLED_CLAIM_MS;
use ag_sync_types::model::EventKind;

use crate::clock::test_support::TEST_NOW_MS;
use crate::domain::account::Account;
use crate::domain::automatic_release::{AutomaticRelease, BODY_START, LostClaim, is_claim_event};
use crate::domain::claim::{ClaimRequest, RELEASE_SESSION, check_proof, check_settled};
use crate::domain::event::Event;
use crate::domain::refusal::Refusal;
use crate::domain::secret::SecretHash;
use crate::domain::task::test_support::{held, now, open_task, unheld};
use crate::service::test_support::{STALE_AFTER_MS, hubot, octocat};

/// Returns an event of `kind` on task 1 by `account`'s session `session`.
fn event(kind: EventKind, account: Account, session: &str, body: Option<&str>) -> Event {
    Event {
        actor: account.github_login,
        at_ms: TEST_NOW_MS,
        body: body.map(str::to_owned),
        kind,
        milestone: None,
        seq: 1,
        session: Some(session.to_owned()),
        task: Some(1),
    }
}

/// Returns the event of the automatic release of `octocat`'s claim.
fn released_event() -> Event {
    let body = format!("{BODY_START}2026-11-20T10:00:00Z. The task's notes are kept.");

    event(
        EventKind::ClaimReleased,
        octocat(),
        RELEASE_SESSION,
        Some(&body),
    )
}

/// Returns the release [`released_event`] records.
fn release() -> AutomaticRelease {
    AutomaticRelease {
        at_ms: TEST_NOW_MS,
        holder: octocat().github_login,
        quiet_since_ms: TEST_NOW_MS - 4 * 24 * 60 * 60 * 1_000,
    }
}

#[test]
fn only_the_events_of_a_claims_start_change_and_release_are_claim_events() {
    // Arrange
    let kinds = [
        EventKind::TaskClaimed,
        EventKind::ClaimTakenOver,
        EventKind::ClaimReleased,
        EventKind::NoteAdded,
        EventKind::TaskFinished,
    ];

    // Act
    let claims = kinds.map(is_claim_event);

    // Assert
    assert_eq!(claims, [true, true, true, false, false]);
}

#[test]
fn an_automatic_release_is_told_by_its_kind_session_and_body() {
    // Arrange
    let by_the_holder = event(
        EventKind::ClaimReleased,
        octocat(),
        "api",
        released_event().body.as_deref(),
    );
    let warning = Event {
        kind: EventKind::NoteAdded,
        ..released_event()
    };
    let other_text =
        |body: Option<&str>| event(EventKind::ClaimReleased, octocat(), RELEASE_SESSION, body);
    let no_time = format!("{BODY_START}yesterday. Kept.");
    let no_stop = format!("{BODY_START}2026-11-20T10:00:00Z");
    let others = [
        by_the_holder,
        warning,
        other_text(None),
        other_text(Some("I stop here. Later.")),
        other_text(Some(&no_time)),
        other_text(Some(&no_stop)),
    ];

    // Act
    let read = AutomaticRelease::of(&released_event());
    let misread: Vec<AutomaticRelease> = others.iter().filter_map(AutomaticRelease::of).collect();

    // Assert
    assert_eq!(read, Some(release()));
    assert_eq!(misread, []);
}

#[test]
fn a_release_stands_until_the_task_is_claimed_again() {
    // Arrange
    let claimed = event(EventKind::TaskClaimed, hubot(), "desk", None);
    let taken_over = event(EventKind::ClaimTakenOver, hubot(), "desk", None);
    let given_up = event(EventKind::ClaimReleased, hubot(), "desk", Some("Stopped"));

    // Act
    let standing = [claimed.clone(), released_event()];
    let since = [released_event(), claimed.clone()];
    let others = [
        vec![],
        vec![claimed.clone()],
        vec![claimed.clone(), taken_over.clone()],
        vec![released_event(), taken_over],
        vec![claimed, given_up],
    ];

    // Assert
    assert_eq!(AutomaticRelease::standing(&standing), Some(release()));
    assert_eq!(AutomaticRelease::standing(&since), None);
    assert_eq!(LostClaim::of(&standing), LostClaim::Released(release()));
    assert_eq!(
        LostClaim::of(&since),
        LostClaim::ClaimedSince {
            holder: hubot().github_login,
            release: release(),
            session: Some("desk".to_owned()),
        }
    );
    for events in others {
        assert_eq!(LostClaim::of(&events), LostClaim::Other, "{events:?}");
    }
}

#[test]
fn a_lost_proof_carries_what_the_claim_events_tell() {
    // Arrange
    let old = SecretHash::of("clm_old");

    // Act
    let refused = check_proof(&open_task(1, "Open"), None, &old, &[released_event()]);

    // Assert
    assert_eq!(
        refused,
        Err(Refusal::NotYourClaim {
            lost: LostClaim::Released(release()),
            number: 1,
        })
    );
}

#[test]
fn only_the_former_holder_claims_a_released_task_back_past_its_claims_to_settle()
-> Result<(), Refusal> {
    // Arrange: both accounts hold a claim that they have to settle.
    let abandoned_at_ms = TEST_NOW_MS - STALE_AFTER_MS - 1 - UNSETTLED_CLAIM_MS;
    let entries = [
        held(open_task(2, "Left"), octocat(), abandoned_at_ms),
        held(open_task(3, "Left too"), hubot(), abandoned_at_ms),
    ];
    let task = unheld(open_task(1, "Released"));
    let asks = |account| ClaimRequest::new(account, SecretHash::of("clm_new"), None, now(), false);
    let renamed_case = Account {
        github_login: octocat().github_login.to_uppercase(),
        ..octocat()
    };

    // Act
    let back = check_settled(
        &entries,
        &asks(renamed_case)?,
        Some(&task),
        Some(&release()),
    );
    let by_another = check_settled(&entries, &asks(hubot())?, Some(&task), Some(&release()));
    let not_released = check_settled(&entries, &asks(octocat())?, Some(&task), None);

    // Assert
    assert_eq!(back, Ok(()));
    assert!(matches!(by_another, Err(Refusal::UnsettledClaims { .. })));
    assert!(matches!(not_released, Err(Refusal::UnsettledClaims { .. })));

    Ok(())
}
