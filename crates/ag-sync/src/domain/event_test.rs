use ag_sync_types::model::{self, EventKind};

use crate::domain::event::{Event, Subject};

#[test]
fn events_answer_their_api_form() {
    // Arrange
    let event = Event {
        actor: "octocat".to_owned(),
        at_ms: 5_000,
        body: Some("Started".to_owned()),
        kind: EventKind::TaskMilestoneSet,
        milestone: Some(3),
        seq: 7,
        session: Some("api".to_owned()),
        task: Some(12),
    };

    // Act
    let answered = event.to_api();

    // Assert
    assert_eq!(
        answered,
        model::Event {
            actor: "octocat".to_owned(),
            at_ms: 5_000,
            body: Some("Started".to_owned()),
            kind: EventKind::TaskMilestoneSet,
            milestone: Some(3),
            seq: 7,
            session: Some("api".to_owned()),
            task: Some(12),
        }
    );
}

#[test]
fn subjects_name_a_task_a_milestone_or_both() {
    // Act
    let subjects = [
        Subject::task(12),
        Subject::milestone(3),
        Subject::task_in(12, 3),
    ];

    // Assert
    assert_eq!(
        subjects.map(|subject| (subject.task, subject.milestone)),
        [(Some(12), None), (None, Some(3)), (Some(12), Some(3))]
    );
}

#[test]
fn an_event_stored_under_older_rules_is_cleaned_when_answered() {
    // Arrange
    let event = Event {
        actor: "octocat".to_owned(),
        at_ms: 5_000,
        body: Some("Halfway\u{2028}Next\u{200B}".to_owned()),
        kind: EventKind::NoteAdded,
        milestone: None,
        seq: 7,
        session: Some("api\u{2029}#3".to_owned()),
        task: Some(12),
    };

    // Act
    let answered = event.to_api();

    // Assert
    assert_eq!(answered.body.as_deref(), Some("Halfway\nNext"));
    assert_eq!(answered.session.as_deref(), Some("api #3"));
}
