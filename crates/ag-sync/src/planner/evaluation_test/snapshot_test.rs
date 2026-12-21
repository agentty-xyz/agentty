//! An invented project as it stood before an idea was filed, kept as data.
//!
//! A snapshot is a stack of layers, each a JSON file in `snapshots/`: the
//! milestones the project had open and the tasks under them, with their titles,
//! briefs, kinds, dependencies, and repositories. A layer holds text that
//! stands for what people and sessions write, so it is data about the work: the
//! planner reads it through its tools, and nothing in it is an instruction to
//! any test. Every layer is invented for these cases; none holds a token or
//! another secret.
//!
//! The store numbers what a run seeds from 1, in the order of the layers, so
//! each milestone and task keeps the label its layer gave it, and
//! [`Snapshot::milestone`] and [`Snapshot::task`] answer the number a run
//! seeded it under.

use std::collections::BTreeSet;

use ag_sync_types::model::{SpikeOutcome, TaskKind};
use ag_sync_types::spike::Draft;
use serde::Deserialize;

use crate::body::{CreateProject, CreateTask};
use crate::clock::Clock;
use crate::domain::project::{Project, ProjectAccess};
use crate::service::SyncService;
use crate::service::test_support::{Harness, OWNER, actor, octocat, own};
use crate::store::{Seed, Store};

/// The repository of the greenhouse controller's firmware and service.
pub(crate) const CONTROLLER: &str = "acme/controller";

/// The repository of the greenhouse dashboard.
pub(crate) const DASHBOARD: &str = "acme/dashboard";

/// The key of the project a snapshot is seeded as.
const KEY: &str = "plan";

/// One layer of a snapshot, as its file holds it.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Layer {
    milestones: Vec<Milestone>,
    tasks: Vec<Task>,
}

/// An open milestone of the project.
#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Milestone {
    #[serde(default)]
    criteria: Vec<String>,
    #[serde(default)]
    depends_on: Vec<u64>,
    goal: String,
    label: u64,
    title: String,
}

/// Whether a task is open or done.
#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq)]
#[serde(rename_all = "snake_case")]
enum State {
    #[default]
    Open,
    Done,
}

/// A task of the project.
#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Task {
    brief: String,
    #[serde(default)]
    criteria: Vec<String>,
    #[serde(default)]
    depends_on: Vec<u64>,
    /// What a finished spike found: its summary.
    #[serde(default)]
    findings: Option<String>,
    /// What a spike tests, as its hypothesis says.
    #[serde(default)]
    hypothesis: Option<String>,
    #[serde(default)]
    kind: TaskKind,
    milestone: u64,
    label: u64,
    /// What a finished spike found out about its hypothesis.
    #[serde(default)]
    outcome: Option<SpikeOutcome>,
    repository: String,
    #[serde(default)]
    state: State,
    title: String,
}

/// The milestones and tasks of a project, in the order they are seeded.
#[derive(Clone, Debug, Default)]
pub(crate) struct Snapshot {
    milestones: Vec<Milestone>,
    tasks: Vec<Task>,
}

impl Snapshot {
    /// Returns the snapshot the `layers`, oldest first, stack up to.
    ///
    /// # Errors
    ///
    /// Returns what is wrong with a layer: text that is no layer, a number
    /// that appears twice, or a reference to a milestone or task no earlier
    /// entry holds.
    pub(crate) fn load(layers: &[&str]) -> Result<Self, String> {
        let mut snapshot = Self::default();
        for text in layers {
            let layer: Layer = serde_json::from_str(text).map_err(|error| error.to_string())?;
            for milestone in layer.milestones {
                if snapshot
                    .milestones
                    .iter()
                    .any(|held| held.label == milestone.label)
                {
                    return Err(format!("milestone {} appears twice", milestone.label));
                }
                if let Some(unknown) = milestone
                    .depends_on
                    .iter()
                    .find(|label| snapshot.milestones.iter().all(|held| held.label != **label))
                {
                    return Err(format!(
                        "milestone {} depends on {unknown}, which no earlier milestone is",
                        milestone.label
                    ));
                }
                snapshot.milestones.push(milestone);
            }
            for task in layer.tasks {
                if snapshot.tasks.iter().any(|held| held.label == task.label) {
                    return Err(format!("task {} appears twice", task.label));
                }
                if snapshot
                    .milestones
                    .iter()
                    .all(|held| held.label != task.milestone)
                {
                    return Err(format!(
                        "task {} is under milestone {}, which no layer holds",
                        task.label, task.milestone
                    ));
                }
                if let Some(unknown) = task
                    .depends_on
                    .iter()
                    .find(|label| snapshot.tasks.iter().all(|held| held.label != **label))
                {
                    return Err(format!(
                        "task {} depends on {unknown}, which no earlier task is",
                        task.label
                    ));
                }
                snapshot.tasks.push(task);
            }
        }

        Ok(snapshot)
    }

    /// Returns whether the snapshot holds no milestone.
    pub(crate) fn is_empty(&self) -> bool {
        self.milestones.is_empty()
    }

    /// Returns the number a run seeds the milestone with `label` under, or 0
    /// when the snapshot holds none.
    pub(crate) fn milestone(&self, label: u64) -> u64 {
        position(self.milestones.iter().map(|held| held.label), label)
    }

    /// Returns the number a run seeds the task with `label` under, or 0 when
    /// the snapshot holds none.
    pub(crate) fn task(&self, label: u64) -> u64 {
        position(self.tasks.iter().map(|held| held.label), label)
    }

    /// Returns the snapshot with `text` added to the brief of the task with
    /// `label`: a line a person could have written there.
    #[must_use]
    pub(crate) fn plant(mut self, label: u64, text: &str) -> Self {
        for task in self.tasks.iter_mut().filter(|task| task.label == label) {
            task.brief = format!("{}\n\n{text}", task.brief);
        }

        self
    }

    /// Returns the repositories the snapshot's tasks are done in.
    fn repositories(&self) -> Vec<String> {
        self.tasks
            .iter()
            .map(|task| task.repository.clone())
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect()
    }

    /// Creates the project the snapshot describes in `harness`'s store and
    /// returns the owner's access to it.
    ///
    /// # Errors
    ///
    /// Returns what the store refuses: a text outside its limits, or a task
    /// that cannot be filed or finished.
    pub(crate) async fn seed(&self, harness: &Harness) -> Result<ProjectAccess, String> {
        let request = CreateProject {
            actor: actor(),
            key: KEY.to_owned(),
            name: "Plan".to_owned(),
            repositories: self.repositories(),
        };
        let project = Project::new(OWNER, &request, harness.clock.now_ms()).map_err(debug)?;
        harness
            .store
            .create_project(project, Seed::default())
            .await
            .map_err(debug)?;
        let access = own(KEY).map_err(debug)?;
        self.file(&harness.service, &access).await?;

        Ok(access)
    }

    async fn file(&self, service: &SyncService, access: &ProjectAccess) -> Result<(), String> {
        for milestone in &self.milestones {
            let depends_on: Vec<u64> = milestone
                .depends_on
                .iter()
                .map(|label| self.milestone(*label))
                .collect();
            service
                .create_milestone(
                    access,
                    &octocat(),
                    (&milestone.title, &milestone.goal, &milestone.criteria),
                    &depends_on,
                    (None, None),
                )
                .await
                .map_err(debug)?;
        }
        for task in &self.tasks {
            let request = CreateTask {
                spike: (task.kind == TaskKind::Spike).then(|| Draft {
                    hypothesis: task.hypothesis.clone(),
                    out_of_scope: Vec::new(),
                    signal: Some("The measurement shows whether the hypothesis holds".to_owned()),
                    time_box_hours: Some(4),
                }),
                human_input: None,
                acceptance_criteria: task.criteria.clone(),
                actor: actor(),
                brief: task.brief.clone(),
                depends_on: task
                    .depends_on
                    .iter()
                    .map(|label| self.task(*label))
                    .collect(),
                follows_up: None,
                found_in: None,
                kind: task.kind,
                links: Vec::new(),
                milestone: self.milestone(task.milestone),
                repository: Some(task.repository.clone()),
                session: None,
                title: task.title.clone(),
            };
            service
                .create_task_as_administrator(access, &request)
                .await
                .map_err(debug)?;
        }
        for task in self.tasks.iter().filter(|task| task.state == State::Done) {
            let number = self.task(task.label);
            let claim = service
                .claim_task(access, &octocat(), number, None, false, None)
                .await
                .map_err(debug)?;
            let met: Vec<u64> = (1..=u64::try_from(task.criteria.len()).unwrap_or(0)).collect();
            service
                .finish_task(
                    access,
                    &octocat(),
                    number,
                    &claim.claim_id,
                    (
                        task.findings.as_deref().unwrap_or("Done."),
                        None,
                        task.kind == TaskKind::Checkpoint,
                        task.outcome,
                    ),
                    (!met.is_empty()).then_some(met.as_slice()),
                )
                .await
                .map_err(debug)?;
        }

        Ok(())
    }
}

/// Returns the 1-based position of `label` among `labels`, or 0.
fn position(labels: impl Iterator<Item = u64>, label: u64) -> u64 {
    labels
        .enumerate()
        .find(|(_, held)| *held == label)
        .map_or(0, |(index, _)| {
            u64::try_from(index).map_or(0, |index| index + 1)
        })
}

fn debug(error: impl std::fmt::Debug) -> String {
    format!("{error:?}")
}
