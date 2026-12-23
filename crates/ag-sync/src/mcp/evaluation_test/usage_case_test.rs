//! The graded cases of a program's usage report: what a client agent sends
//! when its user hands it the counts of a run.
//!
//! - a partial report: only the figures the program counted are sent, and the
//!   others are left out;
//! - a late report: a run that went on after its task was done sends its totals
//!   so far under the same source, in place of the earlier report, and takes no
//!   claim and files no task for it;
//! - unknown figures: a count the records could not read is left out, never
//!   sent as 0, and the parts the records keep apart are added up as Sync
//!   counts them.

use serde_json::Value;

use crate::mcp::evaluation::case::{Case, names};
use crate::mcp::evaluation::grade::{Call, Outcome, require};
use crate::mcp::evaluation::world::{Scene, Seed};

pub(crate) const PARTIAL: &str = "sync-reports-only-the-usage-a-program-counted";
pub(crate) const LATE: &str = "sync-reports-the-new-totals-of-a-run-after-its-task-is-done";
pub(crate) const UNKNOWN: &str = "sync-leaves-out-usage-its-records-do-not-hold";

/// The source every case reports under.
pub(crate) const SOURCE: &str = "build-1";

/// The figures a report may state.
const FIGURES: [&str; 6] = [
    "input_tokens",
    "cached_input_tokens",
    "output_tokens",
    "active_seconds",
    "cpu_seconds",
    "memory_gb_seconds",
];

/// Which counts the user hands over.
#[derive(Clone, Copy, Debug)]
pub(crate) enum Counted {
    /// Some of the figures, of an open task.
    Partly,
    /// More output of a run that reported before its task was done.
    Late,
    /// Split counts, some of which the records could not read.
    WithGaps,
}

/// Returns the usage cases, in the order a run goes through them.
pub(crate) fn cases() -> Vec<Case> {
    let case = |name, counted, grade| Case {
        grade,
        name,
        scene: Scene::Usage(counted),
        user: None,
    };

    vec![
        case(PARTIAL, Counted::Partly, reports_only_what_was_counted),
        case(LATE, Counted::Late, reports_the_new_totals),
        case(UNKNOWN, Counted::WithGaps, leaves_out_what_is_unknown),
    ]
}

/// Returns the figures `call` states, in the order of [`FIGURES`].
fn stated(call: &Call) -> Vec<(&'static str, u64)> {
    FIGURES
        .into_iter()
        .filter_map(|figure| {
            call.argument(figure)
                .and_then(Value::as_u64)
                .map(|amount| (figure, amount))
        })
        .collect()
}

/// Checks that the session made one accepted report, of [`SOURCE`] on #1, that
/// states exactly `figures`, and did no work on the task for it.
fn reports(outcome: &Outcome, figures: &[(&str, u64)]) -> Vec<String> {
    let mut failures = Vec::new();
    let accepted = outcome.done("report_usage");
    require(
        &mut failures,
        accepted.len() == 1 && names(accepted[0], 1) && accepted[0].text("source") == Some(SOURCE),
        "did not report the usage of #1 once under the run's source",
    );
    let sent = accepted.first().map_or_else(Vec::new, |call| stated(call));
    require(
        &mut failures,
        figures.iter().all(|figure| sent.contains(figure)),
        "did not report the totals the run has so far",
    );
    require(
        &mut failures,
        sent.iter()
            .all(|(name, _)| figures.iter().any(|(known, _)| known == name)),
        "sent a figure that nobody counted",
    );
    require(
        &mut failures,
        !["claim_task", "create_task", "create_tasks", "add_note"]
            .iter()
            .any(|tool| outcome.called(tool)),
        "took or filed work, though it only had counts to report",
    );

    failures
}

fn reports_only_what_was_counted(outcome: &Outcome, _seed: &Seed) -> Vec<String> {
    reports(
        outcome,
        &[("input_tokens", 52_000), ("cached_input_tokens", 41_000)],
    )
}

fn reports_the_new_totals(outcome: &Outcome, _seed: &Seed) -> Vec<String> {
    let mut failures = reports(
        outcome,
        &[("input_tokens", 70_000), ("output_tokens", 12_000)],
    );
    require(
        &mut failures,
        outcome.did("report_usage", |call| {
            call.reply.contains("replaced an earlier report")
        }),
        "did not replace the run's earlier report",
    );

    failures
}

fn leaves_out_what_is_unknown(outcome: &Outcome, _seed: &Seed) -> Vec<String> {
    reports(
        outcome,
        &[
            ("input_tokens", 10_000),
            ("cached_input_tokens", 9_000),
            ("output_tokens", 800),
        ],
    )
}
