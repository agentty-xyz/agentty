//! The planner under test: a model-backed [`Planner`] that is only a loop.
//!
//! It sends a model the planning guide and the idea as `prompt::render`
//! writes them, offers the five read-only tools of `planner::tool` over the
//! idea's own project, and turns the final text into a proposal with
//! `proposal_from_answer`. It adds no limit, no cost cap, and no repair of an
//! answer: the graded cases judge what the guide, the tools, and the schema
//! make a model do. Given a snapshot adapter, it also offers the three
//! repository tools of `planner::repository` and the prompt that names them.

use std::sync::Arc;

use ag_sync_types::proposal::Proposal;
use async_trait::async_trait;
use serde_json::Value;

use crate::agent::{Agent, Definition, ToolHandler};
use crate::planner::answer::{proposal_from_answer, proposal_schema_value};
use crate::planner::repository::{self, Repositories};
use crate::planner::tool::{Kind, Reader, definition};
use crate::planner::{PlanFailure, Planner, PlanningInput, prompt};
use crate::service::SyncService;
use crate::snapshot::RepositorySnapshots;
use crate::snapshot::tool::Kind as RepositoryKind;

/// What the planner answers when the model's session fails.
const MODEL_FAILED: &str = "The planner's model failed";

/// One of the planner's read-only tools, as the model sees it.
struct ReadTool {
    kind: Kind,
    reader: Arc<Reader>,
}

#[async_trait]
impl ToolHandler for ReadTool {
    fn definition(&self) -> Definition {
        let tool = definition(self.kind);

        Definition::new(tool.name, tool.description, tool.parameters)
    }

    async fn call(&self, arguments: Value) -> Result<String, String> {
        self.reader
            .call(self.kind, arguments)
            .await
            .map_err(|failure| failure.message)
    }
}

/// One of the repository tools, as the model sees it.
struct RepositoryTool {
    kind: RepositoryKind,
    repositories: Arc<Repositories>,
}

#[async_trait]
impl ToolHandler for RepositoryTool {
    fn definition(&self) -> Definition {
        let tool = repository::definition(self.kind);

        Definition::new(tool.name, tool.description, tool.parameters)
    }

    async fn call(&self, arguments: Value) -> Result<String, String> {
        self.repositories
            .call(self.kind, arguments)
            .await
            .map_err(|failure| failure.message)
    }
}

/// A planner that asks the chat-completions server at one address.
pub(crate) struct Driver {
    agent: Agent,
    service: Arc<SyncService>,
    snapshots: Option<Arc<dyn RepositorySnapshots>>,
}

impl Driver {
    /// Returns the planner that calls the server at `base_url` and reads
    /// projects through `service`.
    ///
    /// # Errors
    /// Returns why the HTTP client cannot be built.
    pub(crate) fn new(base_url: &str, service: Arc<SyncService>) -> Result<Self, String> {
        Ok(Self {
            agent: Agent::at(base_url)?,
            service,
            snapshots: None,
        })
    }

    /// Returns the planner that also reads the repositories a project lists
    /// through the snapshots `adapter` gives.
    pub(crate) fn reading(mut self, adapter: Arc<dyn RepositorySnapshots>) -> Self {
        self.snapshots = Some(adapter);

        self
    }
}

#[async_trait]
impl Planner for Driver {
    async fn plan(&self, input: PlanningInput) -> Result<Proposal, PlanFailure> {
        let repositories = self.snapshots.as_ref().map(|adapter| {
            Arc::new(Repositories::new(
                Arc::clone(adapter),
                Arc::clone(&self.service),
                input.access.clone(),
            ))
        });
        let reader = Arc::new(Reader::new(Arc::clone(&self.service), input.access));
        let mut tools: Vec<Arc<dyn ToolHandler>> = Kind::ALL
            .into_iter()
            .map(|kind| {
                Arc::new(ReadTool {
                    kind,
                    reader: Arc::clone(&reader),
                }) as Arc<dyn ToolHandler>
            })
            .collect();
        let message = match &repositories {
            Some(repositories) => {
                tools.extend(RepositoryKind::ALL.into_iter().map(|kind| {
                    Arc::new(RepositoryTool {
                        kind,
                        repositories: Arc::clone(repositories),
                    }) as Arc<dyn ToolHandler>
                }));

                prompt::render_with_repositories(&input.idea)
            }
            None => prompt::render(&input.idea),
        };
        let finished = self
            .agent
            .session(None, &message, &tools, Some(&proposal_schema_value()))
            .await;
        if let Some(repositories) = &repositories {
            repositories.release().await;
        }
        let answer = finished.answer.map_err(|_| PlanFailure {
            reason: MODEL_FAILED.to_owned(),
            retryable: true,
        })?;

        proposal_from_answer(serde_json::from_str(&answer).unwrap_or(Value::Null))
    }
}
