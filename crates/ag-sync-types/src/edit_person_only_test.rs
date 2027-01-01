//! What an agent's edit may do to a forecast that only a person answers.

use crate::edit::{Change, Current, Request};
use crate::human_input::{Forecast, Kind, Level, Topic, When};
use crate::model::{HumanInput, HumanInputRecorded};

/// Returns a forecast of `level`, `kind`, and `topic`, due at landing.
fn asking(level: Level, kind: Kind, topic: Option<Topic>) -> Forecast {
    Forecast {
        kind: Some(kind),
        level,
        what: Some("rotate the key".to_owned()),
        topic,
        when: Some(When::AtLanding),
    }
}

/// Returns an answer recorded at `at_ms`: a person's, or that of the standing
/// decision on `topic`.
fn answer(at_ms: u64, topic: Option<Topic>) -> HumanInputRecorded {
    HumanInputRecorded {
        at_ms,
        by: "octocat".to_owned(),
        text: "Yes".to_owned(),
        topic,
    }
}

/// Decides, for an agent, setting `new` on task 9, which is `open` or closed,
/// whose forecast is `current` and whose answer is `recorded`.
fn decided(
    new: Forecast,
    current: &HumanInput,
    recorded: Option<&HumanInputRecorded>,
    open: bool,
) -> Result<Option<Change>, String> {
    Request::new(None, None, None, Some(new), None)?
        .keeping_person_only()
        .decide(
            9,
            Current {
                acceptance_criteria: &[],
                brief: "Goal",
                human_input: Some(current),
                human_input_recorded: recorded,
                research: None,
                title: "Old",
            },
            open,
            20,
        )
}

/// Returns whether an agent may replace the unanswered `current` with `new`.
fn allowed(new: Forecast, current: Forecast) -> bool {
    matches!(decided(new, &current.at(10), None, true), Ok(Some(_)))
}

#[test]
fn an_unanswered_question_never_leaves_the_person_by_its_level_kind_or_topic() {
    // Arrange
    let access = asking(Level::Certain, Kind::Access, None);
    let action = asking(Level::Likely, Kind::ManualAction, None);
    let deletion = asking(Level::Likely, Kind::Approval, Some(Topic::DataDeletion));

    // Act
    let refused = [
        (Forecast::none(), access.clone()),
        (asking(Level::Certain, Kind::Decision, None), access),
        (asking(Level::Likely, Kind::Approval, None), action),
        (
            asking(Level::Likely, Kind::Approval, None),
            deletion.clone(),
        ),
        (
            asking(Level::Likely, Kind::Approval, Some(Topic::Merge)),
            deletion,
        ),
    ]
    .map(|(new, current)| decided(new, &current.at(10), None, true));

    // Assert
    for result in refused {
        assert_eq!(
            result,
            Err(
                "human_input of #9 asks what only a person answers, so edit_task cannot change \
                 its level, kind, or topic to one that needs no person until a person's answer, \
                 given since the forecast last changed, is recorded: ask your user and record \
                 their answer with record_input, in their words and never one of your own, or \
                 they answer it on the task's page"
                    .to_owned()
            )
        );
    }
}

#[test]
fn an_unanswered_required_forecast_takes_only_another_wording() {
    // Arrange
    let required = asking(Level::Required, Kind::Approval, None);

    // Act
    let refused = [
        Forecast::none(),
        asking(Level::Certain, Kind::Access, None),
        asking(Level::Required, Kind::Access, None),
        asking(Level::Required, Kind::Approval, Some(Topic::Merge)),
        Forecast {
            when: Some(When::BeforeStart),
            ..required.clone()
        },
    ]
    .map(|new| decided(new, &required.clone().at(10), None, true));
    let same = decided(required.clone(), &required.clone().at(10), None, true);
    let reworded = allowed(
        Forecast {
            what: Some("rotate the signing key".to_owned()),
            ..required.clone()
        },
        required,
    );

    // Assert
    for result in refused {
        assert_eq!(
            result,
            Err(
                "human_input of #9 has level required, so edit_task can correct only its what \
                 until a person's answer, given since the forecast last changed, is recorded: ask \
                 your user and record their answer with record_input, in their words and never \
                 one of your own, or they answer it on the task's page"
                    .to_owned()
            )
        );
    }
    assert_eq!(same, Ok(None), "naming the forecast it has changes nothing");
    assert!(reworded);
}

#[test]
fn a_question_that_still_needs_a_person_takes_any_other_change() {
    // Arrange
    let access = asking(Level::Certain, Kind::Access, None);

    // Act
    let changes = [
        Forecast {
            what: Some("rotate the signing key".to_owned()),
            ..access.clone()
        },
        asking(Level::Required, Kind::Access, None),
        asking(Level::Required, Kind::Decision, None),
        asking(Level::Likely, Kind::Access, None),
        asking(Level::Certain, Kind::Approval, Some(Topic::Release)),
    ]
    .map(|new| allowed(new, access.clone()));

    // Assert
    assert_eq!(changes, [true; 5]);
}

#[test]
fn an_unanswered_question_never_takes_a_topic_that_a_standing_decision_may_answer() {
    // Arrange
    let spending = asking(Level::Likely, Kind::Approval, Some(Topic::Spending));
    let access = asking(Level::Certain, Kind::Access, None);
    let merging = asking(Level::Certain, Kind::Access, Some(Topic::Merge));

    // Act
    let refused = [
        (Level::Required, Kind::Approval, &spending),
        (Level::Likely, Kind::Access, &spending),
        (Level::Certain, Kind::Access, &access),
    ]
    .map(|(level, kind, current)| {
        decided(
            asking(level, kind, Some(Topic::Merge)),
            &current.clone().at(10),
            None,
            true,
        )
    });
    let others = [Topic::Takeover, Topic::DependencyBump].map(|topic| {
        allowed(
            asking(Level::Certain, Kind::Access, Some(topic)),
            merging.clone(),
        )
    });
    let kept = [Level::Likely, Level::Required].map(|level| {
        allowed(
            asking(level, Kind::Access, Some(Topic::Merge)),
            merging.clone(),
        )
    });
    let answered = decided(merging, &access.at(10), Some(&answer(11, None)), true);

    // Assert
    for result in refused {
        assert_eq!(
            result,
            Err(
                "human_input of #9 asks what only a person answers, so edit_task cannot change \
                 its topic to merge, which a standing decision may answer, until a person's \
                 answer, given since the forecast last changed, is recorded: ask your user and \
                 record their answer with record_input, in their words and never one of your own, \
                 or they answer it on the task's page"
                    .to_owned()
            )
        );
    }
    assert_eq!(others, [false; 2]);
    assert_eq!(kept, [true; 2], "the topic it has already may stay");
    assert!(answered.is_ok(), "{answered:?}");
}

#[test]
fn a_question_that_needs_no_person_takes_any_change() {
    // Arrange
    let approval = asking(Level::Certain, Kind::Approval, Some(Topic::Merge));

    // Act
    let changes = [
        Forecast::none(),
        asking(Level::Likely, Kind::Decision, None),
        asking(Level::Required, Kind::Approval, Some(Topic::Merge)),
    ]
    .map(|new| allowed(new, approval.clone()));

    // Assert
    assert_eq!(changes, [true; 3]);
}

#[test]
fn only_a_persons_answer_to_the_current_question_opens_it() {
    // Arrange
    let access = asking(Level::Certain, Kind::Access, Some(Topic::Merge)).at(10);
    let required = asking(Level::Required, Kind::Approval, Some(Topic::Merge)).at(10);

    // Act
    let opened = [
        answer(10, None),
        answer(9, None),
        answer(11, Some(Topic::Merge)),
    ]
    .map(|recorded| {
        [&access, &required]
            .map(|current| decided(Forecast::none(), current, Some(&recorded), true).is_ok())
    });

    // Assert
    assert_eq!(
        opened,
        [[true; 2], [false; 2], [false; 2]],
        "an answer older than the question, and a standing decision's, leave it closed"
    );
}

#[test]
fn a_closed_tasks_refusal_comes_first() {
    // Arrange
    let required = asking(Level::Required, Kind::Approval, None);

    // Act
    let cleared = decided(Forecast::none(), &required.clone().at(10), None, false);
    let same = decided(required.clone(), &required.at(10), None, false);

    // Assert
    assert!(
        cleared
            .as_ref()
            .err()
            .is_some_and(|text| text.contains("can change only while a task is open")),
        "{cleared:?}"
    );
    assert_eq!(same, Ok(None));
}
