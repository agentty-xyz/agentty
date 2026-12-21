//! A planner's proposal for an idea: the milestone, existing or new, the
//! tasks to file under it, and the questions for the owner, and the pure
//! decision whether a project could apply it.
//!
//! A proposal applies only on the owner's accept, through the operations
//! `create_milestone` and `create_tasks` use, which decide again. Checking
//! it first only keeps an invalid one from reaching the owner: every rule
//! is the one those operations apply, reused from [`crate::acceptance`],
//! [`crate::human_input`], [`crate::link`], [`crate::repository`],
//! [`crate::dependency`], [`crate::milestone`], and [`crate::checkpoint`].

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};

use crate::acceptance::{self, Criteria};
use crate::checkpoint::{OpenGraph, check_horizon};
use crate::dependency::{self, Status, Subject, plan_call};
use crate::human_input::{self, Forecast};
use crate::limit::{
    BRIEF_MAX_CHARS, CREATE_TASKS_MAX, MILESTONE_GOAL_MAX_CHARS, MILESTONE_TITLE_MAX_CHARS,
    PROPOSAL_QUESTION_MAX_CHARS, PROPOSAL_QUESTIONS_MAX, TITLE_MAX_CHARS,
};
use crate::model::{MilestoneStatus, TaskKind, TaskLink};
use crate::{link, milestone, repository, text};

/// The milestone a proposal files its tasks under.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ProposedMilestone {
    /// An open milestone of the project, by its number.
    Existing(u64),
    /// A milestone the proposal creates, as `create_milestone` would.
    New(NewMilestone),
}

/// A milestone a proposal creates.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct NewMilestone {
    /// See [`Milestone::acceptance_criteria`](crate::model::Milestone).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub acceptance_criteria: Vec<String>,
    /// The numbers of the existing milestones it depends on.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub depends_on: Vec<u64>,
    /// What the milestone achieves, at most
    /// [`MILESTONE_GOAL_MAX_CHARS`] characters.
    #[serde(default)]
    pub goal: String,
    /// The milestone's title, 1 to [`MILESTONE_TITLE_MAX_CHARS`]
    /// characters.
    pub title: String,
}

/// A task a proposal files, as `create_tasks` takes it.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct ProposedTask {
    /// What must be true for the task to count as done.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub acceptance_criteria: Vec<String>,
    /// The goal, what done means, and the decisions made so far, at most
    /// [`BRIEF_MAX_CHARS`] characters.
    pub brief: String,
    /// The numbers of the existing tasks it depends on.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub depends_on: Vec<u64>,
    /// The positions, counted from 1, of the earlier tasks of the proposal
    /// it depends on.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub depends_on_new: Vec<u64>,
    /// The forecast of the input it needs from a person.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub human_input: Option<Forecast>,
    /// Ordinary work, or a checkpoint for what the proposal leaves
    /// unplanned.
    #[serde(default, skip_serializing_if = "TaskKind::is_task")]
    pub kind: TaskKind,
    /// Links to the related tasks and other work, in order.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub links: Vec<TaskLink>,
    /// The repository the work is done in, one the project lists.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repository: Option<String>,
    /// The task's title, 1 to [`TITLE_MAX_CHARS`] characters.
    pub title: String,
}

/// What the planner proposes for one idea.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct Proposal {
    /// The milestone to file the tasks under.
    pub milestone: ProposedMilestone,
    /// What the planner could not decide, for the owner to answer: at most
    /// [`PROPOSAL_QUESTIONS_MAX`] one-line questions.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub questions: Vec<String>,
    /// The tasks to file in order, 1 to [`CREATE_TASKS_MAX`].
    pub tasks: Vec<ProposedTask>,
}

/// What a project holds that a proposal is checked against.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct Snapshot {
    /// The open tasks and the dependencies between them.
    pub graph: OpenGraph,
    /// What each milestone of the project is stored as.
    pub milestones: BTreeMap<u64, MilestoneStatus>,
    /// The number the next milestone takes.
    pub next_milestone: u64,
    /// The number the first task of the proposal takes.
    pub next_task: u64,
    /// The repositories the project lists.
    pub repositories: Vec<String>,
    /// What each task of the project is stored as.
    pub tasks: BTreeMap<u64, Status>,
}

impl Proposal {
    /// Checks that the project `project` could apply the proposal.
    ///
    /// In this order: at most [`PROPOSAL_QUESTIONS_MAX`] questions of 1 to
    /// [`PROPOSAL_QUESTION_MAX_CHARS`] characters; the milestone, which is
    /// open or is a new one in its limits whose dependencies hold; 1 to
    /// [`CREATE_TASKS_MAX`] tasks, each in order with its title, brief,
    /// criteria, forecast, links, and repository; the dependencies of the
    /// tasks together; and the planning horizon, which a task that is no
    /// checkpoint may not pass.
    ///
    /// # Errors
    ///
    /// Returns the first rule the proposal breaks, which names the field:
    /// prefixed `milestone: ` for a new milestone and `@N: ` for the task at
    /// position N, as `create_tasks` words its refusals.
    pub fn check(&self, project: &Snapshot) -> Result<(), String> {
        self.check_questions()?;
        self.check_milestone(project)?;
        self.check_tasks(project)?;
        self.check_dependencies(project)
    }

    fn check_questions(&self) -> Result<(), String> {
        if self.questions.len() > PROPOSAL_QUESTIONS_MAX {
            return Err(format!(
                "questions must hold at most {PROPOSAL_QUESTIONS_MAX} questions"
            ));
        }
        for question in &self.questions {
            text::bounded(
                "questions",
                text::line(question),
                1,
                PROPOSAL_QUESTION_MAX_CHARS,
            )?;
        }

        Ok(())
    }

    fn check_milestone(&self, project: &Snapshot) -> Result<(), String> {
        match &self.milestone {
            ProposedMilestone::Existing(number) => {
                milestone::check_filing(*number, project.milestones.get(number).copied())
            }
            ProposedMilestone::New(new) => new
                .check(project)
                .map_err(|message| format!("milestone: {message}")),
        }
    }

    fn check_tasks(&self, project: &Snapshot) -> Result<(), String> {
        if self.tasks.is_empty() || self.tasks.len() > CREATE_TASKS_MAX {
            return Err(format!(
                "tasks must name 1 to {CREATE_TASKS_MAX} tasks; propose a checkpoint for the rest"
            ));
        }
        for (task, position) in self.tasks.iter().zip(1..) {
            task.check(&project.repositories)
                .map_err(|message| format!("@{position}: {message}"))?;
        }

        Ok(())
    }

    fn check_dependencies(&self, project: &Snapshot) -> Result<(), String> {
        let planned: Vec<(&[u64], &[u64])> = self
            .tasks
            .iter()
            .map(|task| (task.depends_on.as_slice(), task.depends_on_new.as_slice()))
            .collect();
        let dependencies = plan_call(project.next_task, &planned, |number| {
            project.tasks.get(&number).copied()
        })
        .map_err(|refused| format!("@{}: {}", refused.position, refused.message))?;
        let created = dependencies
            .iter()
            .zip(project.next_task..)
            .map(|(depends_on, number)| (number, depends_on.as_slice()));
        let after = project.graph.with_created(created);
        let checkpoints: BTreeSet<u64> = self
            .tasks
            .iter()
            .zip(project.next_task..)
            .filter(|(task, _)| task.kind == TaskKind::Checkpoint)
            .map(|(_, number)| number)
            .collect();

        // Only a proposed task can pass the horizon: the tasks that exist
        // keep their depth.
        check_horizon(&project.graph, &after, |number| {
            checkpoints.contains(&number)
        })
        .map_err(|past| {
            let position = past.task.saturating_sub(project.next_task) + 1;

            format!("@{position}: {}", past.message_for("depends_on"))
        })
    }
}

impl NewMilestone {
    /// Checks the milestone as `create_milestone` would: its title and goal
    /// in their limits, its criteria, and its dependencies on milestones
    /// that exist and are not canceled.
    fn check(&self, project: &Snapshot) -> Result<(), String> {
        text::bounded(
            "title",
            text::line(&self.title),
            1,
            MILESTONE_TITLE_MAX_CHARS,
        )?;
        text::bounded("goal", text::text(&self.goal), 0, MILESTONE_GOAL_MAX_CHARS)?;
        Criteria::new(&self.acceptance_criteria)?;
        dependency::plan_new(project.next_milestone, &self.depends_on, |number| {
            project.milestones.get(&number).map(|status| match status {
                MilestoneStatus::Open => Status::Open,
                MilestoneStatus::Done => Status::Done,
                MilestoneStatus::Canceled => Status::Canceled,
            })
        })
        .map(|_| ())
        .map_err(|invalid| invalid.message_of(Subject::Milestone, "depends_on"))
    }
}

impl ProposedTask {
    /// Checks the task as `create_tasks` would, but for the dependencies:
    /// its title and brief in their limits, criteria and forecast as the
    /// kind requires and the shared rules allow, its links, and its
    /// repository among the project's `repositories`. A proposal names no
    /// spike, whose experiment it has no field for.
    fn check(&self, repositories: &[String]) -> Result<(), String> {
        if self.kind == TaskKind::Spike {
            return Err(
                "kind must be task, bug, or checkpoint: a proposal never files a spike".to_owned(),
            );
        }
        text::bounded("title", text::line(&self.title), 1, TITLE_MAX_CHARS)?;
        text::bounded("brief", text::text(&self.brief), 0, BRIEF_MAX_CHARS)?;
        acceptance::require(self.kind, &self.acceptance_criteria)?;
        Criteria::new(&self.acceptance_criteria)?;
        human_input::require(self.kind, self.human_input.as_ref())?;
        if let Some(forecast) = &self.human_input {
            forecast.clone().checked()?;
        }
        link::new_links(&self.links).map_err(|invalid| invalid.message())?;
        repository::file(repositories, self.repository.as_deref())?;

        Ok(())
    }
}

#[cfg(test)]
#[path = "proposal_test.rs"]
mod tests;
