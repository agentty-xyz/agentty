//! Shared Agentty protocol models, schema helpers, and prompt payloads.
//!
//! This crate contains the transport-neutral wire contracts used between
//! Agentty frontends, session workflows, and provider adapters. It
//! intentionally avoids depending on the main `agentty` crate so future
//! frontends can reuse protocol parsing and turn-prompt serialization without
//! pulling in TUI state.

mod envelope;
mod fence;
mod graph_proposal;
mod model;
mod orchestrator;
mod parse;
mod prompt;
mod question;
mod review;
mod schema;
mod text;

pub use envelope::{
    ProtocolSchemaInstructionMode, build_protocol_repair_prompt,
    prepend_harness_protocol_instructions, prepend_protocol_instructions,
    prepend_protocol_refresh_reminder, prepend_response_contract, workspace_instructions,
};
pub use fence::{diff_fence, fenced_file};
pub use graph_proposal::{
    GraphProposal, GraphProposalContext, GraphProposalDependency, GraphProposalEnvironment,
    GraphProposalExecution, GraphProposalGate, GraphProposalInput, GraphProposalNode,
    GraphProposalOutcome, GraphProposalOutput, GraphProposalPostProcessing, GraphProposalResponse,
    GraphProposalTarget, GraphProposalTargetKind, GraphProposalWorkspaceAccess,
};
pub use model::{
    AgentResponse, AgentResponseParseError, ProtocolRequestProfile, ReviewCommentOutcome,
    ReviewCommentResolution, ReviewMetadata, SessionTurnKind, UtilityResponse,
};
pub use orchestrator::{
    GraphDirective, GraphDirectiveItem, GraphDirectiveKind, GraphDirectiveNode,
    InvalidGraphDirective, InvalidGraphDirectiveReason, OrchestratorBrief, OrchestratorBriefAgent,
    OrchestratorBriefCount, OrchestratorBriefEvent, OrchestratorBriefEventKind,
    OrchestratorBriefGraph, OrchestratorBriefLimits, OrchestratorBriefNode, OrchestratorBriefNote,
    OrchestratorBriefOutcome, OrchestratorBriefOutcomeState, OrchestratorBriefWaitingItem,
    OrchestratorBriefWaitingKind,
};
pub use parse::{
    format_protocol_parse_debug_details, parse_agent_response_strict,
    parse_protocol_response_strict,
};
pub use prompt::{
    TurnPrompt, TurnPromptAttachment, TurnPromptContentPart, TurnPromptTextSource,
    render_prompt_text_for_agent, split_turn_prompt_content,
};
pub use question::QuestionItem;
pub use review::{
    FocusedReview, FocusedReviewDecision, FocusedReviewEvidence, FocusedReviewSeverity,
    FocusedReviewSide, FocusedReviewSuggestion,
};
pub use schema::{
    SchemaRequiredPolicy, agent_response_output_schema, bounded_protocol_output_schema,
    bounded_turn_output_schema, protocol_output_schema, turn_output_schema,
};
pub(crate) use text::escaped_json_string;
pub use text::{escaped_json, is_hidden_character};
