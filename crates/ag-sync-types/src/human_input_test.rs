use crate::human_input::{
    Forecast, Kind, Level, Set, Topic, When, answer, gate_block, gates, require, required_message,
    takes_answer,
};
use crate::model::{HumanInputRecorded, TaskKind};

fn forecast(level: Level, when: When) -> Forecast {
    Forecast {
        topic: None,
        kind: Some(Kind::Decision),
        level,
        what: Some("pick the model".to_owned()),
        when: Some(when),
    }
}

#[test]
fn names_round_trip_through_their_text() {
    // Act
    let levels = [Level::None, Level::Likely, Level::Certain, Level::Required]
        .map(|level| Level::parse(level.as_str()));
    let kinds = [
        Kind::Decision,
        Kind::Access,
        Kind::ManualAction,
        Kind::Approval,
    ]
    .map(|kind| Kind::parse(kind.as_str()));
    let whens =
        [When::BeforeStart, When::MidWork, When::AtLanding].map(|when| When::parse(when.as_str()));

    // Assert
    assert_eq!(
        levels,
        [
            Some(Level::None),
            Some(Level::Likely),
            Some(Level::Certain),
            Some(Level::Required)
        ]
    );
    assert_eq!(
        kinds,
        [
            Some(Kind::Decision),
            Some(Kind::Access),
            Some(Kind::ManualAction),
            Some(Kind::Approval)
        ]
    );
    assert_eq!(
        whens,
        [
            Some(When::BeforeStart),
            Some(When::MidWork),
            Some(When::AtLanding)
        ]
    );
    assert_eq!(Level::parse("maybe"), None);
    assert_eq!(Kind::parse("wish"), None);
    assert_eq!(When::parse("later"), None);
    assert_eq!(Kind::ManualAction.as_str(), "manual_action");
    assert_eq!(When::AtLanding.as_str(), "at_landing");
}

#[test]
fn none_takes_no_other_field() {
    // Arrange
    let with_kind = Forecast {
        kind: Some(Kind::Access),
        ..Forecast::none()
    };
    let with_when = Forecast {
        when: Some(When::MidWork),
        ..Forecast::none()
    };
    let with_what = Forecast {
        what: Some("a key".to_owned()),
        ..Forecast::none()
    };
    let with_topic = Forecast {
        topic: Some(Topic::Merge),
        ..Forecast::none()
    };

    // Act
    let bare = Forecast::none().checked();
    let refused = [with_kind, with_when, with_what, with_topic].map(Forecast::checked);

    // Assert
    assert_eq!(bare, Ok(Forecast::none()));
    for result in refused {
        assert_eq!(
            result,
            Err("human_input with level none takes no kind, when, what, or topic".to_owned())
        );
    }
}

#[test]
fn a_topic_is_optional_and_one_of_a_fixed_set() {
    // Arrange
    let with = |topic| Forecast {
        topic,
        ..forecast(Level::Required, When::AtLanding)
    };

    // Act
    let names = Topic::ALL.map(|topic| (topic.as_str(), Topic::parse(topic.as_str())));
    let kept = with(Some(Topic::Release)).checked();
    let without = with(None).checked();

    // Assert
    assert_eq!(
        Topic::ALL.map(Topic::as_str),
        [
            "merge",
            "takeover",
            "dependency_bump",
            "data_deletion",
            "spending",
            "release",
            "public_api_break",
        ]
    );
    for (name, parsed) in names {
        assert_eq!(parsed.map(Topic::as_str), Some(name));
    }
    assert_eq!(Topic::parse("lunch"), None);
    assert_eq!(
        kept.map(|forecast| forecast.topic),
        Ok(Some(Topic::Release))
    );
    assert_eq!(without.map(|forecast| forecast.topic), Ok(None));
}

#[test]
fn only_data_deletion_spending_release_and_public_api_breaks_always_ask() {
    // Act
    let always: Vec<&str> = Topic::ALL
        .into_iter()
        .filter(|topic| topic.always_asks())
        .map(Topic::as_str)
        .collect();

    // Assert
    assert_eq!(
        always,
        ["data_deletion", "spending", "release", "public_api_break"]
    );
}

#[test]
fn every_other_level_needs_kind_when_and_what() {
    // Arrange
    let complete = forecast(Level::Certain, When::MidWork);
    let without = [
        Forecast {
            kind: None,
            ..complete.clone()
        },
        Forecast {
            when: None,
            ..complete.clone()
        },
        Forecast {
            what: None,
            ..complete
        },
    ];

    // Act
    let accepted = complete.clone().checked();
    let refused = without.map(Forecast::checked);

    // Assert
    assert_eq!(accepted, Ok(complete));
    for result in refused {
        assert_eq!(
            result,
            Err("human_input with level certain needs kind, when, and what".to_owned())
        );
    }
}

#[test]
fn what_is_cleaned_to_one_line_of_1_to_200_characters() {
    // Arrange
    let with = |what: &str| Forecast {
        what: Some(what.to_owned()),
        ..forecast(Level::Likely, When::AtLanding)
    };
    let message = "human_input what must be 1 to 200 characters";

    // Act
    let cleaned = with("  pick\nthe\u{200B} model\t").checked();
    let longest = with(&"w".repeat(200)).checked();
    let too_long = with(&"w".repeat(201)).checked();
    let empty = with(" \u{200B}\n").checked();

    // Assert
    assert_eq!(
        cleaned.map(|forecast| forecast.what),
        Ok(Some("pick the model".to_owned()))
    );
    assert!(longest.is_ok());
    assert_eq!(too_long, Err(message.to_owned()));
    assert_eq!(empty, Err(message.to_owned()));
}

#[test]
fn required_allows_only_before_start_and_at_landing() {
    // Act
    let before = forecast(Level::Required, When::BeforeStart).checked();
    let landing = forecast(Level::Required, When::AtLanding).checked();
    let mid = forecast(Level::Required, When::MidWork).checked();
    let certain_mid = forecast(Level::Certain, When::MidWork).checked();

    // Assert
    assert!(before.is_ok());
    assert!(landing.is_ok());
    assert_eq!(
        mid,
        Err(
            "human_input level required is due before_start or at_landing, not mid_work: forecast \
             it as certain, or file it as a task of its own"
                .to_owned()
        )
    );
    assert!(certain_mid.is_ok());
}

#[test]
fn a_forecast_words_its_body_by_level_kind_and_moment() {
    // Act
    let bodies = [
        forecast(Level::Required, When::BeforeStart).body(),
        Forecast {
            kind: Some(Kind::Access),
            ..forecast(Level::Likely, When::MidWork)
        }
        .body(),
        Forecast {
            kind: Some(Kind::Approval),
            ..forecast(Level::Certain, When::AtLanding)
        }
        .body(),
        Forecast::none().body(),
    ];

    // Assert
    assert_eq!(
        bodies,
        [
            "required, decision, before start: pick the model",
            "likely, access, mid-work: pick the model",
            "certain, approval, at landing: pick the model",
            "none",
        ]
    );
}

#[test]
fn a_topic_follows_the_moment_in_a_body_and_a_read() {
    // Arrange
    let merge = Forecast {
        kind: Some(Kind::Approval),
        topic: Some(Topic::Merge),
        ..forecast(Level::Required, When::AtLanding)
    };
    let bump = Forecast {
        topic: Some(Topic::DependencyBump),
        ..forecast(Level::Likely, When::MidWork)
    };

    // Act
    let bodies = [merge.body(), bump.body(), Forecast::none().body()];
    let words = [merge.words(), bump.words(), Forecast::none().words()];

    // Assert
    assert_eq!(
        bodies,
        [
            "required, approval, at landing, merge: pick the model",
            "likely, decision, mid-work, dependency_bump: pick the model",
            "none",
        ]
    );
    assert_eq!(
        words,
        [
            "required approval at landing merge: pick the model",
            "likely decision mid-work dependency_bump: pick the model",
            "none",
        ]
    );
}

#[test]
fn changing_only_the_topic_is_a_change_that_keeps_the_level_it_replaces() {
    // Arrange
    let first = forecast(Level::Likely, When::BeforeStart);
    let stored = first.clone().at(10);
    let with_topic = Forecast {
        topic: Some(Topic::Takeover),
        ..first
    };

    // Act
    let changed = with_topic.decide(Some(&stored), 99);
    let same = with_topic.decide(Some(&with_topic.clone().at(10)), 99);

    // Assert
    let set = changed.expect("a changed topic is a change");
    assert_eq!(
        set.body,
        "likely, decision, before start, takeover: pick the model, was likely"
    );
    assert_eq!(set.forecast.topic, Some(Topic::Takeover));
    assert_eq!(set.forecast.set_at_ms, 99);
    assert_eq!(same, None);
}

#[test]
fn setting_a_forecast_stamps_its_time_and_names_the_level_it_replaces() {
    // Arrange
    let first = forecast(Level::Likely, When::BeforeStart);
    let stored = first.clone().at(10);

    // Act
    let fresh = first.decide(None, 10);
    let same = first.decide(Some(&stored), 99);
    let changed = forecast(Level::Required, When::BeforeStart).decide(Some(&stored), 99);
    let cleared = Forecast::none().decide(Some(&stored), 99);

    // Assert
    assert_eq!(
        fresh,
        Some(Set {
            body: "likely, decision, before start: pick the model".to_owned(),
            forecast: stored.clone(),
        })
    );
    assert_eq!(same, None);
    assert_eq!(
        changed,
        Some(Set {
            body: "required, decision, before start: pick the model, was likely".to_owned(),
            forecast: forecast(Level::Required, When::BeforeStart).at(99),
        })
    );
    assert_eq!(
        cleared.map(|set| set.body),
        Some("none, was likely".to_owned())
    );
    assert_eq!(stored.forecast(), first);
}

#[test]
fn an_answer_is_cleaned_as_a_note_and_kept_in_its_limits() {
    // Arrange
    let message = "text must be 1 to 2000 characters";

    // Act
    let cleaned = answer("  Use **Opus**\r\nfor planning\u{200B} \n");
    let longest = answer(&"a".repeat(2_000));
    let too_long = answer(&"a".repeat(2_001));
    let empty = answer(" \n\u{200B} ");

    // Assert
    assert_eq!(cleaned, Ok("Use **Opus**\nfor planning".to_owned()));
    assert!(longest.is_ok());
    assert_eq!(too_long, Err(message.to_owned()));
    assert_eq!(empty, Err(message.to_owned()));
}

#[test]
fn only_a_task_forecast_likely_certain_or_required_takes_an_answer() {
    // Arrange
    let at = |level| forecast(level, When::BeforeStart).at(1);
    let none = Forecast::none().at(1);

    // Act
    let takes = [Level::Likely, Level::Certain, Level::Required]
        .map(|level| takes_answer(Some(&at(level))));

    // Assert
    assert_eq!(takes, [true; 3]);
    assert!(!takes_answer(Some(&none)));
    assert!(!takes_answer(None));
}

#[test]
fn a_forecast_words_a_read_by_level_kind_and_moment() {
    // Act
    let words = [
        forecast(Level::Required, When::BeforeStart).words(),
        forecast(Level::Likely, When::MidWork).words(),
        Forecast::none().words(),
    ];

    // Assert
    assert_eq!(
        words,
        [
            "required decision before start: pick the model",
            "likely decision mid-work: pick the model",
            "none",
        ]
    );
}

fn answered() -> HumanInputRecorded {
    HumanInputRecorded {
        at_ms: 9,
        by: "octocat".to_owned(),
        text: "the small one".to_owned(),
        topic: None,
    }
}

#[test]
fn only_an_unanswered_required_forecast_gates_at_its_own_moment() {
    // Arrange
    let at = |level, when| forecast(level, when).at(5);
    let required = at(Level::Required, When::BeforeStart);
    let landing = at(Level::Required, When::AtLanding);

    // Act
    let before = gates(Some(&required), None, When::BeforeStart);
    let before_at_landing = gates(Some(&required), None, When::AtLanding);
    let landing_at_landing = gates(Some(&landing), None, When::AtLanding);
    let softer = [Level::None, Level::Likely, Level::Certain]
        .map(|level| gates(Some(&at(level, When::BeforeStart)), None, When::BeforeStart));
    let answer = answered();

    // Assert
    assert!(before);
    assert!(!before_at_landing);
    assert!(landing_at_landing);
    assert_eq!(softer, [false; 3]);
    assert!(!gates(Some(&required), Some(&answer), When::BeforeStart));
    assert!(!gates(None, None, When::BeforeStart));
}

#[test]
fn a_gated_task_blocks_with_the_reason_and_since_its_forecast() {
    // Arrange
    let required = forecast(Level::Required, When::BeforeStart).at(5);
    let landing = forecast(Level::Required, When::AtLanding).at(5);

    // Act
    let block = gate_block(Some(&required), None);

    // Assert
    let block = block.expect("a gated task blocks");
    assert_eq!(block.reason, "waiting for a person's input: pick the model");
    assert_eq!(block.since_ms, 5);
    assert_eq!(gate_block(Some(&required), Some(&answered())), None);
    assert_eq!(gate_block(Some(&landing), None), None);
    assert_eq!(gate_block(None, None), None);
}

#[test]
fn the_refusal_names_what_the_page_and_the_moment() {
    // Act
    let start = required_message(
        12,
        "pick the model",
        When::BeforeStart,
        "/projects/acme/tasks/12",
    );
    let landing = required_message(
        12,
        "pick the model",
        When::AtLanding,
        "/projects/acme/tasks/12",
    );

    // Assert
    assert_eq!(
        start,
        "#12 needs a person's input before it starts: pick the model. Ask your user and record \
         their answer with record_input, in their words and never one of your own, or they answer \
         it on its page, /projects/acme/tasks/12. Nothing changed."
    );
    assert_eq!(
        landing,
        "#12 needs a person's input before it is finished: pick the model. Ask your user and \
         record their answer with record_input, in their words and never one of your own, or they \
         answer it on its page, /projects/acme/tasks/12. Nothing changed and the claim stays held."
    );
}

#[test]
fn a_task_or_bug_needs_a_forecast_and_a_checkpoint_does_not() {
    // Arrange
    let none = Forecast::none();

    // Act
    let task = require(TaskKind::Task, None);
    let bug = require(TaskKind::Bug, None);
    let checkpoint = require(TaskKind::Checkpoint, None);
    let given = require(TaskKind::Task, Some(&none));

    // Assert
    let refusal = "human_input must be set for a task or bug: { \"level\": \"none\" } when no \
                   person's input is needed";
    assert_eq!(task, Err(refusal.to_owned()));
    assert_eq!(bug, Err(refusal.to_owned()));
    assert_eq!(checkpoint, Ok(()));
    assert_eq!(given, Ok(()));
}
