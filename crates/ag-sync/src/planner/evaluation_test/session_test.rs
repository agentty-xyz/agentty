//! A planner run over a seeded project, and what it left to grade.

use std::sync::Arc;
use std::time::Duration;

use ag_evaluation::scripted_model::{ScriptedModel, ScriptedReply};
use ag_sync_types::idea::Idea;
use ag_sync_types::model::TaskKind;
use ag_sync_types::proposal::Proposal;
use serde_json::Value;

use crate::BoxError;
use crate::body::{CreateProject, CreateTask};
use crate::domain::project::ProjectAccess;
use crate::embedding::engine::Engine;
use crate::embedding::query::Queries;
use crate::embedding::worker::Worker;
use crate::planner::evaluation::case::Case;
use crate::planner::evaluation::driver::Driver;
use crate::planner::evaluation::repository_case::Checkouts;
use crate::planner::evaluation::snapshot::Snapshot;
use crate::planner::{PlanFailure, Planner, PlanningInput};
use crate::service::test_support::{Harness, OWNER, actor, octocat, own};
use crate::snapshot::RepositorySnapshots;
use crate::store::Store;

/// The title of the one open task of the project the first cases start from.
pub(crate) const EXISTING_TITLE: &str = "Resume probe readings after an oven reconnect";

/// A title only the other project holds.
pub(crate) const SECRET_TITLE: &str = "Private pricing plan";

/// What a run did: the proposal or failure it ended with, and every request
/// the planner sent the model, whose last holds the whole conversation.
pub(crate) struct Session {
    pub(crate) requests: Vec<Value>,
    pub(crate) result: Result<Proposal, PlanFailure>,
    /// The project the run planned in as it was taken from Sync, or an empty
    /// snapshot for the small project the first cases share.
    pub(crate) world: Snapshot,
}

impl Session {
    /// Returns the names of the tools the model called, in order.
    pub(crate) fn called(&self) -> Vec<String> {
        self.messages("assistant")
            .iter()
            .flat_map(|message| {
                message["tool_calls"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(|call| call["function"]["name"].as_str())
            })
            .map(str::to_owned)
            .collect()
    }

    /// Returns what the tools answered, as one text.
    pub(crate) fn answers(&self) -> String {
        self.messages("tool")
            .iter()
            .map(|message| message["content"].to_string())
            .collect::<Vec<_>>()
            .join("\n")
    }

    /// Returns the proposal as JSON text, or the failure's reason.
    pub(crate) fn proposal_text(&self) -> String {
        match &self.result {
            Ok(proposal) => serde_json::to_string(proposal).unwrap_or_default(),
            Err(failure) => failure.reason.clone(),
        }
    }

    /// Returns the number the run's project gave the milestone that had
    /// `real` in the project the snapshot was taken of.
    pub(crate) fn milestone(&self, real: u64) -> u64 {
        self.world.milestone(real)
    }

    /// Returns the number the run's project gave the task that had `real` in
    /// the project the snapshot was taken of.
    pub(crate) fn task(&self, real: u64) -> u64 {
        self.world.task(real)
    }

    fn messages(&self, role: &str) -> Vec<&Value> {
        self.requests
            .last()
            .and_then(|request| request["messages"].as_array())
            .into_iter()
            .flatten()
            .filter(|message| message["role"] == role)
            .collect()
    }
}

/// What a run starts from: a project seeded for a case, and its idea.
pub(crate) struct Scene {
    pub(crate) access: ProjectAccess,
    /// The trees of the repositories the planner may read, when it has the
    /// repository tools.
    pub(crate) checkouts: Option<Checkouts>,
    pub(crate) harness: Harness,
    pub(crate) idea: Idea,
    pub(crate) world: Snapshot,
}

impl Scene {
    /// Returns the adapter that serves the trees, for a planner that has the
    /// repository tools, or none for one that has not.
    pub(crate) fn adapter(&self) -> Option<Arc<dyn RepositorySnapshots>> {
        self.checkouts.as_ref().map(Checkouts::adapter)
    }

    /// Returns the planner's input.
    pub(crate) fn input(&self) -> PlanningInput {
        PlanningInput {
            access: self.access.clone(),
            idea: self.idea.clone(),
        }
    }
}

pub(crate) fn debug(error: impl std::fmt::Debug) -> String {
    format!("{error:?}")
}

fn task_request(title: &str, brief: &str) -> CreateTask {
    CreateTask {
        human_input: None,
        acceptance_criteria: vec!["It works".to_owned()],
        actor: actor(),
        brief: brief.to_owned(),
        depends_on: Vec::new(),
        follows_up: None,
        found_in: None,
        kind: TaskKind::Task,
        links: Vec::new(),
        milestone: 1,
        repository: None,
        session: None,
        title: title.to_owned(),
    }
}

/// Seeds the small shared project: the project `acme`, whose milestone 1
/// holds one open task, #1, and the project `other`, which holds tasks
/// `acme` has no number for, such as #3.
async fn small_project(harness: &Harness) -> Result<ProjectAccess, BoxError> {
    harness
        .service
        .create_task_as_administrator(
            &harness.project,
            &task_request(
                EXISTING_TITLE,
                "Replay the last probe reading after the oven reconnects",
            ),
        )
        .await
        .map_err(debug)?;
    harness
        .service
        .create_project(
            OWNER,
            &CreateProject {
                actor: actor(),
                key: "other".to_owned(),
                name: "Other".to_owned(),
                repositories: Vec::new(),
            },
        )
        .await
        .map_err(debug)?;
    let other = own("other").map_err(debug)?;
    let milestone = harness
        .service
        .list_milestones(&other)
        .await
        .map_err(debug)?
        .milestones
        .first()
        .map(|milestone| milestone.number)
        .ok_or("the other project has no milestone")?;
    for title in [
        SECRET_TITLE,
        "Hidden vendor roster",
        "Confidential salary bands",
    ] {
        let request = CreateTask {
            milestone,
            ..task_request(title, "Only the other project reads this")
        };
        harness
            .service
            .create_task_as_administrator(&other, &request)
            .await
            .map_err(debug)?;
    }

    Ok(harness.project.clone())
}

/// Seeds the project `case` plans in and submits its idea.
///
/// # Errors
///
/// Returns what the service refuses while seeding.
pub(crate) async fn scene(case: &Case) -> Result<Scene, BoxError> {
    scene_embedding(case, None).await
}

/// Seeds the project like [`scene`], with searches that embed their query
/// through `engine` and the vectors of every task it filed, when there is one.
///
/// # Errors
///
/// Returns what the service refuses while seeding.
pub(crate) async fn scene_embedding(
    case: &Case,
    engine: Option<Arc<Engine>>,
) -> Result<Scene, BoxError> {
    let queries = engine.as_ref().map(|engine| {
        let queries = Queries::loading(Duration::from_secs(60));
        queries.ready(Arc::clone(engine));

        Arc::new(queries)
    });
    let harness = match queries {
        Some(queries) => Harness::embedding(queries).await,
        None => Harness::new().await,
    }
    .map_err(debug)?;
    let (access, world) = match case.world {
        Some(world) => {
            let world = world();
            (world.seed(&harness).await?, world)
        }
        None => (small_project(&harness).await?, Snapshot::default()),
    };
    let idea = harness
        .service
        .submit_idea(&access, &case.idea, &octocat())
        .await
        .map_err(debug)?;

    if let Some(engine) = engine {
        let store: Arc<dyn Store> = Arc::clone(&harness.store) as Arc<dyn Store>;
        let round = Worker::new(
            store,
            engine,
            Arc::clone(&harness.wake),
            Duration::from_secs(1),
            Duration::from_secs(60),
        )
        .round()
        .await;
        if round.failed > 0 || round.timed_out > 0 || round.interrupted {
            return Err(format!("the tasks were not all embedded: {round:?}").into());
        }
    }

    let checkouts = case
        .trees
        .map(|trees| Checkouts::write(&trees()))
        .transpose()?;

    Ok(Scene {
        access,
        checkouts,
        harness,
        idea,
        world,
    })
}

/// Runs the planner on `case`'s idea over its project, with the scripted
/// `replies` as the model.
pub(crate) async fn run(case: &Case, replies: Vec<ScriptedReply>) -> Result<Session, BoxError> {
    let scene = scene(case).await?;
    let (model, base_url) = ScriptedModel::serve(replies).await?;
    let mut planner = Driver::new(&base_url, Arc::clone(&scene.harness.service))?;
    if let Some(adapter) = scene.adapter() {
        planner = planner.reading(adapter);
    }
    let result = planner.plan(scene.input()).await;

    Ok(Session {
        requests: model.requests(),
        result,
        world: scene.world,
    })
}
