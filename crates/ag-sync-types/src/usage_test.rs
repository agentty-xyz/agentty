use crate::limit::{USAGE_AMOUNT_MAX, USAGE_CLOCK_SKEW_MS, USAGE_TOKENS_MAX};
use crate::model::Actor;
use crate::usage::{
    Basis, Figures, MilestoneTotal, MilestoneUsage, SourceUsage, Total, Totals, UsageReport,
    check_as_of,
};

/// The time the reports arrive at: 2026-12-21 00:00 UTC.
const NOW_MS: u64 = 1_797_811_200_000;

/// The refusal of a report without a figure.
const NO_FIGURE: &str = "a usage report needs at least one of input_tokens, cached_input_tokens, \
                         output_tokens, active_seconds, cpu_seconds, memory_gb_seconds";

/// Sets one figure of a report.
type SetFigure = fn(&mut Figures, u64);

/// Sets one name of a report.
type SetName = fn(&mut UsageReport, &str);

/// A report of `source` that states `figures` and nothing else.
fn report(source: &str, figures: Figures) -> UsageReport {
    UsageReport {
        as_of_ms: None,
        basis: None,
        figures,
        label: None,
        measured_by: None,
        model: None,
        source: source.to_owned(),
    }
}

/// Every figure, each of another value.
fn all_figures() -> Figures {
    Figures {
        active_seconds: Some(600),
        cached_input_tokens: Some(800),
        cpu_seconds: Some(90),
        input_tokens: Some(1_000),
        memory_gb_seconds: Some(1_200),
        output_tokens: Some(50),
    }
}

/// `report` as Sync keeps it.
fn kept(report: UsageReport) -> SourceUsage {
    SourceUsage {
        report,
        reported_at_ms: NOW_MS,
        reporter: Actor {
            github_id: 7,
            github_login: "octo-dev".to_owned(),
        },
    }
}

#[test]
fn a_basis_is_named_as_its_json_form() {
    // Arrange
    let bases = [
        (Basis::Measured, "measured"),
        (Basis::Estimated, "estimated"),
    ];

    for (basis, name) in bases {
        // Act
        let json = serde_json::to_string(&basis).expect("a basis serializes");

        // Assert
        assert_eq!(basis.as_str(), name);
        assert_eq!(json, format!("\"{name}\""));
        assert_eq!(Basis::parse(name), Some(basis));
    }
    assert_eq!(Basis::parse("Measured"), None);
}

#[test]
fn a_full_report_of_a_source_keeps_its_json_form() {
    // Arrange
    let source = kept(UsageReport {
        as_of_ms: Some(1_797_811_100_000),
        basis: Some(Basis::Measured),
        figures: all_figures(),
        label: Some("build".to_owned()),
        measured_by: Some("tally-1.2".to_owned()),
        model: Some("example/model:7b".to_owned()),
        source: "run-1".to_owned(),
    });

    // Act
    let json = serde_json::to_string(&source).expect("a source serializes");
    let read: SourceUsage = serde_json::from_str(&json).expect("a source deserializes");

    // Assert
    assert_eq!(
        json,
        "{\"report\":{\"as_of_ms\":1797811100000,\"basis\":\"measured\",\"figures\":{\"\
         active_seconds\":600,\"cached_input_tokens\":800,\"cpu_seconds\":90,\"input_tokens\":\
         1000,\"memory_gb_seconds\":1200,\"output_tokens\":50},\"label\":\"build\",\"measured_by\"\
         :\"tally-1.2\",\"model\":\"example/model:7b\",\"source\":\"run-1\"},\"reported_at_ms\":\
         1797811200000,\"reporter\":{\"github_id\":7,\"github_login\":\"octo-dev\"}}"
    );
    assert_eq!(read, source);
}

#[test]
fn an_unknown_figure_is_left_out_and_a_zero_is_kept() {
    // Arrange
    let sparse = report(
        "run-1",
        Figures {
            output_tokens: Some(0),
            ..Figures::default()
        },
    );

    // Act
    let json = serde_json::to_string(&sparse).expect("a report serializes");
    let read: UsageReport = serde_json::from_str(&json).expect("a report deserializes");

    // Assert
    assert_eq!(
        json,
        "{\"figures\":{\"output_tokens\":0},\"source\":\"run-1\"}"
    );
    assert_eq!(read, sparse);
    assert_eq!(sparse.check(), Ok(()));
}

#[test]
fn a_report_needs_at_least_one_figure() {
    // Arrange
    let empty = report("run-1", Figures::default());

    // Act
    let checked = empty.check();

    // Assert
    assert_eq!(checked, Err(NO_FIGURE.to_owned()));
}

#[test]
fn any_one_figure_is_enough_up_to_its_limit() {
    // Arrange
    let fields: [(&str, u64, SetFigure); 6] = [
        ("input_tokens", USAGE_TOKENS_MAX, |figures, value| {
            figures.input_tokens = Some(value);
        }),
        ("cached_input_tokens", USAGE_TOKENS_MAX, |figures, value| {
            figures.cached_input_tokens = Some(value);
        }),
        ("output_tokens", USAGE_TOKENS_MAX, |figures, value| {
            figures.output_tokens = Some(value);
        }),
        ("active_seconds", USAGE_AMOUNT_MAX, |figures, value| {
            figures.active_seconds = Some(value);
        }),
        ("cpu_seconds", USAGE_AMOUNT_MAX, |figures, value| {
            figures.cpu_seconds = Some(value);
        }),
        ("memory_gb_seconds", USAGE_AMOUNT_MAX, |figures, value| {
            figures.memory_gb_seconds = Some(value);
        }),
    ];

    for (field, max, set) in fields {
        let mut at_most = Figures::default();
        set(&mut at_most, max);
        let mut above = Figures::default();
        set(&mut above, max + 1);

        // Act
        let taken = report("run-1", at_most).check();
        let refused = report("run-1", above).check();

        // Assert
        assert_eq!(taken, Ok(()), "{field}");
        assert_eq!(refused, Err(format!("{field} must be at most {max}")));
    }
}

#[test]
fn the_cached_part_is_at_most_the_input() {
    // Arrange
    let input = |cached: u64| {
        report(
            "run-1",
            Figures {
                cached_input_tokens: Some(cached),
                input_tokens: Some(1_000),
                ..Figures::default()
            },
        )
    };

    // Act
    let whole = input(1_000).check();
    let above = input(1_001).check();

    // Assert
    assert_eq!(whole, Ok(()));
    assert_eq!(
        above,
        Err(
            "cached_input_tokens must be at most input_tokens, which includes the cached part"
                .to_owned()
        )
    );
}

#[test]
fn a_name_is_bounded_plain_ascii_that_starts_with_a_letter_or_a_digit() {
    // Arrange
    let longest = "x".repeat(64);
    let long = "x".repeat(65);
    let accepted = ["a", "7", "run-1_b.C", longest.as_str()];
    let refused = [
        "",
        ".a",
        "-a",
        "_a",
        "/home/a",
        "a b",
        "a/b",
        "a:b",
        "a\n",
        "\u{e9}t\u{e9}",
        long.as_str(),
    ];
    let fields: [(&str, SetName); 3] = [
        ("source", |report, name| report.source = name.to_owned()),
        ("label", |report, name| report.label = Some(name.to_owned())),
        ("measured_by", |report, name| {
            report.measured_by = Some(name.to_owned());
        }),
    ];

    for (field, set) in fields {
        let check = |name: &str| {
            let mut named = report("run-1", all_figures());
            set(&mut named, name);

            named.check()
        };

        for name in accepted {
            // Act
            let checked = check(name);

            // Assert
            assert_eq!(checked, Ok(()), "{field} {name:?}");
        }
        for name in refused {
            // Act
            let checked = check(name);

            // Assert
            assert_eq!(
                checked,
                Err(format!(
                    "{field} must be 1 to 64 ASCII letters, digits, and any of . _ -, starting \
                     with a letter or a digit"
                )),
                "{name:?}"
            );
        }
    }
}

#[test]
fn a_model_also_takes_the_punctuation_of_model_names() {
    // Arrange
    let check = |model: &str| {
        let mut named = report("run-1", all_figures());
        named.model = Some(model.to_owned());

        named.check()
    };
    let longest = "x".repeat(100);
    let long = "x".repeat(101);

    for model in [
        "example-7b",
        "example/model:7b@v1.2_a",
        "example[1m]",
        &longest,
    ] {
        // Act
        let checked = check(model);

        // Assert
        assert_eq!(checked, Ok(()), "{model:?}");
    }
    for model in ["", "/opt/model", "[a]", "a b", "a\\b", "a+b", &long] {
        // Act
        let checked = check(model);

        // Assert
        assert_eq!(
            checked,
            Err(
                "model must be 1 to 100 ASCII letters, digits, and any of . _ - / : @ [ ], \
                 starting with a letter or a digit"
                    .to_owned()
            ),
            "{model:?}"
        );
    }
}

#[test]
fn a_report_without_as_of_is_taken_whatever_the_earlier_one_says() {
    // Arrange
    let earlier = [None, Some(NOW_MS)];

    for earlier_ms in earlier {
        // Act
        let checked = check_as_of(None, earlier_ms, NOW_MS);

        // Assert
        assert_eq!(checked, Ok(()));
    }
}

#[test]
fn a_report_older_than_the_earlier_one_is_refused() {
    // Arrange
    let earlier_ms = NOW_MS - 1_000;

    // Act
    let before = check_as_of(Some(earlier_ms - 1), Some(earlier_ms), NOW_MS);
    let same = check_as_of(Some(earlier_ms), Some(earlier_ms), NOW_MS);
    let after = check_as_of(Some(earlier_ms + 1), Some(earlier_ms), NOW_MS);
    let first = check_as_of(Some(0), None, NOW_MS);

    // Assert
    assert_eq!(
        before,
        Err(
            "as_of_ms must not be before 1797811199000, the as_of_ms of the report this source \
             already has; that report stays, so send only newer figures"
                .to_owned()
        )
    );
    assert_eq!(same, Ok(()));
    assert_eq!(after, Ok(()));
    assert_eq!(first, Ok(()));
}

#[test]
fn a_time_more_than_five_minutes_ahead_is_refused() {
    // Arrange
    let latest_ms = NOW_MS + USAGE_CLOCK_SKEW_MS;

    // Act
    let latest = check_as_of(Some(latest_ms), None, NOW_MS);
    let past = check_as_of(Some(latest_ms + 1), None, NOW_MS);

    // Assert
    assert_eq!(USAGE_CLOCK_SKEW_MS, 300_000);
    assert_eq!(latest, Ok(()));
    assert_eq!(
        past,
        Err(
            "as_of_ms must be at most 5 minutes ahead of the server's clock, which reads \
             1797811200000"
                .to_owned()
        )
    );
}

#[test]
fn totals_add_each_figure_over_the_sources_that_reported_it() {
    // Arrange
    let mut measured = report("run-1", all_figures());
    measured.basis = Some(Basis::Measured);
    let mut estimated = report(
        "run-2",
        Figures {
            input_tokens: Some(500),
            output_tokens: Some(0),
            ..Figures::default()
        },
    );
    estimated.basis = Some(Basis::Estimated);
    let unstated = report(
        "run-3",
        Figures {
            input_tokens: Some(30),
            ..Figures::default()
        },
    );
    let one = |sum: u64| {
        Some(Total {
            estimated: 0,
            sources: 1,
            sum,
            unstated: 0,
        })
    };

    // Act
    let totals = Totals::of(&[kept(measured), kept(estimated), kept(unstated)]);

    // Assert
    assert_eq!(
        totals,
        Totals {
            active_seconds: one(600),
            cached_input_tokens: one(800),
            cpu_seconds: one(90),
            input_tokens: Some(Total {
                estimated: 1,
                sources: 3,
                sum: 1_530,
                unstated: 1,
            }),
            memory_gb_seconds: one(1_200),
            output_tokens: Some(Total {
                estimated: 1,
                sources: 2,
                sum: 50,
                unstated: 0,
            }),
        }
    );
}

#[test]
fn a_figure_nobody_reported_stays_unknown_in_the_totals() {
    // Arrange
    let zero = report(
        "run-1",
        Figures {
            cpu_seconds: Some(0),
            ..Figures::default()
        },
    );

    // Act
    let none = Totals::of(&[]);
    let totals = Totals::of(&[kept(zero)]);
    let json = serde_json::to_string(&totals).expect("totals serialize");
    let read: Totals = serde_json::from_str(&json).expect("totals deserialize");

    // Assert
    assert_eq!(none, Totals::default());
    assert_eq!(
        json,
        "{\"cpu_seconds\":{\"estimated\":0,\"sources\":1,\"sum\":0,\"unstated\":1}}"
    );
    assert_eq!(read, totals);
}

#[test]
fn a_milestone_adds_up_the_totals_of_its_tasks_and_counts_who_reported_each_figure() {
    // Arrange
    let mut estimated = report("run-1", all_figures());
    estimated.basis = Some(Basis::Estimated);
    let input = |source: &str, input_tokens| {
        kept(report(
            source,
            Figures {
                input_tokens: Some(input_tokens),
                ..Figures::default()
            },
        ))
    };
    let first = [kept(estimated), input("run-2", 30)];
    let second = [input("run-1", 0)];
    let once = |sum: u64| {
        Some(MilestoneTotal {
            tasks: 1,
            total: Total {
                estimated: 1,
                sources: 1,
                sum,
                unstated: 0,
            },
        })
    };

    // Act
    let usage = MilestoneUsage::of(4, [&first[..], &second[..], &[]]);

    // Assert
    assert_eq!(
        usage,
        MilestoneUsage {
            active_seconds: once(600),
            cached_input_tokens: once(800),
            cpu_seconds: once(90),
            input_tokens: Some(MilestoneTotal {
                tasks: 2,
                total: Total {
                    estimated: 1,
                    sources: 3,
                    sum: 1_030,
                    unstated: 2,
                },
            }),
            memory_gb_seconds: once(1_200),
            output_tokens: once(50),
            tasks: 4,
        }
    );
}

#[test]
fn a_figure_no_task_of_a_milestone_reported_stays_unknown() {
    // Arrange
    let zero = [kept(report(
        "run-1",
        Figures {
            cpu_seconds: Some(0),
            ..Figures::default()
        },
    ))];

    // Act
    let none = MilestoneUsage::of(2, []);
    let usage = MilestoneUsage::of(2, [&zero[..]]);
    let none_json = serde_json::to_string(&none).expect("a usage serializes");
    let json = serde_json::to_string(&usage).expect("a usage serializes");
    let read: MilestoneUsage = serde_json::from_str(&json).expect("a usage deserializes");

    // Assert
    assert_eq!(none_json, "{\"tasks\":2}");
    assert_eq!(
        json,
        "{\"cpu_seconds\":{\"tasks\":1,\"total\":{\"estimated\":0,\"sources\":1,\"sum\":0,\"\
         unstated\":1}},\"tasks\":2}"
    );
    assert_eq!(read, usage);
}
