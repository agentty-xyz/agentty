//! The rules of a project's roadmap, which Sync's stores and its readers both
//! build their answers by: what an open task waits on, its roadmap state, its
//! wave, what it holds up, the longest chain, the lanes, the cut, and how
//! much of the work can run at once.

use std::cmp::Reverse;
use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};

use crate::claim;
use crate::dependency::{Edge, Status};
use crate::limit::{
    ROADMAP_CHAIN, ROADMAP_CHAIN_TRIES, ROADMAP_LANES, ROADMAP_MOST_WAITED_ON, ROADMAP_OPEN_TASKS,
    ROADMAP_TASKS, ROADMAP_UNFOLDED_TASKS,
};
use crate::milestone::{self, Reach};
use crate::model::{
    Blocked, ChainDependency, ChainStep, DoneWork, Holder, MilestoneStatus, Parallel, Project,
    Roadmap, RoadmapCounts, RoadmapLane, RoadmapScope, RoadmapTask, TaskCounts, TaskKind, TaskLink,
    TaskState, WaitedOn, WaveCounts, WaveWidth,
};

/// What a task is on a roadmap: the first of these that applies.
#[derive(Clone, Copy, Debug, Deserialize, Eq, Hash, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum RoadmapState {
    /// Finished.
    Done,
    /// Abandoned on purpose.
    Canceled,
    /// Open, and blocked or depending on a canceled task.
    Blocked,
    /// Held and quiet for longer than the stale threshold.
    Stale,
    /// Held.
    InProgress,
    /// Unclaimed, and depending on an open task.
    Waiting,
    /// Unclaimed, and every task it depends on is done.
    Ready,
}

impl RoadmapState {
    /// Returns the state's name, as it is serialized.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Done => "done",
            Self::Canceled => "canceled",
            Self::Blocked => "blocked",
            Self::Stale => "stale",
            Self::InProgress => "in_progress",
            Self::Waiting => "waiting",
            Self::Ready => "ready",
        }
    }

    /// Returns the roadmap state of a task in `state` whose dependencies
    /// and milestone leave `unmet`, and which is `blocked` with a reason or
    /// not.
    pub fn of(state: TaskState, unmet: &Unmet, blocked: bool) -> Self {
        match state {
            TaskState::Done => Self::Done,
            TaskState::Canceled => Self::Canceled,
            _ if blocked || !unmet.broken.is_empty() => Self::Blocked,
            TaskState::Stale => Self::Stale,
            TaskState::InProgress => Self::InProgress,
            TaskState::Unclaimed if unmet.waits_on.is_empty() && unmet.milestones.is_empty() => {
                Self::Ready
            }
            TaskState::Unclaimed => Self::Waiting,
        }
    }
}

/// The dependencies of a task that are not done, each list ascending.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct Unmet {
    /// Those on canceled tasks.
    pub broken: Vec<u64>,
    /// The open milestones its milestone depends on, which [`Unmet::of`]
    /// leaves empty for a caller that knows them to fill.
    pub milestones: Vec<u64>,
    /// Those on open tasks.
    pub waits_on: Vec<u64>,
}

impl Unmet {
    /// Returns the unmet ones of `dependencies`, each a task's number with
    /// what that task is stored as.
    pub fn of(dependencies: impl IntoIterator<Item = (u64, Status)>) -> Self {
        let mut unmet = Self::default();
        for (number, status) in dependencies {
            match status {
                Status::Open => unmet.waits_on.push(number),
                Status::Canceled => unmet.broken.push(number),
                Status::Done => {}
            }
        }
        unmet.broken.sort_unstable();
        unmet.waits_on.sort_unstable();

        unmet
    }
}

/// Returns the wave of every task of `open`, by Kahn's algorithm over the
/// `edges` between two of them: the lowest-numbered task with no edge left
/// goes first; its wave is 0 when it has no edge, and otherwise one more
/// than the largest wave among the tasks it depends on. Tasks a cycle
/// leaves over all take the wave after the largest one assigned. It never
/// recurses, so it ends on any edges.
pub fn waves(open: &BTreeSet<u64>, edges: &[Edge]) -> BTreeMap<u64, u64> {
    let mut remaining: BTreeMap<u64, usize> = open.iter().map(|number| (*number, 0)).collect();
    let mut targets: BTreeMap<u64, Vec<u64>> = BTreeMap::new();
    let mut dependents: BTreeMap<u64, Vec<u64>> = BTreeMap::new();
    let between_open = edges
        .iter()
        .filter(|edge| open.contains(&edge.task) && open.contains(&edge.depends_on));
    for edge in between_open {
        *remaining.entry(edge.task).or_default() += 1;
        targets.entry(edge.task).or_default().push(edge.depends_on);
        dependents
            .entry(edge.depends_on)
            .or_default()
            .push(edge.task);
    }
    let mut ready: BTreeSet<u64> = remaining
        .iter()
        .filter(|(_, count)| **count == 0)
        .map(|(number, _)| *number)
        .collect();
    let mut waves: BTreeMap<u64, u64> = BTreeMap::new();
    while let Some(number) = ready.pop_first() {
        let wave = targets
            .get(&number)
            .into_iter()
            .flatten()
            .filter_map(|target| waves.get(target))
            .max()
            .map_or(0, |largest| largest + 1);
        waves.insert(number, wave);
        for dependent in dependents.get(&number).into_iter().flatten() {
            let count = remaining.entry(*dependent).or_default();
            *count = count.saturating_sub(1);
            if *count == 0 {
                ready.insert(*dependent);
            }
        }
    }
    let leftover = waves.values().max().map_or(0, |largest| largest + 1);
    for number in open {
        waves.entry(*number).or_insert(leftover);
    }

    waves
}

/// What a store reads for a project's roadmap, as plain rows, which
/// [`build`] shapes.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RoadmapRead {
    /// How many closed tasks there are under each milestone, as done or
    /// canceled.
    pub closed: Vec<StateCount>,
    /// The dependencies of the open tasks, each with what the task it
    /// depends on is stored as; none under overflow.
    pub dependencies: Vec<ReadDependency>,
    /// The scope's most recently closed done tasks, the most recently closed
    /// first, as many as [`RoadmapLimits::tasks`]; read only when
    /// [`RoadmapRead::shows_done`] says so, and empty otherwise.
    pub done: Vec<DoneTask>,
    /// Every milestone of the project.
    pub milestones: Vec<LaneMilestone>,
    /// The open tasks, or only their counts under overflow.
    pub open: OpenRead,
    /// The project.
    pub project: Project,
}

impl RoadmapRead {
    /// Returns whether a roadmap of `scope` answers done work when `choice`
    /// is what was asked for: when it was asked for, or, when nothing was
    /// asked, when the scope holds at most [`ROADMAP_UNFOLDED_TASKS`] open
    /// and done tasks together. Under overflow no task is answered, so none
    /// is. A store reads [`RoadmapRead::done`] only when it is, and
    /// [`build`] answers it only when it is.
    pub fn shows_done(&self, scope: RoadmapScope, choice: Option<DoneWork>) -> bool {
        let OpenRead::Tasks(open) = &self.open else {
            return false;
        };
        let open = open
            .iter()
            .filter(|task| scope.holds(task.milestone))
            .count();
        let open = u64::try_from(open).unwrap_or(u64::MAX);
        let done: u64 = self
            .closed
            .iter()
            .filter(|counted| counted.state == TaskState::Done && scope.holds(counted.milestone))
            .map(|counted| counted.count)
            .sum();

        match choice {
            Some(DoneWork::Show) => true,
            Some(DoneWork::Fold) => false,
            None => open + done <= u64::try_from(ROADMAP_UNFOLDED_TASKS).unwrap_or(u64::MAX),
        }
    }
}

/// A done task as a store read it, for a roadmap that shows done work.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct DoneTask {
    /// The numbers it depends on, whatever they are stored as, ascending.
    pub depends_on: Vec<u64>,
    /// Whether it is ordinary work or a bug.
    pub kind: TaskKind,
    /// The number of the milestone it is filed under.
    pub milestone: u64,
    /// Counts from 1 inside the project.
    pub number: u64,
    /// The repository it names, if any.
    pub repository: Option<String>,
    /// The task's title, cleaned by the store.
    pub title: String,
}

/// How many tasks under a milestone are in a state.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct StateCount {
    /// How many tasks.
    pub count: u64,
    /// The milestone's number.
    pub milestone: u64,
    /// Their state.
    pub state: TaskState,
}

/// One dependency of an open task, with what its target is stored as.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ReadDependency {
    /// The task that must be done first.
    pub depends_on: u64,
    /// What [`ReadDependency::depends_on`] is stored as.
    pub status: Status,
    /// The open dependent.
    pub task: u64,
}

/// A milestone, as a lane names it and as [`crate::milestone`] orders it.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct LaneMilestone {
    /// The numbers of the milestones it depends on, ascending.
    pub depends_on: Vec<u64>,
    /// Counts from 1 inside the project.
    pub number: u64,
    /// Its rank among the project's milestones, from 1.
    pub position: u64,
    /// Open, done, or canceled.
    pub status: MilestoneStatus,
    /// The milestone's title, cleaned by the store.
    pub title: String,
}

/// A project's open tasks as a store read them.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum OpenRead {
    /// Every open task, when there are at most the limit's.
    Tasks(Vec<OpenTask>),
    /// Their counts by milestone and state, when there are more: the
    /// overflow.
    Counted(Vec<StateCount>),
}

/// An open task as a store read it, without its brief.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct OpenTask {
    /// Why it is blocked and since when, if it is; its reason cleaned by the
    /// store.
    pub blocked: Option<Blocked>,
    /// The session that holds it, if any.
    pub holder: Option<Holder>,
    /// Whether it is ordinary work or a bug.
    pub kind: TaskKind,
    /// Its latest link while a session holds it, cleaned by the store.
    pub link: Option<TaskLink>,
    /// The number of the milestone it is filed under.
    pub milestone: u64,
    /// Counts from 1 inside the project.
    pub number: u64,
    /// The repository it names, if any.
    pub repository: Option<String>,
    /// The task's title, cleaned by the store.
    pub title: String,
}

/// How much a roadmap answers.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct RoadmapLimits {
    /// The milestone lanes.
    pub lanes: usize,
    /// The open tasks a project may have for its dependencies to be read.
    pub open_tasks: usize,
    /// The tasks, outside tasks counted.
    pub tasks: usize,
}

impl RoadmapLimits {
    /// The limits of a served roadmap.
    pub const ANSWER: Self = Self {
        lanes: ROADMAP_LANES,
        open_tasks: ROADMAP_OPEN_TASKS,
        tasks: ROADMAP_TASKS,
    };

    /// Returns whether a project with `open` open tasks is past the limit,
    /// so a store reads only their counts.
    pub fn overflows(&self, open: u64) -> bool {
        open > u64::try_from(self.open_tasks).unwrap_or(u64::MAX)
    }
}

/// When a roadmap was read, and the stale threshold its states are
/// derived at.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ReadTime {
    /// When the store read it.
    pub read_at_ms: u64,
    /// A held task quiet for longer reads as stale, unless its holder marked
    /// the claim held until a later time.
    pub stale_after_ms: u64,
}

impl ReadTime {
    /// Returns the state of an open task that `holder` holds, if any.
    fn state_of(self, holder: Option<&Holder>) -> TaskState {
        match holder {
            None => TaskState::Unclaimed,
            Some(holder)
                if self.read_at_ms
                    >= claim::stale_at_ms(
                        holder.last_activity_at_ms,
                        holder.held_until_ms,
                        self.stale_after_ms,
                    ) =>
            {
                TaskState::Stale
            }
            Some(_) => TaskState::InProgress,
        }
    }
}

/// Returns the roadmap of what `read` holds, for `scope`, within `limits`,
/// with the states derived at `time` and done work answered as `choice`
/// asks. A milestone scope
/// that names no milestone answers its tasks, none.
pub fn build(
    read: RoadmapRead,
    scope: RoadmapScope,
    choice: Option<DoneWork>,
    limits: RoadmapLimits,
    time: ReadTime,
) -> Roadmap {
    let done_shown = read.shows_done(scope, choice);
    let mut tally = Tally::new(scope);
    for closed in &read.closed {
        let state = RoadmapState::of(closed.state, &Unmet::default(), false);
        tally.add(closed.milestone, closed.state, state, None, closed.count);
    }
    let (
        overflow,
        tasks,
        taken,
        (chain, chain_length, chain_passes_checkpoint),
        checkpoints,
        parallel,
    ) = match read.open {
        OpenRead::Counted(counts) => {
            for open in &counts {
                tally.add_state(open.milestone, open.state, open.count);
            }

            (true, Vec::new(), 0, (Vec::new(), 0, false), 0, None)
        }
        OpenRead::Tasks(open) => {
            let edges = edges(&read.dependencies);
            let rows = rows(open, &read.dependencies, &edges, &read.milestones, time);
            for row in rows.values() {
                let stored = time.state_of(row.holder.as_ref());
                tally.add(row.milestone, stored, row.state, row.wave, 1);
            }
            let (mut tasks, taken) = cut(&rows, &tally, limits.tasks);
            if done_shown {
                let left = limits.tasks.saturating_sub(tasks.len());
                tasks.extend(read.done.into_iter().take(left).map(done_row));
            }

            let checkpoints = rows
                .values()
                .filter(|row| row.kind == TaskKind::Checkpoint && tally.in_scope(row.milestone))
                .count();
            let walked = walk(&rows, &tally);
            let chain = chain(&walked);
            let parallel = parallel(&rows, &tally, &walked, chain.1, &edges);

            (
                false,
                tasks,
                taken,
                chain,
                u64::try_from(checkpoints).unwrap_or(u64::MAX),
                Some(parallel),
            )
        }
    };
    let waves = tasks_waves(&tally);
    let (lanes, more_lanes) = tally.lanes(read.milestones, limits.lanes, overflow);
    let scoped = tally.scope;

    Roadmap {
        chain,
        chain_length,
        chain_passes_checkpoint,
        checkpoints,
        counts: (!overflow).then_some(scoped.counts),
        done_shown,
        lanes,
        more_lanes,
        more_tasks: scoped.states.open().saturating_sub(taken),
        overflow,
        parallel,
        project: read.project,
        read_at_ms: time.read_at_ms,
        scope,
        stale_after_ms: time.stale_after_ms,
        states: scoped.states,
        tasks,
        waves,
    }
}

/// Returns the done task `task` as a roadmap answers it: with the
/// dependencies it declared, and neither a wave nor anything it waits on.
fn done_row(task: DoneTask) -> RoadmapTask {
    RoadmapTask {
        against: Vec::new(),
        blocked: None,
        broken: Vec::new(),
        depends_on: task.depends_on,
        holder: None,
        holds_up: 0,
        implied: Vec::new(),
        kind: task.kind,
        link: None,
        milestone: task.milestone,
        number: task.number,
        outside: false,
        repository: task.repository,
        state: RoadmapState::Done,
        title: task.title,
        waits_on: Vec::new(),
        waits_on_milestones: Vec::new(),
        wave: None,
    }
}

/// Returns the edge of each of `dependencies`.
fn edges(dependencies: &[ReadDependency]) -> Vec<Edge> {
    dependencies
        .iter()
        .map(|dependency| Edge {
            depends_on: dependency.depends_on,
            task: dependency.task,
        })
        .collect()
}

/// Returns every open task of `open` as a roadmap answers it, by number,
/// with its dependencies from `dependencies`, whose `edges` set its wave,
/// the open milestones its milestone depends on and the edges that run
/// against them, both by `milestones`, and its roadmap state at `time`.
fn rows(
    open: Vec<OpenTask>,
    dependencies: &[ReadDependency],
    edges: &[Edge],
    milestones: &[LaneMilestone],
    time: ReadTime,
) -> BTreeMap<u64, RoadmapTask> {
    let milestone_of: BTreeMap<u64, u64> = open
        .iter()
        .map(|task| (task.number, task.milestone))
        .collect();
    let waits = milestone::waits_on(milestones);
    let reach = Reach::of(milestones);
    let numbers: BTreeSet<u64> = open.iter().map(|task| task.number).collect();
    let mut by_task: BTreeMap<u64, Vec<(u64, Status)>> = BTreeMap::new();
    for dependency in dependencies {
        by_task
            .entry(dependency.task)
            .or_default()
            .push((dependency.depends_on, dependency.status));
    }
    let waves = waves(&numbers, edges);
    let held_up = holds_up(&numbers, edges, &waves);
    let mut implied_by = implied(&numbers, edges, &waves);

    open.into_iter()
        .map(|task| {
            let declared = by_task.remove(&task.number).unwrap_or_default();
            let unmet = Unmet {
                milestones: waits.get(&task.milestone).cloned().unwrap_or_default(),
                ..Unmet::of(declared.iter().copied())
            };
            let against: Vec<u64> = unmet
                .waits_on
                .iter()
                .copied()
                .filter(|number| {
                    milestone_of
                        .get(number)
                        .is_some_and(|target| reach.against(task.milestone, *target))
                })
                .collect();
            let mut depends_on: Vec<u64> = declared.iter().map(|(number, _)| *number).collect();
            depends_on.sort_unstable();
            let stored = time.state_of(task.holder.as_ref());
            let row = RoadmapTask {
                state: RoadmapState::of(stored, &unmet, task.blocked.is_some()),
                against,
                blocked: task.blocked,
                broken: unmet.broken.clone(),
                depends_on,
                holder: task.holder,
                holds_up: held_up.get(&task.number).copied().unwrap_or_default(),
                implied: implied_by.remove(&task.number).unwrap_or_default(),
                kind: task.kind,
                link: task.link,
                milestone: task.milestone,
                number: task.number,
                outside: false,
                repository: task.repository,
                title: task.title,
                waits_on: unmet.waits_on,
                waits_on_milestones: unmet.milestones,
                wave: waves.get(&task.number).copied(),
            };

            (task.number, row)
        })
        .collect()
}

/// Returns how many open tasks of `open` depend on each of them through the
/// counting `edges`, those whose dependent's wave in `waves` is larger than
/// their task's, directly or through others, each counted once. It fills a
/// bitset per task, from the last wave to the first and then from the
/// highest number, as the union over each dependent of that dependent and
/// its set, so it never recurses and ends on any edges.
pub fn holds_up(
    open: &BTreeSet<u64>,
    edges: &[Edge],
    waves: &BTreeMap<u64, u64>,
) -> BTreeMap<u64, u64> {
    let index: BTreeMap<u64, usize> = open
        .iter()
        .enumerate()
        .map(|(place, number)| (*number, place))
        .collect();
    let wave_of = |number: u64| waves.get(&number).copied().unwrap_or_default();
    let mut dependents: Vec<Vec<usize>> = vec![Vec::new(); open.len()];
    for edge in edges {
        let (Some(task), Some(target)) = (index.get(&edge.task), index.get(&edge.depends_on))
        else {
            continue;
        };
        if wave_of(edge.task) > wave_of(edge.depends_on) {
            dependents[*target].push(*task);
        }
    }
    let mut order: Vec<(u64, u64, usize)> = index
        .iter()
        .map(|(number, place)| (wave_of(*number), *number, *place))
        .collect();
    order.sort_unstable_by(|left, right| right.cmp(left));
    let words = open.len().div_ceil(64);
    let mut sets: Vec<Vec<u64>> = vec![Vec::new(); open.len()];
    for (_, _, place) in order {
        let mut set = vec![0_u64; words];
        for dependent in &dependents[place] {
            set[dependent / 64] |= 1 << (dependent % 64);
            for (word, held) in set.iter_mut().zip(&sets[*dependent]) {
                *word |= held;
            }
        }
        sets[place] = set;
    }

    index
        .iter()
        .map(|(number, place)| {
            let count: u32 = sets[*place].iter().map(|word| word.count_ones()).sum();

            (*number, u64::from(count))
        })
        .collect()
}

/// Returns the implied dependencies of each open task of `open` that has
/// one, ascending: its direct dependencies on open tasks that it already
/// reaches through another of its open dependencies, so they order nothing
/// that path does not. It follows only the counting `edges`, those whose
/// dependent's wave in `waves` is larger than their task's. [`waves`]
/// gives a task in a leftover cycle, and every task that waits on one, the
/// same last wave, so no edge between two of them counts, and no
/// dependency of such a task is implied. It fills a bitset per task of the open
/// tasks it reaches, from the first wave to the last and then from the lowest
/// number, as the union over each task it depends on of that task and its
/// set, so it never recurses and ends on any edges.
pub fn implied(
    open: &BTreeSet<u64>,
    edges: &[Edge],
    waves: &BTreeMap<u64, u64>,
) -> BTreeMap<u64, Vec<u64>> {
    let numbers: Vec<u64> = open.iter().copied().collect();
    let index: BTreeMap<u64, usize> = numbers
        .iter()
        .enumerate()
        .map(|(place, number)| (*number, place))
        .collect();
    let wave_of = |number: u64| waves.get(&number).copied().unwrap_or_default();
    let mut targets: Vec<BTreeSet<usize>> = vec![BTreeSet::new(); open.len()];
    for edge in edges {
        let (Some(task), Some(target)) = (index.get(&edge.task), index.get(&edge.depends_on))
        else {
            continue;
        };
        if wave_of(edge.task) > wave_of(edge.depends_on) {
            targets[*task].insert(*target);
        }
    }
    let mut order: Vec<(u64, u64, usize)> = index
        .iter()
        .map(|(number, place)| (wave_of(*number), *number, *place))
        .collect();
    order.sort_unstable();
    let words = open.len().div_ceil(64);
    let mut sets: Vec<Vec<u64>> = vec![Vec::new(); open.len()];
    let mut implied = BTreeMap::new();
    for (_, number, place) in order {
        let mut through = vec![0_u64; words];
        for target in &targets[place] {
            for (word, reached) in through.iter_mut().zip(&sets[*target]) {
                *word |= reached;
            }
        }
        let found: Vec<u64> = targets[place]
            .iter()
            .filter(|target| through[*target / 64] & (1 << (*target % 64)) != 0)
            .map(|target| numbers[*target])
            .collect();
        if !found.is_empty() {
            implied.insert(number, found);
        }
        for target in &targets[place] {
            through[target / 64] |= 1 << (target % 64);
        }
        sets[place] = through;
    }

    implied
}

/// Returns the steps of the longest chain of the scope's open work among
/// `rows`, the first first, walked back from its last step. Its last step
/// is the lowest-numbered open task of the scope in the scope's largest
/// wave; each earlier step is the lowest-numbered task the step after it
/// waits on whose wave is exactly one less. The walk stops at a task a
/// cycle left over.
fn walk<'rows>(rows: &'rows BTreeMap<u64, RoadmapTask>, tally: &Tally) -> Vec<&'rows RoadmapTask> {
    let last = rows
        .values()
        .filter(|row| tally.in_scope(row.milestone))
        .max_by_key(|row| (row.wave, Reverse(row.number)));
    let Some((last, last_wave)) = last.and_then(|row| Some((row, row.wave?))) else {
        return Vec::new();
    };
    let mut steps = vec![last];
    let (mut step, mut wave) = (last, last_wave);
    while wave > 0 {
        let Some(earlier) = step
            .waits_on
            .iter()
            .filter_map(|number| rows.get(number))
            .find(|row| row.wave == Some(wave - 1))
        else {
            break;
        };
        steps.push(earlier);
        (step, wave) = (earlier, wave - 1);
    }
    steps.reverse();

    steps
}

/// Returns the longest chain whose `walked` steps [`walk`] found: its first
/// [`ROADMAP_CHAIN`] steps but one and its last, how many steps it takes,
/// which is one more than its last step's wave, and whether one of them is
/// a checkpoint.
fn chain(walked: &[&RoadmapTask]) -> (Vec<ChainStep>, u64, bool) {
    let length = walked
        .last()
        .and_then(|row| row.wave)
        .map_or(0, |wave| wave + 1);
    let passes_checkpoint = walked.iter().any(|row| row.kind == TaskKind::Checkpoint);
    let mut steps = walked.to_vec();
    if steps.len() > ROADMAP_CHAIN {
        steps.drain(ROADMAP_CHAIN - 1..steps.len() - 1);
    }
    let chain = steps
        .into_iter()
        .map(|row| ChainStep {
            kind: row.kind,
            milestone: row.milestone,
            number: row.number,
            state: row.state,
            wave: row.wave.unwrap_or_default(),
        })
        .collect();

    (chain, length, passes_checkpoint)
}

/// Returns how much of the scope's open work among `rows` can run at once,
/// and which dependencies between the `walked` steps of its longest chain,
/// `chain_length` steps long, set that length, by deriving the waves of
/// `rows` again over `edges` without each of them, the first
/// [`ROADMAP_CHAIN_TRIES`] only. Like [`waves`], it never recurses, so it
/// ends on any edges.
fn parallel(
    rows: &BTreeMap<u64, RoadmapTask>,
    tally: &Tally,
    walked: &[&RoadmapTask],
    chain_length: u64,
    edges: &[Edge],
) -> Parallel {
    let scoped: Vec<&RoadmapTask> = rows
        .values()
        .filter(|row| tally.in_scope(row.milestone))
        .collect();
    let mut widths: BTreeMap<u64, u64> = BTreeMap::new();
    for wave in scoped.iter().filter_map(|row| row.wave) {
        *widths.entry(wave).or_default() += 1;
    }
    let wave_widths: Vec<WaveWidth> = widths
        .into_iter()
        .map(|(wave, tasks)| WaveWidth { tasks, wave })
        .collect();
    let widest_wave = wave_widths
        .iter()
        .copied()
        .max_by_key(|width| (width.tasks, Reverse(width.wave)));
    let mut most_waited_on: Vec<WaitedOn> = scoped
        .iter()
        .filter(|row| row.holds_up > 0)
        .map(|row| WaitedOn {
            holds_up: row.holds_up,
            number: row.number,
        })
        .collect();
    most_waited_on.sort_by_key(|waited| (Reverse(waited.holds_up), waited.number));
    most_waited_on.truncate(ROADMAP_MOST_WAITED_ON);
    let numbers: BTreeSet<u64> = rows.keys().copied().collect();
    let steps: Vec<Edge> = walked
        .iter()
        .zip(walked.iter().skip(1))
        .map(|(earlier, later)| Edge {
            depends_on: earlier.number,
            task: later.number,
        })
        .collect();
    let mut sets_chain = Vec::new();
    for step in steps.iter().take(ROADMAP_CHAIN_TRIES) {
        let without: Vec<Edge> = edges.iter().copied().filter(|edge| edge != step).collect();
        let waves = waves(&numbers, &without);
        let length_without = scoped
            .iter()
            .filter_map(|row| waves.get(&row.number))
            .max()
            .map_or(0, |largest| largest + 1);
        if length_without < chain_length {
            sets_chain.push(ChainDependency {
                depends_on: step.depends_on,
                length_without,
                task: step.task,
            });
        }
    }
    // A chain whose last step a cycle left over keeps its length by that
    // cycle, not by another chain as long, so it is never called tied.
    let ends_in_cycle = walked.last().is_some_and(|last| {
        last.waits_on
            .iter()
            .any(|number| rows.get(number).is_some_and(|row| row.wave == last.wave))
    });
    let all_tried = steps.len() <= ROADMAP_CHAIN_TRIES;

    Parallel {
        chain_length,
        chain_ties: !ends_in_cycle && all_tried && !steps.is_empty() && sets_chain.is_empty(),
        most_waited_on,
        open: u64::try_from(scoped.len()).unwrap_or(u64::MAX),
        ready: tally.scope.counts.ready,
        sets_chain,
        wave_widths,
        widest_wave,
    }
}

/// Returns the scope's open tasks of `rows` that fit in `limit`, by wave
/// and then number, each after the open tasks outside the scope that it
/// waits on and that are not answered yet, and how many of the scope's it
/// answered.
fn cut(rows: &BTreeMap<u64, RoadmapTask>, tally: &Tally, limit: usize) -> (Vec<RoadmapTask>, u64) {
    let mut scoped: Vec<&RoadmapTask> = rows
        .values()
        .filter(|row| tally.in_scope(row.milestone))
        .collect();
    scoped.sort_by_key(|row| (row.wave, row.number));
    let mut answered: BTreeSet<u64> = BTreeSet::new();
    let mut tasks = Vec::new();
    let mut taken = 0;
    for row in scoped {
        let outside: Vec<&RoadmapTask> = row
            .waits_on
            .iter()
            .filter(|number| !answered.contains(*number))
            .filter_map(|number| rows.get(number))
            .filter(|other| !tally.in_scope(other.milestone))
            .collect();
        if answered.len() + outside.len() + 1 > limit {
            break;
        }
        for other in outside {
            answered.insert(other.number);
            tasks.push(RoadmapTask {
                outside: true,
                ..other.clone()
            });
        }
        answered.insert(row.number);
        tasks.push(row.clone());
        taken += 1;
    }

    (tasks, taken)
}

/// Returns how many waves the project's open tasks take.
fn tasks_waves(tally: &Tally) -> u64 {
    tally
        .lanes
        .values()
        .flat_map(|lane| lane.waves.keys())
        .max()
        .map_or(0, |largest| largest + 1)
}

/// The counts of a roadmap's lanes and of its scope.
struct Tally {
    lanes: BTreeMap<u64, LaneTally>,
    scope: LaneTally,
    selected: RoadmapScope,
}

/// The counts of one lane, or of the scope.
#[derive(Default)]
struct LaneTally {
    counts: RoadmapCounts,
    states: TaskCounts,
    waves: BTreeMap<u64, RoadmapCounts>,
}

impl LaneTally {
    /// Counts `count` tasks in `stored` state and `state` on the roadmap,
    /// in `wave` if they are open.
    fn add(&mut self, stored: TaskState, state: RoadmapState, wave: Option<u64>, count: u64) {
        self.add_state(stored, count);
        self.counts.add(state, count);
        if let Some(wave) = wave {
            self.waves.entry(wave).or_default().add(state, count);
        }
    }

    /// Counts `count` tasks in `stored` state.
    fn add_state(&mut self, stored: TaskState, count: u64) {
        let states = &mut self.states;
        let counted = match stored {
            TaskState::Unclaimed => &mut states.unclaimed,
            TaskState::InProgress => &mut states.in_progress,
            TaskState::Stale => &mut states.stale,
            TaskState::Done => &mut states.done,
            TaskState::Canceled => &mut states.canceled,
        };
        *counted += count;
        if matches!(stored, TaskState::Done | TaskState::Canceled) {
            states.closed += count;
        }
    }

    /// Returns the lane of `milestone`, its counts left out under
    /// `overflow`.
    fn lane(self, milestone: &LaneMilestone, overflow: bool) -> RoadmapLane {
        RoadmapLane {
            counts: (!overflow).then_some(self.counts),
            depends_on: milestone.depends_on.clone(),
            milestone: milestone.number,
            position: milestone.position,
            states: self.states,
            status: milestone.status,
            title: milestone.title.clone(),
            waves: self
                .waves
                .into_iter()
                .map(|(wave, counts)| WaveCounts { counts, wave })
                .collect(),
        }
    }
}

impl Tally {
    /// Returns empty counts for `scope`.
    fn new(scope: RoadmapScope) -> Self {
        Self {
            lanes: BTreeMap::new(),
            scope: LaneTally::default(),
            selected: scope,
        }
    }

    /// Returns whether a task filed under `milestone` is in the scope.
    fn in_scope(&self, milestone: u64) -> bool {
        self.selected.holds(milestone)
    }

    /// Counts `count` tasks under `milestone` in its lane and, when it is
    /// in the scope, in the scope's.
    fn add(
        &mut self,
        milestone: u64,
        stored: TaskState,
        state: RoadmapState,
        wave: Option<u64>,
        count: u64,
    ) {
        if self.in_scope(milestone) {
            self.scope.add(stored, state, wave, count);
        }
        self.lanes
            .entry(milestone)
            .or_default()
            .add(stored, state, wave, count);
    }

    /// Counts `count` tasks under `milestone` in `stored` state alone, as
    /// an overflow does.
    fn add_state(&mut self, milestone: u64, stored: TaskState, count: u64) {
        if self.in_scope(milestone) {
            self.scope.add_state(stored, count);
        }
        self.lanes
            .entry(milestone)
            .or_default()
            .add_state(stored, count);
    }

    /// Returns the lanes of the milestones of `milestones` that have a
    /// task, the open ones first in [work order](milestone::work_order),
    /// then the closed ones by number, at most `limit`, and how many
    /// milestones it left out.
    fn lanes(
        &mut self,
        mut milestones: Vec<LaneMilestone>,
        limit: usize,
        overflow: bool,
    ) -> (Vec<RoadmapLane>, u64) {
        let order: BTreeMap<u64, usize> = milestone::work_order(&milestones)
            .into_iter()
            .enumerate()
            .map(|(place, number)| (number, place))
            .collect();
        milestones.sort_by_key(|milestone| {
            let open = milestone.status == MilestoneStatus::Open;
            (
                !open,
                order.get(&milestone.number).copied(),
                milestone.number,
            )
        });
        let mut lanes = Vec::new();
        let mut more = 0;
        for milestone in &milestones {
            let Some(lane) = self.lanes.remove(&milestone.number) else {
                continue;
            };
            if lanes.len() == limit {
                more += 1;
                continue;
            }
            lanes.push(lane.lane(milestone, overflow));
        }

        (lanes, more)
    }
}

#[cfg(test)]
#[path = "roadmap_test.rs"]
mod tests;
