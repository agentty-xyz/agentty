//! Tasks, the claims that hold them, and the state a reader sees, which is
//! derived from the stored status and the claim so the two cannot disagree.

use std::cmp::Reverse;
use std::collections::BTreeMap;

use ag_sync_types::acceptance::{self, Work};
use ag_sync_types::block::{Request as BlockRequest, WaitInput};
use ag_sync_types::decision_record::Asked;
use ag_sync_types::human_input::{self, Forecast, Level, When};
use ag_sync_types::limit::{
    BRIEF_MAX_CHARS, RESULT_URL_MAX_CHARS, SESSION_MAX_CHARS, SUMMARY_MAX_CHARS, TITLE_MAX_CHARS,
};
use ag_sync_types::model::{
    self, Blocked, FinishedTask, Holder, HumanInput, HumanInputRecorded, Research, ResearchOutcome,
    TaskKind, TaskLink, TaskState, TaskSummary, Wait,
};
use ag_sync_types::research::{self, Draft as ResearchDraft};
use ag_sync_types::review::{self, Report, ReviewTask};
use ag_sync_types::roadmap::Unmet;
use ag_sync_types::{claim, owner_queue, text as clean, time_box};

use crate::domain::account::Account;
use crate::domain::project::ProjectKey;
use crate::domain::refusal::{Gated, Refusal};
use crate::domain::{pull_request, text};

/// What a task is stored as.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum TaskStatus {
    /// Not yet done or canceled.
    Open,
    /// Finished.
    Done,
    /// Abandoned on purpose.
    Canceled,
}

/// A task as it is stored.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Task {
    /// What must be true for it to count as done, in order, at most
    /// [`ag_sync_types::limit::ACCEPTANCE_CRITERIA_MAX`].
    pub acceptance_criteria: Vec<String>,
    /// Why the open task is blocked and since when, if it is.
    pub blocked: Option<Blocked>,
    /// What the work is.
    pub brief: String,
    /// When it closed, in Unix epoch milliseconds, once it has.
    pub closed_at_ms: Option<u64>,
    /// When it was created, in Unix epoch milliseconds.
    pub created_at_ms: u64,
    /// The login of the account that created it.
    pub created_by: String,
    /// The GitHub identifier of the account that created it; `None` for a
    /// task stored before the identifier was kept whose creator's login
    /// named no member of its project. No surface shows it.
    pub created_by_github_id: Option<u64>,
    /// Whether the session that finished it confirmed its criteria; only a
    /// done task can be confirmed.
    pub criteria_confirmed: bool,
    /// The `seq` of the recorded decision that settles its forecast, if one
    /// does. With no recorded input it is an agent's, and otherwise the
    /// person's whose answer the input is.
    pub decided_seq: Option<u64>,
    /// When the earliest `task_claimed` event that names it happened, read
    /// from the log by a store; `None` for a task never claimed.
    pub first_claimed_at_ms: Option<u64>,
    /// The number of the done or canceled task it follows up, if any.
    pub follows_up: Option<u64>,
    /// Where a bug was found, if it names where.
    pub found_in: Option<TaskLink>,
    /// The input forecast for it from a person, if it has a forecast.
    pub human_input: Option<HumanInput>,
    /// The latest answer a person recorded to the forecast.
    pub human_input_recorded: Option<HumanInputRecorded>,
    /// What the task is for: ordinary work, a bug, a checkpoint, or a research
    /// task.
    pub kind: TaskKind,
    /// The number of the milestone it is filed under, which every task has.
    pub milestone: u64,
    /// Its number within the project.
    pub number: u64,
    /// The repository of the project's list its work is done in, spelled
    /// as the list spelled it, if it names one.
    pub repository: Option<String>,
    /// The hypothesis, signal, time box, and exclusions of a research task;
    /// `None` for every other kind.
    pub research: Option<Research>,
    /// What the finished research task found out; `None` until a research task
    /// is finished and for every other kind.
    pub research_outcome: Option<ResearchOutcome>,
    /// What the work produced, as a URL, once it is done.
    pub result_url: Option<String>,
    /// The lens, the point its delta counts from, and the time box of a
    /// review; `None` for every other kind.
    pub review: Option<ReviewTask>,
    /// Where it stands.
    pub status: TaskStatus,
    /// What the work did, or why it was canceled, once it is closed.
    pub summary: Option<String>,
    /// What it is called.
    pub title: String,
    /// When the latest event that names it happened.
    pub updated_at_ms: u64,
}

/// What a live claim says about the session that holds a task. It never
/// carries the claim's secret.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Hold {
    /// The account whose session holds the task.
    pub account: Account,
    /// When it was claimed, in Unix epoch milliseconds.
    pub claimed_at_ms: u64,
    /// When the claim was last active: taken, noted on or reported active by
    /// its holder, or left by a block of its task that ended.
    pub last_activity_at_ms: u64,
    /// The label of the holding session.
    pub session: Option<String>,
    /// The name of the account's worker the claim was taken for, as the
    /// worker spelled it then, if any.
    pub worker: Option<String>,
    /// Until when the holder marked the claim held on purpose, in Unix epoch
    /// milliseconds, if it did. A claim held until a future time is not stale.
    pub held_until_ms: Option<u64>,
}

impl Hold {
    /// Returns the holder as readers see it at `staleness`: with the time the
    /// claim is marked held until only while that time is ahead.
    pub fn to_api(&self, staleness: Staleness) -> Holder {
        Holder {
            claimed_at_ms: self.claimed_at_ms,
            github_login: clean::line(&self.account.github_login),
            last_activity_at_ms: self.last_activity_at_ms,
            session: self.session.as_deref().map(clean::line),
            worker: self.worker.as_deref().map(clean::line),
            held_until_ms: self
                .held_until_ms
                .filter(|until_ms| *until_ms > staleness.now_ms),
        }
    }

    /// Returns since when the claim has been quiet, in Unix epoch
    /// milliseconds: its last activity, or the time its holder marked it held
    /// until, whichever is later. A mark whose date passed before the last
    /// activity thus changes nothing.
    pub fn quiet_since_ms(&self) -> u64 {
        self.last_activity_at_ms
            .max(self.held_until_ms.unwrap_or(0))
    }
}

/// The current time and the stale threshold, which together decide whether
/// a held task reads as stale.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Staleness {
    /// The time to judge by, in Unix epoch milliseconds.
    pub now_ms: u64,
    /// How long a claim may be silent before it is stale.
    pub stale_after_ms: u64,
}

impl Staleness {
    /// Returns whether `hold` has been quiet for longer than the threshold,
    /// unless its holder marked it held until a time after now. A held claim
    /// goes stale as usual once that time passes. A task's time box does not
    /// depend on it.
    pub fn is_stale(self, hold: &Hold) -> bool {
        self.now_ms >= self.stale_at_ms(hold)
    }

    /// Returns the first moment, in Unix epoch milliseconds, at which `hold`
    /// reads as stale if nothing touches it first: the end of the quiet that
    /// exceeds the threshold, or the time its holder marked it held until,
    /// whichever is later. [`Staleness::is_stale`] is true from then on.
    pub fn stale_at_ms(self, hold: &Hold) -> u64 {
        claim::stale_at_ms(
            hold.last_activity_at_ms,
            hold.held_until_ms,
            self.stale_after_ms,
        )
    }
}

/// A task with its live claim, if it has one.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct TaskEntry {
    /// The live claim, if any.
    pub hold: Option<Hold>,
    /// The task's latest link, which a store reads for the held tasks of a
    /// list, such as a board, a status, or a milestone, and never for one
    /// task read alone.
    pub link: Option<TaskLink>,
    /// The task.
    pub task: Task,
}

impl TaskEntry {
    /// Returns when the time box of a research task or a review that has been
    /// claimed ends, by [`time_box::ends_at`]; `None` for every other task and
    /// for one never claimed.
    pub fn time_box_ends_at_ms(&self) -> Option<u64> {
        let hours = self
            .task
            .research
            .as_ref()
            .map(|research| research.time_box_hours)
            .or_else(|| self.task.review.map(|review| review.time_box_hours))?;
        let claimed = self.task.first_claimed_at_ms?;

        Some(time_box::ends_at(claimed, hours))
    }

    /// Returns the state a reader sees at `staleness`.
    pub fn state(&self, staleness: Staleness) -> TaskState {
        match (self.task.status, &self.hold) {
            (TaskStatus::Done, _) => TaskState::Done,
            (TaskStatus::Canceled, _) => TaskState::Canceled,
            (TaskStatus::Open, None) => TaskState::Unclaimed,
            (TaskStatus::Open, Some(hold)) if staleness.is_stale(hold) => TaskState::Stale,
            (TaskStatus::Open, Some(_)) => TaskState::InProgress,
        }
    }

    /// Returns the block a reader sees: the stored one, and for an unclaimed
    /// task that a `required` forecast gates before start, the derived one,
    /// which Sync stores nowhere. A claim already held, and a closed task,
    /// have none of it.
    pub fn blocked(&self) -> Option<Blocked> {
        let task = &self.task;
        let derived = || {
            if self.hold.is_some() || task.status != TaskStatus::Open {
                return None;
            }

            human_input::gate_block(
                task.human_input.as_ref(),
                task.human_input_recorded.as_ref(),
            )
        };

        task.blocked
            .clone()
            .or_else(derived)
            .map(|blocked| clean_blocked(&blocked))
    }

    /// Returns the task as a list shows it, without what it waits on, which
    /// [`TaskEntry::to_waiting_summary`] adds.
    pub fn to_summary(&self, staleness: Staleness) -> TaskSummary {
        TaskSummary {
            blocked: self.blocked(),
            broken: None,
            closed_at_ms: self.task.closed_at_ms,
            first_claimed_at_ms: self.task.first_claimed_at_ms,
            follows_up: self.task.follows_up,
            holder: self.hold.as_ref().map(|hold| hold.to_api(staleness)),
            human_input: self.task.human_input.as_ref().map(clean_human_input),
            human_input_recorded: self.task.human_input_recorded.as_ref().map(clean_recorded),
            kind: self.task.kind,
            link: self.link.as_ref().map(clean_link),
            milestone: self.task.milestone,
            number: self.task.number,
            repository: self.task.repository.as_deref().map(clean::line),
            research_outcome: self.task.research_outcome,
            state: self.state(staleness),
            time_box_ends_at_ms: self.time_box_ends_at_ms(),
            title: clean::line(&self.task.title),
            updated_at_ms: self.task.updated_at_ms,
            waits_on: None,
            waits_on_milestones: None,
        }
    }

    /// Returns the task as a list shows it with what it waits on: the
    /// dependencies of `unmet` that name it, none for a closed task.
    pub fn to_waiting_summary(
        &self,
        staleness: Staleness,
        unmet: &BTreeMap<u64, Unmet>,
    ) -> TaskSummary {
        let open = self.task.status == TaskStatus::Open;

        waiting(
            self.to_summary(staleness),
            unmet.get(&self.task.number).filter(|_| open),
        )
    }

    /// Returns the task as a project's status shows a done one: closed at
    /// its closing time, which every closed task has.
    pub fn to_finished(&self) -> FinishedTask {
        let task = &self.task;

        FinishedTask {
            closed_at_ms: task.closed_at_ms.unwrap_or(task.updated_at_ms),
            first_claimed_at_ms: task.first_claimed_at_ms,
            milestone: task.milestone,
            number: task.number,
            repository: task.repository.clone(),
            result_url: task.result_url.clone(),
            title: clean::line(&task.title),
        }
    }

    /// Returns the whole task, without its dependencies, which only a task's
    /// read answers.
    pub fn to_api(&self, staleness: Staleness) -> model::Task {
        let task = &self.task;

        model::Task {
            acceptance_criteria: task
                .acceptance_criteria
                .iter()
                .map(|criterion| clean::line(criterion))
                .collect(),
            blocked: self.blocked(),
            brief: clean::text(&task.brief),
            closed_at_ms: task.closed_at_ms,
            created_at_ms: task.created_at_ms,
            created_by: clean::line(&task.created_by),
            criteria_confirmed: task.criteria_confirmed,
            depends_on: None,
            first_claimed_at_ms: task.first_claimed_at_ms,
            follows_up: task.follows_up,
            found_in: task.found_in.as_ref().map(clean_link),
            human_input: task.human_input.as_ref().map(clean_human_input),
            human_input_recorded: task.human_input_recorded.as_ref().map(clean_recorded),
            kind: task.kind,
            links: None,
            milestone: task.milestone,
            number: task.number,
            repository: task.repository.as_deref().map(clean::line),
            result_url: task.result_url.clone(),
            review: task.review,
            research: task.research.as_ref().map(clean_research),
            research_outcome: task.research_outcome,
            state: self.state(staleness),
            summary: task.summary.as_deref().map(clean::text),
            title: clean::line(&task.title),
            updated_at_ms: task.updated_at_ms,
            waits_on_milestones: None,
        }
    }
}

impl Task {
    /// Returns the task's question as the project keeps it, where agents
    /// decide when `agents_decide` says so.
    pub fn asked(&self, agents_decide: bool) -> Asked<'_> {
        Asked {
            agents_decide,
            forecast: self.human_input.as_ref(),
            recorded: self.human_input_recorded.as_ref(),
        }
    }

    /// Returns whether the task is open and its question waits on a person, by
    /// [`owner_queue::queued`], in a project where agents decide when
    /// `agents_decide` says so.
    pub fn waits_on_a_person(&self, agents_decide: bool) -> bool {
        self.status == TaskStatus::Open
            && owner_queue::queued(self.asked(agents_decide), self.decided_seq)
    }

    /// Returns the question of its forecast that nobody answered yet: one of
    /// any level above `none`, without a recorded input and without a decision
    /// that settles it, whoever may answer it.
    pub fn open_question(&self) -> Option<&str> {
        self.human_input
            .as_ref()
            .filter(|forecast| {
                forecast.level != Level::None
                    && self.human_input_recorded.is_none()
                    && self.decided_seq.is_none()
            })
            .and_then(|forecast| forecast.what.as_deref())
    }

    /// Checks that no `required` forecast without a recorded input gates the
    /// task at `when`, as claiming and taking it over, which are due before
    /// start, and finishing it, which is due at landing, require. A task
    /// that is unset, forecast otherwise, or answered passes.
    ///
    /// # Errors
    ///
    /// Returns [`Refusal::HumanInputRequired`] for the task of the project
    /// `project` when the forecast gates it.
    pub fn check_gate(&self, project: &ProjectKey, when: When) -> Result<(), Refusal> {
        let gated = human_input::gates(
            self.human_input.as_ref(),
            self.human_input_recorded.as_ref(),
            when,
        );
        let Some(what) = self.human_input.as_ref().filter(|_| gated) else {
            return Ok(());
        };

        Err(Refusal::HumanInputRequired(Box::new(Gated {
            number: self.number,
            project: project.as_str().to_owned(),
            what: clean::line(what.what.as_deref().unwrap_or_default()),
            when,
            work: None,
        })))
    }
}

/// The validated title and brief of a new task.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Wording {
    /// The brief.
    pub brief: String,
    /// The title.
    pub title: String,
}

impl Wording {
    /// Returns `title` and `brief` cleaned and in their limits.
    ///
    /// # Errors
    ///
    /// Returns [`Refusal::Invalid`] naming the first field outside its
    /// limits.
    pub fn new(title: &str, brief: &str) -> Result<Self, Refusal> {
        Ok(Self {
            brief: text::text("brief", brief, 0, BRIEF_MAX_CHARS)?,
            title: text::line("title", title, TITLE_MAX_CHARS)?,
        })
    }

    /// Returns the draft of a task with this wording, filed under
    /// `milestone`.
    pub fn under(self, milestone: u64) -> Draft {
        Draft {
            acceptance_criteria: Vec::new(),
            brief: self.brief,
            human_input: None,
            milestone,
            title: self.title,
        }
    }
}

/// The validated text of a new task and the milestone it is filed under.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Draft {
    /// Its acceptance criteria, cleaned and in their limits.
    pub acceptance_criteria: Vec<String>,
    /// The brief.
    pub brief: String,
    /// The forecast of the input it needs from a person, checked and
    /// cleaned, if the caller gives one.
    pub human_input: Option<Forecast>,
    /// The number of the milestone to file it under.
    pub milestone: u64,
    /// The title.
    pub title: String,
}

impl Draft {
    /// Returns the draft of a task titled `title` with `brief`, filed under
    /// `milestone`. The store checks that the milestone is open, by
    /// [`crate::domain::milestone::check_filing`].
    ///
    /// # Errors
    ///
    /// Returns [`Refusal::Invalid`] naming the first field outside its
    /// limits.
    pub fn new(title: &str, brief: &str, milestone: u64) -> Result<Self, Refusal> {
        Ok(Wording::new(title, brief)?.under(milestone))
    }

    /// Returns the draft with `criteria` as its acceptance criteria.
    ///
    /// # Errors
    ///
    /// Returns [`Refusal::Invalid`] naming `acceptance_criteria` for a list
    /// the shared rules refuse.
    pub fn with_criteria(self, criteria: &[String]) -> Result<Self, Refusal> {
        Ok(Self {
            acceptance_criteria: text::criteria(criteria)?,
            ..self
        })
    }

    /// Returns the draft with `forecast` as the input it needs from a
    /// person; none leaves the task unset.
    ///
    /// # Errors
    ///
    /// Returns [`Refusal::Invalid`] naming `human_input` for a forecast the
    /// shared rules refuse.
    pub fn with_human_input(self, forecast: Option<&Forecast>) -> Result<Self, Refusal> {
        Ok(Self {
            human_input: forecast
                .cloned()
                .map(Forecast::checked)
                .transpose()
                .map_err(Refusal::Invalid)?,
            ..self
        })
    }
}

/// The validated outcome of finished work, or the reason of a cancellation.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Finish {
    /// Whether a checkpoint is finished without producing a task, which its
    /// summary explains.
    pub nothing_needed: bool,
    /// The numbers of the acceptance criteria the finishing session holds
    /// met, if it confirms them.
    pub criteria_met: Option<Vec<u64>>,
    /// What a finished research task found out about its hypothesis; `None` for
    /// every other kind.
    pub outcome: Option<ResearchOutcome>,
    /// What a finished review found; `None` for every other kind.
    pub review: Option<Report>,
    /// What the work produced, as a URL.
    pub result_url: Option<String>,
    /// What the work did, or for a research task, what it found.
    pub summary: String,
    /// Whether the finishing session says that the work follows what a person
    /// changed of an agent's decisions on the task.
    pub work_follows_change: bool,
}

impl Finish {
    /// Returns the finish with `summary` and the optional `result_url`.
    ///
    /// # Errors
    ///
    /// Returns [`Refusal::Invalid`] naming the first field outside its
    /// limits.
    pub fn new(summary: &str, result_url: Option<&str>) -> Result<Self, Refusal> {
        Ok(Self {
            nothing_needed: false,
            criteria_met: None,
            outcome: None,
            review: None,
            result_url: result_url
                .map(str::trim)
                .filter(|url| !url.is_empty())
                .map(Self::result_url)
                .transpose()?,
            summary: text::text("summary", summary, 1, SUMMARY_MAX_CHARS)?,
            work_follows_change: false,
        })
    }

    /// Returns the finish with `outcome`, which a research task's finish needs
    /// and no other kind takes.
    #[must_use]
    pub fn with_outcome(self, outcome: Option<ResearchOutcome>) -> Self {
        Self { outcome, ..self }
    }

    /// Checks this finish of `task` by [`research::check_finish`]: a research
    /// task needs an outcome and leads to no pull request, and no other kind
    /// takes an outcome.
    ///
    /// # Errors
    ///
    /// Returns [`Refusal::Invalid`] naming `outcome` or `result_url`.
    pub fn check_research(&self, task: &Task) -> Result<(), Refusal> {
        research::check_finish(
            task.number,
            task.kind,
            self.outcome,
            self.result_url.as_deref(),
        )
        .map_err(Refusal::Invalid)
    }

    /// Returns the finish with `review`, which a review's finish needs and
    /// no other kind takes.
    #[must_use]
    pub fn with_review(self, review: Option<Report>) -> Self {
        Self { review, ..self }
    }

    /// Checks this finish of `task` by [`review::check_finish`]: a review
    /// needs a report and leads to no pull request, and no other kind takes
    /// a report. Returns the report cleaned, if the task is a review.
    ///
    /// # Errors
    ///
    /// Returns [`Refusal::Invalid`] naming the field of `review` or
    /// `result_url` that the rules refuse.
    pub fn check_review(&self, task: &Task) -> Result<Option<Report>, Refusal> {
        review::check_finish(
            task.number,
            task.kind,
            self.review.as_ref(),
            self.result_url.as_deref(),
        )
        .map_err(Refusal::Invalid)
    }

    /// Returns whether finishing `task` with this finish confirms its
    /// acceptance criteria, by [`acceptance::confirm`], whose refusal gives a
    /// closing check (`closing_check`) its own way out.
    ///
    /// # Errors
    ///
    /// Returns [`Refusal::Invalid`] naming `criteria_met` for numbers the
    /// shared rules refuse, which finishes nothing.
    pub fn confirms(&self, task: &Task, closing_check: bool) -> Result<bool, Refusal> {
        let work = if closing_check {
            Work::ClosingCheck(task.number)
        } else {
            Work::Task(task.number)
        };
        acceptance::confirm(
            work,
            &task.acceptance_criteria,
            self.criteria_met.as_deref(),
        )
        .map_err(Refusal::Invalid)
    }

    /// Returns `url` when it is an `http://` or `https://` URL with a host,
    /// at most [`RESULT_URL_MAX_CHARS`] characters.
    fn result_url(url: &str) -> Result<String, Refusal> {
        let rest = url
            .strip_prefix("https://")
            .or_else(|| url.strip_prefix("http://"));
        let host_present = rest.is_some_and(|rest| {
            rest.split(['/', '?', '#'])
                .next()
                .is_some_and(|authority| !authority.is_empty())
        });
        let visible = url.chars().all(|character| character.is_ascii_graphic());
        if !host_present || !visible || url.chars().count() > RESULT_URL_MAX_CHARS {
            return Err(Refusal::invalid(format!(
                "result_url must be an http:// or https:// URL of at most {RESULT_URL_MAX_CHARS} \
                 characters"
            )));
        }

        Ok(url.to_owned())
    }
}

/// The validated reason an open task is canceled for, and who cancels it.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Cancellation {
    /// Why the work is abandoned on purpose.
    pub reason: String,
    /// The session label the `task_canceled` event carries, if any.
    pub session: Option<String>,
}

impl Cancellation {
    /// Returns the cancellation for `reason` by the session labeled
    /// `session`, both cleaned and in their limits.
    ///
    /// # Errors
    ///
    /// Returns [`Refusal::Invalid`] naming `reason` when it is empty once
    /// cleaned or longer than [`SUMMARY_MAX_CHARS`], and `session` when it
    /// is longer than [`SESSION_MAX_CHARS`].
    pub fn new(reason: &str, session: Option<&str>) -> Result<Self, Refusal> {
        Ok(Self {
            reason: text::text("reason", reason, 1, SUMMARY_MAX_CHARS)?,
            session: text::optional_line("session", session, SESSION_MAX_CHARS)?,
        })
    }

    /// Returns what a canceled task keeps of it: the reason, as the summary
    /// a finished task keeps, and no result.
    pub fn outcome(&self) -> Finish {
        Finish {
            nothing_needed: false,
            criteria_met: None,
            outcome: None,
            review: None,
            result_url: None,
            summary: self.reason.clone(),
            work_follows_change: false,
        }
    }
}

/// Checks that a new task that `creator` files may follow up task
/// `number`, which is `found`, or does not exist when `found` is `None`, at
/// `staleness`, by [`ag_sync_types::follow_up::check_by`]: a closed task,
/// or an open checkpoint the creator's account holds.
///
/// # Errors
///
/// Returns [`Refusal::Invalid`] naming `follows_up` for another open task
/// or one the project does not have.
pub fn check_follow_up(
    number: u64,
    found: Option<&TaskEntry>,
    creator: &Account,
    staleness: Staleness,
) -> Result<(), Refusal> {
    let held_by_creator = found
        .and_then(|entry| entry.hold.as_ref())
        .is_some_and(|hold| hold.account.github_id == creator.github_id);
    ag_sync_types::follow_up::check_by(
        number,
        found.map(|entry| entry.state(staleness)),
        found.map_or(TaskKind::Task, |entry| entry.task.kind),
        held_by_creator,
    )
    .map_err(Refusal::Invalid)
}

/// Returns `research` with its text cleaned, each field one line.
pub fn clean_research(research: &Research) -> Research {
    Research {
        hypothesis: clean::line(&research.hypothesis),
        out_of_scope: research
            .out_of_scope
            .iter()
            .map(|line| clean::line(line))
            .collect(),
        signal: clean::line(&research.signal),
        time_box_hours: research.time_box_hours,
    }
}

/// Returns `link` with its label and target cleaned, each one line.
pub fn clean_link(link: &TaskLink) -> TaskLink {
    TaskLink {
        label: link.label.as_deref().map(clean::line),
        target: clean::line(&link.target),
    }
}

/// Returns `forecast` with its `what` cleaned as one line.
pub fn clean_human_input(forecast: &HumanInput) -> HumanInput {
    HumanInput {
        what: forecast.what.as_deref().map(clean::line),
        ..forecast.clone()
    }
}

/// Returns `recorded` with its text cleaned as text and its login as one
/// line.
pub fn clean_recorded(recorded: &HumanInputRecorded) -> HumanInputRecorded {
    HumanInputRecorded {
        at_ms: recorded.at_ms,
        by: clean::line(&recorded.by),
        text: clean::text(&recorded.text),
        topic: recorded.topic,
    }
}

/// Returns `blocked` with its reason, and the login of the member it waits
/// on, cleaned as one line.
pub fn clean_blocked(blocked: &Blocked) -> Blocked {
    let waits_on = match &blocked.waits_on {
        Wait::Person {
            github_id,
            github_login,
        } => Wait::Person {
            github_id: *github_id,
            github_login: clean::line(github_login),
        },
        other => other.clone(),
    };

    Blocked {
        check_at_ms: blocked.check_at_ms,
        reason: clean::line(&blocked.reason),
        since_ms: blocked.since_ms,
        waits_on,
    }
}

/// Returns the request to block a task for `reason` and `wait`, or to
/// unblock it with `note` when there is no reason, cleaned and checked at
/// `now_ms` by [`ag_sync_types::block::Request::new`].
///
/// # Errors
///
/// Returns [`Refusal::Invalid`] naming the field for a value outside its
/// limits or a wait it refuses.
pub fn block_request(
    reason: Option<&str>,
    note: Option<&str>,
    wait: &WaitInput<'_>,
    now_ms: u64,
) -> Result<BlockRequest, Refusal> {
    BlockRequest::new(reason, note, wait, now_ms).map_err(Refusal::Invalid)
}

/// The kind a task is created with or corrected to: a bug may name where
/// it was found, a research task carries its experiment, and a review its lens.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct KindChange {
    /// Where the bug was found, already checked by [`check_kind`].
    pub found_in: Option<TaskLink>,
    /// The kind the task takes.
    pub kind: TaskKind,
    /// The experiment of a new research task, already checked by
    /// [`check_filing`]; `None` for every other kind, and for a correction of a
    /// kind, which never makes a research task.
    pub research: Option<Research>,
    /// The lens, point, and time box of a review Sync files when a schedule
    /// is due; `None` for every other kind, and for every task a caller
    /// files or corrects, which never makes a review.
    pub review: Option<ReviewTask>,
}

impl KindChange {
    /// Returns whether `task` is already of this kind, found where it says.
    pub fn is_of(&self, task: &Task) -> bool {
        task.kind == self.kind && task.found_in == self.found_in
    }

    /// Returns the body of its `task_kind_changed` event: `task`, `bug`, or
    /// `bug, found in <target>`.
    pub fn event_body(&self) -> String {
        match &self.found_in {
            Some(found) => format!("{}, found in {}", self.kind.as_str(), found.target),
            None => self.kind.as_str().to_owned(),
        }
    }
}

/// Returns the kind of a task corrected to `kind`, with `found_in` checked
/// and cleaned by [`ag_sync_types::link::found_in`].
///
/// # Errors
///
/// Returns [`Refusal::Invalid`] naming `found_in` for a task of kind `task`
/// that names one, and for a link outside its limits; and naming `kind` for
/// a research task, which a task is never corrected to: file one instead, and
/// for a review, which only Sync files, when a lens is due.
pub fn check_kind(kind: TaskKind, found_in: Option<&TaskLink>) -> Result<KindChange, Refusal> {
    if kind == TaskKind::Research {
        return Err(Refusal::invalid(
            "kind cannot be changed to research: a research task is filed with create_task, with \
             its hypothesis, signal, and time box",
        ));
    }
    check_not_filed(kind)?;
    let found_in = ag_sync_types::link::found_in(kind, found_in).map_err(Refusal::Invalid)?;

    Ok(KindChange {
        found_in,
        kind,
        review: None,
        research: None,
    })
}

/// Checks that `kind` is no review, which no caller files or corrects a task
/// to: Sync files one when a lens is due.
fn check_not_filed(kind: TaskKind) -> Result<(), Refusal> {
    if kind != TaskKind::Review {
        return Ok(());
    }

    Err(Refusal::invalid(
        "kind cannot be review: Sync files a review when a lens is due; kind must be task, bug, \
         checkpoint, or research task",
    ))
}

/// Checks that open task `task` is no research task, as correcting its kind
/// requires: a research task keeps the kind it was filed with.
///
/// # Errors
///
/// Returns [`Refusal::Invalid`] naming `kind` for a research task.
pub fn check_not_research(task: &Task) -> Result<(), Refusal> {
    if task.kind != TaskKind::Research {
        return Ok(());
    }

    Err(Refusal::invalid(format!(
        "kind of research #{} cannot be changed: a research task keeps its kind; cancel it and \
         file a task instead",
        task.number
    )))
}

/// Checks that open task `task` is no review, as correcting its kind
/// requires: a review keeps the kind Sync filed it with.
///
/// # Errors
///
/// Returns [`Refusal::Invalid`] naming `kind` for a review.
pub fn check_not_review(task: &Task) -> Result<(), Refusal> {
    if task.kind != TaskKind::Review {
        return Ok(());
    }

    Err(Refusal::invalid(format!(
        "kind of review #{} cannot be changed: a review keeps its kind; cancel it instead",
        task.number
    )))
}

/// Returns the kind of a new task of `kind`, with `found_in` checked as
/// [`check_kind`] checks it, and its research task checked and cleaned by
/// [`ag_sync_types::research::check_filing`] against its acceptance `criteria`
/// and its human-input `forecast`.
///
/// # Errors
///
/// Returns [`Refusal::Invalid`] naming the field first, for a research task
/// that [`ag_sync_types::research::check_filing`] refuses, a research field of
/// another kind, a `found_in` that [`check_kind`] refuses, and kind `review`,
/// which only Sync files.
pub fn check_filing(
    kind: TaskKind,
    found_in: Option<&TaskLink>,
    research: &ResearchDraft,
    (criteria, forecast): (&[String], Option<&Forecast>),
) -> Result<KindChange, Refusal> {
    check_not_filed(kind)?;
    let research =
        research::check_filing(kind, research, criteria, forecast).map_err(Refusal::Invalid)?;
    let found_in = ag_sync_types::link::found_in(kind, found_in).map_err(Refusal::Invalid)?;

    Ok(KindChange {
        found_in,
        kind,
        review: None,
        research,
    })
}

/// Checks that `actor` may change the research task of `entry`: its creator,
/// and the account that holds it.
///
/// # Errors
///
/// Returns [`Refusal::Invalid`] naming `research` for any other account.
pub fn check_research_editor(entry: &TaskEntry, actor: &Account) -> Result<(), Refusal> {
    let holds = entry
        .hold
        .as_ref()
        .is_some_and(|hold| hold.account.github_id == actor.github_id);
    if holds || entry.task.created_by_github_id == Some(actor.github_id) {
        return Ok(());
    }

    Err(Refusal::invalid(format!(
        "research of #{} can change only by the account that created it or holds it",
        entry.task.number
    )))
}

/// Checks that a task of `kind` created over MCP lists acceptance
/// `criteria`: a task or a bug names at least one, and a checkpoint may name
/// none. The list's own rules are [`Draft::with_criteria`]'s.
///
/// # Errors
///
/// Returns [`Refusal::Invalid`] naming `acceptance_criteria` for a task or a
/// bug with none.
pub fn require_criteria(kind: TaskKind, criteria: &[String]) -> Result<(), Refusal> {
    acceptance::require(kind, criteria).map_err(Refusal::invalid)
}

/// Checks that a task or a bug of the MCP tools names its human-input
/// forecast, as it names its acceptance criteria: a checkpoint may lack it.
///
/// # Errors
///
/// Returns [`Refusal::Invalid`] naming `human_input` for a task or a bug
/// with none, which says what to send when no person's input is needed.
pub fn require_human_input(kind: TaskKind, forecast: Option<&Forecast>) -> Result<(), Refusal> {
    human_input::require(kind, forecast).map_err(Refusal::invalid)
}

/// Checks that a new task that its creator claims at once is not gated before
/// start: no person could have answered a `required` forecast due before
/// start of a task that did not exist.
///
/// # Errors
///
/// Returns [`Refusal::Invalid`] naming `human_input` for such a forecast.
pub fn check_claimable(claim: bool, forecast: Option<&Forecast>) -> Result<(), Refusal> {
    let gated = forecast.is_some_and(|forecast| {
        forecast.level == Level::Required && forecast.when == Some(When::BeforeStart)
    });
    if !claim || !gated {
        return Ok(());
    }

    Err(Refusal::invalid(
        "human_input has level required and is due before_start, so a new task with it cannot be \
         claimed at once: create it without claim, record your user's answer with record_input, \
         then claim it, or forecast it as certain",
    ))
}

/// Returns the body of a follow-up's `task_created` event: the task it
/// follows up, as in `follows up #9`.
pub fn follow_up_body(number: u64) -> String {
    format!("follows up #{number}")
}

/// Returns the body of the `task_created` event of a review the member
/// `login` asked for before its time: who asked and why, as in
/// `requested early by hubot: a new dependency`.
pub fn requested_body(login: &str, reason: &str) -> String {
    format!("requested early by {login}: {reason}")
}

/// Returns the held tasks among `entries` as a project's status shows them
/// at `staleness`, by the state each reads as, so a closed task is never
/// one of them, whatever its claim: the stale ones, the longest quiet first, at
/// most `stale_limit`, and the others, the latest active first, at most
/// `active_limit`; the lower number first among equally quiet ones.
pub fn held_by_state(
    entries: &[TaskEntry],
    staleness: Staleness,
    stale_limit: usize,
    active_limit: usize,
) -> (Vec<TaskEntry>, Vec<TaskEntry>) {
    let mut stale: Vec<(u64, u64, &TaskEntry)> = Vec::new();
    let mut active: Vec<(Reverse<u64>, u64, &TaskEntry)> = Vec::new();
    for entry in entries {
        let active_at_ms = entry
            .hold
            .as_ref()
            .map_or(0, |hold| hold.last_activity_at_ms);
        match entry.state(staleness) {
            TaskState::Stale => stale.push((active_at_ms, entry.task.number, entry)),
            TaskState::InProgress => {
                active.push((Reverse(active_at_ms), entry.task.number, entry));
            }
            TaskState::Unclaimed | TaskState::Done | TaskState::Canceled => {}
        }
    }
    stale.sort_by_key(|(active_at_ms, number, _)| (*active_at_ms, *number));
    active.sort_by_key(|(active_at_ms, number, _)| (*active_at_ms, *number));

    (
        stale
            .into_iter()
            .take(stale_limit)
            .map(|(_, _, entry)| entry.clone())
            .collect(),
        active
            .into_iter()
            .take(active_limit)
            .map(|(_, _, entry)| entry.clone())
            .collect(),
    )
}

/// Returns the open tasks among `entries` that are blocked, as a project's
/// status shows them: the longest blocked first, the lower number first
/// among those blocked at once, at most `limit`.
pub fn longest_blocked(entries: &[TaskEntry], limit: usize) -> Vec<TaskEntry> {
    let mut blocked: Vec<(u64, u64, &TaskEntry)> = entries
        .iter()
        .filter(|entry| entry.task.status == TaskStatus::Open)
        .filter_map(|entry| {
            let since_ms = entry.blocked()?.since_ms;

            Some((since_ms, entry.task.number, entry))
        })
        .collect();
    blocked.sort_by_key(|(since_ms, number, _)| (*since_ms, *number));

    blocked
        .into_iter()
        .take(limit)
        .map(|(_, _, entry)| entry.clone())
        .collect()
}

/// Returns `summary` saying that it waits on what `unmet` holds, or on
/// nothing.
pub fn waiting(summary: TaskSummary, unmet: Option<&Unmet>) -> TaskSummary {
    let unmet = unmet.cloned().unwrap_or_default();

    TaskSummary {
        broken: Some(unmet.broken),
        waits_on: Some(unmet.waits_on),
        ..summary
    }
}

/// Checks that `task` is open, as claiming, noting on, finishing, and
/// canceling it require.
///
/// # Errors
///
/// Returns [`Refusal::TaskClosed`] when it is done or canceled.
pub fn check_open(task: &Task) -> Result<(), Refusal> {
    if task.status == TaskStatus::Open {
        return Ok(());
    }

    Err(closed(task))
}

/// Returns the refusal of a change that `task`, which is done or canceled,
/// no longer takes.
pub fn closed(task: &Task) -> Refusal {
    Refusal::TaskClosed {
        by_merge: pull_request::finished(task),
        number: task.number,
        status: task.status,
    }
}

/// Checks that `task` is open and forecast to need a person's input, as
/// recording one requires.
///
/// # Errors
///
/// Returns [`Refusal::TaskClosed`] when it is done or canceled, then
/// [`Refusal::NoHumanInput`] when it is unset or forecast as `none`.
pub fn check_takes_input(task: &Task) -> Result<(), Refusal> {
    check_open(task)?;
    if human_input::takes_answer(task.human_input.as_ref()) {
        return Ok(());
    }

    Err(Refusal::NoHumanInput(task.number))
}

#[cfg(test)]
#[path = "task_test_support_test.rs"]
pub(crate) mod test_support;

#[cfg(test)]
#[path = "task_test.rs"]
mod tests;
