//! A task's or milestone's acceptance criteria: the short list of plain
//! sentences that says what must be true for the work to count as done,
//! which both of Sync's stores and its readers keep by
//! the same rules.

use crate::limit::{ACCEPTANCE_CRITERIA_MAX, ACCEPTANCE_CRITERION_MAX_CHARS};
use crate::model::{MilestoneStatus, TaskKind};
use crate::text;

/// A list of acceptance criteria, each cleaned as one line, in order.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct Criteria(Vec<String>);

impl Criteria {
    /// Returns the list of `criteria`, each cleaned as a one-line value. An
    /// empty list is the list of no criteria.
    ///
    /// # Errors
    ///
    /// Returns the refusal's text, which names `acceptance_criteria`, for
    /// more than [`ACCEPTANCE_CRITERIA_MAX`] criteria, a criterion that is
    /// empty or longer than [`ACCEPTANCE_CRITERION_MAX_CHARS`] once cleaned,
    /// and a criterion that repeats an earlier one, counted from 1.
    pub fn new(criteria: &[String]) -> Result<Self, String> {
        if criteria.len() > ACCEPTANCE_CRITERIA_MAX {
            return Err(format!(
                "acceptance_criteria must list at most {ACCEPTANCE_CRITERIA_MAX} criteria"
            ));
        }
        let mut cleaned: Vec<String> = Vec::with_capacity(criteria.len());
        for (criterion, position) in criteria.iter().zip(1..) {
            let criterion = text::line(criterion);
            let length = criterion.chars().count();
            if length == 0 || length > ACCEPTANCE_CRITERION_MAX_CHARS {
                return Err(format!(
                    "acceptance_criteria: criterion {position} must be 1 to \
                     {ACCEPTANCE_CRITERION_MAX_CHARS} characters"
                ));
            }
            if let Some(earlier) = cleaned.iter().position(|other| *other == criterion) {
                return Err(format!(
                    "acceptance_criteria: criterion {position} repeats criterion {}",
                    earlier + 1
                ));
            }
            cleaned.push(criterion);
        }

        Ok(Self(cleaned))
    }

    /// Returns the criteria in order.
    #[must_use]
    pub fn into_vec(self) -> Vec<String> {
        self.0
    }
}

/// Checks that a task of `kind` created over MCP lists acceptance
/// `criteria`: a task or a bug names at least one, and a checkpoint, a research
/// task, or a review may name none. The list's own rules are
/// [`Criteria::new`]'s, and a research task's refusal of criteria is
/// [`research::check_filing`](crate::research::check_filing)'s.
///
/// # Errors
///
/// Returns the refusal's text, which names `acceptance_criteria`, for a task
/// or a bug with none.
pub fn require(kind: TaskKind, criteria: &[String]) -> Result<(), String> {
    if matches!(
        kind,
        TaskKind::Checkpoint | TaskKind::Research | TaskKind::Review
    ) || !criteria.is_empty()
    {
        return Ok(());
    }

    Err(
        "acceptance_criteria must list 1 to 10 criteria for a task or bug: what must be true for \
         it to count as done"
            .to_owned(),
    )
}

/// The work whose criteria a finish or a close confirms.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Work {
    /// The task with this number, named `#12`.
    Task(u64),
    /// The closing check with this number, named `#12`: the task whose
    /// criteria are its milestone's.
    ClosingCheck(u64),
    /// The milestone with this number, named `M3`.
    Milestone(u64),
}

impl Work {
    /// Returns how the work is named: `#12` or `M3`.
    fn name(self) -> String {
        match self {
            Self::Task(number) | Self::ClosingCheck(number) => format!("#{number}"),
            Self::Milestone(number) => format!("M{number}"),
        }
    }

    /// Returns what a session may do about a criterion it cannot meet.
    fn way_out(self) -> &'static str {
        match self {
            Self::Task(_) => {
                "Finish the work, correct the criteria with edit_task if what done means changed, \
                 or release the task."
            }
            Self::ClosingCheck(_) => {
                "File the missing work as tasks in its milestone, make this task depend on them \
                 with edit_task_dependencies, and release it: it is ready again once they close. \
                 Do not edit its criteria or cancel it to get past the gap; if the milestone's \
                 criteria are wrong, tell the user."
            }
            Self::Milestone(_) => {
                "Finish the work, correct the criteria with edit_milestone if what done means \
                 changed, or leave the milestone open."
            }
        }
    }
}

/// Decides whether finishing or closing `work`, whose acceptance criteria
/// are `criteria`, confirms them, given the `criteria_met` the caller named.
///
/// `None` confirms nothing and never refuses. `Some(numbers)` must name each
/// criterion `1` to `n` exactly once, and confirms them when `criteria`
/// holds at least one; an empty list for no criteria confirms nothing and
/// passes.
///
/// # Errors
///
/// Returns the refusal's text, which names `criteria_met`, for a number
/// named for work that has no criteria, a number outside `1` to `n` or named
/// twice, and each number that is missing, quoting its criterion.
pub fn confirm(
    work: Work,
    criteria: &[String],
    criteria_met: Option<&[u64]>,
) -> Result<bool, String> {
    let Some(met) = criteria_met else {
        return Ok(false);
    };
    let name = work.name();
    if criteria.is_empty() {
        return if met.is_empty() {
            Ok(false)
        } else {
            Err(format!(
                "criteria_met must be empty: {name} has no acceptance criteria"
            ))
        };
    }
    let mut named = vec![false; criteria.len()];
    for number in met {
        let slot = usize::try_from(*number)
            .ok()
            .and_then(|number| number.checked_sub(1))
            .and_then(|index| named.get_mut(index))
            .ok_or_else(|| {
                format!(
                    "criteria_met: {number} is not one of the {} acceptance criteria of {name}",
                    criteria.len()
                )
            })?;
        if std::mem::replace(slot, true) {
            return Err(format!("criteria_met: {number} is named twice"));
        }
    }
    let lacking: Vec<String> = named
        .iter()
        .zip(criteria)
        .zip(1..)
        .filter(|((named, _), _)| !**named)
        .map(|((_, criterion), number): ((_, &String), u64)| format!("{number} (\"{criterion}\")"))
        .collect();
    if lacking.is_empty() {
        return Ok(true);
    }

    let verb = match work {
        Work::Task(_) | Work::ClosingCheck(_) => "finished",
        Work::Milestone(_) => "done",
    };
    Err(format!(
        "{name} is {verb} only once every acceptance criterion is met: criteria_met lacks {}. {}",
        lacking.join(", "),
        work.way_out()
    ))
}

/// Decides whether closing milestone `number` as `status` confirms its
/// `criteria`: [`confirm`] for `done`, and for `canceled` nothing, which
/// takes no `criteria_met`. An open `status` closes nothing and confirms
/// nothing.
///
/// # Errors
///
/// Returns the refusal's text, which names `criteria_met`, as [`confirm`]
/// does, and for any `criteria_met` given with `canceled`.
pub fn confirm_closure(
    number: u64,
    status: MilestoneStatus,
    criteria: &[String],
    criteria_met: Option<&[u64]>,
) -> Result<bool, String> {
    match status {
        MilestoneStatus::Done => confirm(Work::Milestone(number), criteria, criteria_met),
        MilestoneStatus::Canceled if criteria_met.is_some() => {
            Err("criteria_met applies only to a milestone closed as done".to_owned())
        }
        MilestoneStatus::Canceled | MilestoneStatus::Open => Ok(false),
    }
}

#[cfg(test)]
#[path = "acceptance_test.rs"]
mod tests;
