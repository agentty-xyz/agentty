use crate::decision_record::{
    AgentDecision, Asked, DecisionBasis, DecisionRecord, DecisionSubject, Kept, Refusal, RuleDraft,
    Stamp, check_topic, plan_agent, plan_agents_decide, plan_revoke, plan_rule, stays_settled,
};
use crate::human_input::{Forecast, Kind, Level, Topic, When, needs_person};
use crate::limit::{
    AGENT_CHOICE_MAX_CHARS, DECISION_QUESTION_MAX_CHARS, DECISION_REASON_MAX_CHARS,
    DECISION_UNDO_MAX_CHARS, HUMAN_INPUT_WHAT_MAX_CHARS, RULE_TEXT_MAX_CHARS, RULES_MAX,
};
use crate::model::{HumanInput, HumanInputRecorded};

/// Every topic, and none.
fn topics() -> impl Iterator<Item = Option<Topic>> {
    Topic::ALL.into_iter().map(Some).chain([None])
}

/// Returns a forecast of `level`, `kind`, and `topic` that asks which store
/// to use.
fn forecast(level: Level, kind: Kind, topic: Option<Topic>) -> HumanInput {
    Forecast {
        kind: Some(kind),
        level,
        what: Some("Which store?".to_owned()),
        topic,
        when: Some(When::MidWork),
    }
    .at(5)
}

/// Returns a person's recorded answer.
fn answer() -> HumanInputRecorded {
    HumanInputRecorded {
        at_ms: 9,
        by: "octocat".to_owned(),
        text: "SQLite".to_owned(),
        topic: None,
    }
}

/// Returns a decision about `subject` that every limit allows.
fn decision(subject: DecisionSubject) -> AgentDecision {
    AgentDecision {
        choice: " SQLite\u{0} ".to_owned(),
        options: vec!["Postgres".to_owned(), "SQLite".to_owned()],
        reason: "One machine".to_owned(),
        subject,
        undo: "Change the flag".to_owned(),
    }
}

/// Returns a question of the agent's own about `topic`.
fn own(topic: Option<Topic>) -> DecisionSubject {
    DecisionSubject::Question {
        question: "Which\nport?".to_owned(),
        topic,
    }
}

/// Returns what a task with `forecast` asks where agents decide.
fn asked(forecast: Option<&HumanInput>) -> Asked<'_> {
    Asked {
        agents_decide: true,
        forecast,
        recorded: None,
    }
}

/// Returns the stamp of the event 7.
fn stamp() -> Stamp {
    Stamp {
        at_ms: 11,
        by_github_id: 1,
        by_login: "octocat".to_owned(),
        seq: 7,
        session: Some("api".to_owned()),
    }
}

/// Returns the live rule 3.
fn rule() -> DecisionRecord {
    DecisionRecord {
        at_ms: 1,
        basis: DecisionBasis::Rule,
        by_github_id: Some(1),
        by_login: "octocat".to_owned(),
        choice: "Prefer SQLite".to_owned(),
        ended_seq: None,
        options: Vec::new(),
        question: "Which store?".to_owned(),
        reason: None,
        seq: 3,
        session: None,
        source_seq: None,
        task: None,
        topic: Some(Topic::Merge),
        undo: None,
    }
}

/// Returns a draft of a rule that every limit allows.
fn draft() -> RuleDraft {
    RuleDraft {
        question: "Which store?".to_owned(),
        replaces: None,
        source: None,
        text: "Prefer SQLite".to_owned(),
    }
}

#[test]
fn a_basis_parses_from_its_name() {
    // Arrange
    let bases = [
        DecisionBasis::Agent,
        DecisionBasis::Person,
        DecisionBasis::Rule,
    ];

    // Act
    let parsed = bases.map(|basis| DecisionBasis::parse(basis.as_str()));

    // Assert
    assert_eq!(parsed, bases.map(Some));
    assert_eq!(DecisionBasis::parse("fact"), None);
}

#[test]
fn a_question_fits_the_forecast_it_comes_from() {
    // Assert
    assert_eq!(DECISION_QUESTION_MAX_CHARS, HUMAN_INPUT_WHAT_MAX_CHARS);
}

#[test]
fn an_agent_settles_exactly_the_forecasts_that_need_no_person() {
    for level in [Level::Likely, Level::Certain, Level::Required] {
        for kind in [
            Kind::Decision,
            Kind::Access,
            Kind::ManualAction,
            Kind::Approval,
        ] {
            for topic in topics() {
                // Arrange
                let forecast = forecast(level, kind, topic);

                // Act
                let planned =
                    plan_agent(decision(DecisionSubject::Forecast), asked(Some(&forecast)));

                // Assert
                let expected = !needs_person(level, Some(kind), topic);
                assert_eq!(planned.is_ok(), expected, "{forecast:?}");
                if let Err(refused) = planned {
                    assert_eq!(
                        refused,
                        Refusal::NotDecidable(
                            "Only a person answers the task's question".to_owned()
                        )
                    );
                }
            }
        }
    }
}

#[test]
fn a_settling_decision_takes_the_forecasts_question_and_topic() {
    // Arrange
    let forecast = forecast(Level::Likely, Kind::Approval, Some(Topic::Merge));
    let decision = decision(DecisionSubject::Forecast);
    let settles = decision.settles_forecast();

    // Act
    let planned = plan_agent(decision, asked(Some(&forecast))).expect("allowed");
    let body = planned.body();
    let record = planned.recorded(Some(4), stamp());

    // Assert
    assert!(settles);
    assert_eq!(body, "Which store?\nSQLite");
    assert_eq!(
        record,
        DecisionRecord {
            at_ms: 11,
            basis: DecisionBasis::Agent,
            by_github_id: Some(1),
            by_login: "octocat".to_owned(),
            choice: "SQLite".to_owned(),
            ended_seq: None,
            options: vec!["Postgres".to_owned(), "SQLite".to_owned()],
            question: "Which store?".to_owned(),
            reason: Some("One machine".to_owned()),
            seq: 7,
            session: Some("api".to_owned()),
            source_seq: None,
            task: Some(4),
            topic: Some(Topic::Merge),
            undo: Some("Change the flag".to_owned()),
        }
    );
}

#[test]
fn an_agent_settles_no_question_that_is_answered_absent_or_not_agents_to_decide() {
    // Arrange
    let likely = forecast(Level::Likely, Kind::Decision, None);
    let none = Forecast::none().at(5);
    let answer = answer();
    let answered = Asked {
        recorded: Some(&answer),
        ..asked(Some(&likely))
    };
    let off = Asked {
        agents_decide: false,
        ..asked(Some(&likely))
    };
    let cases = [
        (off, "Agents do not decide in this project"),
        (asked(None), "The task's forecast asks no question"),
        (asked(Some(&none)), "The task's forecast asks no question"),
        (answered, "The task has a recorded answer"),
    ];

    for (asked, expected) in cases {
        // Act
        let refused = plan_agent(decision(DecisionSubject::Forecast), asked);

        // Assert
        assert!(
            matches!(&refused, Err(Refusal::NotDecidable(why)) if why.starts_with(expected)),
            "{refused:?}"
        );
    }
}

#[test]
fn an_agents_own_question_is_recorded_whatever_the_project_and_the_forecast_say() {
    // Arrange
    let required = forecast(Level::Required, Kind::Decision, None);
    let answer = answer();
    let asked = Asked {
        agents_decide: false,
        forecast: Some(&required),
        recorded: Some(&answer),
    };

    for topic in topics() {
        let decision = decision(own(topic));
        let settles = decision.settles_forecast();

        // Act
        let planned = plan_agent(decision, asked);

        // Assert
        assert!(!settles);
        if topic.is_some_and(Topic::always_asks) {
            assert!(
                matches!(&planned, Err(Refusal::NotDecidable(why))
                    if why.starts_with("A person is always asked about")),
                "{planned:?}"
            );
        } else {
            let record = planned.expect("allowed").recorded(Some(4), stamp());
            assert_eq!(record.question, "Which port?");
            assert_eq!(record.topic, topic);
        }
    }
}

#[test]
fn an_agents_decision_keeps_to_its_limits() {
    // Arrange
    let long = |max: usize| "x".repeat(max + 1);
    let allowed = decision(own(None));
    let with_options = |options: &[&str]| AgentDecision {
        options: options.iter().map(|option| (*option).to_owned()).collect(),
        ..allowed.clone()
    };
    let asking = |question: String| {
        decision(DecisionSubject::Question {
            question,
            topic: None,
        })
    };
    let cases = [
        (
            asking(long(DECISION_QUESTION_MAX_CHARS)),
            "question must be 1 to 200 characters",
        ),
        (
            asking(" \n".to_owned()),
            "question must be 1 to 200 characters",
        ),
        (with_options(&["SQLite"]), "options must be 2 to 5 texts"),
        (
            with_options(&["a", "b", "c", "d", "e", "SQLite"]),
            "options must be 2 to 5 texts",
        ),
        (
            with_options(&["SQLite", " SQLite"]),
            "options must differ from one another",
        ),
        (
            with_options(&["SQLite", ""]),
            "options must be 1 to 500 characters",
        ),
        (
            with_options(&["Postgres", "Files"]),
            "choice must be one of the options",
        ),
        (
            AgentDecision {
                choice: long(AGENT_CHOICE_MAX_CHARS),
                ..allowed.clone()
            },
            "choice must be 1 to 500 characters",
        ),
        (
            AgentDecision {
                reason: long(DECISION_REASON_MAX_CHARS),
                ..allowed.clone()
            },
            "reason must be 1 to 1000 characters",
        ),
        (
            AgentDecision {
                undo: long(DECISION_UNDO_MAX_CHARS),
                ..allowed.clone()
            },
            "undo must be 1 to 1000 characters",
        ),
    ];

    for (decision, expected) in cases {
        // Act
        let refused = plan_agent(decision, asked(None));

        // Assert
        assert_eq!(refused, Err(Refusal::Invalid(expected.to_owned())));
    }
}

#[test]
fn a_choice_without_a_way_to_undo_it_is_a_persons() {
    // Arrange
    let likely = forecast(Level::Likely, Kind::Decision, None);

    for subject in [DecisionSubject::Forecast, own(None)] {
        let decision = AgentDecision {
            undo: " \n".to_owned(),
            ..decision(subject)
        };

        // Act
        let refused = plan_agent(decision, asked(Some(&likely)));

        // Assert
        assert!(
            matches!(&refused, Err(Refusal::NotDecidable(why)) if why.contains("to required")),
            "{refused:?}"
        );
    }
}

#[test]
fn an_agent_may_decide_every_topic_but_those_a_person_always_answers() {
    for topic in topics() {
        // Act
        let checked = check_topic(topic);

        // Assert
        assert_eq!(
            checked.is_err(),
            topic.is_some_and(Topic::always_asks),
            "{topic:?}"
        );
    }
}

#[test]
fn a_rule_is_the_owners_and_takes_the_topic_of_its_source() {
    // Arrange
    let source = rule();
    let draft = RuleDraft {
        replaces: Some(3),
        source: Some(3),
        ..draft()
    };

    // Act
    let kept = Kept {
        live_rules: 1,
        replaced: Some(&source),
        source: Some(&source),
    };
    let refused = plan_rule(false, &draft, kept);
    let planned = plan_rule(true, &draft, kept).expect("allowed");
    let record = planned.recorded(None, stamp());

    // Assert
    assert_eq!(refused, Err(Refusal::NotOwner));
    assert_eq!(record.basis, DecisionBasis::Rule);
    assert_eq!(record.source_seq, Some(3));
    assert_eq!(record.topic, Some(Topic::Merge));
    assert_eq!((record.reason, record.undo), (None, None));
    assert_eq!(record.options, Vec::<String>::new());
}

#[test]
fn a_rule_keeps_to_its_limits_and_names_only_what_the_project_has() {
    // Arrange
    let ended = DecisionRecord {
        ended_seq: Some(5),
        ..rule()
    };
    let agents = DecisionRecord {
        basis: DecisionBasis::Agent,
        ..rule()
    };
    let too_long = RuleDraft {
        text: "x".repeat(RULE_TEXT_MAX_CHARS + 1),
        ..draft()
    };
    let nameless = RuleDraft {
        question: String::new(),
        ..draft()
    };
    let sourced = RuleDraft {
        source: Some(9),
        ..draft()
    };
    let replacing = RuleDraft {
        replaces: Some(3),
        ..draft()
    };
    let live = "replaces must name a live rule of the project";
    let cases = [
        (&too_long, None, "text must be 1 to 300 characters"),
        (&nameless, None, "question must be 1 to 200 characters"),
        (&sourced, None, "source must name a decision of the project"),
        (&replacing, None, live),
        (&replacing, Some(&ended), live),
        (&replacing, Some(&agents), live),
    ];

    for (draft, replaced, expected) in cases {
        // Act
        let refused = plan_rule(
            true,
            draft,
            Kept {
                replaced,
                ..Kept::default()
            },
        );

        // Assert
        assert_eq!(refused, Err(Refusal::Invalid(expected.to_owned())));
    }
}

#[test]
fn no_rule_is_made_from_a_decision_whose_topic_always_asks_a_person() {
    // Arrange
    let draft = RuleDraft {
        source: Some(3),
        ..draft()
    };
    let refused = |topic: Topic| {
        Err(Refusal::Invalid(format!(
            "source must not be a decision about {}, which a person answers every time",
            topic.as_str()
        )))
    };

    for topic in Topic::ALL {
        let source = DecisionRecord {
            basis: DecisionBasis::Person,
            topic: Some(topic),
            ..rule()
        };

        // Act
        let planned = plan_rule(
            true,
            &draft,
            Kept {
                source: Some(&source),
                ..Kept::default()
            },
        );

        // Assert
        if topic.always_asks() {
            assert_eq!(planned, refused(topic));
            assert_eq!(source.standing_topic(), None);
        } else {
            assert!(planned.is_ok(), "{planned:?}");
            assert_eq!(source.standing_topic(), Some(topic));
        }
    }
}

#[test]
fn a_project_takes_no_rule_past_its_limit_but_replaces_one_at_it() {
    // Arrange
    let live = rule();
    let replacing = RuleDraft {
        replaces: Some(3),
        ..draft()
    };
    let kept = |live_rules| Kept {
        live_rules,
        replaced: Some(&live),
        source: None,
    };

    // Act
    let last = plan_rule(true, &draft(), kept(RULES_MAX - 1));
    let one_more = plan_rule(true, &draft(), kept(RULES_MAX));
    let replaced = plan_rule(true, &replacing, kept(RULES_MAX));

    // Assert
    assert!(last.is_ok(), "{last:?}");
    assert_eq!(
        one_more,
        Err(Refusal::LimitReached(
            "A project keeps at most 20 live rules: replace or revoke one first".to_owned()
        ))
    );
    assert!(replaced.is_ok(), "{replaced:?}");
}

#[test]
fn only_the_owner_revokes_a_rule_and_only_a_live_one() {
    // Arrange
    let live = rule();
    let ended = DecisionRecord {
        ended_seq: Some(5),
        ..rule()
    };

    // Act
    let revoked = plan_revoke(true, Some(&live));
    let by_a_member = plan_revoke(false, Some(&live));
    let again = plan_revoke(true, Some(&ended));
    let unknown = plan_revoke(true, None);

    // Assert
    assert_eq!(revoked, Ok(&live));
    assert_eq!(by_a_member, Err(Refusal::NotOwner));
    for refused in [again, unknown] {
        assert_eq!(
            refused,
            Err(Refusal::Invalid(
                "rule must name a live rule of the project".to_owned()
            ))
        );
    }
}

#[test]
fn only_the_owner_says_whether_agents_decide_and_the_same_again_changes_nothing() {
    // Act
    let changes = [
        plan_agents_decide(true, true, false),
        plan_agents_decide(true, false, true),
        plan_agents_decide(true, true, true),
        plan_agents_decide(false, true, true),
    ];

    // Assert
    assert_eq!(
        changes,
        [
            Ok(Some("off")),
            Ok(Some("on")),
            Ok(None),
            Err(Refusal::NotOwner)
        ]
    );
}

#[test]
fn an_agents_decision_settles_a_changed_forecast_only_while_it_asks_the_same_of_no_person() {
    // Arrange
    let was = forecast(Level::Likely, Kind::Decision, Some(Topic::Merge));
    let answer = answer();
    let reworded = HumanInput {
        what: Some("Which port?".to_owned()),
        ..was
    };
    let cases = [
        (
            forecast(Level::Certain, Kind::Decision, Some(Topic::Merge)),
            true,
        ),
        (
            HumanInput {
                when: Some(When::BeforeStart),
                ..was.clone()
            },
            true,
        ),
        (reworded, false),
        (
            forecast(Level::Likely, Kind::Approval, Some(Topic::Merge)),
            false,
        ),
        (forecast(Level::Likely, Kind::Decision, None), false),
        (
            forecast(Level::Required, Kind::Decision, Some(Topic::Merge)),
            false,
        ),
        (Forecast::none().at(9), false),
    ];

    for (now, expected) in cases {
        // Act
        let settled = stays_settled(None, Some(&was), &now);
        let answered = stays_settled(Some(&answer), Some(&was), &now);
        let unasked = stays_settled(None, None, &now);

        // Assert
        assert_eq!(settled, expected, "{now:?}");
        assert!(!answered, "a person's answer is older than the change");
        assert!(!unasked);
    }
}
