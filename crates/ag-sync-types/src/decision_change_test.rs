use crate::decision_change::{
    Answered, DecisionChange, PersonAnswer, PlannedAnswer, Refusal, changes, plan_answer,
};
use crate::decision_record::{DecisionBasis, DecisionRecord, Stamp};
use crate::human_input::{Forecast, Kind, Level, Topic, When};
use crate::limit::HUMAN_INPUT_TEXT_MAX_CHARS;
use crate::model::HumanInput;

/// Returns the decision `seq` of task 4 on `basis`, ended by `ended_seq` when
/// something ended it.
fn decision(seq: u64, basis: DecisionBasis, ended_seq: Option<u64>) -> DecisionRecord {
    DecisionRecord {
        at_ms: seq,
        basis,
        by_github_id: Some(1),
        by_login: "octocat".to_owned(),
        choice: format!("Choice {seq}"),
        ended_seq,
        options: Vec::new(),
        question: "Which store?".to_owned(),
        reason: None,
        seq,
        session: None,
        source_seq: None,
        task: Some(4),
        topic: Some(Topic::Merge),
        undo: None,
    }
}

/// Returns an agent's decision 7, which stands.
fn standing() -> DecisionRecord {
    decision(7, DecisionBasis::Agent, None)
}

/// Returns a forecast that asks which cache to use.
fn forecast() -> HumanInput {
    Forecast {
        kind: Some(Kind::Decision),
        level: Level::Likely,
        what: Some("Which cache?".to_owned()),
        topic: Some(Topic::Takeover),
        when: Some(When::MidWork),
    }
    .at(5)
}

/// Returns the answer `text`, which changes the decision `seq` if one is given.
fn answer(seq: Option<u64>, text: &str) -> PersonAnswer {
    PersonAnswer {
        decision: seq,
        session: None,
        text: text.to_owned(),
    }
}

/// Returns what an account that may change decisions answers on a task whose
/// decisions are `records` and whose forecast `decided_seq` settles.
fn asked(records: &[DecisionRecord], decided_seq: Option<u64>) -> Answered<'_> {
    Answered {
        decided_seq,
        forecast: None,
        may_change: true,
        records,
    }
}

/// Returns `planned` as the decision that the event 9 records.
fn recorded(planned: PlannedAnswer) -> DecisionRecord {
    planned.decision.recorded(
        Some(4),
        Stamp {
            at_ms: 9,
            by_github_id: 2,
            by_login: "hubot".to_owned(),
            seq: 9,
            session: Some("web".to_owned()),
        },
    )
}

#[test]
fn an_answer_to_the_forecast_is_a_persons_decision_of_its_question() -> Result<(), Refusal> {
    // Arrange
    let forecast = forecast();
    let earlier = [decision(6, DecisionBasis::Person, None)];
    let asked = Answered {
        forecast: Some(&forecast),
        may_change: false,
        ..asked(&earlier, Some(6))
    };

    // Act
    let planned = plan_answer(&answer(None, " LRU\u{0} "), asked)?;
    let body = planned.decision.body();

    // Assert
    assert!(planned.answers_forecast);
    assert_eq!(
        planned.changed, None,
        "a person's answer is no agent's, so any member replaces it"
    );
    assert_eq!(body, "LRU", "the question is the forecast's");
    assert_eq!(
        recorded(planned),
        DecisionRecord {
            by_github_id: Some(2),
            by_login: "hubot".to_owned(),
            choice: "LRU".to_owned(),
            question: "Which cache?".to_owned(),
            session: Some("web".to_owned()),
            topic: Some(Topic::Takeover),
            ..decision(9, DecisionBasis::Person, None)
        }
    );

    Ok(())
}

#[test]
fn an_answer_changes_the_agents_decision_that_it_names_or_that_settles_the_forecast()
-> Result<(), Refusal> {
    // Arrange
    let records = [standing()];

    // Act
    let settled = plan_answer(&answer(None, "Postgres"), asked(&records, Some(7)))?;
    let named = plan_answer(&answer(Some(7), "Postgres"), asked(&records, Some(7)))?;
    let own = plan_answer(&answer(Some(7), "Postgres"), asked(&records, None))?;

    // Assert
    assert_eq!(settled, named);
    assert!(settled.answers_forecast && !own.answers_forecast);
    assert_eq!(settled.changed, Some(standing()));
    assert_eq!(own.changed, Some(standing()));
    assert_eq!(
        own.decision.body(),
        "Which store?\nPostgres",
        "no forecast holds the question"
    );
    let own = recorded(own);
    assert_eq!(
        (own.basis, own.question.as_str(), own.topic),
        (DecisionBasis::Person, "Which store?", Some(Topic::Merge))
    );

    Ok(())
}

#[test]
fn a_persons_change_of_an_agents_decision_can_change_again() -> Result<(), Refusal> {
    // Arrange
    let records = [
        decision(8, DecisionBasis::Person, None),
        decision(7, DecisionBasis::Agent, Some(8)),
    ];

    // Act
    let named = plan_answer(&answer(Some(8), "Files"), asked(&records, None))?;
    let settled = plan_answer(&answer(None, "Files"), asked(&records, Some(8)))?;

    // Assert
    assert_eq!(named.changed.map(|changed| changed.seq), Some(8));
    assert_eq!(settled.changed.map(|changed| changed.seq), Some(8));

    Ok(())
}

#[test]
fn only_an_account_that_may_changes_what_an_agent_decided() {
    // Arrange
    let records = [
        decision(8, DecisionBasis::Person, None),
        decision(7, DecisionBasis::Agent, Some(8)),
        decision(9, DecisionBasis::Agent, None),
    ];
    let cases = [(Some(8), None), (Some(9), None), (None, Some(8))];

    for (seq, decided_seq) in cases {
        // Act
        let refused = plan_answer(
            &answer(seq, "Files"),
            Answered {
                may_change: false,
                ..asked(&records, decided_seq)
            },
        );

        // Assert
        assert_eq!(refused, Err(Refusal::NotChanger), "{seq:?}");
    }
}

#[test]
fn a_change_names_a_decision_that_stands_and_says_something_new() {
    // Arrange
    let records = [
        decision(12, DecisionBasis::Person, Some(20)),
        decision(11, DecisionBasis::Agent, Some(12)),
        decision(9, DecisionBasis::Person, None),
        decision(8, DecisionBasis::Person, Some(9)),
        decision(7, DecisionBasis::Agent, Some(8)),
        decision(6, DecisionBasis::Person, None),
        decision(5, DecisionBasis::Agent, None),
    ];
    let too_long = "x".repeat(HUMAN_INPUT_TEXT_MAX_CHARS + 1);
    let cases = [
        (3, "Files", "decision must be the seq of a decision that"),
        (6, "Files", "decision must be the seq of a decision that"),
        (7, "Files", "decision 7 no longer stands, 9 replaced it:"),
        (8, "Files", "decision 8 no longer stands, 9 replaced it:"),
        (
            11,
            "Files",
            "decision 11 no longer stands, since its question was",
        ),
        (5, " Choice 5 ", "text is what the decision says already"),
        (5, "", "text must be 1 to"),
        (5, too_long.as_str(), "text must be 1 to"),
    ];

    for (seq, text, expected) in cases {
        // Act
        let refused = plan_answer(&answer(Some(seq), text), asked(&records, None));

        // Assert
        assert!(
            matches!(&refused, Err(Refusal::Invalid(why)) if why.starts_with(expected)),
            "{seq}: {refused:?}"
        );
    }
}

#[test]
fn a_plain_answer_that_repeats_the_agents_choice_changes_nothing() {
    // Arrange
    let records = [standing()];

    // Act
    let refused = plan_answer(&answer(None, "Choice 7"), asked(&records, Some(7)));

    // Assert
    assert!(
        matches!(&refused, Err(Refusal::Invalid(why)) if why.contains("nothing to change")),
        "{refused:?}"
    );
}

#[test]
fn the_changes_of_a_task_are_the_agents_decisions_with_the_latest_answer() {
    // Arrange: 1 and 2 were changed, 1 twice; the change of a forecast ended 3,
    // an agent replaced 4, and nothing ended 5. A later forecast ended the
    // answer to 2.
    let records = [
        decision(23, DecisionBasis::Agent, None),
        decision(22, DecisionBasis::Person, None),
        decision(21, DecisionBasis::Person, Some(30)),
        decision(20, DecisionBasis::Person, Some(22)),
        decision(5, DecisionBasis::Agent, None),
        decision(4, DecisionBasis::Agent, Some(23)),
        decision(3, DecisionBasis::Agent, Some(31)),
        decision(2, DecisionBasis::Agent, Some(21)),
        decision(1, DecisionBasis::Agent, Some(20)),
    ];

    // Act
    let changed = changes(&records);
    let none = changes(&records[..1]);

    // Assert
    assert_eq!(
        changed,
        [
            DecisionChange {
                answer: records[1].clone(),
                decided: records[8].clone(),
                earlier: vec![records[3].clone()],
            },
            DecisionChange {
                answer: records[2].clone(),
                decided: records[7].clone(),
                earlier: Vec::new(),
            },
        ]
    );
    assert_eq!(none, []);
}
