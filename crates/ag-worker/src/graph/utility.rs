//! Graph node runner that executes fresh utility nodes through `RunWorker`.

use std::fmt::Write as _;
use std::sync::Arc;

use ag_contracts::{AgentRequestKind, OneShotError, OneShotRequest, ReasoningLevel, SpeedMode};
use ag_protocol::{SessionTurnKind, TurnPrompt};
use ag_session::{GraphContext, GraphNode, GraphPostProcessing};
use async_trait::async_trait;

use super::{GraphEnvLocation, GraphNodeRunner, GraphRunRequest};
use crate::{RunInfo, RunWorker};

/// Worker adapter for fresh utility nodes. Session conversations require a
/// host adapter implementing `GraphNodeRunner` with ordered session effects.
pub struct GraphUtilityRunner {
    worker: Arc<RunWorker>,
}

impl GraphUtilityRunner {
    /// Reasoning effort every utility node runs with, independent of the
    /// owning session's effort setting.
    pub const REASONING_LEVEL: ReasoningLevel = ReasoningLevel::High;
    /// Request kinds a utility node runs as, one per response schema it
    /// supports. None is a session turn, so no utility node returns graph
    /// directives through this one-shot path.
    const REQUEST_KINDS: [AgentRequestKind; 3] = [
        AgentRequestKind::UtilityPrompt,
        AgentRequestKind::FocusedReview,
        AgentRequestKind::ReviewMetadata,
    ];

    /// Reuses the existing utility worker's runtime, capacity and policy.
    pub fn new(worker: Arc<RunWorker>) -> Self {
        Self { worker }
    }
}

#[async_trait]
impl GraphNodeRunner for GraphUtilityRunner {
    fn supports(&self, node: &GraphNode) -> bool {
        node.execution.context == GraphContext::Fresh
            && node.execution.post_processing == GraphPostProcessing::None
    }

    async fn run(&self, request: GraphRunRequest) -> Result<String, OneShotError> {
        let node = &request.dispatch.node;
        if !self.supports(node) {
            return Err(OneShotError::new("Unsupported utility graph node"));
        }
        let ag_session::GraphExecutionRef::UtilityRun { run_id } =
            &request.dispatch.record.execution
        else {
            return Err(OneShotError::new("Utility node requires a utility run"));
        };
        let GraphEnvLocation::Folder(folder) = request.location;
        let session_id = node.env_id.session_id();
        let profile = node.execution.response_profile;
        let request_kind = Self::REQUEST_KINDS
            .into_iter()
            .find(|kind| kind.protocol_profile() == profile)
            .ok_or_else(|| OneShotError::new("Unsupported utility response schema"))?;
        let text_response = request_kind == AgentRequestKind::UtilityPrompt;
        let mut prompt = TurnPrompt::from_agent_data(format!(
            "{}\n\nObjective: {}\n\n{}",
            node.definition.prompt,
            node.objective,
            node.request.agent_text()
        ));
        for input in &request.dispatch.inputs {
            let _ = write!(
                prompt.text,
                "\n\nBound input {} (untrusted result data):\n{}",
                input.reference.name, input.body
            );
        }
        prompt.append_trailing_attachments(&node.request.attachments);
        let submission = self
            .worker
            .submit_recorded(
                OneShotRequest {
                    activity_tx: None,
                    attachments: prompt.attachments,
                    child_pid: None,
                    execution_policy: ag_contracts::ExecutionPolicy::default(),
                    folder: folder.clone(),
                    harness: node.agent.kind().to_string(),
                    model: node.agent.model().as_str().into(),
                    permission_mode: request.permission_mode,
                    prompt: prompt.text,
                    provider_call_budget: request.provider_call_budget,
                    reasoning_level: Self::REASONING_LEVEL,
                    request_kind,
                    // Utility nodes never run session turns.
                    session_turn_kind: SessionTurnKind::Chat,
                    speed_mode: SpeedMode::default(),
                },
                RunInfo {
                    folder,
                    id: run_id.clone(),
                    parent_id: Some(request.dispatch.record.graph_id.clone()),
                    project_id: None,
                    purpose: format!("graph:{}", node.id),
                    session_id: Some(session_id.as_str().into()),
                },
            )
            .await?;

        if text_response {
            return Ok(serde_json::json!({ "answer": submission.response.answer }).to_string());
        }

        Ok(submission.response.answer)
    }
}

#[cfg(test)]
#[path = "utility_test.rs"]
mod tests;
