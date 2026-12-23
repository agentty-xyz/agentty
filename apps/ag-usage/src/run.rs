//! The catch-up: collects, sends unless it is a dry run, and prints what was
//! reported and what was left out.

use std::collections::BTreeSet;
use std::error::Error;
use std::io::Write;
use std::path::Path;

use ag_sync_types::usage::Figures;

use crate::attribution::Attribution;
use crate::collection::{Collection, LeftOut, add_up};
use crate::config::{Cli, TOKEN_VARIABLE};
use crate::record::Kind;
use crate::sync::{CallError, Sync};

/// The status of a catch-up that did all it should.
const DONE: u8 = 0;
/// The status of a catch-up that failed, in whole or in part.
const FAILED: u8 = 1;
/// The tasks of a run that are listed.
const TASKS_SHOWN: usize = 10;

/// Reports what the runs before `now_ms` used, as `cli` asks, for the member
/// whose `token` it is. It prints the result on `out` and why it stopped on
/// `err`, and returns the exit status.
pub(crate) async fn catch_up(
    cli: Cli,
    token: Option<String>,
    now_ms: u64,
    (out, err): (&mut dyn Write, &mut dyn Write),
) -> u8 {
    match attempt(cli, token, now_ms, out).await {
        Ok(true) => DONE,
        Ok(false) => FAILED,
        Err(error) => {
            let _ = writeln!(err, "ag-usage: {error}");

            FAILED
        }
    }
}

/// Does the work of [`catch_up`], and returns whether every run could be read
/// and every call was taken.
async fn attempt(
    cli: Cli,
    token: Option<String>,
    now_ms: u64,
    out: &mut dyn Write,
) -> Result<bool, Box<dyn Error>> {
    let records = cli.records();
    let since_ms = cli.since_ms(now_ms);
    let sync = if cli.dry_run {
        None
    } else {
        let token = token.ok_or_else(|| format!("set {TOKEN_VARIABLE} to your Sync token"))?;

        Some(Sync::new(
            &cli.server.unwrap_or_default(),
            cli.project.clone(),
            token,
        )?)
    };
    let mut collection = Collection::read(&records, &cli.project, since_ms)
        .map_err(|error| format!("cannot list the records in {}: {error}", records.display()))?;
    let is_sent = if let Some(sync) = &sync {
        send(sync, &mut collection, out).await?
    } else {
        true
    };
    let heading = if sync.is_some() {
        "Reported"
    } else {
        "Dry run, nothing sent. Would report"
    };
    writeln!(
        out,
        "{heading} to {}, from runs active in the last {} days:",
        cli.project, cli.days
    )?;
    print_reports(&collection, out)?;
    if sync.is_none() && !collection.withdrawn.is_empty() {
        writeln!(
            out,
            "Would withdraw up to {} earlier reports, of runs that now name another task or whose \
             responses count for another run.",
            collection.withdrawn.len()
        )?;
    }
    print_left_out(&collection.left_out, out)?;
    for (file, reason) in &collection.unreadable {
        // The folders above the file spell out paths of this machine.
        let name = Path::new(file.file_name().unwrap_or_default());
        writeln!(out, "Not counted, {}: {reason}", name.display())?;
    }

    Ok(is_sent && collection.unreadable.is_empty())
}

/// Sends the withdrawals and the reports of `collection`, and removes from it
/// the reports that Sync did not take. It prints each failure, stops at the
/// first call without an answer, and returns whether every call was taken.
async fn send(
    sync: &Sync,
    collection: &mut Collection,
    out: &mut dyn Write,
) -> Result<bool, Box<dyn Error>> {
    let mut is_sent = true;
    for (task, source) in &collection.withdrawn {
        if let Err(error) = sync.withdraw(*task, source).await {
            is_sent = false;
            writeln!(out, "Not withdrawn, #{task} {source}: {error}")?;
            if matches!(error, CallError::Unanswered(_)) {
                collection.reports.clear();

                return stopped(out);
            }
        }
    }
    let mut taken = Collection::default().reports;
    'tasks: for (task, reports) in std::mem::take(&mut collection.reports) {
        for report in reports {
            let Err(error) = sync.report(task, &report).await else {
                taken.entry(task).or_default().push(report);

                continue;
            };
            is_sent = false;
            writeln!(out, "Not reported, #{task} {}: {error}", report.source)?;
            if matches!(error, CallError::Unanswered(_)) {
                stopped(out)?;

                break 'tasks;
            }
        }
    }
    collection.reports = taken;

    Ok(is_sent)
}

/// Prints that no more calls follow, and returns that not every call was
/// taken.
fn stopped(out: &mut dyn Write) -> Result<bool, Box<dyn Error>> {
    writeln!(
        out,
        "Stopped sending. Run the command again; it repeats every report safely."
    )?;

    Ok(false)
}

/// Prints a line for each reported task, and their total.
fn print_reports(collection: &Collection, out: &mut dyn Write) -> Result<(), Box<dyn Error>> {
    for (task, reports) in &collection.reports {
        let figures = add_up(reports.iter().map(|report| &report.figures));
        let sources = counted(reports.len(), "source");
        writeln!(out, "- #{task}: {sources}, {}", figures_text(&figures))?;
    }
    let all = collection.reports.values().flatten();
    let total = add_up(all.clone().map(|report| &report.figures));
    writeln!(
        out,
        "Total: {}, {}",
        counted(all.count(), "source"),
        figures_text(&total)
    )?;

    Ok(())
}

/// Prints the runs that name several tasks, then the totals by reason and in
/// all.
fn print_left_out(runs: &[LeftOut], out: &mut dyn Write) -> Result<(), Box<dyn Error>> {
    writeln!(out, "Left out, because they belong to no single task:")?;
    for run in runs {
        if let Attribution::Several(tasks) = &run.attribution {
            writeln!(
                out,
                "- A {} that names {}: {}",
                run.kind.as_str(),
                tasks_text(tasks),
                figures_text(&run.figures)
            )?;
        }
    }
    let group = |belongs: fn(&Attribution) -> bool| {
        group_text(runs.iter().filter(|run| belongs(&run.attribution)))
    };
    let several = group(|run| matches!(run, Attribution::Several(_)));
    let elsewhere = group(|run| *run == Attribution::Elsewhere);
    let unnamed = group(|run| *run == Attribution::Unnamed);
    writeln!(out, "Several tasks: {several}")?;
    writeln!(out, "No task: {unnamed}")?;
    writeln!(out, "Another project: {elsewhere}")?;
    writeln!(out, "Total left out: {}", group_text(runs.iter()))?;

    Ok(())
}

/// Returns how many sessions and helpers `runs` are, and what they used.
fn group_text<'runs>(runs: impl Iterator<Item = &'runs LeftOut>) -> String {
    let (sessions, helpers): (Vec<&LeftOut>, Vec<&LeftOut>) =
        runs.partition(|run| run.kind == Kind::Session);
    let figures = add_up(sessions.iter().chain(&helpers).map(|run| &run.figures));

    format!(
        "{}, {}, {}",
        counted(sessions.len(), "session"),
        counted(helpers.len(), "helper"),
        figures_text(&figures)
    )
}

/// Returns the first of `tasks`, and how many more there are.
fn tasks_text(tasks: &BTreeSet<u64>) -> String {
    let shown: Vec<String> = tasks
        .iter()
        .take(TASKS_SHOWN)
        .map(|task| format!("#{task}"))
        .collect();
    let rest = tasks.len() - shown.len();
    let more = if rest == 0 {
        String::new()
    } else {
        format!(" and {rest} more")
    };

    format!("{}{more}", shown.join(", "))
}

/// Returns `figures` by the names Sync gives them.
fn figures_text(figures: &Figures) -> String {
    let known = [
        ("input_tokens", figures.input_tokens),
        ("cached_input_tokens", figures.cached_input_tokens),
        ("output_tokens", figures.output_tokens),
        ("active_seconds", figures.active_seconds),
    ];
    let texts: Vec<String> = known
        .iter()
        .filter_map(|(name, figure)| figure.map(|figure| format!("{name} {figure}")))
        .collect();
    if texts.is_empty() {
        return "nothing counted".to_owned();
    }

    texts.join(", ")
}

/// Returns `count` with `noun`, in the plural unless it is one.
fn counted(count: usize, noun: &str) -> String {
    let plural = if count == 1 { "" } else { "s" };

    format!("{count} {noun}{plural}")
}

#[cfg(test)]
#[path = "run_test.rs"]
mod tests;
