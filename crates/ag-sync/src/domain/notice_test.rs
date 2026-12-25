use crate::domain::notice::{
    ClosureKey, DigestKey, Notice, NoticeChange, NoticeEnding, NoticeKey, NoticeStatus, WaitKey,
    outcome_name, parse_outcome, undelivered,
};
use crate::domain::project::ProjectKey;
use crate::notice::NoticeOutcome;

const KEY: NoticeKey = NoticeKey {
    task: 3,
    set_at_ms: 40,
};

const OUTCOMES: [NoticeOutcome; 5] = [
    NoticeOutcome::Sent,
    NoticeOutcome::NoAddress,
    NoticeOutcome::OptedOut,
    NoticeOutcome::NotEligible,
    NoticeOutcome::Unconfigured,
];

/// Returns the pending notice [`KEY`], inserted at 100 and due at 700.
fn pending() -> Notice {
    Notice::new(KEY, 700, 100)
}

#[test]
fn a_status_and_an_outcome_parse_from_the_name_they_keep() {
    // Arrange
    let statuses = [
        NoticeStatus::Pending,
        NoticeStatus::Sent,
        NoticeStatus::Skipped,
        NoticeStatus::Obsolete,
        NoticeStatus::Failed,
    ];

    // Act
    let parsed = statuses.map(|status| NoticeStatus::parse(status.as_str()));
    let outcomes = OUTCOMES.map(|outcome| parse_outcome(outcome_name(outcome)));

    // Assert
    assert_eq!(parsed, statuses.map(Some));
    assert_eq!(outcomes, OUTCOMES.map(Some));
    assert_eq!(NoticeStatus::parse("done"), None);
    assert_eq!(parse_outcome("done"), None);
}

#[test]
fn the_delivery_answer_maps_sent_to_sent_and_every_other_to_skipped() {
    // Act
    let statuses = OUTCOMES.map(|outcome| NoticeEnding::Answered(outcome).status());

    // Assert
    assert_eq!(
        statuses,
        [
            NoticeStatus::Sent,
            NoticeStatus::Skipped,
            NoticeStatus::Skipped,
            NoticeStatus::Skipped,
            NoticeStatus::Skipped,
        ]
    );
    assert_eq!(NoticeEnding::Obsolete.status(), NoticeStatus::Obsolete);
    assert_eq!(NoticeEnding::Failed.status(), NoticeStatus::Failed);
    assert_eq!(NoticeEnding::Failed.outcome(), None);
}

#[test]
fn a_new_notice_is_pending_with_no_attempt() {
    // Act
    let notice = pending();

    // Assert
    assert_eq!(notice.status, NoticeStatus::Pending);
    assert_eq!((notice.attempts, notice.due_at_ms), (0, 700));
    assert_eq!((notice.created_at_ms, notice.updated_at_ms), (100, 100));
    assert_eq!(notice.outcome, None);
}

#[test]
fn a_reschedule_counts_an_attempt_and_moves_the_due_time() {
    // Act
    let again = pending().rescheduled(900, 710);

    // Assert
    let again = again.expect("a pending notice reschedules");
    assert_eq!(again.status, NoticeStatus::Pending);
    assert_eq!(
        (again.attempts, again.due_at_ms, again.updated_at_ms),
        (1, 900, 710)
    );
    assert_eq!(again.created_at_ms, 100);
}

#[test]
fn an_ending_counts_the_call_it_follows_and_obsolete_follows_none() {
    // Arrange
    let tried = pending()
        .rescheduled(900, 710)
        .expect("a pending notice reschedules");
    let endings = [
        NoticeEnding::Answered(NoticeOutcome::Sent),
        NoticeEnding::Answered(NoticeOutcome::OptedOut),
        NoticeEnding::Failed,
        NoticeEnding::Obsolete,
    ];

    // Act
    let ended = endings.map(|ending| tried.ended(ending, 950).expect("a pending notice ends"));

    // Assert
    assert_eq!(
        ended.map(|notice| notice.status),
        [
            NoticeStatus::Sent,
            NoticeStatus::Skipped,
            NoticeStatus::Failed,
            NoticeStatus::Obsolete,
        ]
    );
    assert_eq!(ended.map(|notice| notice.attempts), [2, 2, 2, 1]);
    assert_eq!(
        ended.map(|notice| notice.outcome),
        [
            Some(NoticeOutcome::Sent),
            Some(NoticeOutcome::OptedOut),
            None,
            None,
        ]
    );
    assert!(ended.iter().all(|notice| notice.updated_at_ms == 950));
}

#[test]
fn an_ended_notice_changes_no_more() {
    // Arrange
    let ended = pending()
        .ended(NoticeEnding::Obsolete, 800)
        .expect("a pending notice ends");

    // Act
    let again = ended.ended(NoticeEnding::Failed, 900);
    let later = ended.rescheduled(1_000, 900);

    // Assert
    assert_eq!((again, later), (None, None));
}

#[test]
fn a_notice_identifier_is_the_hex_of_a_hash_that_differs_by_project_task_and_forecast_time() {
    // Arrange
    let project = ProjectKey::parse("acme").expect("a key");
    let other = ProjectKey::parse("oven").expect("a key");
    let later = NoticeKey {
        set_at_ms: 41,
        ..KEY
    };
    let task = NoticeKey { task: 4, ..KEY };

    // Act
    let ids = [
        KEY.id(&project),
        KEY.id(&other),
        later.id(&project),
        task.id(&project),
    ];

    // Assert
    assert_eq!(KEY.id(&project), KEY.id(&project));
    assert!(
        ids.iter()
            .all(|id| id.len() == 64 && id.bytes().all(|byte| byte.is_ascii_hexdigit()))
    );
    let mut distinct = ids.to_vec();
    distinct.sort();
    distinct.dedup();
    assert_eq!(distinct.len(), 4);
}

#[test]
fn a_digest_identifier_differs_by_project_and_last_decision() {
    // Arrange
    let project = ProjectKey::parse("acme").expect("a key");
    let other = ProjectKey::parse("oven").expect("a key");
    let key = DigestKey { through_seq: 3 };
    let later = DigestKey { through_seq: 4 };

    // Act
    let ids = [key.id(&project), key.id(&other), later.id(&project)];

    // Assert
    assert_eq!(ids[0], key.id(&project));
    assert_eq!(ids[0].len(), 64);
    assert!(ids[0] != ids[1] && ids[0] != ids[2] && ids[1] != ids[2]);
}

#[test]
fn a_closure_identifier_differs_by_project_milestone_and_close_time_and_from_a_question() {
    // Arrange
    let project = ProjectKey::parse("acme").expect("a key");
    let other = ProjectKey::parse("oven").expect("a key");
    let key = ClosureKey {
        milestone: 3,
        closed_at_ms: 40,
    };
    let later = ClosureKey {
        closed_at_ms: 41,
        ..key
    };
    let milestone = ClosureKey {
        milestone: 4,
        ..key
    };

    // Act
    let mut ids = vec![
        key.id(&project),
        key.id(&other),
        later.id(&project),
        milestone.id(&project),
        KEY.id(&project),
    ];

    // Assert
    assert_eq!(key.id(&project), key.id(&project));
    assert!(
        ids.iter()
            .all(|id| id.len() == 64 && id.bytes().all(|byte| byte.is_ascii_hexdigit()))
    );
    ids.sort();
    ids.dedup();
    assert_eq!(ids.len(), 5);
}

#[test]
fn a_change_defers_retries_or_ends_a_pending_notice_and_no_other() {
    // Arrange
    let defer = NoticeChange::Defer { due_at_ms: 900 };
    let retry = NoticeChange::Retry { due_at_ms: 800 };
    let end = NoticeChange::End(NoticeEnding::Failed);

    // Act
    let changed = [defer, retry, end].map(|change| {
        pending()
            .changed(change, 710)
            .expect("a pending notice changes")
    });
    let ended = [defer, retry, end].map(|change| changed[2].changed(change, 720));

    // Assert
    assert_eq!(
        changed.map(|notice| (
            notice.status,
            notice.attempts,
            notice.due_at_ms,
            notice.updated_at_ms
        )),
        [
            (NoticeStatus::Pending, 0, 900, 710),
            (NoticeStatus::Pending, 1, 800, 710),
            (NoticeStatus::Failed, 1, 700, 710),
        ],
        "putting a notice off counts no attempt"
    );
    assert_eq!(ended, [None; 3]);
}

#[test]
fn a_started_call_is_counted_once_and_only_for_the_notice_as_it_was_read() {
    // Arrange
    let read = pending();

    // Act
    let started = read.started(&read, 900, 710).expect("a pending notice");
    let again = started.started(&read, 950, 720);
    let settle = NoticeChange::End(NoticeEnding::Failed).of_started();
    let settled = started.changed(settle, 730).expect("a pending notice");
    let after_the_end = settled.started(&settled, 990, 740);
    let settled_again = settled.changed(settle, 750);

    // Assert
    assert_eq!(
        [started, settled].map(|notice| (
            notice.status,
            notice.attempts,
            notice.due_at_ms,
            notice.updated_at_ms
        )),
        [
            (NoticeStatus::Pending, 1, 900, 710),
            (NoticeStatus::Failed, 1, 730, 730),
        ]
    );
    assert_eq!([again, after_the_end, settled_again], [None; 3]);
    let retry = NoticeChange::Retry { due_at_ms: 800 };
    let defer = NoticeChange::Defer { due_at_ms: 800 };
    assert_eq!(retry.of_started(), defer);
    assert_eq!(defer.of_started(), defer);
    assert_eq!(settle.of_started(), settle);
}

#[test]
fn a_wait_identifier_differs_by_project_task_date_and_member() {
    // Arrange
    let project = ProjectKey::parse("acme").expect("a key");
    let other = ProjectKey::parse("oven").expect("a key");
    let key = WaitKey {
        task: 3,
        check_at_ms: 40,
        recipient_github_id: 7,
    };

    // Act
    let mut ids = vec![
        key.id(&project),
        key.id(&other),
        WaitKey { task: 4, ..key }.id(&project),
        WaitKey {
            check_at_ms: 41,
            ..key
        }
        .id(&project),
        WaitKey {
            recipient_github_id: 8,
            ..key
        }
        .id(&project),
        KEY.id(&project),
    ];

    // Assert
    assert_eq!(key.id(&project), key.id(&project));
    assert!(ids.iter().all(|id| id.len() == 64));
    ids.sort();
    ids.dedup();
    assert_eq!(ids.len(), 6);
}

#[test]
fn the_undelivered_notices_are_those_that_failed_after_the_latest_sent_one() {
    // Arrange
    let quiet = [
        (NoticeStatus::Pending, 90),
        (NoticeStatus::Skipped, 91),
        (NoticeStatus::Obsolete, 92),
    ];
    let failed = [30, 50, 51, 70].map(|at_ms| (NoticeStatus::Failed, at_ms));
    let sent = [(NoticeStatus::Sent, 50), (NoticeStatus::Sent, 20)];

    // Act
    let without_any = undelivered(quiet.into_iter());
    let never_sent = undelivered(quiet.into_iter().chain(failed));
    let since_the_latest = undelivered(failed.into_iter().chain(sent).chain(quiet));

    // Assert
    assert_eq!(without_any, 0);
    assert_eq!(never_sent, 4);
    assert_eq!(since_the_latest, 2);
}
