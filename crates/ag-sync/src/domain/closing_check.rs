//! The closing check: the last task of a milestone with acceptance criteria,
//! which Sync files when no other task under it is open, so that a session
//! compares the criteria with what landed before the milestone closes.
//! [`automatic_closure`](crate::domain::milestone::automatic_closure) decides
//! when one is filed and what its end does to the milestone.
//!
//! A check is an ordinary task. Sync recognizes it by the session label its
//! `task_created` event carries, so no store keeps anything more for it. No
//! caller may label its session so:
//! [`session_label`](crate::domain::claim::session_label) refuses it.

use ag_sync_types::human_input::{Forecast, Kind, Level, When};
use ag_sync_types::model::EventKind;
use ag_sync_types::person_input;

use crate::domain::account::Account;
use crate::domain::event::Event;
use crate::domain::milestone::Milestone;
use crate::domain::task::{Draft, KindChange, Staleness};
use crate::store::NewTask;

/// The label of the session a closing check is filed as, which its
/// `task_created` event carries.
pub const SESSION: &str = "closing check";

/// Returns whether `events` hold the creation of task `number` as the closing
/// check of `milestone`, the one it is in. A check moved to another milestone
/// is an ordinary task there.
pub fn is_check(number: u64, milestone: u64, events: &[Event]) -> bool {
    events.iter().any(|event| {
        event.kind == EventKind::TaskCreated
            && event.task == Some(number)
            && event.milestone == Some(milestone)
            && event.session.as_deref() == Some(SESSION)
    })
}

/// Returns the closing check of `milestone`, created at `now_ms` by `owner`,
/// the project's owner: a task with the milestone's criteria that names no
/// repository, since its work spans whatever the milestone's tasks changed.
pub fn new_task(milestone: &Milestone, owner: Account, now_ms: u64) -> NewTask {
    NewTask {
        body: None,
        claim: None,
        creator: owner,
        depends_on: Vec::new(),
        draft: Draft {
            acceptance_criteria: milestone.acceptance_criteria.clone(),
            brief: brief(milestone.number),
            human_input: Some(forecast(milestone)),
            milestone: milestone.number,
            title: ag_sync_types::closing_check::title(milestone.number),
        },
        follows_up: None,
        guard: None,
        kind: KindChange::default(),
        links: Vec::new(),
        repository: None,
        session: Some(SESSION.to_owned()),
        staleness: Staleness {
            now_ms,
            stale_after_ms: 0,
        },
    }
}

/// Returns the brief of the closing check of milestone `number`.
pub(crate) fn brief(number: u64) -> String {
    format!(
        "Sync filed this check because no other task of M{number} is open. The criteria of this \
         task are the milestone's.\n\n- Compare each criterion with what landed: read the \
         milestone with `get_milestone`, then the merged work itself, not only the summaries of \
         its tasks.\n- When every criterion holds, finish this task with `criteria_met` naming \
         each of them. That closes M{number} as done.\n- For a gap, file the missing tasks under \
         M{number}, make this task depend on them with `edit_task_dependencies`, and release it. \
         It is ready again once they close.\n- Do not edit the criteria of this task or cancel it \
         to get past a gap. If the milestone's criteria are wrong, tell the user."
    )
}

/// Returns the forecast of the closing check of `milestone`: the approval of
/// each criterion that names a person's, due at landing, or none. It is
/// `required`, so that no agent decides it and the finish that closes the
/// milestone waits for the person.
fn forecast(milestone: &Milestone) -> Forecast {
    let numbers: Vec<String> = person_input::naming_a_person(&milestone.acceptance_criteria)
        .iter()
        .map(ToString::to_string)
        .collect();
    if numbers.is_empty() {
        return Forecast::none();
    }

    Forecast {
        kind: Some(Kind::Approval),
        level: Level::Required,
        what: Some(format!(
            "Confirm what M{} achieved, as these of its criteria ask of a person: {}",
            milestone.number,
            numbers.join(", ")
        )),
        topic: None,
        when: Some(When::AtLanding),
    }
}

#[cfg(test)]
#[path = "closing_check_test.rs"]
mod tests;
