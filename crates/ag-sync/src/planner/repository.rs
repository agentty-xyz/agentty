//! The planner's repository tools: `list_files`, `read_file`, and
//! `search_text` over a snapshot of one repository the idea's project lists,
//! offered only when a snapshot adapter is configured.
//!
//! Each tool takes a `repository`, and the model's text decides nothing but
//! which listed repository it means: a repository the project does not list is
//! answered as not listed, whoever else serves it, and the adapter is asked
//! only for the project's own spelling of a listed one. A run takes its
//! snapshots on first use, never reuses one from another run, takes at most
//! [`MAX_REPOSITORIES`], and drops every one when it ends; a call that comes
//! after the run ended takes none. A snapshot that is
//! not available, or whose files cannot be read, is answered with a fixed
//! reason and the run goes on from what Sync holds: the repositories help to
//! place work, and a missing one must not fail an idea.
//!
//! The description of each tool is text a model reads, so the evaluation
//! inventory lists it, as it does for the project's own tools.

use std::sync::Arc;

use ag_harness::ToolHandler;
use ag_harness::tool::{
    ToolContext, ToolDefinition, ToolEffects, ToolError, ToolOutput, ToolSetBuilder,
};
use async_trait::async_trait;
use serde_json::{Value, json};
use tokio::sync::Mutex;

use crate::BoxError;
use crate::domain::project::ProjectAccess;
use crate::planner::tool::{Definition, ReadFailure};
use crate::service::SyncService;
use crate::snapshot::tool::{self, Kind};
use crate::snapshot::{RepositorySnapshots, Snapshot, Unavailable};

/// The most repositories one run takes a snapshot of; the daily limit of
/// ideas keeps runs few, and this bounds the disk and the cost of one.
pub const MAX_REPOSITORIES: usize = 3;

/// What the model is told of a repository the project does not list.
const NOT_LISTED: &str = "that repository is not one this project lists; list_milestones names \
                          the repositories it lists";

/// What the model is told when a run has taken its share of snapshots.
const OVER_THE_LIMIT: &str = "this run has read the most repositories it may; go on from the \
                              repositories it has read and from the project";

/// What the model is told when the project could not be read.
const PROJECT_UNREADABLE: &str = "the project could not be read";

/// The tools of a run, over the snapshots it takes on the way.
pub struct Repositories {
    access: ProjectAccess,
    adapter: Arc<dyn RepositorySnapshots>,
    service: Arc<SyncService>,
    state: Mutex<State>,
}

/// What a run has learned: the repositories the project lists, once asked,
/// and the answer the adapter gave for each repository it was asked for.
#[derive(Default)]
struct State {
    closed: bool,
    listed: Option<Vec<String>>,
    taken: Vec<(String, Result<Arc<Snapshot>, Unavailable>)>,
}

impl Repositories {
    /// Returns the tools of one run of the idea's project, which `access`
    /// names, over the snapshots `adapter` gives.
    #[must_use]
    pub fn new(
        adapter: Arc<dyn RepositorySnapshots>,
        service: Arc<SyncService>,
        access: ProjectAccess,
    ) -> Self {
        Self {
            access,
            adapter,
            service,
            state: Mutex::new(State::default()),
        }
    }

    /// Calls the tool `kind` with the JSON `args`, which name the
    /// `repository` to read, and returns its answer: JSON that opens with a
    /// notice that the repository text it holds is data.
    ///
    /// # Errors
    ///
    /// Returns [`ReadFailure`] when the arguments do not fit the tool, the
    /// repository is not one the project lists, the run has taken its share
    /// of snapshots, the snapshot is not available, or its files could not be
    /// read. Only a project that could not be read is a failure the model
    /// cannot fix.
    pub async fn call(&self, kind: Kind, mut args: Value) -> Result<String, ReadFailure> {
        let Some(Value::String(repository)) = args
            .as_object_mut()
            .and_then(|map| map.remove("repository"))
        else {
            return Err(ReadFailure::rejected(
                "`repository` is required, as the name of a repository the project lists",
            ));
        };
        let snapshot = self.snapshot(&repository).await?;

        // The tool's failures that a model cannot fix, such as a file that
        // cannot be read, still leave the run what Sync holds.
        tool::Reader::new(snapshot)
            .call(kind, args)
            .await
            .map_err(|failure| ReadFailure::rejected(failure.message))
    }

    /// Drops every snapshot the run took, so that none outlives it, and takes
    /// no more. A read still in flight, or one whose call was cancelled
    /// while a blocking read ran, keeps its snapshot until it ends.
    pub async fn release(&self) {
        let mut state = self.state.lock().await;
        state.closed = true;
        state.taken.clear();
    }

    /// Returns the snapshot of `repository`, taken now if the run has not.
    async fn snapshot(&self, repository: &str) -> Result<Arc<Snapshot>, ReadFailure> {
        // The lock is held while the adapter answers: a run takes at most
        // `MAX_REPOSITORIES` snapshots, so no call waits for more than those.
        let mut state = self.state.lock().await;
        if state.closed {
            return Err(ReadFailure::rejected(OVER_THE_LIMIT));
        }
        if state.listed.is_none() {
            state.listed = Some(self.listed().await?);
        }
        let name = state
            .listed
            .iter()
            .flatten()
            .find(|listed| listed.eq_ignore_ascii_case(repository))
            .cloned()
            .ok_or_else(|| ReadFailure::rejected(NOT_LISTED))?;
        let taken = state
            .taken
            .iter()
            .find(|(held, _)| *held == name)
            .map(|(_, taken)| taken.clone());
        let taken = match taken {
            Some(taken) => taken,
            None if state.taken.len() >= MAX_REPOSITORIES => {
                return Err(ReadFailure::rejected(OVER_THE_LIMIT));
            }
            None => {
                let taken = self.adapter.snapshot(&name).await.map(Arc::new);
                state.taken.push((name, taken.clone()));

                taken
            }
        };

        taken.map_err(|reason| ReadFailure::rejected(reason.to_string()))
    }

    /// Returns the repositories the project lists.
    async fn listed(&self) -> Result<Vec<String>, ReadFailure> {
        let projects = self
            .service
            .member_projects(self.access.member)
            .await
            .map_err(|_| ReadFailure::failed(PROJECT_UNREADABLE))?;

        Ok(projects
            .into_iter()
            .find(|project| project.id == self.access.project)
            .map_or_default(|project| project.repositories))
    }
}

/// Returns the definition of `kind`: the snapshot tool's own, whose arguments
/// also name the `repository` to read.
pub fn definition(kind: Kind) -> Definition {
    let mut definition = tool::definition(kind);
    definition.parameters["properties"]["repository"] = json!({
        "type": "string",
        "description": "A repository the project lists, as `owner/name`."
    });
    let mut required = vec![json!("repository")];
    required.extend(
        definition.parameters["required"]
            .as_array()
            .cloned()
            .unwrap_or_default(),
    );
    definition.parameters["required"] = Value::Array(required);

    definition
}

/// Adds the three repository tools of `repositories` to `tools`.
///
/// # Errors
///
/// Returns an error when the harness refuses a tool definition.
pub fn offer(
    tools: ToolSetBuilder,
    repositories: &Arc<Repositories>,
) -> Result<ToolSetBuilder, BoxError> {
    let mut tools = tools;
    for kind in Kind::ALL {
        let tool = definition(kind);
        tools = tools.handler(Arc::new(RepositoryTool {
            definition: ToolDefinition::new(tool.name, tool.description, tool.parameters)?,
            kind,
            repositories: Arc::clone(repositories),
        }));
    }

    Ok(tools)
}

/// One of the repository tools, as the harness hosts it.
struct RepositoryTool {
    definition: ToolDefinition,
    kind: Kind,
    repositories: Arc<Repositories>,
}

#[async_trait]
impl ToolHandler for RepositoryTool {
    fn definition(&self) -> ToolDefinition {
        self.definition.clone()
    }

    fn effects(&self) -> ToolEffects {
        ToolEffects::ReadOnly
    }

    async fn call(&self, args: Value, _ctx: ToolContext) -> Result<ToolOutput, ToolError> {
        match self.repositories.call(self.kind, args).await {
            Ok(answer) => Ok(ToolOutput::new(answer)),
            Err(failure) if failure.rejected => Err(ToolError::rejected(failure.message)),
            Err(failure) => Err(ToolError::failed(failure.message)),
        }
    }
}

#[cfg(test)]
#[path = "repository_test.rs"]
mod tests;
