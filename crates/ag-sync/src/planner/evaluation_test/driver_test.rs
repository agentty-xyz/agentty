//! The planner under test: a model-backed [`Planner`] that is only a loop.
//!
//! It sends a model the planning guide and the idea as `prompt::render`
//! writes them, offers the five read-only tools of `planner::tool` over the
//! idea's own project, and turns the final text into a proposal with
//! `proposal_from_answer`. It adds no limit, no cost cap, and no repair of an
//! answer: the graded cases judge what the guide, the tools, and the schema
//! make a model do.

use std::sync::Arc;

use ag_sync_types::proposal::Proposal;
use async_trait::async_trait;
use serde_json::Value;

use crate::agent::{Agent, Definition, ToolHandler};
use crate::planner::answer::{proposal_from_answer, proposal_schema_value};
use crate::planner::tool::{Kind, Reader, definition};
use crate::planner::{PlanFailure, Planner, PlanningInput, prompt};
use crate::service::SyncService;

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

/// A planner that asks the chat-completions server at one address.
pub(crate) struct Driver {
    agent: Agent,
    service: Arc<SyncService>,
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
        })
    }
}

#[async_trait]
impl Planner for Driver {
    async fn plan(&self, input: PlanningInput) -> Result<Proposal, PlanFailure> {
        let reader = Arc::new(Reader::new(Arc::clone(&self.service), input.access));
        let tools: Vec<Arc<dyn ToolHandler>> = Kind::ALL
            .into_iter()
            .map(|kind| {
                Arc::new(ReadTool {
                    kind,
                    reader: Arc::clone(&reader),
                }) as Arc<dyn ToolHandler>
            })
            .collect();
        let finished = self
            .agent
            .session(
                None,
                &prompt::render(&input.idea),
                &tools,
                Some(&proposal_schema_value()),
            )
            .await;
        let answer = finished.answer.map_err(|_| PlanFailure {
            reason: MODEL_FAILED.to_owned(),
            retryable: true,
        })?;

        proposal_from_answer(serde_json::from_str(&answer).unwrap_or(Value::Null))
    }
}
