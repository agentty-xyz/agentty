use ag_sync_types::human_input::{Forecast, Kind, Level, When};
use ag_sync_types::model::{EventKind, MilestoneStatus, TaskKind};

use crate::domain::account::Account;
use crate::domain::closing_check::{SESSION, is_check, new_task};
use crate::domain::event::Event;
use crate::domain::milestone::Milestone;
use crate::domain::task::Draft;
use crate::store::NewTask;

/// Returns the closing check of the open milestone 4 with `criteria`, which
/// the owner's account creates.
fn check_of(criteria: &[String]) -> NewTask {
    let milestone = Milestone {
        acceptance_criteria: criteria.to_vec(),
        closed_at_ms: None,
        created_at_ms: 1,
        created_by: "octocat".to_owned(),
        criteria_confirmed: false,
        depends_on: Vec::new(),
        first_claimed_at_ms: None,
        goal: "Goal".to_owned(),
        number: 4,
        position: 1,
        status: MilestoneStatus::Open,
        title: "Ship".to_owned(),
        updated_at_ms: 2,
    };

    new_task(
        &milestone,
        Account {
            github_id: 7,
            github_login: "octocat".to_owned(),
        },
        9,
    )
}

/// Returns the event `kind` of task `task` by a session labeled `session`.
fn event(kind: EventKind, task: u64, session: Option<&str>) -> Event {
    Event {
        actor: "octocat".to_owned(),
        at_ms: 1,
        body: None,
        kind,
        milestone: Some(4),
        seq: 1,
        session: session.map(str::to_owned),
        task: Some(task),
    }
}

#[test]
fn a_check_carries_the_milestones_criteria_and_names_no_repository() {
    // Arrange
    let criteria = ["It ships".to_owned(), "Docs match".to_owned()];

    // Act
    let check = check_of(&criteria);

    // Assert
    assert_eq!(check.draft.acceptance_criteria, criteria);
    assert_eq!(check.draft.milestone, 4);
    assert_eq!(
        check.draft.title,
        "Check the criteria of M4 before it closes"
    );
    assert_eq!(check.draft.human_input, Some(Forecast::none()));
    assert_eq!(check.kind.kind, TaskKind::Task);
    assert_eq!(check.repository, None);
    assert_eq!(check.creator.github_id, 7);
    assert_eq!(check.event_session().as_deref(), Some(SESSION));
    assert_eq!(check.staleness.now_ms, 9);
    for rule in [
        "finish this task with `criteria_met` naming each of them",
        "make this task depend on them with `edit_task_dependencies`, and release it",
        "Do not edit the criteria of this task or cancel it to get past a gap",
        "tell the user",
    ] {
        assert!(check.draft.brief.contains(rule), "{}", check.draft.brief);
    }
}

#[test]
fn a_check_forecasts_the_approval_its_criteria_name() {
    // Arrange
    let criteria = [
        "It ships".to_owned(),
        "The owner confirms the design".to_owned(),
        "Approved by the maintainer".to_owned(),
    ];

    // Act
    let forecast = check_of(&criteria).draft.human_input;

    // Assert
    assert_eq!(
        forecast,
        Some(Forecast {
            kind: Some(Kind::Approval),
            level: Level::Required,
            what: Some(
                "Confirm what M4 achieved, as these of its criteria ask of a person: 2, 3"
                    .to_owned()
            ),
            topic: None,
            when: Some(When::AtLanding),
        })
    );
}

#[test]
fn a_check_keeps_the_limits_of_a_task_with_the_most_criteria() {
    // Arrange
    let criteria: Vec<String> = (1..=10)
        .map(|number| format!("The owner confirms part {number}"))
        .collect();
    let written = check_of(&criteria).draft;

    // Act
    let checked = Draft::new(&written.title, &written.brief, written.milestone)
        .and_then(|draft| draft.with_criteria(&written.acceptance_criteria))
        .and_then(|draft| draft.with_human_input(written.human_input.as_ref()));

    // Assert
    assert_eq!(checked, Ok(written));
}

#[test]
fn only_the_creation_as_a_check_of_its_milestone_marks_a_task_as_one() {
    // Arrange
    let events = [
        event(EventKind::TaskCreated, 1, None),
        event(EventKind::TaskCreated, 2, Some(SESSION)),
        event(EventKind::TaskCreated, 3, Some("review schedule")),
        event(EventKind::TaskClaimed, 1, Some(SESSION)),
        Event {
            milestone: Some(5),
            ..event(EventKind::TaskCreated, 4, Some(SESSION))
        },
    ];

    // Act
    let checks = [1, 2, 3, 4].map(|number| is_check(number, 4, &events));

    // Assert
    assert_eq!(checks, [false, true, false, false]);
}
