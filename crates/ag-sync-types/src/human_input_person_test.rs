//! Which forecasts only a person answers, and which answers count for the
//! question a forecast asks now.

use crate::human_input::{Forecast, Kind, Level, Topic, When, answers_forecast, needs_person};
use crate::model::HumanInputRecorded;

const KINDS: [Kind; 4] = [
    Kind::Decision,
    Kind::Access,
    Kind::ManualAction,
    Kind::Approval,
];

/// Returns every topic a forecast may name, and none.
fn topics() -> impl Iterator<Item = Option<Topic>> {
    std::iter::once(None).chain(Topic::ALL.into_iter().map(Some))
}

#[test]
fn a_likely_or_certain_forecast_needs_a_person_by_its_kind_or_its_topic() {
    for level in [Level::Likely, Level::Certain] {
        for kind in KINDS {
            for topic in topics() {
                // Act
                let needed = needs_person(level, Some(kind), topic);

                // Assert
                let by_kind = ["access", "manual_action"].contains(&kind.as_str());
                let by_topic = topic.is_some_and(|topic| {
                    ["data_deletion", "spending", "release", "public_api_break"]
                        .contains(&topic.as_str())
                });
                assert_eq!(needed, by_kind || by_topic, "{level:?} {kind:?} {topic:?}");
            }
        }
    }
}

#[test]
fn a_required_forecast_always_needs_a_person_and_none_never_does() {
    for kind in KINDS {
        for topic in topics() {
            // Act
            let required = needs_person(Level::Required, Some(kind), topic);
            let none = needs_person(Level::None, Some(kind), topic);

            // Assert
            assert!(required, "{kind:?} {topic:?}");
            assert!(!none, "{kind:?} {topic:?}");
        }
    }
    assert!(!needs_person(Level::None, None, None));
}

#[test]
fn an_approval_alone_needs_no_person() {
    // Act
    let needed = [Level::Likely, Level::Certain].map(|level| {
        [
            None,
            Some(Topic::Merge),
            Some(Topic::Takeover),
            Some(Topic::DependencyBump),
        ]
        .map(|topic| needs_person(level, Some(Kind::Approval), topic))
    });

    // Assert
    assert_eq!(needed, [[false; 4]; 2]);
}

#[test]
fn an_answer_counts_for_the_forecast_it_is_no_older_than_and_a_decisions_for_its_topic() {
    // Arrange
    let asked = Forecast {
        kind: Some(Kind::Approval),
        level: Level::Likely,
        what: Some("land it".to_owned()),
        topic: Some(Topic::Merge),
        when: Some(When::AtLanding),
    }
    .at(10);
    let recorded = |at_ms, topic| HumanInputRecorded {
        at_ms,
        by: "octocat".to_owned(),
        text: "Yes".to_owned(),
        topic,
    };

    // Act
    let answers = [
        recorded(9, None),
        recorded(10, None),
        recorded(1, Some(Topic::Merge)),
        recorded(11, Some(Topic::Takeover)),
    ]
    .map(|recorded| answers_forecast(&recorded, &asked));

    // Assert
    assert_eq!(answers, [false, true, true, false]);
}
