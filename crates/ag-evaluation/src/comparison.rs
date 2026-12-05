//! Per-case comparison of a candidate run with a baseline run.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

use crate::Record;

/// What a run recorded for one case.
struct Summary {
    fingerprint: Option<String>,
    mean_latency_ms: u64,
    mean_tokens: Option<u64>,
    passed: usize,
    repetitions: usize,
}

impl Summary {
    /// Summarizes the repetitions of one case, which are not empty.
    fn of(records: &[&Record]) -> Self {
        let count = u64::try_from(records.len()).unwrap_or(u64::MAX);
        let latency = records.iter().fold(0_u64, |total, record| {
            total.saturating_add(record.latency_ms)
        });
        let tokens: Vec<u64> = records
            .iter()
            .filter_map(|record| record.tokens())
            .collect();
        let token_count = u64::try_from(tokens.len()).unwrap_or(u64::MAX);

        Self {
            fingerprint: records
                .first()
                .and_then(|record| record.case_fingerprint.clone()),
            mean_latency_ms: latency / count,
            mean_tokens: tokens
                .iter()
                .fold(0_u64, |total, count| total.saturating_add(*count))
                .checked_div(token_count),
            passed: records.iter().filter(|record| record.passed()).count(),
            repetitions: records.len(),
        }
    }

    /// Returns `passed/repetitions (percent%)`.
    fn success(&self) -> String {
        let percent = (self.passed * 100 + self.repetitions / 2) / self.repetitions;

        format!("{}/{} ({percent}%)", self.passed, self.repetitions)
    }

    /// Returns the mean tokens, or `unknown` when no repetition reported
    /// them.
    fn tokens(&self) -> String {
        self.mean_tokens
            .map_or_else(|| "unknown".to_string(), |tokens| tokens.to_string())
    }
}

/// One case of a [`Comparison`].
struct Row {
    after: Summary,
    before: Option<Summary>,
    case: String,
}

impl Row {
    /// Returns `before → after`, or `- → after` for a case the baseline
    /// lacks.
    fn cells(&self, describe: impl Fn(&Summary) -> String) -> String {
        let before = self
            .before
            .as_ref()
            .map_or_else(|| "-".to_string(), &describe);

        format!("{before} → {}", describe(&self.after))
    }

    /// Returns whether the covered instructions `changed`, stayed
    /// `unchanged`, or cannot be told apart because a run recorded no
    /// fingerprint; `-` for a case the baseline lacks.
    fn fingerprint(&self) -> &'static str {
        let Some(before) = &self.before else {
            return "-";
        };

        match (&before.fingerprint, &self.after.fingerprint) {
            (Some(old), Some(new)) if old == new => "unchanged",
            (Some(_), Some(_)) => "changed",
            _ => "unknown",
        }
    }
}

/// How a candidate run compares with a baseline run, case by case. It
/// renders as a Markdown table for a pull request description.
pub struct Comparison {
    baseline: String,
    candidate: String,
    rows: Vec<Row>,
}

/// Compares the `candidate` records with the `baseline` records.
///
/// The table follows the candidate: a run may select a subset of the cases,
/// so a case only the baseline holds is not listed, and a case only the
/// candidate holds shows `-` for its baseline. The header names the
/// provider, model, and effort of each side, so runs on different settings
/// are visible.
#[must_use]
pub fn compare(baseline: &[Record], candidate: &[Record]) -> Comparison {
    let before = group(baseline);

    Comparison {
        baseline: settings(baseline),
        candidate: settings(candidate),
        rows: group(candidate)
            .into_iter()
            .map(|(case, records)| Row {
                after: Summary::of(&records),
                before: before.get(case).map(|records| Summary::of(records)),
                case: case.to_string(),
            })
            .collect(),
    }
}

/// Groups `records` by case name.
fn group(records: &[Record]) -> BTreeMap<&str, Vec<&Record>> {
    let mut groups: BTreeMap<&str, Vec<&Record>> = BTreeMap::new();
    for record in records {
        groups.entry(&record.case).or_default().push(record);
    }

    groups
}

/// Names the distinct provider, model, and effort of `records`.
fn settings(records: &[Record]) -> String {
    let distinct: BTreeSet<String> = records
        .iter()
        .map(|record| format!("{} {} {}", record.provider, record.model, record.effort))
        .collect();

    if distinct.is_empty() {
        return "none".to_string();
    }

    distinct.into_iter().collect::<Vec<_>>().join(", ")
}

impl fmt::Display for Comparison {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        let rows = self
            .rows
            .iter()
            .map(|row| {
                format!(
                    "| {} | {} | {} | {} | {} |\n",
                    row.case,
                    row.cells(Summary::success),
                    row.cells(Summary::tokens),
                    row.cells(|summary| summary.mean_latency_ms.to_string()),
                    row.fingerprint(),
                )
            })
            .collect::<Vec<_>>()
            .concat();

        formatter.write_str(&format!(
            "Baseline: {}. Candidate: {}.\n\n| Case | Success | Mean tokens | Mean latency (ms) | \
             Fingerprint |\n| --- | --- | --- | --- | --- |\n{rows}",
            self.baseline, self.candidate
        ))
    }
}

#[cfg(test)]
#[path = "comparison_test.rs"]
mod tests;
