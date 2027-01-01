use crate::human_input::{Forecast, Kind, Level, When};
use crate::model::{Research, ResearchOutcome, TaskKind};
use crate::research::{Draft, Edit, changed_fields, check_filing, check_finish, time_box_ends_at};

const HOUR_MS: u64 = 3_600_000;

fn draft() -> Draft {
    Draft {
        hypothesis: Some("A fixed pool halves the build time".to_owned()),
        out_of_scope: Vec::new(),
        signal: Some("The cold build takes under ten minutes".to_owned()),
        time_box_hours: Some(8),
    }
}

fn forecast(level: Level, when: Option<When>) -> Forecast {
    Forecast {
        kind: when.map(|_| Kind::Decision),
        level,
        what: when.map(|_| "pick the model".to_owned()),
        topic: None,
        when,
    }
}

fn filing(draft: &Draft) -> Result<Option<Research>, String> {
    check_filing(TaskKind::Research, draft, &[], None)
}

#[test]
fn a_research_task_keeps_its_cleaned_fields() {
    // Arrange
    let draft = Draft {
        hypothesis: Some("  A fixed pool\nhalves the build time \t".to_owned()),
        out_of_scope: vec!["  The\tcache ".to_owned(), "Windows".to_owned()],
        signal: Some("The cold build takes under ten minutes\n".to_owned()),
        time_box_hours: Some(40),
    };

    // Act
    let checked = filing(&draft);

    // Assert
    assert_eq!(
        checked,
        Ok(Some(Research {
            hypothesis: "A fixed pool halves the build time".to_owned(),
            out_of_scope: vec!["The cache".to_owned(), "Windows".to_owned()],
            signal: "The cold build takes under ten minutes".to_owned(),
            time_box_hours: 40,
        }))
    );
}

#[test]
fn a_research_task_without_a_hypothesis_a_signal_or_a_time_box_is_refused_by_field() {
    // Arrange
    let cases = [
        (
            Draft {
                hypothesis: None,
                ..draft()
            },
            "hypothesis must be set for a research task: one line, what it tests",
        ),
        (
            Draft {
                signal: None,
                ..draft()
            },
            "signal must be set for a research task: one line, how you will know",
        ),
        (
            Draft {
                time_box_hours: None,
                ..draft()
            },
            "time_box_hours must be set for a research task: whole hours, 1 to 40",
        ),
        (
            Draft::default(),
            "hypothesis must be set for a research task: one line, what it tests",
        ),
    ];

    for (draft, expected) in cases {
        // Act
        let checked = filing(&draft);

        // Assert
        assert_eq!(checked, Err(expected.to_owned()), "{draft:?}");
    }
}

#[test]
fn a_research_task_text_and_time_box_keep_their_limits() {
    // Arrange
    let long = "x".repeat(201);
    let edge = "x".repeat(200);
    let cases = [
        (
            Draft {
                hypothesis: Some(" \n ".to_owned()),
                ..draft()
            },
            Err("hypothesis must be 1 to 200 characters"),
        ),
        (
            Draft {
                hypothesis: Some(long.clone()),
                ..draft()
            },
            Err("hypothesis must be 1 to 200 characters"),
        ),
        (
            Draft {
                signal: Some(long),
                ..draft()
            },
            Err("signal must be 1 to 200 characters"),
        ),
        (
            Draft {
                hypothesis: Some(edge.clone()),
                signal: Some(edge),
                time_box_hours: Some(1),
                ..draft()
            },
            Ok(()),
        ),
        (
            Draft {
                time_box_hours: Some(0),
                ..draft()
            },
            Err("time_box_hours must be 1 to 40 whole hours"),
        ),
        (
            Draft {
                time_box_hours: Some(41),
                ..draft()
            },
            Err("time_box_hours must be 1 to 40 whole hours"),
        ),
    ];

    for (draft, expected) in cases {
        // Act
        let checked = filing(&draft).map(|_| ());

        // Assert
        assert_eq!(checked, expected.map_err(str::to_owned), "{draft:?}");
    }
}

#[test]
fn out_of_scope_lists_at_most_five_lines_of_two_hundred_characters() {
    // Arrange
    let five: Vec<String> = (1..=5).map(|line| format!("Line {line}")).collect();
    let mut six = five.clone();
    six.push("Line 6".to_owned());
    let with = |out_of_scope| Draft {
        out_of_scope,
        ..draft()
    };

    // Act
    let at_most = filing(&with(five.clone()));
    let too_many = filing(&with(six));
    let empty_line = filing(&with(vec!["Fine".to_owned(), " ".to_owned()]));
    let long_line = filing(&with(vec!["x".repeat(201)]));
    let edge_line = filing(&with(vec!["x".repeat(200)]));

    // Assert
    assert_eq!(
        at_most.map(|research| research.map(|research| research.out_of_scope)),
        Ok(Some(five))
    );
    assert_eq!(
        too_many,
        Err("out_of_scope must list at most 5 lines".to_owned())
    );
    assert_eq!(
        empty_line,
        Err("out_of_scope: line 2 must be 1 to 200 characters".to_owned())
    );
    assert_eq!(
        long_line,
        Err("out_of_scope: line 1 must be 1 to 200 characters".to_owned())
    );
    assert!(edge_line.is_ok());
}

#[test]
fn a_research_task_with_acceptance_criteria_is_refused() {
    // Arrange
    let criteria = ["It is faster".to_owned()];

    // Act
    let checked = check_filing(TaskKind::Research, &draft(), &criteria, None);

    // Assert
    assert_eq!(
        checked,
        Err(
            "acceptance_criteria must be empty for a research task: its hypothesis and signal say \
             what done means"
                .to_owned()
        )
    );
}

#[test]
fn a_research_task_never_lands_so_no_input_is_due_at_landing() {
    // Arrange
    let refused = "human_input for a research task cannot be due at_landing: a research task \
                   never lands; forecast it before_start or mid_work, or as none";
    let cases = [
        (forecast(Level::Likely, Some(When::AtLanding)), false),
        (forecast(Level::Required, Some(When::AtLanding)), false),
        (forecast(Level::Required, Some(When::BeforeStart)), true),
        (forecast(Level::Certain, Some(When::MidWork)), true),
        (forecast(Level::None, None), true),
    ];

    for (forecast, allowed) in cases {
        // Act
        let checked = check_filing(TaskKind::Research, &draft(), &[], Some(&forecast));

        // Assert
        assert_eq!(checked.is_ok(), allowed, "{forecast:?}: {checked:?}");
        if !allowed {
            assert_eq!(checked, Err(refused.to_owned()));
        }
    }
}

#[test]
fn a_task_of_another_kind_files_no_research_and_refuses_research_fields() {
    // Arrange
    let full = Draft {
        out_of_scope: vec!["Windows".to_owned()],
        ..draft()
    };

    for kind in [TaskKind::Task, TaskKind::Bug, TaskKind::Checkpoint] {
        // Act
        let none = check_filing(kind, &Draft::default(), &[], None);
        let all = check_filing(kind, &full, &[], None);
        let one = check_filing(
            kind,
            &Draft {
                time_box_hours: Some(2),
                ..Draft::default()
            },
            &[],
            None,
        );
        let scope = check_filing(
            kind,
            &Draft {
                out_of_scope: vec!["Windows".to_owned()],
                ..Draft::default()
            },
            &[],
            None,
        );

        // Assert
        let name = kind.as_str();
        assert_eq!(none, Ok(None), "{name}");
        assert_eq!(
            all,
            Err(format!(
                "hypothesis, signal, time_box_hours, out_of_scope is for a research task only, \
                 and this is a {name}: leave it out, or file it with kind=research"
            ))
        );
        assert_eq!(
            one,
            Err(format!(
                "time_box_hours is for a research task only, and this is a {name}: leave it out, \
                 or file it with kind=research"
            ))
        );
        assert_eq!(
            scope,
            Err(format!(
                "out_of_scope is for a research task only, and this is a {name}: leave it out, or \
                 file it with kind=research"
            ))
        );
    }
}

#[test]
fn a_research_task_finishes_only_with_an_outcome_and_no_pull_request() {
    // Arrange
    let pull = "https://github.com/octo/repo/pull/12";
    let branch = "https://github.com/octo/repo/tree/research/fixed-pool";

    // Act
    let missing = check_finish(5, TaskKind::Research, None, None);
    let with_pull = check_finish(
        5,
        TaskKind::Research,
        Some(ResearchOutcome::Confirmed),
        Some(pull),
    );
    let pull_without_outcome = check_finish(5, TaskKind::Research, None, Some(pull));
    let confirmed = check_finish(
        5,
        TaskKind::Research,
        Some(ResearchOutcome::Confirmed),
        None,
    );
    let refuted = check_finish(
        5,
        TaskKind::Research,
        Some(ResearchOutcome::Refuted),
        Some(branch),
    );
    let inconclusive = check_finish(
        5,
        TaskKind::Research,
        Some(ResearchOutcome::Inconclusive),
        None,
    );

    // Assert
    let needs = "outcome must be confirmed, refuted, or inconclusive to finish research #5: say \
                 what the experiment found";
    assert_eq!(missing, Err(needs.to_owned()));
    assert_eq!(pull_without_outcome, Err(needs.to_owned()));
    assert_eq!(
        with_pull,
        Err(
            "result_url names a pull request, and research #5 leads to none: give its branch or \
             no result_url"
                .to_owned()
        )
    );
    assert_eq!(confirmed, Ok(()));
    assert_eq!(refuted, Ok(()));
    assert_eq!(inconclusive, Ok(()));
}

#[test]
fn only_a_research_task_finishes_with_an_outcome() {
    for kind in [TaskKind::Task, TaskKind::Bug, TaskKind::Checkpoint] {
        // Act
        let with = check_finish(7, kind, Some(ResearchOutcome::Refuted), None);
        let without = check_finish(7, kind, None, Some("https://github.com/octo/repo/pull/3"));

        // Assert
        assert_eq!(
            with,
            Err(format!(
                "outcome is for a research task only, and #7 is a {}: finish it without outcome",
                kind.as_str()
            ))
        );
        assert_eq!(without, Ok(()));
    }
}

#[test]
fn a_research_task_time_box_ends_whole_hours_after_the_first_claim() {
    // Act
    let eight = time_box_ends_at(1_000, 8);

    // Assert
    assert_eq!(eight, 1_000 + 8 * HOUR_MS);
}

#[test]
fn outcomes_round_trip_through_their_names() {
    // Act
    let parsed = ResearchOutcome::ALL.map(|outcome| ResearchOutcome::parse(outcome.as_str()));

    // Assert
    assert_eq!(
        parsed,
        [
            Some(ResearchOutcome::Confirmed),
            Some(ResearchOutcome::Refuted),
            Some(ResearchOutcome::Inconclusive)
        ]
    );
    assert_eq!(ResearchOutcome::parse("maybe"), None);
}

#[test]
fn a_draft_leaves_out_what_it_does_not_set() -> Result<(), serde_json::Error> {
    // Arrange
    let empty = serde_json::to_string(&Draft::default())?;
    let full = serde_json::to_string(&Draft {
        out_of_scope: vec!["Windows".to_owned()],
        ..draft()
    })?;

    // Act
    let read: Draft = serde_json::from_str("{}")?;

    // Assert
    assert_eq!(empty, "{}");
    assert_eq!(
        full,
        r#"{"hypothesis":"A fixed pool halves the build time","out_of_scope":["Windows"],"signal":"The cold build takes under ten minutes","time_box_hours":8}"#
    );
    assert_eq!(read, Draft::default());

    Ok(())
}

fn filed() -> Research {
    Research {
        hypothesis: "A fixed pool halves the build time".to_owned(),
        out_of_scope: vec!["Windows".to_owned()],
        signal: "The cold build takes under ten minutes".to_owned(),
        time_box_hours: 8,
    }
}

#[test]
fn an_edit_replaces_only_the_fields_it_names() {
    // Arrange
    let raised = Edit {
        time_box_hours: Some(16),
        ..Edit::default()
    };
    let rewritten = Edit {
        hypothesis: Some("  A larger\npool halves it ".to_owned()),
        out_of_scope: Some(Vec::new()),
        signal: Some("Under nine minutes".to_owned()),
        time_box_hours: None,
    };

    // Act
    let raised = raised.apply(&filed());
    let rewritten = rewritten.apply(&filed());

    // Assert
    assert_eq!(
        raised,
        Ok(Research {
            time_box_hours: 16,
            ..filed()
        })
    );
    assert_eq!(
        rewritten,
        Ok(Research {
            hypothesis: "A larger pool halves it".to_owned(),
            out_of_scope: Vec::new(),
            signal: "Under nine minutes".to_owned(),
            time_box_hours: 8,
        })
    );
}

#[test]
fn an_edit_is_checked_as_a_filing_is() {
    // Arrange
    let long = "x".repeat(201);
    let cases = [
        (
            Edit {
                time_box_hours: Some(41),
                ..Edit::default()
            },
            "time_box_hours must be 1 to 40 whole hours",
        ),
        (
            Edit {
                hypothesis: Some(" ".to_owned()),
                ..Edit::default()
            },
            "hypothesis",
        ),
        (
            Edit {
                signal: Some(long),
                ..Edit::default()
            },
            "signal",
        ),
        (
            Edit {
                out_of_scope: Some(vec!["x".to_owned(); 6]),
                ..Edit::default()
            },
            "out_of_scope must list at most 5 lines",
        ),
    ];

    for (edit, named) in cases {
        // Act
        let refused = edit.apply(&filed());

        // Assert
        assert!(
            refused
                .as_ref()
                .err()
                .is_some_and(|text| text.contains(named)),
            "{refused:?} names {named}"
        );
    }
}

#[test]
fn an_edit_names_a_field_or_it_is_empty() {
    // Arrange
    let named = Edit {
        out_of_scope: Some(Vec::new()),
        ..Edit::default()
    };

    // Assert
    assert!(Edit::default().is_empty());
    assert!(!named.is_empty());
    for edit in [
        Edit {
            hypothesis: Some("x".to_owned()),
            ..Edit::default()
        },
        Edit {
            signal: Some("x".to_owned()),
            ..Edit::default()
        },
        Edit {
            time_box_hours: Some(1),
            ..Edit::default()
        },
    ] {
        assert!(!edit.is_empty());
    }
}

#[test]
fn the_changed_fields_are_named_in_a_fixed_order() {
    // Arrange
    let after = Research {
        hypothesis: "Another".to_owned(),
        out_of_scope: Vec::new(),
        signal: "Another signal".to_owned(),
        time_box_hours: 9,
    };

    // Act
    let all = changed_fields(&filed(), &after);
    let none = changed_fields(&filed(), &filed());

    // Assert
    assert_eq!(all, ["hypothesis", "signal", "time box", "out of scope"]);
    assert_eq!(none, Vec::<&str>::new());
}

#[test]
fn an_edit_leaves_out_what_it_does_not_name() -> Result<(), serde_json::Error> {
    // Arrange
    let empty = serde_json::to_string(&Edit::default())?;
    let cleared = serde_json::to_string(&Edit {
        out_of_scope: Some(Vec::new()),
        ..Edit::default()
    })?;

    // Act
    let read: Edit = serde_json::from_str("{}")?;

    // Assert
    assert_eq!(empty, "{}");
    assert_eq!(cleared, r#"{"out_of_scope":[]}"#);
    assert_eq!(read, Edit::default());

    Ok(())
}
