//! Correlation of harness lifecycle events into the turn and tool call
//! they belong to, shared by the OpenTelemetry metric and trace projections.

use std::collections::HashMap;

use crate::lifecycle::{LifecycleEventKind, LifecycleId};
use crate::tool::DELEGATE_NAME;

/// Tracks the open turns and tool calls of one ordered lifecycle stream.
///
/// Each projection owns one correlator, feeds it every event, and keeps only
/// its own instruments or spans. A turn is tracked from its start to its
/// completion or failure, and a tool call from its request inside a tracked
/// turn to its completion, denial, or failure, or to the end of its turn, so
/// a finished, failed, or cancelled lifecycle leaves nothing behind.
#[derive(Default)]
pub(crate) struct LifecycleCorrelator {
    tools: HashMap<LifecycleId, CorrelatedTool>,
    turns: HashMap<LifecycleId, TurnCalls>,
}

impl LifecycleCorrelator {
    /// Applies one event and returns the fact it resolves to, or `None` for
    /// an event that resolves to none or belongs to an untracked turn or
    /// tool call.
    pub(crate) fn observe(&mut self, event: &LifecycleEventKind) -> Option<Correlation> {
        match event {
            LifecycleEventKind::TurnStarted { turn_id } => {
                self.turns.insert(*turn_id, TurnCalls::default());

                None
            }
            LifecycleEventKind::TurnCompleted { turn_id, .. }
            | LifecycleEventKind::TurnFailed { turn_id, .. } => self.end_turn(*turn_id),
            LifecycleEventKind::ModelRequestStarted {
                turn_id: Some(turn_id),
                ..
            } => {
                if let Some(turn) = self.turns.get_mut(turn_id) {
                    turn.inference_calls += 1;
                }

                None
            }
            LifecycleEventKind::ToolRequested {
                delegate_call_id,
                provider_call_id,
                tool_call_id,
                tool_name,
                turn_id,
            } => {
                if let Some(turn) = self.turns.get_mut(turn_id) {
                    turn.tool_calls += 1;
                    self.tools.insert(
                        *tool_call_id,
                        CorrelatedTool {
                            delegate_call_id: delegate_call_id.clone(),
                            name: tool_name.clone(),
                            provider_call_id: provider_call_id.clone(),
                            started: false,
                            turn_id: *turn_id,
                        },
                    );
                }

                None
            }
            LifecycleEventKind::ToolStarted { tool_call_id, .. } => {
                let tool = self
                    .tools
                    .get_mut(tool_call_id)
                    .filter(|tool| !tool.started)?;
                tool.started = true;

                Some(Correlation::ToolStarted(tool.clone()))
            }
            LifecycleEventKind::ToolCompleted { tool_call_id, .. }
            | LifecycleEventKind::ToolDenied { tool_call_id, .. }
            | LifecycleEventKind::ToolFailed { tool_call_id, .. } => {
                self.tools.remove(tool_call_id).map(Correlation::ToolEnded)
            }
            LifecycleEventKind::ModelRequestStarted { turn_id: None, .. }
            | LifecycleEventKind::ModelRequestCompleted { .. }
            | LifecycleEventKind::ModelRequestFailed { .. }
            | LifecycleEventKind::ModelRequestCancelled { .. }
            | LifecycleEventKind::ContextOverflowRetried { .. }
            | LifecycleEventKind::StructuredOutputFellBack { .. }
            | LifecycleEventKind::ToolCallsRepeated { .. }
            | LifecycleEventKind::ContextSummaryStarted { .. }
            | LifecycleEventKind::ContextSummaryCompleted { .. }
            | LifecycleEventKind::ContextSummaryFailed { .. } => None,
        }
    }

    /// Returns the started, still open `delegate` call that the turn
    /// `turn_id`'s own model made with the provider identifier
    /// `provider_call_id`. A child's calls never match, even when a server
    /// that numbers identifiers per response gives one the same identifier.
    pub(crate) fn started_delegate(
        &self,
        turn_id: LifecycleId,
        provider_call_id: &str,
    ) -> Option<LifecycleId> {
        self.tools.iter().find_map(|(tool_call_id, tool)| {
            (tool.started
                && tool.turn_id == turn_id
                && tool.delegate_call_id.is_none()
                && tool.name == DELEGATE_NAME
                && tool.provider_call_id == provider_call_id)
                .then_some(*tool_call_id)
        })
    }

    /// Forgets a turn with the tool calls it still holds.
    fn end_turn(&mut self, turn_id: LifecycleId) -> Option<Correlation> {
        let calls = self.turns.remove(&turn_id)?;
        self.tools.retain(|_, tool| tool.turn_id != turn_id);

        Some(Correlation::TurnEnded(calls))
    }
}

/// What one lifecycle event resolved to.
pub(crate) enum Correlation {
    /// A tracked tool call completed, was denied, or failed.
    ToolEnded(CorrelatedTool),
    /// A tracked tool call started executing, for the first time.
    ToolStarted(CorrelatedTool),
    /// A tracked turn completed or failed, with the calls counted in it.
    TurnEnded(TurnCalls),
}

/// One tool call requested inside a tracked turn.
#[derive(Clone)]
pub(crate) struct CorrelatedTool {
    /// Provider identifier of the `delegate` call whose child loop made
    /// this call, or `None` for a call the turn's own model made.
    pub(crate) delegate_call_id: Option<String>,
    /// Function name the model requested.
    pub(crate) name: String,
    /// Provider-assigned identifier of the call.
    pub(crate) provider_call_id: String,
    /// Whether the call started executing.
    pub(crate) started: bool,
    /// Owning turn.
    pub(crate) turn_id: LifecycleId,
}

/// Calls counted in one turn.
#[derive(Default)]
pub(crate) struct TurnCalls {
    /// Model requests started in the turn.
    pub(crate) inference_calls: u64,
    /// Tool calls the model requested in the turn.
    pub(crate) tool_calls: u64,
}

#[cfg(test)]
#[path = "correlator_test.rs"]
mod tests;
