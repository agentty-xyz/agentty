//! Slow-test reports and a duration ratchet over nextest `JUnit` reports.
//!
//! One slow run does not prove a slow test: a runner that stalls for a few
//! seconds delays whichever tests it was running. With a rerun command, the
//! ratchet therefore fails a test only when it is over the limit twice.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};

use clap::Args;
use serde::Deserialize;

use crate::cargo_environment;
use crate::timing::{self, FileReader, Junit, Reader, TestCase};

/// Exclusive upper bounds, in seconds, of the reported duration bands.
const BANDS: [(f64, &str); 7] = [
    (0.01, "<10ms"),
    (0.05, "10-50ms"),
    (0.1, "50-100ms"),
    (0.5, "100-500ms"),
    (1.0, "0.5-1s"),
    (5.0, "1-5s"),
    (f64::INFINITY, ">=5s"),
];

/// Report input, ranking limits, and the optional duration check.
#[derive(Args)]
pub(crate) struct Options {
    /// Known slow tests allowed over `--max-seconds`, each with a reason.
    #[arg(long, requires = "max_seconds")]
    allowlist: Option<PathBuf>,
    /// Fail when a test missing from the allowlist runs longer than this.
    #[arg(long, value_parser = timing::number)]
    max_seconds: Option<f64>,
    /// Leading test-path module segments that group tests within a binary.
    #[arg(long, default_value_t = 2)]
    module_depth: usize,
    /// Nextest `JUnit` report, such as `target/nextest/ci/junit.xml`.
    report: PathBuf,
    /// Nextest command that runs the unlisted tests over the limit again. A
    /// filterset selecting exactly those tests is appended to it.
    #[arg(last = true, requires_all = ["max_seconds", "rerun_report"])]
    rerun: Vec<String>,
    /// `JUnit` report the rerun command writes.
    #[arg(long, requires = "rerun")]
    rerun_report: Option<PathBuf>,
    /// Entries listed in each ranking.
    #[arg(long, default_value_t = 20)]
    top: usize,
}

/// Prints the slow-test report and fails when an unlisted test is too slow.
pub(crate) fn run(options: &Options) -> Result<(), String> {
    report(
        options,
        &FileReader,
        &ProcessRunner,
        &mut io::stdout().lock(),
    )
}

/// Runs the rerun command so the ratchet can be tested without processes.
#[cfg_attr(test, mockall::automock)]
trait Runner {
    /// Removes the report an earlier rerun left, so it never stands in for
    /// this one, and runs `command` until it succeeds or fails.
    fn rerun(&self, command: &[String], report: &Path) -> Result<(), String>;
}

struct ProcessRunner;

impl Runner for ProcessRunner {
    fn rerun(&self, command: &[String], report: &Path) -> Result<(), String> {
        if let Err(error) = fs::remove_file(report)
            && error.kind() != io::ErrorKind::NotFound
        {
            return Err(format!("{}: {error}", report.display()));
        }
        let (program, arguments) = command.split_first().ok_or("The rerun command is empty")?;
        let status = cargo_environment::command(program)
            .args(arguments)
            .status()
            .map_err(|error| format!("Could not execute {program}: {error}"))?;
        if !status.success() {
            return Err(format!("The rerun command failed with {status}"));
        }

        Ok(())
    }
}

/// A known slow test and why it may exceed the threshold.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct AllowedTest {
    binary: String,
    reason: String,
    test: String,
}

/// Number of tests and their summed duration.
#[derive(Default)]
struct Total {
    seconds: f64,
    tests: usize,
}

impl Total {
    fn add(&mut self, seconds: f64) {
        self.seconds += seconds;
        self.tests += 1;
    }

    fn render(&self) -> String {
        format!("{:>9.3} s  {:>6} tests", self.seconds, self.tests)
    }
}

fn report(
    options: &Options,
    reader: &impl Reader,
    runner: &impl Runner,
    writer: &mut impl Write,
) -> Result<(), String> {
    let junit = read_junit(&options.report, reader)?;
    let mut cases: Vec<&TestCase> = junit.cases.iter().collect();
    cases.sort_by(|left, right| {
        right
            .seconds
            .total_cmp(&left.seconds)
            .then_with(|| (&left.binary, &left.name).cmp(&(&right.binary, &right.name)))
    });
    let mut lines = summary(&cases, junit.seconds, options);
    let Some(max_seconds) = options.max_seconds else {
        return write_lines(&lines, writer);
    };
    let allowlist = match &options.allowlist {
        Some(path) => parse_allowlist(&reader.read(path)?)
            .map_err(|error| format!("{}: {error}", path.display()))?,
        None => Vec::new(),
    };
    let offenders = check(&cases, &allowlist, max_seconds, &mut lines);
    write_lines(&lines, writer)?;
    let mut offending: Vec<String> = offenders.iter().map(|case| describe(case)).collect();
    if let Some(path) = &options.rerun_report
        && !offenders.is_empty()
    {
        let mut command = options.rerun.clone();
        command.extend(["-E".into(), filterset(&offenders)]);
        runner.rerun(&command, path).map_err(|error| {
            format!(
                "Could not time the tests over the threshold again: {error}\n{}",
                offending.join("\n")
            )
        })?;
        let rerun = read_junit(path, reader)?;
        let mut outcomes = vec!["\nRun again alone:".into()];
        offending = confirm(&offenders, &rerun.cases, max_seconds, &mut outcomes);
        write_lines(&outcomes, writer)?;
    }
    if offending.is_empty() {
        return Ok(());
    }

    Err(format!(
        "{} tests exceed the slow-test threshold and are not allowlisted:\n{}\nSpeed them up, or \
         add each to the allowlist with a reason.",
        offending.len(),
        offending.join("\n")
    ))
}

fn read_junit(path: &Path, reader: &impl Reader) -> Result<Junit, String> {
    timing::parse_junit(&reader.read(path)?).map_err(|error| format!("{}: {error}", path.display()))
}

fn write_lines(lines: &[String], writer: &mut impl Write) -> Result<(), String> {
    writeln!(writer, "{}", lines.join("\n"))
        .and_then(|()| writer.flush())
        .map_err(|error| error.to_string())
}

fn summary(cases: &[&TestCase], suite_seconds: f64, options: &Options) -> Vec<String> {
    let mut binaries: BTreeMap<&str, Total> = BTreeMap::new();
    let mut modules: BTreeMap<(&str, String), Total> = BTreeMap::new();
    let mut bands: [Total; BANDS.len()] = Default::default();
    for case in cases {
        binaries.entry(&case.binary).or_default().add(case.seconds);
        modules
            .entry((&case.binary, module(&case.name, options.module_depth)))
            .or_default()
            .add(case.seconds);
        let band = BANDS
            .iter()
            .position(|(bound, _)| case.seconds < *bound)
            .unwrap_or(BANDS.len() - 1);
        bands[band].add(case.seconds);
    }
    let summed: f64 = cases.iter().map(|case| case.seconds).sum();
    let mut lines = vec![format!(
        "{} tests: {summed:.3} s summed test time, {suite_seconds:.3} s suite time",
        cases.len()
    )];
    lines.push(format!(
        "\nSlowest tests (top {} of {}):",
        options.top,
        cases.len()
    ));
    lines.extend(cases.iter().take(options.top).map(|case| describe(case)));
    lines.push(format!(
        "\nBinaries by summed time (top {} of {}):",
        options.top,
        binaries.len()
    ));
    lines.extend(
        ranked(binaries)
            .into_iter()
            .take(options.top)
            .map(|(binary, total)| format!("{}  {binary}", total.render())),
    );
    lines.push(format!(
        "\nModules at depth {} by summed time (top {} of {}):",
        options.module_depth,
        options.top,
        modules.len()
    ));
    lines.extend(
        ranked(modules)
            .into_iter()
            .take(options.top)
            .map(|((binary, module), total)| format!("{}  {binary}  {module}", total.render())),
    );
    lines.push("\nDuration bands:".into());
    lines.extend(
        BANDS
            .iter()
            .zip(&bands)
            .map(|((_, label), total)| format!("{}  {label}", total.render())),
    );

    lines
}

fn describe(case: &TestCase) -> String {
    format!("{:>9.3} s  {}  {}", case.seconds, case.binary, case.name)
}

/// Returns the first `depth` module segments of a test path, excluding the
/// test function itself.
fn module(name: &str, depth: usize) -> String {
    let segments: Vec<&str> = name.split("::").collect();
    let modules = &segments[..segments.len() - 1];
    let kept = &modules[..modules.len().min(depth)];
    if kept.is_empty() {
        return "(root)".into();
    }

    kept.join("::")
}

/// Orders groups by summed time, slowest first, then by key.
fn ranked<K: Ord>(groups: BTreeMap<K, Total>) -> Vec<(K, Total)> {
    let mut groups: Vec<_> = groups.into_iter().collect();
    groups.sort_by(|(left_key, left), (right_key, right)| {
        right
            .seconds
            .total_cmp(&left.seconds)
            .then_with(|| left_key.cmp(right_key))
    });

    groups
}

fn parse_allowlist(text: &str) -> Result<Vec<AllowedTest>, String> {
    let entries: Vec<AllowedTest> =
        serde_yaml_ng::from_str(text).map_err(|error| format!("Invalid allowlist: {error}"))?;
    let mut seen = BTreeSet::new();
    for entry in &entries {
        let id = format!("{}  {}", entry.binary, entry.test);
        if [&entry.binary, &entry.test, &entry.reason]
            .iter()
            .any(|field| field.trim().is_empty())
        {
            return Err(format!(
                "Allowlist entry `{id}` needs a binary, test, and reason"
            ));
        }
        if !seen.insert(id.clone()) {
            return Err(format!("Duplicate allowlist entry `{id}`"));
        }
    }

    Ok(entries)
}

/// Appends the threshold summary and stale-entry warnings, and returns each
/// unlisted test over the threshold.
fn check<'cases>(
    cases: &[&'cases TestCase],
    allowlist: &[AllowedTest],
    max_seconds: f64,
    lines: &mut Vec<String>,
) -> Vec<&'cases TestCase> {
    let allowed: BTreeSet<(&str, &str)> = allowlist
        .iter()
        .map(|entry| (entry.binary.as_str(), entry.test.as_str()))
        .collect();
    let over: Vec<&TestCase> = cases
        .iter()
        .copied()
        .filter(|case| case.seconds > max_seconds)
        .collect();
    let offenders: Vec<&TestCase> = over
        .iter()
        .copied()
        .filter(|case| !allowed.contains(&(case.binary.as_str(), case.name.as_str())))
        .collect();
    lines.push(format!(
        "\nThreshold {max_seconds} s: {} over, {} allowlisted, {} new",
        over.len(),
        over.len() - offenders.len(),
        offenders.len()
    ));
    for entry in allowlist {
        let id = format!("{}  {}", entry.binary, entry.test);
        match cases
            .iter()
            .find(|case| case.binary == entry.binary && case.name == entry.test)
        {
            None => lines.push(format!(
                "warning: allowlisted test not in report; remove it if it is gone: {id}"
            )),
            Some(case) if case.seconds <= max_seconds => lines.push(format!(
                "warning: allowlisted test took {:.3} s, within {max_seconds} s; remove it once \
                 it stays fast: {id}",
                case.seconds
            )),
            Some(_) => {}
        }
    }

    offenders
}

/// Returns the nextest filterset that selects exactly `cases`.
fn filterset(cases: &[&TestCase]) -> String {
    cases
        .iter()
        .map(|case| format!("(binary_id(={}) and test(={}))", case.binary, case.name))
        .collect::<Vec<_>>()
        .join(" or ")
}

/// Appends how long each offender took when it ran again, and returns those
/// that were over the threshold again or did not run.
fn confirm(
    offenders: &[&TestCase],
    rerun: &[TestCase],
    max_seconds: f64,
    lines: &mut Vec<String>,
) -> Vec<String> {
    let mut confirmed = Vec::new();
    for case in offenders {
        let again = rerun
            .iter()
            .find(|again| again.binary == case.binary && again.name == case.name);
        let outcome = match again {
            Some(again) if again.seconds <= max_seconds => {
                lines.push(format!(
                    "{}, after {:.3} s in the suite: slow runner, not counted",
                    describe(again),
                    case.seconds
                ));

                continue;
            }
            Some(again) => format!(
                "{}, after {:.3} s in the suite: slow twice",
                describe(again),
                case.seconds
            ),
            None => format!("{}: missing from the second run", describe(case)),
        };
        lines.push(outcome.clone());
        confirmed.push(outcome);
    }

    confirmed
}

#[cfg(test)]
#[path = "slow_test_test.rs"]
mod tests;
