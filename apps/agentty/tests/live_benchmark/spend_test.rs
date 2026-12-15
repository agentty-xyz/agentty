//! Deterministic checks of the benchmark's spend limit, with recorded runs
//! instead of live sessions.

use std::io;

use serde_json::{Value, json};

use crate::spend::{
    Outcome, PlannedRun, SpendLimit, SpendStop, cost_cap_arguments, run_within_limit,
};

/// Runs one planned run for each of `records` under `limit`, each returning
/// its record, and returns the outcome with the lines written to the results
/// file and to the output. `reports_requests` tells whether the runs are on
/// the harness rather than an agent CLI.
async fn run_records(
    limit: SpendLimit,
    reports_requests: bool,
    records: Vec<Value>,
) -> Result<(Outcome, Vec<String>, Vec<String>), io::Error> {
    let runs = records
        .into_iter()
        .map(|record| PlannedRun {
            case: "code_search",
            input: record,
            label: String::new(),
            provider: "muse",
            reports_requests,
            takes_cost_cap: reports_requests,
        })
        .collect::<Vec<_>>();
    let mut results = Vec::new();
    let mut output = Vec::new();

    let outcome = run_within_limit(
        &runs,
        limit,
        &mut results,
        &mut output,
        async |record: &Value, _| Ok::<_, io::Error>(record.clone()),
    )
    .await?;
    let lines = |bytes: Vec<u8>| {
        String::from_utf8_lossy(&bytes)
            .lines()
            .map(str::to_string)
            .collect()
    };

    Ok((outcome, lines(results), lines(output)))
}

/// Returns a passing run's record whose summary priced it at `micro_usd`.
fn priced(micro_usd: u64) -> Value {
    json!({
        "cost": {"api_equivalent_micro_usd": null, "charge_micro_usd": micro_usd},
        "passed": true,
    })
}

/// Returns a limit of `value` dollars.
fn limit(value: &str) -> Result<SpendLimit, String> {
    SpendLimit::parse(Some(value))
}

#[test]
fn limit_defaults_to_ten_dollars() -> Result<(), String> {
    // Arrange, Act
    let default = SpendLimit::parse(None)?;

    // Assert
    assert_eq!(default, limit("10")?);
    assert_eq!(default, limit("10.000000")?);

    Ok(())
}

#[test]
fn limit_reads_dollar_amounts_and_none() -> Result<(), String> {
    // Arrange, Act, Assert
    assert_eq!(limit("2.5")?, limit("2.500000")?);
    assert_eq!(limit(".5")?, limit("0.50")?);
    assert_eq!(limit("3.")?, limit("3")?);
    assert_eq!(limit(" 1\t")?, limit("1")?);
    assert_eq!(limit("NONE")?, limit("none")?);
    assert_eq!(limit(" None ")?, limit("none")?);
    assert_ne!(limit("0.000001")?, limit("none")?);
    for invalid in [
        "",
        "  ",
        ".",
        "0",
        "0.0",
        "-1",
        "$10",
        "ten",
        "nothing",
        "1.2345678",
        "1,5",
        "1 0",
        "1e3",
    ] {
        let error = limit(invalid).err().ok_or(format!("`{invalid}` parsed"))?;
        assert!(error.contains("AGENTTY_BENCHMARK_SPEND_LIMIT"), "{error}");
        assert!(error.contains(&format!("got `{invalid}`")), "{error}");
    }
    assert!(limit("18446744073709551615").is_err());

    Ok(())
}

#[tokio::test]
async fn runs_every_planned_run_under_the_limit() -> Result<(), Box<dyn std::error::Error>> {
    // Arrange
    let records = vec![priced(1_200_000), priced(3_120)];

    // Act
    let (outcome, results, output) = run_records(SpendLimit::parse(None)?, true, records).await?;

    // Assert
    assert_eq!(outcome.stop, None);
    assert_eq!(outcome.not_run, 0);
    assert_eq!((outcome.tally.passed(), outcome.tally.total()), (2, 2));
    assert_eq!(results.len(), 2);
    assert_eq!(
        output.last().map(String::as_str),
        Some(
            "SUMMARY spent_usd=1.20312 limit_usd=10.00 unknown_cost_runs=0 lower_bound=false \
             stopped=none not_run=0"
        )
    );

    Ok(())
}

#[tokio::test]
async fn stops_between_sessions_once_the_limit_is_reached_and_keeps_the_results()
-> Result<(), Box<dyn std::error::Error>> {
    // Arrange
    let records = vec![priced(600_000), priced(400_000), priced(1), priced(1)];

    // Act
    let (outcome, results, output) = run_records(limit("1")?, true, records).await?;

    // Assert
    assert_eq!(outcome.stop, Some(SpendStop::LimitReached));
    assert_eq!(outcome.not_run, 2);
    assert_eq!((outcome.tally.passed(), outcome.tally.total()), (2, 2));
    assert_eq!(
        results,
        [priced(600_000).to_string(), priced(400_000).to_string()]
    );
    assert_eq!(
        output
            .iter()
            .filter(|line| line.starts_with("RUN "))
            .count(),
        2
    );
    assert_eq!(
        output.iter().rev().take(2).rev().collect::<Vec<_>>(),
        [
            "SUMMARY provider=muse case=code_search passed=2 total=2",
            "SUMMARY spent_usd=1.00 limit_usd=1.00 unknown_cost_runs=0 lower_bound=false \
             stopped=spend_limit not_run=2",
        ]
    );

    Ok(())
}

#[tokio::test]
async fn stops_after_a_run_without_a_reported_cost() -> Result<(), Box<dyn std::error::Error>> {
    // Arrange: a run that sent requests to a model without prices.
    let unpriced = json!({
        "cost": {
            "api_equivalent_micro_usd": null,
            "charge_micro_usd": null,
            "unreported_requests": 0,
        },
        "passed": false,
        "requests": [{"cost_micro_usd": null}],
        "tokens": {"input": 1_200, "output": 80},
    });
    let records = vec![priced(1_000), unpriced, priced(1_000)];

    // Act
    let (outcome, results, output) = run_records(SpendLimit::parse(None)?, true, records).await?;

    // Assert
    assert_eq!(outcome.stop, Some(SpendStop::UnknownCost));
    assert_eq!(outcome.not_run, 1);
    assert_eq!((outcome.tally.passed(), outcome.tally.total()), (1, 2));
    assert_eq!(results.len(), 2);
    assert!(output.iter().any(|line| line
        == "WARN provider=muse case=code_search reported no cost; it counts as unknown, not \
            zero, and the spend limit starts no further run"));
    assert_eq!(
        output.last().map(String::as_str),
        Some(
            "SUMMARY spent_usd=0.001 limit_usd=10.00 unknown_cost_runs=1 lower_bound=true \
             stopped=unknown_cost not_run=1"
        )
    );

    Ok(())
}

#[tokio::test]
async fn counts_unknown_costs_without_stopping_when_the_limit_is_none()
-> Result<(), Box<dyn std::error::Error>> {
    // Arrange: a run that wrote no summary records no cost at all.
    let records = vec![json!({"passed": false}), priced(20_000_000)];

    // Act
    let (outcome, results, output) = run_records(limit("none")?, true, records).await?;

    // Assert
    assert_eq!(outcome.stop, None);
    assert_eq!(results.len(), 2);
    assert!(output.iter().any(|line| line
        == "WARN provider=muse case=code_search reported no cost; it counts as unknown, not \
            zero, and spent_usd leaves it out"));
    assert_eq!(
        output.last().map(String::as_str),
        Some(
            "SUMMARY spent_usd=20.00 limit_usd=none unknown_cost_runs=1 lower_bound=true \
             stopped=none not_run=0"
        )
    );

    Ok(())
}

#[tokio::test]
async fn counts_a_run_without_model_work_as_free() -> Result<(), Box<dyn std::error::Error>> {
    // Arrange: a summary of a harness run whose provider failed before its
    // first request.
    let idle = json!({
        "cost": {
            "api_equivalent_micro_usd": null,
            "charge_micro_usd": null,
            "unreported_requests": 0,
        },
        "outcome": "failed",
        "passed": false,
        "requests": [],
        "tokens": {"input": 0, "output": 0},
    });

    // Act
    let (outcome, results, output) =
        run_records(SpendLimit::parse(None)?, true, vec![idle.clone(), idle]).await?;

    // Assert
    assert_eq!(outcome.stop, None);
    assert_eq!(results.len(), 2);
    assert!(!output.iter().any(|line| line.starts_with("WARN ")));
    assert_eq!(
        output.last().map(String::as_str),
        Some(
            "SUMMARY spent_usd=0.00 limit_usd=10.00 unknown_cost_runs=0 lower_bound=false \
             stopped=none not_run=0"
        )
    );

    Ok(())
}

#[tokio::test]
async fn counts_a_run_with_any_sign_of_model_work_as_unknown()
-> Result<(), Box<dyn std::error::Error>> {
    // Arrange: each run differs from a harness run without model work in
    // one respect.
    let summary = |outcome: &str, tokens: Value, unreported_requests: u64, requests: Value| {
        json!({
            "cost": {
                "api_equivalent_micro_usd": null,
                "charge_micro_usd": null,
                "unreported_requests": unreported_requests,
            },
            "outcome": outcome,
            "passed": false,
            "requests": requests,
            "tokens": tokens,
        })
    };
    let idle_tokens = json!({"input": 0, "output": 0});
    let idle = summary("failed", idle_tokens.clone(), 0, json!([]));
    let runs = [
        (
            true,
            summary("failed", json!({"input": 5, "output": 0}), 0, json!([])),
        ),
        (
            true,
            summary("failed", json!({"input": 0, "output": 5}), 0, json!([])),
        ),
        (true, summary("failed", idle_tokens.clone(), 1, json!([]))),
        (
            true,
            summary(
                "failed",
                idle_tokens.clone(),
                0,
                json!([{"cost_micro_usd": null}]),
            ),
        ),
        (true, summary("failed", idle_tokens.clone(), 0, Value::Null)),
        // A cut-off harness turn leaves its requests unlisted.
        (true, summary("incomplete", idle_tokens, 0, json!([]))),
        // An agent CLI lists no requests and may report usage only at its
        // end.
        (false, idle),
    ];

    for (reports_requests, record) in runs {
        // Act
        let (outcome, _, _) = run_records(
            SpendLimit::parse(None)?,
            reports_requests,
            vec![record.clone(), priced(1)],
        )
        .await?;

        // Assert
        assert_eq!(outcome.stop, Some(SpendStop::UnknownCost), "{record}");
        assert_eq!(outcome.not_run, 1, "{record}");
    }

    Ok(())
}

#[tokio::test]
async fn gives_each_harness_run_what_is_left_of_the_limit_as_its_cost_cap()
-> Result<(), Box<dyn std::error::Error>> {
    // Arrange: two harness runs around an agent CLI run, under a limit and
    // without one.
    let plan = |records: [Value; 3]| {
        records
            .into_iter()
            .zip([true, false, true])
            .map(|(record, harness)| PlannedRun {
                case: "code_search",
                input: record,
                label: String::new(),
                provider: if harness { "muse" } else { "claude-cli" },
                reports_requests: harness,
                takes_cost_cap: harness,
            })
            .collect::<Vec<_>>()
    };
    let runs = plan([priced(600_000), priced(150_000), priced(50_000)]);

    for (limit, expected) in [
        (limit("1")?, [Some(1_000_000), None, Some(250_000)]),
        (limit("none")?, [None, None, None]),
    ] {
        let mut caps = Vec::new();

        // Act
        let outcome = run_within_limit(
            &runs,
            limit,
            &mut io::sink(),
            &mut io::sink(),
            async |record: &Value, cost_cap| {
                caps.push(cost_cap);

                Ok::<_, io::Error>(record.clone())
            },
        )
        .await?;

        // Assert
        assert_eq!(caps, expected);
        assert_eq!(outcome.stop, None);
    }

    Ok(())
}

#[test]
fn a_cost_cap_becomes_the_dollar_amount_agentty_run_reads() {
    // Arrange, Act, Assert
    assert_eq!(
        cost_cap_arguments(Some(250_000)),
        ["--max-cost-usd", "0.25"]
    );
    assert_eq!(
        cost_cap_arguments(Some(1_000_001)),
        ["--max-cost-usd", "1.000001"]
    );
    assert_eq!(cost_cap_arguments(None), Vec::<String>::new());
}

#[tokio::test]
async fn a_run_stopped_at_its_cost_cap_starts_no_further_run()
-> Result<(), Box<dyn std::error::Error>> {
    // Arrange: one run stopped at its cap after model work, and one whose
    // cap refused its first request, before it did any.
    let capped = json!({
        "cost": {"api_equivalent_micro_usd": null, "charge_micro_usd": 400_000},
        "outcome": "cost_cap",
        "passed": false,
    });
    let refused = json!({
        "cost": {
            "api_equivalent_micro_usd": null,
            "charge_micro_usd": null,
            "unreported_requests": 0,
        },
        "outcome": "cost_cap",
        "passed": false,
        "requests": [],
        "tokens": {"input": 0, "output": 0},
    });

    for (record, spent) in [(capped, "0.40"), (refused, "0.00")] {
        // Act
        let (outcome, results, output) =
            run_records(limit("1")?, true, vec![record, priced(1)]).await?;

        // Assert
        assert_eq!(outcome.stop, Some(SpendStop::LimitReached));
        assert_eq!(outcome.not_run, 1);
        assert_eq!(results.len(), 1);
        assert!(!output.iter().any(|line| line.starts_with("WARN ")));
        assert_eq!(
            output.last().map(String::as_str),
            Some(
                format!(
                    "SUMMARY spent_usd={spent} limit_usd=1.00 unknown_cost_runs=0 \
                     lower_bound=false stopped=spend_limit not_run=1"
                )
                .as_str()
            )
        );
    }

    Ok(())
}

#[tokio::test]
async fn counts_subscription_prices_and_lower_bounds() -> Result<(), Box<dyn std::error::Error>> {
    // Arrange
    let subscription = json!({
        "cost": {"api_equivalent_micro_usd": 2_000_000, "charge_micro_usd": null},
        "passed": true,
    });
    let incomplete = json!({
        "cost": {
            "api_equivalent_micro_usd": null,
            "charge_micro_usd": 500_000,
            "incomplete": true,
        },
        "passed": true,
    });

    // Act
    let (outcome, _, output) = run_records(
        limit("2.5")?,
        true,
        vec![subscription, incomplete, priced(1)],
    )
    .await?;

    // Assert
    assert_eq!(outcome.stop, Some(SpendStop::LimitReached));
    assert_eq!(
        output.last().map(String::as_str),
        Some(
            "SUMMARY spent_usd=2.50 limit_usd=2.50 unknown_cost_runs=0 lower_bound=true \
             stopped=spend_limit not_run=1"
        )
    );

    Ok(())
}

/// A run's label ends its `RUN` line, and an empty one adds nothing.
#[tokio::test]
async fn run_line_ends_with_the_planned_label() -> Result<(), Box<dyn std::error::Error>> {
    // Arrange
    let runs = ["", " delegation=same"].map(|label| PlannedRun {
        case: "code_search",
        input: priced(1),
        label: label.to_string(),
        provider: "muse",
        reports_requests: true,
        takes_cost_cap: true,
    });
    let mut output = Vec::new();

    // Act
    run_within_limit(
        &runs,
        limit("none")?,
        &mut Vec::new(),
        &mut output,
        async |record: &Value, _| Ok::<_, io::Error>(record.clone()),
    )
    .await?;

    // Assert
    let output = String::from_utf8(output)?;
    let lines = output
        .lines()
        .filter(|line| line.starts_with("RUN "))
        .collect::<Vec<_>>();
    assert_eq!(
        lines,
        [
            "RUN provider=muse case=code_search",
            "RUN provider=muse case=code_search delegation=same",
        ]
    );

    Ok(())
}
