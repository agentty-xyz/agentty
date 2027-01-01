//! The brief of a review task: the scope of its lens and the delta, what the
//! project did since the lens's last review, as far as Sync's own records
//! show it. An agent with a checkout reads git, CI, and dependencies itself.

use std::fmt::Write as _;

use ag_sync_types::limit::BRIEF_MAX_CHARS;
use ag_sync_types::model::{EventKind, ResearchOutcome, TaskKind};
use ag_sync_types::review::{Commit, Lens};
use ag_sync_types::text as clean;

use crate::domain::event::Event;
use crate::domain::review::{Requester, Reviewed};
use crate::domain::task::{TaskEntry, TaskStatus};

/// How many tasks, bugs, or milestones a list of the brief names; the rest
/// is counted.
const LISTED: usize = 8;

/// How many characters of a title the brief keeps.
const TITLE_CHARS: usize = 80;

/// How many events after the last review a read takes for the delta; with
/// that many or more, the brief counts none of them and sends the reader to
/// the log.
pub const EVENTS_READ: usize = 500;

/// How many of a project's latest closed tasks a review reads for its delta.
pub const CLOSED_READ: usize = 50;

/// What the delta of a review is read from.
#[derive(Clone, Copy, Debug)]
pub struct Input<'a> {
    /// The member who asked for the review before its time, with the reason,
    /// or none for a review the schedule filed.
    pub asked: Option<&'a Requester>,
    /// The done and canceled tasks closed latest, newest first, at most
    /// [`CLOSED_READ`].
    pub closed: &'a [TaskEntry],
    /// The commit of each repository that the lens's last review read.
    pub commits: &'a [Commit],
    /// The tasks of the lens's earlier findings that are still open,
    /// ascending: what a review that finds one again records as still open
    /// instead of filing it twice.
    pub earlier: &'a [u64],
    /// The events after the lens's last review, oldest first, at most
    /// [`EVENTS_READ`].
    pub events: &'a [Event],
    /// The lens under review.
    pub lens: Lens,
    /// The lens's last finished review, or none before the first.
    pub last: Option<Reviewed>,
    /// The number and title of every milestone.
    pub milestones: &'a [(u64, String)],
    /// Whether the lens's schedule reviews on a large change of the project's
    /// dependencies, which marks a review a member asked for.
    pub on_dependency_change: bool,
    /// Every open task.
    pub open: &'a [TaskEntry],
    /// What the review reads and looks for, the schedule's template.
    pub scope: &'a str,
}

/// Returns the brief of a review of `input.lens`: its scope, the point its
/// delta counts from, and the facts Sync holds about what changed since,
/// within [`BRIEF_MAX_CHARS`].
pub fn brief(input: &Input<'_>) -> String {
    let since_ms = input.last.map_or(0, |last| last.at_ms);
    let since_seq = input.last.map_or(0, |last| last.seq);
    let mut text = format!(
        "Review the project through the {} lens.",
        input.lens.as_str()
    );
    if !input.scope.trim().is_empty() {
        let _ = write!(text, " {}", input.scope.trim());
    }
    text.push_str("\n\n");
    if let Some(asked) = input.asked {
        let _ = writeln!(
            text,
            "Asked for early by {}: {}",
            clean::line(&asked.account.github_login),
            clean::line(&asked.reason)
        );
        if input.on_dependency_change {
            text.push_str("triggered: dependency change\n");
        }
        text.push('\n');
    }
    match input.last {
        Some(last) => {
            let _ = writeln!(
                text,
                "Since the last review of this lens, #{}: `since_seq={since_seq}`. Read the rest \
                 with `list_changes` after={since_seq}.",
                last.task
            );
            commits(&mut text, input.commits);
        }
        None => {
            let _ = writeln!(
                text,
                "No review of this lens finished before: `since_seq=0`, the whole history is in \
                 scope. Read it with `list_changes` after=0."
            );
        }
    }
    text.push_str(
        "Sync's records of what changed follow; read git, CI, and dependency changes from the \
         repositories yourself.\n",
    );
    earlier(&mut text, input);
    closed(&mut text, input, since_ms);
    bugs(&mut text, input, since_ms);
    if input.events.len() < EVENTS_READ {
        decisions(&mut text, input);
        milestones(&mut text, input);
    } else {
        let _ = writeln!(
            text,
            "\nMore than {EVENTS_READ} events happened since: read them with `list_changes` for \
             the standing decisions and milestones that changed."
        );
    }

    limited(&text)
}

/// Appends the commit of each repository that the last review read, from
/// which the reviewer reads what changed; nothing when it named none.
fn commits(text: &mut String, commits: &[Commit]) {
    if commits.is_empty() {
        return;
    }
    text.push_str("It read these commits; start each repository's changes from its own:\n");
    for commit in commits {
        let _ = writeln!(text, "- {} at {}", commit.repository, commit.commit);
    }
}

/// Appends the tasks of the lens's earlier findings that are still open, and
/// how to report one that is found again.
fn earlier(text: &mut String, input: &Input<'_>) {
    if input.earlier.is_empty() {
        let _ = writeln!(text, "\nEarlier findings of this lens still open: none.");

        return;
    }
    let _ = writeln!(
        text,
        "\nEarlier findings of this lens still open: {}.",
        input.earlier.len()
    );
    for number in input.earlier.iter().take(LISTED) {
        let name = input
            .open
            .iter()
            .find(|entry| entry.task.number == *number)
            .map_or_else(String::new, |entry| format!(" {}", title(entry)));
        let _ = writeln!(text, "- #{number}{name}");
    }
    if input.earlier.len() > LISTED {
        let _ = writeln!(
            text,
            "- and {} more: `project_context` and `search_tasks` list them.",
            input.earlier.len() - LISTED
        );
    }
    text.push_str(
        "A finding of yours that one of these already holds is not filed again: report it in \
         `review.findings` as `still_open` with its number, and file only what is new.\n",
    );
}

/// Appends the tasks closed since `since_ms`, and the research tasks among
/// them.
fn closed(text: &mut String, input: &Input<'_>, since_ms: u64) {
    let done: Vec<&TaskEntry> = input
        .closed
        .iter()
        .filter(|entry| {
            entry.task.status == TaskStatus::Done
                && entry
                    .task
                    .closed_at_ms
                    .is_some_and(|closed_at_ms| closed_at_ms > since_ms)
        })
        .collect();
    let more = if input.closed.len() >= CLOSED_READ {
        "at least "
    } else {
        ""
    };
    let _ = writeln!(text, "\nTasks done since: {more}{}.", done.len());
    for entry in done.iter().take(LISTED) {
        let line = match &entry.task.result_url {
            Some(url) => format!(
                "- #{} {} ({})",
                entry.task.number,
                title(entry),
                clean::line(url)
            ),
            None => format!("- #{} {}", entry.task.number, title(entry)),
        };
        let _ = writeln!(text, "{line}");
    }
    let research_tasks: Vec<&&TaskEntry> = done
        .iter()
        .filter(|entry| entry.task.kind == TaskKind::Research)
        .collect();
    if research_tasks.is_empty() {
        return;
    }
    let _ = writeln!(text, "\nResearch finished since:");
    for entry in research_tasks.iter().take(LISTED) {
        let outcome = entry
            .task
            .research_outcome
            .map_or("no outcome", ResearchOutcome::as_str);
        let _ = writeln!(text, "- #{} {}: {outcome}", entry.task.number, title(entry));
    }
}

/// Appends the bugs opened since `since_ms` that are still open.
fn bugs(text: &mut String, input: &Input<'_>, since_ms: u64) {
    let open: Vec<&TaskEntry> = input
        .open
        .iter()
        .filter(|entry| entry.task.kind == TaskKind::Bug)
        .collect();
    let opened: Vec<&&TaskEntry> = open
        .iter()
        .filter(|entry| entry.task.created_at_ms > since_ms)
        .collect();
    let _ = writeln!(
        text,
        "\nBugs opened since and still open: {} of {} open.",
        opened.len(),
        open.len()
    );
    for entry in opened.iter().take(LISTED) {
        let _ = writeln!(text, "- #{} {}", entry.task.number, title(entry));
    }
}

/// Appends how many times a standing decision changed.
fn decisions(text: &mut String, input: &Input<'_>) {
    let changed = input
        .events
        .iter()
        .filter(|event| {
            matches!(
                event.kind,
                EventKind::DecisionSet | EventKind::DecisionRevoked
            )
        })
        .count();
    let _ = writeln!(
        text,
        "\nStanding decisions set or revoked since: {changed}."
    );
}

/// Appends the milestones created, moved, or canceled since.
fn milestones(text: &mut String, input: &Input<'_>) {
    let changes: Vec<(&Event, u64)> = input
        .events
        .iter()
        .filter(|event| {
            matches!(
                event.kind,
                EventKind::MilestoneCreated
                    | EventKind::MilestoneMoved
                    | EventKind::MilestoneCanceled
            )
        })
        .filter_map(|event| event.milestone.map(|number| (event, number)))
        .collect();
    let _ = writeln!(
        text,
        "\nMilestones created, moved, or canceled since: {}.",
        changes.len()
    );
    for (event, number) in changes.iter().take(LISTED) {
        let name = input
            .milestones
            .iter()
            .find(|(found, _)| found == number)
            .map_or_else(String::new, |(_, name)| clean::line(name));
        let _ = writeln!(
            text,
            "- M{number} {}: {}",
            event.kind.as_str(),
            shortened(&name)
        );
    }
}

/// Returns the title of `entry`, shortened.
fn title(entry: &TaskEntry) -> String {
    shortened(&clean::line(&entry.task.title))
}

/// Returns `text` cut to [`TITLE_CHARS`] characters, with an ellipsis when it
/// was longer.
fn shortened(text: &str) -> String {
    cut(text, TITLE_CHARS)
}

/// Returns `text` cut to `limit` characters, the last an ellipsis when it was
/// longer.
fn cut(text: &str, limit: usize) -> String {
    if text.chars().count() <= limit {
        return text.to_owned();
    }
    let mut kept: String = text.chars().take(limit.saturating_sub(1)).collect();
    kept.push('…');

    kept
}

/// Returns `text` within [`BRIEF_MAX_CHARS`].
fn limited(text: &str) -> String {
    cut(text.trim_end(), BRIEF_MAX_CHARS)
}

#[cfg(test)]
#[path = "review_brief_test.rs"]
mod tests;
