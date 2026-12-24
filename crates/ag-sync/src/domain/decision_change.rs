//! A person's answer to a task's question, and what it does when an agent had
//! decided the question: the work follows the change. An open task is finished
//! only once its session says that the work does, and for a done task Sync
//! files a follow-up. The rules of the answer itself live in
//! [`ag_sync_types::decision_change`], which every store shares.
//!
//! The follow-up is ordinary work and no bug, so it is never a
//! [repair](crate::domain::repair). Its `task_created` event carries the label
//! [`SESSION`], which no caller may give its session.

use ag_sync_types::decision_change::{self, Answered, PersonAnswer, PlannedAnswer};
pub use ag_sync_types::decision_change::{DecisionChange, changes};
use ag_sync_types::decision_record::DecisionRecord;
use ag_sync_types::human_input::Forecast;
use ag_sync_types::limit::{BRIEF_MAX_CHARS, TITLE_MAX_CHARS};
use ag_sync_types::model::MemberRole;
use ag_sync_types::repository;

use crate::domain::account::Account;
use crate::domain::refusal::Refusal;
use crate::domain::task::{self, Draft, KindChange, Staleness, Task};
use crate::store::NewTask;

/// The label of the session the follow-up of a changed decision is filed as,
/// which its `task_created` event carries.
pub const SESSION: &str = "changed decision";

/// The label an answer is recorded with when the session that recorded it gave
/// none, so that readers tell it from an answer a page took.
pub const UNLABELED_SESSION: &str = "unlabeled session";

/// The most characters of an earlier answer that a follow-up's brief holds.
const EARLIER_ANSWER_CHARS: usize = 200;

/// The most follow-ups of earlier answers that a brief names, the latest.
const EARLIER_FOLLOW_UPS: usize = 5;

/// What marks a text that a brief holds only in part.
const CUT: &str = "\u{2026} (cut here; get_task shows the whole)";

/// A follow-up of a changed decision that Sync filed earlier.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Filed {
    /// When its `task_created` was recorded, in Unix epoch milliseconds.
    pub at_ms: u64,
    /// Its number.
    pub number: u64,
    /// The `seq` of its `task_created`.
    pub seq: u64,
}

/// Decides a person's `answer` to `task`, whose decisions are `records`, by a
/// member whose GitHub identifier is `member` and whose role in the project is
/// `role`, by [`ag_sync_types::decision_change::plan_answer`]. Only the
/// project's owner and the task's creator change what an agent decided.
///
/// # Errors
///
/// Without a `decision`, refuses as [`task::check_takes_input`] does. Then
/// refuses with [`Refusal::Invalid`] a value outside its limits or a
/// `decision` that the answer cannot change, and with
/// [`Refusal::NotDecisionChanger`] a change by any other member.
pub fn plan(
    task: &Task,
    answer: &PersonAnswer,
    records: &[DecisionRecord],
    (member, role): (u64, MemberRole),
) -> Result<PlannedAnswer, Refusal> {
    if answer.decision.is_none() {
        task::check_takes_input(task)?;
    }
    let asked = Answered {
        decided_seq: task.decided_seq,
        forecast: task.human_input.as_ref(),
        may_change: role == MemberRole::Owner || task.created_by_github_id == Some(member),
        records,
    };

    decision_change::plan_answer(answer, asked).map_err(|refused| match refused {
        decision_change::Refusal::Invalid(message) => Refusal::Invalid(message),
        decision_change::Refusal::NotChanger => Refusal::NotDecisionChanger(task.number),
    })
}

/// Checks that finishing task `number`, whose decisions are `records`, follows
/// what a person changed of the decisions of agents on it: `followed` is
/// whether the finishing session says so.
///
/// # Errors
///
/// Returns [`Refusal::DecisionChanged`] with the changes when the session did
/// not say so, and [`Refusal::Invalid`] naming `work_follows_change` when it
/// did and nothing changed, so that no session confirms by habit.
pub fn check_followed(
    number: u64,
    records: &[DecisionRecord],
    followed: bool,
) -> Result<(), Refusal> {
    let changes = changes(records);

    match (changes.is_empty(), followed) {
        (true, true) => Err(Refusal::invalid(format!(
            "work_follows_change confirms a changed decision, and no person changed what an agent \
             decided on #{number}: leave it out"
        ))),
        (false, false) => Err(Refusal::DecisionChanged { changes, number }),
        _ => Ok(()),
    }
}

/// Returns the change that the person's decision `seq` made last, if `records`,
/// the decisions of its task, say that it changed what an agent decided.
pub fn change_by(records: &[DecisionRecord], seq: u64) -> Option<DecisionChange> {
    changes(records)
        .into_iter()
        .find(|change| change.answer.seq == seq)
}

/// Returns the open follow-ups that Sync filed for the earlier answers of
/// `change`, by number, among `filed`: the number of each open task that
/// follows up the changed one and that [`SESSION`] filed, with the `seq` and
/// the time of its `task_created`. An answer given while the task was open has
/// none. Sync files a follow-up in one step with its answer, so it is the next
/// one after the answer and bears the same time.
pub fn outdated(change: &DecisionChange, filed: &[Filed]) -> Vec<u64> {
    let mut numbers: Vec<u64> = change
        .earlier
        .iter()
        .filter_map(|answer| {
            filed
                .iter()
                .filter(|filed| filed.seq > answer.seq && filed.at_ms == answer.at_ms)
                .min_by_key(|filed| filed.seq)
        })
        .map(|filed| filed.number)
        .collect();
    numbers.sort_unstable();

    numbers
}

/// Returns the task that makes the work of `task`, which is done, follow
/// `change`, filed at `now_ms` by `person`, who changed the decision: in the
/// milestone of `task`, following it up, and in its repository while the
/// project still lists that among `repositories`. Its brief says that the
/// open follow-ups `outdated` of earlier answers are out of date.
pub fn follow_up(
    task: &Task,
    (change, outdated): (&DecisionChange, &[u64]),
    person: Account,
    repositories: &[String],
    now_ms: u64,
) -> NewTask {
    let number = task.number;

    NewTask {
        body: None,
        claim: None,
        creator: person,
        depends_on: Vec::new(),
        draft: Draft {
            acceptance_criteria: vec![format!(
                "What #{number} built follows the new answer in the brief, or the summary says \
                 why it already did"
            )],
            brief: brief(number, change, outdated),
            human_input: Some(Forecast::none()),
            milestone: task.milestone,
            title: cut(
                &format!(
                    "Follow the changed decision on #{number}: {}",
                    change.answer.question
                ),
                TITLE_MAX_CHARS,
                "\u{2026}",
            ),
        },
        follows_up: Some(number),
        guard: None,
        kind: KindChange::default(),
        links: Vec::new(),
        repository: task
            .repository
            .as_deref()
            .and_then(|named| repository::find(repositories, named))
            .cloned(),
        session: Some(SESSION.to_owned()),
        staleness: Staleness {
            now_ms,
            stale_after_ms: 0,
        },
    }
}

/// Returns the body of the `milestone_reopened` event of a milestone that the
/// follow-up of done task `number` opens again.
pub fn reopened_body(number: u64) -> String {
    format!("a person changed what an agent decided on #{number}, whose follow-up is filed here")
}

/// Returns how readers name the person behind `answer`: the session that
/// recorded the words and the account they are the words of, since Sync does
/// not know who said them. An answer that names no session came from a page, or
/// is older than the labels.
pub fn recorded_by(answer: &DecisionRecord) -> String {
    let session = match answer.session.as_deref() {
        Some(UNLABELED_SESSION) => "by a session that gave no label ".to_owned(),
        Some(label) => format!("by session \"{label}\" "),
        None => String::new(),
    };

    format!("{session}as the words of {}", answer.by_login)
}

/// Returns the brief of the follow-up of done task `number` that `change`
/// asks for, which says that the follow-ups `outdated` are out of date. The new
/// answer and the agent's choice are whole; the latest earlier answer and the
/// undo note are cut to what a brief holds.
pub(crate) fn brief(number: u64, change: &DecisionChange, outdated: &[u64]) -> String {
    let DecisionChange {
        answer,
        decided,
        earlier,
    } = change;
    let earlier = earlier.last().map_or_else(String::new, |earlier| {
        format!(
            "**An earlier answer, which the new one replaces:** {}\n\n",
            cut(&earlier.choice, EARLIER_ANSWER_CHARS, CUT)
        )
    });
    let head = format!(
        "A person changed a decision on #{number} after that task was done, so Sync filed this \
         one: its work must follow the new answer.\n\n**Question:** {}\n\n**Old choice, the \
         agent's:** {}\n\n{earlier}**New answer, recorded {}:** {}\n\n",
        answer.question,
        decided.choice,
        recorded_by(answer),
        answer.choice
    );
    let tail = format!(
        "- Read #{number} with `get_task`, its pull request, and what was built on it since.\n- \
         Change the work so that it follows the new answer, and undo what only a replaced one \
         needed.{}",
        outdated_line(outdated)
    );
    let undo = decided.undo.as_ref().map_or_else(String::new, |undo| {
        let intro = "**How the agent said to undo its choice; check that it still holds:** ";
        let around = [head.as_str(), tail.as_str(), intro, "\n\n"]
            .map(|part| part.chars().count())
            .iter()
            .sum();
        let room = BRIEF_MAX_CHARS.saturating_sub(around);

        format!("{intro}{}\n\n", cut(undo, room, CUT))
    });

    format!("{head}{undo}{tail}")
}

/// Returns the line that sends a session to cancel the follow-ups `outdated`
/// of earlier answers, or nothing when there is none.
fn outdated_line(outdated: &[u64]) -> String {
    if outdated.is_empty() {
        return String::new();
    }
    let skipped = outdated.len().saturating_sub(EARLIER_FOLLOW_UPS);
    let named: Vec<String> = outdated
        .iter()
        .skip(skipped)
        .map(|number| format!("#{number}"))
        .collect();

    format!(
        "\n- Sync filed {} for an earlier answer, which is out of date: cancel what is still open \
         and held by no session.",
        named.join(", ")
    )
}

/// Returns `text`, cut to end with `mark` when it is longer than `max`
/// characters.
fn cut(text: &str, max: usize, mark: &str) -> String {
    if text.chars().count() <= max {
        return text.to_owned();
    }
    let kept: String = text
        .chars()
        .take(max.saturating_sub(mark.chars().count()))
        .collect();

    format!("{kept}{mark}")
}

#[cfg(test)]
#[path = "decision_change_test.rs"]
mod tests;
