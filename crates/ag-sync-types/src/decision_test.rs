use crate::decision::{
    Recording, Refusal, Set, always_asks_message, answers, matches, outdated, owns, plan_revoke,
    plan_set, recording, sort, withdrawal_body,
};
use crate::human_input::{Kind, Level, Topic, When};
use crate::limit::{NOTE_MAX_CHARS, STANDING_DECISION_TEXT_MAX_CHARS};
use crate::model::{HumanInput, HumanInputRecorded, StandingDecision};

fn decision(topic: Topic, text: &str) -> StandingDecision {
    StandingDecision {
        set_at_ms: 5,
        set_by: "octocat".to_owned(),
        text: text.to_owned(),
        topic,
    }
}

#[test]
fn the_owner_sets_the_first_decision_of_a_topic() {
    // Act
    let set = plan_set(true, Topic::Merge, "  Land it\u{0}  ", None, ("hubot", 9));

    // Assert
    assert_eq!(
        set,
        Ok(Set {
            body: Some("merge: Land it".to_owned()),
            decision: decision_by(Topic::Merge, "Land it", "hubot", 9),
        })
    );
}

#[test]
fn an_edit_names_the_text_it_replaced() {
    // Arrange
    let current = decision(Topic::Takeover, "Ask first");

    // Act
    let set = plan_set(
        true,
        Topic::Takeover,
        "Take it",
        Some(&current),
        ("hubot", 9),
    );

    // Assert
    assert_eq!(
        set,
        Ok(Set {
            body: Some("takeover: Take it, was \"Ask first\"".to_owned()),
            decision: decision_by(Topic::Takeover, "Take it", "hubot", 9),
        })
    );
}

#[test]
fn setting_the_text_a_topic_has_changes_nothing() {
    // Arrange
    let current = decision(Topic::Merge, "Land it");

    // Act
    let set = plan_set(
        true,
        Topic::Merge,
        "Land it \n",
        Some(&current),
        ("hubot", 9),
    );

    // Assert
    assert_eq!(
        set,
        Ok(Set {
            body: None,
            decision: current,
        })
    );
}

#[test]
fn a_member_that_is_not_the_owner_is_refused_before_anything_else() {
    // Act
    let set = plan_set(false, Topic::Spending, "", None, ("octocat", 1));
    let revoke = plan_revoke(false, Topic::Spending, None);

    // Assert
    assert_eq!(set, Err(Refusal::NotOwner));
    assert_eq!(revoke, Err(Refusal::NotOwner));
}

#[test]
fn a_topic_a_person_always_answers_takes_no_decision() {
    // Act
    let refusals: Vec<_> = Topic::ALL
        .into_iter()
        .filter(|topic| topic.always_asks())
        .map(|topic| {
            (
                plan_set(true, topic, "", None, ("octocat", 1)),
                plan_revoke(true, topic, None),
            )
        })
        .collect();

    // Assert
    assert_eq!(refusals.len(), 4);
    for ((set, revoke), topic) in refusals.into_iter().zip([
        Topic::DataDeletion,
        Topic::Spending,
        Topic::Release,
        Topic::PublicApiBreak,
    ]) {
        let refusal = Refusal::AlwaysAsks(always_asks_message(topic));
        assert_eq!(set, Err(refusal.clone()));
        assert_eq!(revoke, Err(refusal));
    }
}

#[test]
fn the_refusal_names_the_topics_a_person_always_answers() {
    // Act
    let message = always_asks_message(Topic::Release);

    // Assert
    assert_eq!(
        message,
        "No standing decision answers release: a person is always asked about data_deletion, \
         spending, release, public_api_break."
    );
}

#[test]
fn the_text_must_hold_1_to_2000_characters_once_cleaned() {
    // Act
    let empty = plan_set(true, Topic::Merge, " \u{0} ", None, ("octocat", 1));
    let longest = plan_set(
        true,
        Topic::Merge,
        &"a".repeat(STANDING_DECISION_TEXT_MAX_CHARS),
        None,
        ("octocat", 1),
    );
    let too_long = plan_set(
        true,
        Topic::Merge,
        &"a".repeat(STANDING_DECISION_TEXT_MAX_CHARS + 1),
        None,
        ("octocat", 1),
    );

    // Assert
    let refusal = Err(Refusal::Invalid(
        "text must be 1 to 2000 characters".to_owned(),
    ));
    assert_eq!(empty, refusal);
    assert_eq!(too_long, refusal);
    assert!(longest.is_ok_and(|set| set.body.is_some()));
}

#[test]
fn revoking_names_the_topic_when_the_project_keeps_a_decision() {
    // Arrange
    let current = decision(Topic::DependencyBump, "Bump it");

    // Act
    let kept = plan_revoke(true, Topic::DependencyBump, Some(&current));
    let none = plan_revoke(true, Topic::DependencyBump, None);

    // Assert
    assert_eq!(kept, Ok(Some("dependency_bump".to_owned())));
    assert_eq!(none, Ok(None));
}

#[test]
fn a_body_stays_within_the_limit_of_an_events_body() {
    // Arrange
    let long = "x".repeat(STANDING_DECISION_TEXT_MAX_CHARS);
    let current = decision(Topic::Merge, "y");
    let edited = decision(Topic::Merge, &long);

    // Act
    let first = plan_set(true, Topic::DependencyBump, &long, None, ("o", 1));
    let replaced = plan_set(true, Topic::Merge, &long, Some(&current), ("o", 1));
    let shortened = plan_set(true, Topic::Merge, "z", Some(&edited), ("o", 1));
    let cut_old = plan_set(
        true,
        Topic::Merge,
        &"z".repeat(1_000),
        Some(&edited),
        ("o", 1),
    );

    // Assert
    let bodies =
        [first, replaced, shortened, cut_old].map(|set| set.expect("a set").body.expect("a body"));
    let lengths = bodies.clone().map(|body| body.chars().count());
    assert_eq!(lengths, [NOTE_MAX_CHARS; 4]);
    assert_eq!(bodies[0], format!("dependency_bump: {}…", &long[..1_982]));
    assert_eq!(bodies[1], format!("merge: {}…", &long[..1_992]));
    assert_eq!(bodies[2], format!("merge: z, was \"{}…\"", &long[..1_983]));
    assert_eq!(
        bodies[3],
        format!("merge: {}, was \"{}…\"", "z".repeat(1_000), &long[..984])
    );
}

fn decision_by(topic: Topic, text: &str, set_by: &str, set_at_ms: u64) -> StandingDecision {
    StandingDecision {
        set_at_ms,
        set_by: set_by.to_owned(),
        text: text.to_owned(),
        topic,
    }
}

#[test]
fn decisions_sort_by_the_order_the_topics_are_listed_in() {
    // Arrange
    let mut decisions = vec![
        decision(Topic::DependencyBump, "c"),
        decision(Topic::Merge, "a"),
        decision(Topic::Takeover, "b"),
    ];

    // Act
    sort(&mut decisions);

    // Assert
    let topics: Vec<Topic> = decisions.iter().map(|decision| decision.topic).collect();
    assert_eq!(
        topics,
        [Topic::Merge, Topic::Takeover, Topic::DependencyBump]
    );
}

fn forecast(level: Level, topic: Option<Topic>) -> HumanInput {
    let asks = level != Level::None;

    HumanInput {
        kind: asks.then_some(Kind::Approval),
        level,
        set_at_ms: 1,
        what: asks.then(|| "Land it?".to_owned()),
        topic,
        when: asks.then_some(When::AtLanding),
    }
}

fn answer(topic: Option<Topic>) -> HumanInputRecorded {
    HumanInputRecorded {
        at_ms: 3,
        by: "octocat".to_owned(),
        text: "Yes".to_owned(),
        topic,
    }
}

#[test]
fn a_decision_matches_an_unanswered_forecast_above_none_naming_its_topic() {
    // Arrange
    let merge = decision(Topic::Merge, "Land it");

    // Act
    let matched = [Level::Likely, Level::Certain, Level::Required]
        .map(|level| matches(&merge, Some(&forecast(level, Some(Topic::Merge))), None));

    // Assert
    assert_eq!(matched, [true; 3]);
}

#[test]
fn a_decision_matches_no_other_task() {
    // Arrange
    let merge = decision(Topic::Merge, "Land it");
    let required = forecast(Level::Required, Some(Topic::Merge));

    // Act
    let other_topic = matches(
        &merge,
        Some(&forecast(Level::Required, Some(Topic::Takeover))),
        None,
    );
    let no_topic = matches(&merge, Some(&forecast(Level::Required, None)), None);
    let none = matches(&merge, Some(&forecast(Level::None, None)), None);
    let unset = matches(&merge, None, None);
    let person = matches(&merge, Some(&required), Some(&answer(None)));
    let other_decision = matches(&merge, Some(&required), Some(&answer(Some(Topic::Merge))));

    // Assert
    assert_eq!(
        [other_topic, no_topic, none, unset, person, other_decision],
        [false; 6]
    );
}

#[test]
fn a_decision_owns_only_the_answer_that_names_its_topic() {
    // Act
    let own = owns(Topic::Merge, Some(&answer(Some(Topic::Merge))));
    let other = owns(Topic::Merge, Some(&answer(Some(Topic::Takeover))));
    let person = owns(Topic::Merge, Some(&answer(None)));
    let none = owns(Topic::Merge, None);

    // Assert
    assert_eq!([own, other, person, none], [true, false, false, false]);
}

#[test]
fn a_decisions_answer_is_outdated_once_the_forecast_leaves_its_topic() {
    // Arrange
    let merge = answer(Some(Topic::Merge));

    // Act
    let withdrawn = [
        forecast(Level::Required, Some(Topic::Spending)),
        forecast(Level::Likely, None),
        forecast(Level::None, None),
        forecast(Level::Required, Some(Topic::Merge)),
    ]
    .map(|now| outdated(Some(&merge), &now));

    // Assert
    let old = Some(Topic::Merge);
    assert_eq!(withdrawn, [old, old, old, None]);
}

#[test]
fn a_persons_answer_is_never_outdated() {
    // Arrange
    let now = HumanInput {
        set_at_ms: 9,
        ..forecast(Level::Required, Some(Topic::Spending))
    };

    // Act
    let person = outdated(Some(&answer(None)), &now);
    let unanswered = outdated(None, &now);

    // Assert
    assert_eq!([person, unanswered], [None, None]);
}

#[test]
fn setting_a_decision_answers_the_tasks_it_matches_and_the_answers_it_owns() {
    // Arrange
    let merge = decision(Topic::Merge, "Land it");
    let required = forecast(Level::Required, Some(Topic::Merge));
    let moved_on = forecast(Level::Required, Some(Topic::Takeover));

    // Act
    let unanswered = answers(&merge, Some(&required), None);
    let rerecorded = answers(&merge, Some(&moved_on), Some(&answer(Some(Topic::Merge))));
    let person = answers(&merge, Some(&required), Some(&answer(None)));
    let elsewhere = answers(&merge, Some(&moved_on), None);

    // Assert
    assert_eq!(
        [unanswered, rerecorded, person, elsewhere],
        [true, true, false, false]
    );
}

#[test]
fn a_decision_records_its_text_setter_time_and_topic() {
    // Arrange
    let merge = decision_by(Topic::Merge, "Land it", "hubot", 9);

    // Act
    let recording = recording(&merge);

    // Assert
    assert_eq!(
        recording,
        Recording {
            body: "from the standing decision on merge: Land it".to_owned(),
            recorded: HumanInputRecorded {
                at_ms: 9,
                by: "hubot".to_owned(),
                text: "Land it".to_owned(),
                topic: Some(Topic::Merge),
            },
        }
    );
}

#[test]
fn the_body_of_a_long_answer_is_cut_to_the_limit_of_an_event() {
    // Arrange
    let long = "y".repeat(STANDING_DECISION_TEXT_MAX_CHARS);
    let takeover = decision(Topic::Takeover, &long);

    // Act
    let recording = recording(&takeover);

    // Assert
    assert_eq!(recording.body.chars().count(), NOTE_MAX_CHARS);
    assert_eq!(
        recording.body,
        format!(
            "from the standing decision on takeover: {}…",
            &long[..1_959]
        )
    );
    assert_eq!(recording.recorded.text, long, "the record keeps the text");
}

#[test]
fn a_withdrawal_names_the_decision_it_withdrew() {
    // Act
    let body = withdrawal_body(Topic::DependencyBump);

    // Assert
    assert_eq!(body, "from the standing decision on dependency_bump");
}
