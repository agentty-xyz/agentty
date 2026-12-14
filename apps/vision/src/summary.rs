//! What a run says about how it ended: one line for the log or a GitHub
//! Actions annotation, and a Markdown section for the job's step summary.
//!
//! None of it carries what the review read or wrote: only the outcome, the
//! review's address, and the run's figures, its model turns, its tool calls
//! by tool, and its cost.

use std::fmt::Write as _;

use ag_vision::report::{ContextScope, NOTHING_SENT, Notice, Outcome};

use crate::review::{Ended, Figures, NAME};

/// The head of the figures table.
const FIGURES_HEADER: &str = "| Model turns | Tool calls | Cost |\n| --- | --- | --- |\n";

/// Returns the outcome as one line for the log.
pub(crate) fn line(ended: &Ended, notice: Option<&Notice>) -> String {
    let (title, summary) = describe(ended, notice);

    format!("{NAME}: {title}. {summary}")
}

/// Returns the outcome as a GitHub Actions workflow command: an error for a
/// failure, a notice otherwise.
pub(crate) fn annotation(ended: &Ended, notice: Option<&Notice>) -> String {
    let (title, summary) = describe(ended, notice);
    let level = if ended.succeeded() { "notice" } else { "error" };

    format!(
        "::{level} title={NAME}::{}",
        escape(&format!("{title}. {summary}"))
    )
}

/// Returns the step summary's section: the title, what happened, the
/// review's address, and the run's figures.
pub(crate) fn step_summary(ended: &Ended, notice: Option<&Notice>) -> String {
    let (title, summary) = describe(ended, notice);
    let mut section = format!("## {NAME}: {title}\n\n{summary}\n");
    if let Ended::Submitted { review, .. } | Ended::AlreadyReviewed(review) = ended {
        let _ = write!(section, "\n[The review]({})\n", review.url);
    }
    let figures = match ended {
        Ended::Submitted { figures, .. } | Ended::Printed { figures, .. } => Some(figures),
        Ended::Failed { figures, .. } => figures.as_ref(),
        Ended::AlreadyReviewed(_) | Ended::Moved | Ended::Skipped(_) | Ended::Ignored { .. } => {
            None
        }
    };
    if let Some(figures) = figures {
        section.push('\n');
        section.push_str(&figures_table(figures));
    }

    section
}

/// Returns the outcome's title and the sentences that say what happened,
/// ending with `notice` when a model read the pull request.
fn describe(ended: &Ended, notice: Option<&Notice>) -> (&'static str, String) {
    let reported = |outcome: Outcome| (outcome.title(), outcome.summary(NAME, notice));
    match ended {
        Ended::Submitted { .. } => reported(Outcome::Submitted {
            scope: ContextScope::Repository,
        }),
        Ended::Skipped(skip) => reported(Outcome::Skipped(*skip)),
        Ended::Failed { failure, .. } => reported(Outcome::Failed(*failure)),
        Ended::Printed { .. } => (
            "Review printed",
            format!("{NAME} printed its review and posted nothing."),
        ),
        Ended::AlreadyReviewed(_) => (
            "Review already posted",
            format!("{NAME} already reviewed this head commit. {NOTHING_SENT}"),
        ),
        Ended::Moved => (
            "Review skipped",
            format!(
                "{NAME} reviews only the commit the job checked out, and the pull request has a \
                 newer head commit. {NOTHING_SENT}"
            ),
        ),
        Ended::Ignored { action } => (
            "Review not requested",
            format!("{NAME} does not review the event action {action}. {NOTHING_SENT}"),
        ),
    }
}

/// Returns the figures as a Markdown table.
fn figures_table(figures: &Figures) -> String {
    let calls: u64 = figures.tool_calls.values().sum();
    let mut tool_calls = calls.to_string();
    for (index, (tool, count)) in figures.tool_calls.iter().enumerate() {
        let separator = if index == 0 { ": " } else { ", " };
        let _ = write!(tool_calls, "{separator}`{tool}` {count}");
    }
    let cost = match figures.cost_micro_usd {
        Some(micro_usd) => format!("${}.{:06}", micro_usd / 1_000_000, micro_usd % 1_000_000),
        None => "not priced".to_owned(),
    };

    let turns = figures.model_turns;

    format!("{FIGURES_HEADER}| {turns} | {tool_calls} | {cost} |\n")
}

/// Returns `message` escaped as a workflow command's message.
fn escape(message: &str) -> String {
    message
        .replace('%', "%25")
        .replace('\r', "%0D")
        .replace('\n', "%0A")
}

#[cfg(test)]
#[path = "summary_test.rs"]
mod tests;
