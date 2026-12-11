//! The rules of a task's dependencies, which Sync's stores and a front end's
//! in-memory adapter both decide by: whether a change of what a task depends
//! on is allowed and what it changes, and whether an added dependency would
//! close a cycle. A milestone's dependencies follow the same rules one level
//! up, worded for milestones by [`Subject::Milestone`].

use std::collections::{BTreeMap, BTreeSet, HashMap, VecDeque};

use crate::limit::DEPENDENCIES_MAX;

/// Tasks between a cycle's two ends that its refusal names; the rest are
/// counted.
const CYCLE_TASKS_NAMED: usize = 3;

/// What the numbers of a change name: tasks, or milestones, which the
/// refusals' text names as `#12` or `M2`.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Subject {
    /// A task's dependencies, on tasks.
    Task,
    /// A milestone's dependencies, on milestones.
    Milestone,
}

impl Subject {
    /// Returns how the text names `number`: `#12` or `M2`.
    pub fn tag(self, number: u64) -> String {
        match self {
            Self::Task => format!("#{number}"),
            Self::Milestone => format!("M{number}"),
        }
    }

    /// Returns the noun of one: `task` or `milestone`.
    pub fn noun(self) -> &'static str {
        match self {
            Self::Task => "task",
            Self::Milestone => "milestone",
        }
    }
}

/// What a task is stored as, as the rules read it.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Status {
    /// Neither done nor canceled.
    Open,
    /// Finished: a dependency on it is met.
    Done,
    /// Abandoned on purpose: a dependency on it is broken.
    Canceled,
}

/// One dependency: `task` can land only after `depends_on` is done.
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub struct Edge {
    /// The task that must be done first.
    pub depends_on: u64,
    /// The dependent.
    pub task: u64,
}

/// What an allowed change does to a task's dependencies. Every list is in
/// ascending order and holds a number once.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct Change {
    /// Numbers the task now depends on that it did not before.
    pub added: Vec<u64>,
    /// The numbers of [`Change::added`] whose task is open: the only added
    /// dependencies whose edge can close a cycle, which [`closes_cycle`]
    /// decides.
    pub added_open: Vec<u64>,
    /// Numbers the task no longer depends on.
    pub removed: Vec<u64>,
}

impl Change {
    /// Returns whether the change leaves the task as it was, so it appends
    /// nothing.
    pub fn is_empty(&self) -> bool {
        self.added.is_empty() && self.removed.is_empty()
    }
}

/// Why a change is refused whole.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Refused {
    /// The task is done or canceled, so its dependencies no longer change.
    TaskClosed,
    /// A value is outside the rules; its message names the field.
    Invalid(Invalid),
}

/// A change's value that the rules refuse.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Invalid {
    /// `add`, or `remove`, names more than
    /// [`DEPENDENCIES_MAX`](crate::limit::DEPENDENCIES_MAX) numbers.
    TooManyNamed(&'static str),
    /// `add` and `remove` both name the number.
    InBoth(u64),
    /// `add` names the task itself.
    Itself(u64),
    /// `add` names a number that is no task of the project.
    Unknown(u64),
    /// `add` names a canceled task.
    Canceled(u64),
    /// The task would depend on this many tasks, more than
    /// [`DEPENDENCIES_MAX`](crate::limit::DEPENDENCIES_MAX).
    TooManyDependencies(usize),
}

impl Invalid {
    /// Returns the refusal's text, which names the field first.
    pub fn message(&self) -> String {
        self.message_for("add")
    }

    /// Returns the refusal's text of a creation, whose dependencies are
    /// named by the field `added` instead of `add`.
    pub fn message_for(&self, added: &str) -> String {
        self.message_of(Subject::Task, added)
    }

    /// Returns the refusal's text of a change of `subject`'s dependencies,
    /// whose added ones are named by the field `added`.
    pub fn message_of(&self, subject: Subject, added: &str) -> String {
        let noun = subject.noun();
        match self {
            Self::TooManyNamed(field) => {
                let field = if *field == "add" { added } else { field };

                format!("{field} must name at most {DEPENDENCIES_MAX} {noun}s")
            }
            Self::InBoth(number) => {
                format!("{added} and remove both name {}", subject.tag(*number))
            }
            Self::Itself(number) => {
                format!("{added} names {}, the {noun} itself", subject.tag(*number))
            }
            Self::Unknown(number) => format!(
                "{added} names {}, which is no {noun} of the project",
                subject.tag(*number)
            ),
            Self::Canceled(number) => format!(
                "{added} names {}, which is canceled: depend on the {noun} that replaces it",
                subject.tag(*number)
            ),
            Self::TooManyDependencies(count) => format!(
                "{added} would make {count} dependencies; a {noun} depends on at most \
                 {DEPENDENCIES_MAX}"
            ),
        }
    }
}

/// An added dependency that would close a cycle: `depends_on` already
/// depends on `task`, through the open tasks of `between`.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Cycle {
    /// The open tasks on the path from `depends_on` to `task`, in order.
    pub between: Vec<u64>,
    /// The added dependency.
    pub depends_on: u64,
    /// The task the change is of.
    pub task: u64,
}

impl Cycle {
    /// Returns the refusal's text. It holds task numbers only, and names
    /// both ends and at most three tasks between them, counting the rest:
    /// "#9 cannot depend on #7: #7 already depends on #9 through #8".
    pub fn text(&self) -> String {
        self.text_of(Subject::Task)
    }

    /// Returns the refusal's text with its numbers named as `subject`'s:
    /// "M4 cannot depend on M2: M2 already depends on M4 through M3".
    pub fn text_of(&self, subject: Subject) -> String {
        let (task, target) = (subject.tag(self.task), subject.tag(self.depends_on));
        let mut text =
            format!("{task} cannot depend on {target}: {target} already depends on {task}");
        if !self.between.is_empty() {
            text.push_str(" through ");
            text.push_str(&Self::between_text(subject, &self.between));
        }

        text
    }

    /// Returns `between` as "#8", "#8 and #10", "#8, #10 and #11", or
    /// "#8, #10, #11 and 40 others", its numbers named as `subject`'s.
    pub(crate) fn between_text(subject: Subject, between: &[u64]) -> String {
        let mut names: Vec<String> = between
            .iter()
            .take(CYCLE_TASKS_NAMED)
            .map(|number| subject.tag(*number))
            .collect();
        match between.len().saturating_sub(CYCLE_TASKS_NAMED) {
            0 => {}
            1 => names.push("1 other".to_owned()),
            others => names.push(format!("{others} others")),
        }

        match names.split_last() {
            Some((last, head)) if !head.is_empty() => format!("{} and {last}", head.join(", ")),
            _ => names.concat(),
        }
    }
}

/// Decides a change of `task`'s dependencies, which are `current`, from the
/// numbers it adds and removes; `status` answers what a number of the
/// project is stored as, or `None` for one that names no task. Every rule
/// of a change but the cycle, which [`closes_cycle`] decides once the
/// store has read the open edges:
///
/// 1. `add` and `remove` each name at most
///    [`DEPENDENCIES_MAX`](crate::limit::DEPENDENCIES_MAX) numbers. Duplicates
///    inside each collapse; a number in both is refused.
/// 1. The task must be open.
/// 1. `remove` takes any number and ignores one the task does not depend on.
///    Removes apply first.
/// 1. `add` ignores a number the task already depends on, and refuses the
///    task's own number, one that names no task, and a canceled task's.
/// 1. The task depends on at most
///    [`DEPENDENCIES_MAX`](crate::limit::DEPENDENCIES_MAX) tasks after the
///    change.
///
/// A change that leaves the task as it was answers an empty [`Change`].
///
/// # Errors
///
/// Returns the first rule the change breaks; nothing of it applies.
pub fn plan(
    task: u64,
    task_status: Status,
    current: &[u64],
    add: &[u64],
    remove: &[u64],
    status: impl Fn(u64) -> Option<Status>,
) -> Result<Change, Refused> {
    for (field, numbers) in [("add", add), ("remove", remove)] {
        if numbers.len() > DEPENDENCIES_MAX {
            return Err(Refused::Invalid(Invalid::TooManyNamed(field)));
        }
    }
    let add: BTreeSet<u64> = add.iter().copied().collect();
    let remove: BTreeSet<u64> = remove.iter().copied().collect();
    if let Some(number) = add.intersection(&remove).next() {
        return Err(Refused::Invalid(Invalid::InBoth(*number)));
    }
    if task_status != Status::Open {
        return Err(Refused::TaskClosed);
    }

    let mut dependencies: BTreeSet<u64> = current.iter().copied().collect();
    let removed: Vec<u64> = remove
        .into_iter()
        .filter(|number| dependencies.remove(number))
        .collect();
    let (added, added_open) =
        add_all(task, &mut dependencies, add, status).map_err(Refused::Invalid)?;

    Ok(Change {
        added,
        added_open,
        removed,
    })
}

/// Decides the dependencies of the task about to be created as `task`,
/// which `depends_on` names: the rules of an added dependency, for a task
/// that depends on none yet, and not the cycle, which a task that does not
/// exist yet cannot close. Returns the numbers it depends on, ascending.
///
/// # Errors
///
/// Returns the first rule `depends_on` breaks, named as `add`, which a
/// caller words for its own field with [`Invalid::message_for`].
pub fn plan_new(
    task: u64,
    depends_on: &[u64],
    status: impl Fn(u64) -> Option<Status>,
) -> Result<Vec<u64>, Invalid> {
    if depends_on.len() > DEPENDENCIES_MAX {
        return Err(Invalid::TooManyNamed("add"));
    }
    let add: BTreeSet<u64> = depends_on.iter().copied().collect();

    add_all(task, &mut BTreeSet::new(), add, status).map(|(added, _)| added)
}

/// A task of a `create_tasks` call whose dependencies are refused.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct CallRefused {
    /// The refusal's text, which names the field.
    pub message: String,
    /// The task's position in the call, counted from 1.
    pub position: usize,
}

/// Decides the dependencies of the tasks of one `create_tasks` call, the
/// first of which is created as `first`. Each of `planned` is a task's
/// `depends_on`, numbers of tasks that exist before the call, decided by
/// [`plan_new`] where `status` answers for them, and its `depends_on_new`,
/// positions counted from 1 of earlier tasks of the call, so a call holds
/// no cycle. Returns each task's dependencies, ascending.
///
/// # Errors
///
/// Returns the first task, with its position, for any rule `depends_on`
/// breaks, for a position that is not an earlier task of the call, and for
/// more than [`DEPENDENCIES_MAX`] together.
pub fn plan_call(
    first: u64,
    planned: &[(&[u64], &[u64])],
    status: impl Fn(u64) -> Option<Status>,
) -> Result<Vec<Vec<u64>>, CallRefused> {
    let existing = |number: u64| (number < first).then(|| status(number)).flatten();
    planned
        .iter()
        .zip(1_u64..)
        .map(|((depends_on, depends_on_new), position)| {
            let at = usize::try_from(position).unwrap_or(usize::MAX);
            let refused = |message: String| CallRefused {
                message,
                position: at,
            };
            let number = first + position - 1;
            let mut all: BTreeSet<u64> = plan_new(number, depends_on, existing)
                .map_err(|invalid| refused(invalid.message_for("depends_on")))?
                .into_iter()
                .collect();
            for earlier in depends_on_new.iter().copied() {
                if earlier == 0 || earlier >= position {
                    return Err(refused(format!(
                        "depends_on_new names @{earlier}, which is no earlier task of this call"
                    )));
                }
                all.insert(first + earlier - 1);
            }
            if all.len() > DEPENDENCIES_MAX {
                return Err(refused(format!(
                    "depends_on and depends_on_new name {} tasks; a task depends on at most \
                     {DEPENDENCIES_MAX}",
                    all.len()
                )));
            }

            Ok(all.into_iter().collect())
        })
        .collect()
}

/// Adds each of `add` that `dependencies` lacks, ascending, and returns
/// the numbers added and those of them whose task is open.
fn add_all(
    task: u64,
    dependencies: &mut BTreeSet<u64>,
    add: BTreeSet<u64>,
    status: impl Fn(u64) -> Option<Status>,
) -> Result<(Vec<u64>, Vec<u64>), Invalid> {
    let mut added = Vec::new();
    let mut added_open = Vec::new();
    for number in add {
        if dependencies.contains(&number) {
            continue;
        }
        if number == task {
            return Err(Invalid::Itself(number));
        }
        match status(number) {
            None => return Err(Invalid::Unknown(number)),
            Some(Status::Canceled) => return Err(Invalid::Canceled(number)),
            Some(Status::Open) => added_open.push(number),
            Some(Status::Done) => {}
        }
        dependencies.insert(number);
        added.push(number);
    }
    if dependencies.len() > DEPENDENCIES_MAX {
        return Err(Invalid::TooManyDependencies(dependencies.len()));
    }

    Ok((added, added_open))
}

/// Returns the first of `targets`, in ascending order, that already depends
/// on `task` through open tasks, with the shortest such path, or `None`
/// when no added dependency closes a cycle.
///
/// `edges` are the dependencies the store read, and `is_open` answers
/// whether a task is open. Only an edge whose dependent is open is
/// followed, so a path through a closed task is no cycle, and the search
/// visits each task once, so it ends on edges that already hold a cycle.
pub fn closes_cycle(
    task: u64,
    targets: &[u64],
    edges: &[Edge],
    is_open: impl Fn(u64) -> bool,
) -> Option<Cycle> {
    let mut dependencies: BTreeMap<u64, BTreeSet<u64>> = BTreeMap::new();
    for edge in edges.iter().filter(|edge| is_open(edge.task)) {
        dependencies
            .entry(edge.task)
            .or_default()
            .insert(edge.depends_on);
    }
    let targets: BTreeSet<u64> = targets.iter().copied().collect();
    let mut visited: BTreeSet<u64> = BTreeSet::new();
    let mut parents: HashMap<u64, u64> = HashMap::new();
    for target in targets {
        if !visited.insert(target) {
            continue;
        }
        let mut queue = VecDeque::from([target]);
        while let Some(at) = queue.pop_front() {
            for &next in dependencies.get(&at).into_iter().flatten() {
                if next == task {
                    return Some(Cycle {
                        between: path_between(target, at, &parents),
                        depends_on: target,
                        task,
                    });
                }
                if visited.insert(next) {
                    parents.insert(next, at);
                    queue.push_back(next);
                }
            }
        }
    }

    None
}

/// Returns the tasks from the one after `target` to `last`, in order, by
/// following `parents` back from `last`.
fn path_between(target: u64, last: u64, parents: &HashMap<u64, u64>) -> Vec<u64> {
    let mut between = Vec::new();
    let mut at = last;
    while at != target {
        between.push(at);
        at = parents.get(&at).copied().unwrap_or(target);
    }
    between.reverse();

    between
}

#[cfg(test)]
#[path = "dependency_test.rs"]
mod tests;
