//! Spend limit of one benchmark invocation: the runs go in order until the
//! cost of the finished ones reaches the limit, or until one reports no cost
//! or stops at its cost cap while a limit is set, and the rest are not
//! started.
//!
//! A run's cost is read from its record once it finished: `agentty run`
//! reports it only in its JSON summary. A harness run is also given what is
//! left of the limit as its `--max-cost-usd` cap, so the harness stops the
//! session before a model request that would pass it; an agent CLI run
//! reports its cost only when it ends, so it is never stopped for its cost.

use std::fmt;
use std::io::{self, Write};

use serde_json::Value;

use super::summary::Tally;

/// Variable that sets the spend limit in US dollars, or `none` to run
/// without one.
pub(crate) const SPEND_LIMIT_VARIABLE: &str = "AGENTTY_BENCHMARK_SPEND_LIMIT";

/// Spend limit when [`SPEND_LIMIT_VARIABLE`] is unset: $10.
const DEFAULT_LIMIT_MICRO_USD: u64 = 10 * MICRO_USD_PER_USD;
/// Millionths of a US dollar in one dollar.
const MICRO_USD_PER_USD: u64 = 1_000_000;
/// Decimal places of a micro-USD amount written in dollars.
const MICRO_USD_DIGITS: usize = 6;

/// Most a benchmark invocation may spend, in millionths of a US dollar, or
/// no limit.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct SpendLimit {
    micro_usd: Option<u64>,
}

impl SpendLimit {
    /// Reads the limit from the value of [`SPEND_LIMIT_VARIABLE`]: $10 when
    /// unset, no limit for `none` in any case, or a dollar amount above zero
    /// with at most six decimal places, such as `10` or `2.50`. Surrounding
    /// whitespace is ignored.
    ///
    /// # Errors
    /// Returns the reason when `value` is neither `none` nor such an amount.
    pub(crate) fn parse(value: Option<&str>) -> Result<Self, String> {
        let Some(value) = value else {
            return Ok(Self {
                micro_usd: Some(DEFAULT_LIMIT_MICRO_USD),
            });
        };
        let amount = value.trim();
        if amount.eq_ignore_ascii_case("none") {
            return Ok(Self { micro_usd: None });
        }

        Self::micro_usd(amount)
            .filter(|micro_usd| *micro_usd > 0)
            .map(|micro_usd| Self {
                micro_usd: Some(micro_usd),
            })
            .ok_or_else(|| {
                format!(
                    "{SPEND_LIMIT_VARIABLE} must be a dollar amount above 0 with at most six \
                     decimal places, such as `10` or `2.50`, or `none`; got `{value}`"
                )
            })
    }

    /// Reads a dollar amount such as `2.50` in millionths of a dollar.
    fn micro_usd(value: &str) -> Option<u64> {
        let (whole, fraction) = value.split_once('.').unwrap_or((value, ""));
        let is_digits = |text: &str| text.bytes().all(|byte| byte.is_ascii_digit());
        if (whole.is_empty() && fraction.is_empty())
            || !is_digits(whole)
            || !is_digits(fraction)
            || fraction.len() > MICRO_USD_DIGITS
        {
            return None;
        }
        let whole = if whole.is_empty() {
            0
        } else {
            whole.parse::<u64>().ok()?
        };
        let fraction = format!("{fraction:0<MICRO_USD_DIGITS$}")
            .parse::<u64>()
            .ok()?;

        whole.checked_mul(MICRO_USD_PER_USD)?.checked_add(fraction)
    }
}

/// One run the benchmark plans: the provider and case it is tallied under,
/// and the input that starts it.
pub(crate) struct PlannedRun<T> {
    pub(crate) case: &'static str,
    pub(crate) input: T,
    /// What the run's `RUN` line adds after its case, such as its delegation
    /// mode; empty for nothing.
    pub(crate) label: String,
    pub(crate) provider: &'static str,
    /// Whether the run's summary lists every model request it completed,
    /// as a harness run's does; an agent CLI's lists none.
    pub(crate) reports_requests: bool,
    /// Whether the run takes what is left of the limit as its cost cap, as
    /// a harness run does; an agent CLI cannot be stopped for its cost.
    pub(crate) takes_cost_cap: bool,
}

/// What a benchmark invocation ran, and why it stopped early when it did.
pub(crate) struct Outcome {
    /// Planned runs that were not started because the run stopped.
    pub(crate) not_run: usize,
    /// Why the invocation stopped before its last planned run.
    pub(crate) stop: Option<SpendStop>,
    /// Pass counts of the runs that finished.
    pub(crate) tally: Tally,
}

/// Why a benchmark invocation started no further run.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum SpendStop {
    /// The finished runs cost the limit or more, or a run stopped at the
    /// cost cap of what was left.
    LimitReached,
    /// A finished run reported no cost while a limit is set.
    UnknownCost,
}

impl fmt::Display for SpendStop {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(match self {
            Self::LimitReached => "spend_limit",
            Self::UnknownCost => "unknown_cost",
        })
    }
}

/// Runs `runs` in order with `run`, appending each record to `results` and
/// printing it to `output`, until the spend of the finished runs stops the
/// invocation under `limit`. Then prints one `SUMMARY` line for each
/// provider and case and one with the spend, the limit, and why the
/// invocation stopped early, if it did.
///
/// `run` gets each planned run's input and, while a limit is set and the
/// run takes a cost cap, what is left of the limit in micro-USD, which is
/// above zero. A run that stopped at that cap starts no further run.
///
/// A run whose record holds neither a charge nor an API-equivalent price
/// has an unknown cost, never zero, unless it is a harness run whose
/// summary shows it failed, or stopped at its cost cap, before any model
/// work: it is counted, warned about, and, while a limit is set, starts no
/// further run.
///
/// # Errors
/// Returns the error of a run or of writing a record or a line.
pub(crate) async fn run_within_limit<T, E: From<io::Error>>(
    runs: &[PlannedRun<T>],
    limit: SpendLimit,
    results: &mut impl Write,
    output: &mut impl Write,
    mut run: impl AsyncFnMut(&T, Option<u64>) -> Result<Value, E>,
) -> Result<Outcome, E> {
    let mut spend = Spend {
        capped: false,
        limit,
        lower_bound: false,
        spent_micro_usd: 0,
        unknown_runs: 0,
    };
    let mut tally = Tally::default();
    let mut stop = None;
    let mut not_run = 0;

    for (index, planned) in runs.iter().enumerate() {
        stop = spend.stop();
        if stop.is_some() {
            not_run = runs.len() - index;

            break;
        }
        writeln!(
            output,
            "RUN provider={} case={}{}",
            planned.provider, planned.case, planned.label
        )?;
        output.flush()?;
        let cost_cap = spend.remaining().filter(|_| planned.takes_cost_cap);
        let record = run(&planned.input, cost_cap).await?;
        tally.record(planned.provider, planned.case, record["passed"] == true);
        writeln!(results, "{record}")?;
        writeln!(output, "RESULT {record}")?;
        if !spend.record(&record, planned.reports_requests) {
            let effect = if limit.micro_usd.is_some() {
                "the spend limit starts no further run"
            } else {
                "spent_usd leaves it out"
            };
            writeln!(
                output,
                "WARN provider={} case={} reported no cost; it counts as unknown, not zero, and \
                 {effect}",
                planned.provider, planned.case
            )?;
        }
        output.flush()?;
    }
    for line in tally.lines() {
        writeln!(output, "{line}")?;
    }
    writeln!(output, "{}", spend.line(stop, not_run))?;

    Ok(Outcome {
        not_run,
        stop,
        tally,
    })
}

/// Returns the `agentty run` arguments that cap a run's harness model
/// requests at `cost_cap` micro-USD, or none without a cap.
pub(crate) fn cost_cap_arguments(cost_cap: Option<u64>) -> Vec<String> {
    cost_cap.map_or_else(Vec::new, |micro_usd| {
        vec!["--max-cost-usd".to_string(), usd(micro_usd)]
    })
}

/// Cost of the finished runs of one invocation under its limit.
struct Spend {
    /// Whether a finished run stopped at the cost cap it was given.
    capped: bool,
    limit: SpendLimit,
    /// Whether `spent_micro_usd` is a lower bound because a run reported
    /// only part of its usage.
    lower_bound: bool,
    spent_micro_usd: u64,
    /// Finished runs that reported no cost.
    unknown_runs: usize,
}

impl Spend {
    /// Returns why no further run may start, if one may not.
    fn stop(&self) -> Option<SpendStop> {
        let limit = self.limit.micro_usd?;
        if self.unknown_runs > 0 {
            return Some(SpendStop::UnknownCost);
        }

        (self.capped || self.spent_micro_usd >= limit).then_some(SpendStop::LimitReached)
    }

    /// Returns what is left of the limit, or `None` without one.
    fn remaining(&self) -> Option<u64> {
        self.limit
            .micro_usd
            .map(|limit| limit.saturating_sub(self.spent_micro_usd))
    }

    /// Adds the cost in a finished run's `record`: its metered charge plus
    /// the API price of work a subscription paid for, or nothing for a run
    /// whose summary shows it did no model work. Returns `false` when the
    /// record holds neither price for any other run, including one that
    /// wrote no summary, so its cost is unknown.
    ///
    /// `reports_requests` tells whether the summary lists every completed
    /// model request, without which no summary shows that a run did no
    /// model work.
    fn record(&mut self, record: &Value, reports_requests: bool) -> bool {
        self.capped |= record["outcome"] == "cost_cap";
        let cost = &record["cost"];
        let prices = [
            cost["charge_micro_usd"].as_u64(),
            cost["api_equivalent_micro_usd"].as_u64(),
        ];
        if prices.iter().all(Option::is_none)
            && !(reports_requests && Self::did_no_model_work(record))
        {
            self.unknown_runs += 1;

            return false;
        }
        let run_micro_usd = prices.into_iter().flatten().fold(0, u64::saturating_add);
        self.spent_micro_usd = self.spent_micro_usd.saturating_add(run_micro_usd);
        self.lower_bound |= cost["incomplete"] == true;

        true
    }

    /// Returns whether a harness run's `record` holds a summary showing no
    /// model work: a `failed` or `cost_cap` outcome, no input or output
    /// tokens, no request without reported usage, and no listed request,
    /// such as a run whose provider failed before its first request, or
    /// whose cap refused it. A cut-off turn's requests go unlisted, so an
    /// `incomplete` outcome never qualifies.
    fn did_no_model_work(record: &Value) -> bool {
        let tokens = &record["tokens"];

        record["cost"].is_object()
            && matches!(record["outcome"].as_str(), Some("failed" | "cost_cap"))
            && tokens["input"].as_u64() == Some(0)
            && tokens["output"].as_u64() == Some(0)
            && record["cost"]["unreported_requests"].as_u64() == Some(0)
            && record["requests"].as_array().is_some_and(Vec::is_empty)
    }

    /// Returns the `SUMMARY` line of the spend, the limit, and why the
    /// invocation stopped early with how many runs it did not start. The
    /// spend is a lower bound when a run reported only part of its usage or
    /// none of its cost.
    fn line(&self, stop: Option<SpendStop>, not_run: usize) -> String {
        let limit = self.limit.micro_usd.map_or_else(|| "none".to_string(), usd);
        let stopped = stop.map_or_else(|| "none".to_string(), |stop| stop.to_string());

        format!(
            "SUMMARY spent_usd={} limit_usd={limit} unknown_cost_runs={} lower_bound={} \
             stopped={stopped} not_run={not_run}",
            usd(self.spent_micro_usd),
            self.unknown_runs,
            self.lower_bound || self.unknown_runs > 0,
        )
    }
}

/// Writes `micro_usd` in dollars with two to six decimal places, such as
/// `1.20` or `0.00312`, as `--max-cost-usd` reads them.
fn usd(micro_usd: u64) -> String {
    let fraction = format!("{:0MICRO_USD_DIGITS$}", micro_usd % MICRO_USD_PER_USD);
    let fraction = fraction.trim_end_matches('0');

    format!("{}.{fraction:0<2}", micro_usd / MICRO_USD_PER_USD)
}
