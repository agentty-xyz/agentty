//! What a closed pull request does to a task that links it: whether Sync
//! finishes the task by itself, leaves a note on it, or does nothing.
//!
//! A finished task never reopens and nobody has checked its criteria then, so
//! Sync finishes one only when nothing about it still asks for a person, and
//! leaves a note in every other case.

use ag_sync_types::decision_change::changes;
use ag_sync_types::decision_record::DecisionRecord;
use ag_sync_types::human_input::{Kind, Level, answers_forecast};
use ag_sync_types::model::{EventKind, TaskKind, TaskLink};
use ag_sync_types::{link, person_input, repository};

use crate::clock::rfc3339;
use crate::domain::account::Account;
use crate::domain::event::Event;
use crate::domain::project::ProjectId;
use crate::domain::task::{Finish, Hold, Task, TaskStatus};

/// How the summary of every task that a merge finished starts.
const FINISHED_START: &str = "Automatically finished: ";

/// What stands between the pull request and the time in the text of a merge.
const MERGED_AT: &str = " merged at ";

/// A GitHub pull request that closed, merged or not, as its host reports it.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ClosedPullRequest {
    /// When GitHub closed it, in Unix epoch milliseconds.
    pub closed_at_ms: u64,
    /// Whether its base is the repository's default branch.
    pub into_default_branch: bool,
    /// Whether it merged, rather than closed without merging.
    pub merged: bool,
    /// Its number within the repository.
    pub number: u64,
    /// The repository it was opened in, as `owner/name`. Only names are
    /// compared, so an event that spells a renamed repository's new name does
    /// not reach a task whose link or repository keeps the old one.
    pub repository: String,
}

/// What a closed pull request does to a task.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Outcome {
    /// Finish the task with its linked pull request as the result, its
    /// criteria unconfirmed.
    Finish(Finish),
    /// Leave this note on the task, which changes nothing else.
    Note(String),
    /// Change nothing.
    Nothing,
}

/// An open task that links a closed pull request.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct LinkedTask {
    /// The task's number.
    pub number: u64,
    /// The project the task belongs to.
    pub project: ProjectId,
}

/// What a store did to a task that links a closed pull request.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Applied {
    /// It finished the task.
    Finished,
    /// It left a note on the task.
    Noted,
    /// It changed nothing.
    Unchanged,
}

/// How many tasks a closed pull request finished, left a note on, and left
/// alone, of those that link it.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct AppliedCounts {
    /// Tasks it finished.
    pub finished: u64,
    /// Tasks it left a note on.
    pub noted: u64,
    /// Tasks it changed nothing of.
    pub unchanged: u64,
}

impl AppliedCounts {
    /// Counts one task that `applied` tells of.
    pub fn count(&mut self, applied: Applied) {
        let counted = match applied {
            Applied::Finished => &mut self.finished,
            Applied::Noted => &mut self.noted,
            Applied::Unchanged => &mut self.unchanged,
        };
        *counted += 1;
    }
}

impl ClosedPullRequest {
    /// Decides what the pull request does to `task`, whose links are `links`,
    /// whose events so far are `events`, and whose recorded decisions are
    /// `decisions`.
    ///
    /// A closed task, one that does not link the pull request, and one that
    /// already carries the same note or a note of this merge are left alone.
    /// A merge finishes the task unless a rule stops it, and then the note
    /// names the first one that does. A close without merging only notes.
    pub fn decide(
        &self,
        task: &Task,
        links: &[TaskLink],
        events: &[Event],
        decisions: &[DecisionRecord],
    ) -> Outcome {
        let Some(linked) = links.iter().find(|link| self.is_at(&link.target)) else {
            return Outcome::Nothing;
        };
        if task.status != TaskStatus::Open || self.noted_merge(events) {
            return Outcome::Nothing;
        }
        if !self.merged {
            return note_once(
                format!(
                    "Automatically noted: {} closed at {} without merging. The task stays open.",
                    self.url(),
                    rfc3339(self.closed_at_ms)
                ),
                events,
            );
        }
        if let Some(reason) = self.obstacle(task, decisions) {
            return Outcome::Note(format!(
                "{}{}. The task stays open: {reason}.",
                self.merged_note_start(),
                rfc3339(self.closed_at_ms)
            ));
        }

        Outcome::Finish(Finish {
            nothing_needed: false,
            criteria_met: None,
            outcome: None,
            review: None,
            result_url: Some(linked.target.clone()),
            summary: self.summary(task),
            work_follows_change: false,
        })
    }

    /// Returns whether a project that lists `repositories` lists the pull
    /// request's: no other project's tasks are reached.
    pub fn is_of(&self, repositories: &[String]) -> bool {
        repository::find(repositories, &self.repository).is_some()
    }

    /// Returns whether `target` is the pull request's address.
    pub fn is_at(&self, target: &str) -> bool {
        link::github_pull_request(target)
            .is_some_and(|pull_request| pull_request.is(&self.repository, self.number))
    }

    /// Returns the pull request's own address, which every body names, so
    /// that a repeated event gives the same text however the task links it.
    fn url(&self) -> String {
        address(&self.repository, self.number)
    }

    /// Returns how every note of this merge starts, up to its time.
    fn merged_note_start(&self) -> String {
        merged_note_start(&self.repository, self.number)
    }

    /// Returns whether `events` hold a note of this merge, whatever its
    /// reason.
    fn noted_merge(&self, events: &[Event]) -> bool {
        let start = self.merged_note_start();

        notes(events).any(|note| starts_with(note, &start))
    }

    /// Returns the first reason why the merge may not finish `task`, if any.
    /// A task waiting on another one is no reason, as finishing one by hand
    /// is not refused for it either.
    fn obstacle(&self, task: &Task, decisions: &[DecisionRecord]) -> Option<String> {
        if !self.into_default_branch {
            return Some("the pull request merged into a branch other than the default one".into());
        }
        if !task
            .repository
            .as_deref()
            .is_some_and(|named| repository::same(named, &self.repository))
        {
            return Some("it does not name the pull request's repository as its own".into());
        }
        if task.blocked.is_some() {
            return Some("it is blocked".into());
        }
        if !changes(decisions).is_empty() {
            return Some(
                "a person changed what an agent decided on it, and only a session can say that \
                 the work follows the change"
                    .into(),
            );
        }
        if !matches!(task.kind, TaskKind::Task | TaskKind::Bug) {
            return Some(format!(
                "a merge alone does not finish a {}",
                task.kind.as_str()
            ));
        }

        criteria_obstacle(&task.acceptance_criteria).or_else(|| forecast_obstacle(task))
    }

    /// Returns the summary the finished `task` keeps.
    fn summary(&self, task: &Task) -> String {
        let finished = format!(
            "{FINISHED_START}{}{MERGED_AT}{}.",
            self.url(),
            rfc3339(self.closed_at_ms)
        );
        if task.acceptance_criteria.is_empty() {
            return finished;
        }

        format!("{finished} No one confirmed the acceptance criteria.")
    }
}

/// Returns the address, as `links` hold it, of the linked pull request that a
/// note Sync left among `events` says merged, if there is one. A note of a
/// pull request the task no longer links counts for nothing, as the task
/// cannot be finished with it, and neither does one that carries a session's
/// label, as Sync's own notes carry none.
pub fn noted_merged<'links>(links: &'links [TaskLink], events: &[Event]) -> Option<&'links str> {
    let linked = link::pull_request(links)?;
    let pull_request = link::github_pull_request(&linked.target)?;
    let start = merged_note_start(&pull_request.repository, pull_request.number);

    events
        .iter()
        .filter(|event| event.session.is_none())
        .filter_map(note)
        .any(|note| starts_with(note, &start))
        .then_some(linked.target.as_str())
}

/// Returns whether Sync finished `task` by itself when the pull request it
/// links merged: its summary starts the way Sync writes it and names the pull
/// request that is its result.
pub fn finished(task: &Task) -> bool {
    let named = task
        .summary
        .as_deref()
        .and_then(|summary| summary.strip_prefix(FINISHED_START))
        .and_then(|rest| rest.split_once(MERGED_AT))
        .and_then(|(address, _)| link::github_pull_request(address));
    let result = task
        .result_url
        .as_deref()
        .and_then(link::github_pull_request);

    task.status == TaskStatus::Done
        && named
            .zip(result)
            .is_some_and(|(named, result)| named.is(&result.repository, result.number))
}

/// Returns the account that a change by a closed pull request is recorded as:
/// the one that holds the task by `hold`, else the project's `owner`. A
/// project keeps only the identifier of its owner, so the owner is named by
/// `login`, that of the latest task there stored with its identifier as the
/// creator's, and by its identifier when there is none; the space in that name
/// keeps it from being read as a login.
pub fn actor(hold: Option<Hold>, owner: u64, login: Option<String>) -> Account {
    hold.map_or_else(
        || Account {
            github_id: owner,
            github_login: login.unwrap_or_else(|| format!("account {owner}")),
        },
        |hold| hold.account,
    )
}

/// Returns why `criteria` keep a merge from finishing their task: the first
/// one that names a person's confirmation or approval. Any other criterion
/// allows it, and stays unconfirmed.
fn criteria_obstacle(criteria: &[String]) -> Option<String> {
    person_input::naming_a_person(criteria)
        .first()
        .map(|number| format!("acceptance criterion {number} needs a person"))
}

/// Returns why the forecast of a person's input keeps a merge from finishing
/// `task`. Access and a manual action do so even when answered, since an
/// answer does not prove that they happened. A decision of an agent that
/// settles the forecast leaves nothing to ask.
fn forecast_obstacle(task: &Task) -> Option<String> {
    let forecast = task
        .human_input
        .as_ref()
        .filter(|forecast| forecast.level != Level::None)?;
    let decided = task.human_input_recorded.is_none() && task.decided_seq.is_some();
    match forecast.kind {
        Some(Kind::Decision | Kind::Approval)
            if decided
                || task
                    .human_input_recorded
                    .as_ref()
                    .is_some_and(|recorded| answers_forecast(recorded, forecast)) =>
        {
            None
        }
        Some(Kind::Access) => {
            Some("it needs access from a person, which an answer does not prove was given".into())
        }
        Some(Kind::ManualAction) => {
            Some("it needs a person's action, which an answer does not prove was done".into())
        }
        _ => Some("the input it needs from a person is not recorded".into()),
    }
}

/// Returns the outcome that leaves `body`, or nothing when `events` hold that
/// note, however it spells the repository's case.
fn note_once(body: String, events: &[Event]) -> Outcome {
    if notes(events).any(|note| note.eq_ignore_ascii_case(&body)) {
        return Outcome::Nothing;
    }

    Outcome::Note(body)
}

/// Returns the text of each note among `events`.
fn notes(events: &[Event]) -> impl Iterator<Item = &str> {
    events.iter().filter_map(note)
}

/// Returns the text of `event` when it is a note.
fn note(event: &Event) -> Option<&str> {
    event
        .body
        .as_deref()
        .filter(|_| event.kind == EventKind::NoteAdded)
}

/// Returns the address of pull request `number` of `repository`.
fn address(repository: &str, number: u64) -> String {
    format!("https://github.com/{repository}/pull/{number}")
}

/// Returns how every note Sync leaves of the merge of pull request `number` of
/// `repository` starts, up to its time.
fn merged_note_start(repository: &str, number: u64) -> String {
    format!(
        "Automatically noted: {}{MERGED_AT}",
        address(repository, number)
    )
}

/// Returns whether `note` starts with `start`, in any case.
fn starts_with(note: &str, start: &str) -> bool {
    note.get(..start.len())
        .is_some_and(|head| head.eq_ignore_ascii_case(start))
}

#[cfg(test)]
#[path = "pull_request_test.rs"]
mod tests;
