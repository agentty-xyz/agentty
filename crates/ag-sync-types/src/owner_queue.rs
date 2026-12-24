//! The owner queue: which open tasks wait on a person's input and in which
//! order, which Sync decides by.

use std::cmp::{Ordering, Reverse};
use std::collections::{BTreeMap, BTreeSet};

use crate::decision_record::Asked;
use crate::dependency::Edge;
use crate::human_input::{Level, When, gates, needs_person};
use crate::model::{HumanInput, HumanInputRecorded};

/// What a [`Rank`] compares first: whether the question stops no work, then
/// the first task it stops in work order, then how many it stops, most first.
type GateKey = (bool, (u64, u64), Reverse<u64>);

/// The fields of a [`Rank`] in the order they break ties.
type RankKey = (GateKey, u64, Reverse<u64>, u8, u8, u64);

/// Where an open task stands in the owner queue; the smaller, the sooner a
/// person is asked. Its fields compare in the order the queue breaks ties:
/// the gates before the questions that stop no work; the first task a gate
/// stops in work order; the tasks it stops, most first; the effective
/// position of the task's milestone, lowest first; what the task holds up,
/// most first; the level, `required` first; when, before start first; the
/// task's number.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Rank {
    gate: GateKey,
    holds_up: Reverse<u64>,
    level: u8,
    milestone_position: u64,
    number: u64,
    when: u8,
}

impl Rank {
    /// Returns the rank of task `number` of a milestone whose effective
    /// position is `milestone_position`, forecast `forecast`, that `holds_up`
    /// open tasks wait on: `None` when no dependency was read, which orders
    /// the queue by gate, effective position, level, and number alone. `gate`
    /// is what the task's question stops, `None` for a question that stops
    /// no work.
    pub fn of(
        number: u64,
        milestone_position: u64,
        holds_up: Option<u64>,
        forecast: &HumanInput,
        gate: Option<&Gate>,
    ) -> Self {
        let derived = holds_up.is_some();

        Self {
            gate: gate.map_or((true, (0, 0), Reverse(0)), |gate| {
                (false, gate.first, Reverse(gate.blocks))
            }),
            holds_up: Reverse(holds_up.unwrap_or_default()),
            level: match forecast.level {
                Level::Required => 0,
                Level::Certain => 1,
                Level::Likely | Level::None => 2,
            },
            milestone_position,
            number,
            when: match forecast.when.filter(|_| derived) {
                Some(When::BeforeStart) | None => 0,
                Some(When::MidWork) => 1,
                Some(When::AtLanding) => 2,
            },
        }
    }

    /// Returns the fields in the order they break ties.
    fn key(&self) -> RankKey {
        (
            self.gate,
            self.milestone_position,
            self.holds_up,
            self.level,
            self.when,
            self.number,
        )
    }
}

impl Ord for Rank {
    fn cmp(&self, other: &Self) -> Ordering {
        self.key().cmp(&other.key())
    }
}

impl PartialOrd for Rank {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

/// Returns whether an open task whose question is `asked`, and which the
/// decision `decided_seq` settles if one does, is in the owner queue: forecast
/// above `none`, with no recorded input and no decision that settles it, and,
/// where agents decide, one that [`needs_person`] says only a person answers.
/// A decision made while agents decided keeps its task out of the queue after
/// the owner turned that off. A task that is not open is in no queue, which
/// the caller checks.
pub fn queued(asked: Asked<'_>, decided_seq: Option<u64>) -> bool {
    asked.recorded.is_none()
        && decided_seq.is_none()
        && asked.forecast.is_some_and(|forecast| {
            forecast.level != Level::None
                && (!asked.agents_decide
                    || needs_person(forecast.level, forecast.kind, forecast.topic))
        })
}

/// Returns the moment at which an unanswered `required` forecast gates a
/// task, `None` for a task no forecast gates.
pub fn gate_of(
    forecast: Option<&HumanInput>,
    recorded: Option<&HumanInputRecorded>,
) -> Option<When> {
    [When::BeforeStart, When::AtLanding]
        .into_iter()
        .find(|when| gates(forecast, recorded, *when))
}

/// The most tasks a gate's runway may hold for the gate to be low: a person
/// is told of a question when 2 or fewer tasks can still start before it.
pub const LOW_RUNWAY: u64 = 2;

/// A task as the runway reads it.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Candidate {
    /// The moment at which the task's unanswered `required` forecast gates
    /// it, `None` for a task none gates.
    pub gate: Option<When>,
    /// Whether a session holds the task, stale or not.
    pub held: bool,
    /// The task's number.
    pub number: u64,
    /// The effective position of the task's milestone.
    pub position: u64,
    /// Whether the task has a block or a canceled dependency, which stops it
    /// whatever is answered.
    pub stalled: bool,
}

/// A question that stops work, and what it stops.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Gate {
    /// How many open tasks it stops.
    pub blocks: u64,
    /// The first task it stops in work order: the effective position of its
    /// milestone, then its number.
    pub first: (u64, u64),
    /// The number of the task whose forecast is the question.
    pub question: u64,
    /// How many tasks can still start before it, the ones it does not stop.
    pub runway: u64,
    /// Whether it stops the next task in work order: the first task no
    /// session holds that has no block and no canceled dependency.
    pub stops_next: bool,
}

/// What the unanswered questions that stop work leave a project to do.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct Runway {
    /// The questions that stop work, the one that blocks soonest first: by
    /// the first task each stops, then by how many it stops, then by number.
    pub gates: Vec<Gate>,
    /// How many tasks can still start with every gate unanswered.
    pub remaining: u64,
}

impl Runway {
    /// Returns the gate that the forecast of task `question` makes, if it
    /// stops work.
    pub fn gate(&self, question: u64) -> Option<&Gate> {
        self.gates.iter().find(|gate| gate.question == question)
    }
}

/// Returns the runway of `tasks`, the open tasks of a project, with the
/// `edges` between them: a gate stops the open tasks that wait on its task,
/// directly or through others, and its own task too when it gates a start no
/// session has made. A task that no session holds and that nothing else stops
/// can start, whether it is ready or waits only on tasks that no gate stops,
/// since those land first.
pub fn runway(tasks: &[Candidate], edges: &[Edge]) -> Runway {
    let by_number: BTreeMap<u64, &Candidate> =
        tasks.iter().map(|task| (task.number, task)).collect();
    let mut dependents: BTreeMap<u64, Vec<u64>> = BTreeMap::new();
    for edge in edges {
        dependents
            .entry(edge.depends_on)
            .or_default()
            .push(edge.task);
    }
    let available: BTreeSet<u64> = tasks
        .iter()
        .filter(|task| !task.held && !task.stalled)
        .map(|task| task.number)
        .collect();
    let next = available
        .iter()
        .filter_map(|number| by_number.get(number))
        .map(|task| (task.position, task.number))
        .min()
        .map(|(_, number)| number);
    let mut every_gate = BTreeSet::new();
    let mut gates = Vec::new();
    for task in tasks {
        let Some(when) = task.gate else { continue };
        let mut stopped = BTreeSet::new();
        let mut pending = vec![task.number];
        while let Some(number) = pending.pop() {
            for dependent in dependents.get(&number).into_iter().flatten() {
                if by_number.contains_key(dependent) && stopped.insert(*dependent) {
                    pending.push(*dependent);
                }
            }
        }
        if when == When::BeforeStart && !task.held {
            stopped.insert(task.number);
        }
        let Some(first) = stopped
            .iter()
            .filter_map(|number| by_number.get(number))
            .map(|stopped| (stopped.position, stopped.number))
            .min()
        else {
            continue;
        };
        gates.push(Gate {
            blocks: u64::try_from(stopped.len()).unwrap_or(u64::MAX),
            first,
            question: task.number,
            runway: u64::try_from(available.difference(&stopped).count()).unwrap_or(u64::MAX),
            stops_next: next.is_some_and(|number| stopped.contains(&number)),
        });
        every_gate.extend(stopped);
    }
    gates.sort_by_key(|gate| (gate.first, Reverse(gate.blocks), gate.question));

    Runway {
        gates,
        remaining: u64::try_from(available.difference(&every_gate).count()).unwrap_or(u64::MAX),
    }
}

/// Returns the gates of `runway` that are low: those whose runway is at most
/// [`LOW_RUNWAY`], or that stop the next task in work order. Their order is
/// the runway's, the one that blocks soonest first.
pub fn low_runway(runway: &Runway) -> Vec<Gate> {
    runway
        .gates
        .iter()
        .filter(|gate| gate.runway <= LOW_RUNWAY || gate.stops_next)
        .copied()
        .collect()
}

#[cfg(test)]
#[path = "owner_queue_test.rs"]
mod tests;
