//! Domain entities and pure business logic.

/// Workspace agent definitions and frontmatter parsing.
pub mod agent_profile;
pub mod composer;
/// Notices for telemetry signals whose OTLP exports fail.
pub mod export_failure_notice;
/// Warning for telemetry signals a launch's OTLP endpoint cannot route.
pub mod export_route_notice;
/// Short file descriptions read from leading source documentation.
pub mod file_description;
pub mod file_entry;
/// Writer and disk space limits on the resources graph nodes take.
pub mod graph_resource;
/// Harness models this launch offers and availability of Harness sessions.
pub mod harness;
/// Editable text-input state and cursor operations.
pub mod input;
/// What a graph node's automatic commit is doing, shown beside the node.
pub(crate) mod node_commit;
/// Persisted project entities and project-list ordering.
/// What a session tells a platform's Sync about its work.
pub mod platform_sync;
pub mod project;
pub mod question;
/// Validation of relay, pairing page, and platform addresses.
pub mod remote_url;
/// Live process-accounting projections.
pub mod resource;
pub mod review;
pub mod selection;
/// Session lifecycle entities, statistics, and identifiers.
pub mod session;
/// Canonical persisted session transcript messages.
pub mod session_message;
pub mod session_order;
pub mod session_usage;
pub mod setting;
/// User-selectable cap on concurrent provider-native subagents.
pub mod subagent;
pub mod theme;
/// Collapsible trajectory tree of a harness session's settled turns.
pub mod trajectory;
pub(crate) mod transcript_notice;
pub(crate) mod transient_message;
pub(crate) mod turn_summary;
pub(crate) mod turn_timeline;

/// Agent provider and model metadata used by the domain layer.
pub mod agent {
    pub use ag_contracts::{ReasoningLevel, ResponseStyle, SpeedMode};
    pub use ag_session::{
        AgentCliInfo, AgentCliVersion, AgentKind, AgentModel, AgentSelection,
        AgentSelectionMetadata, ConfiguredContextWindow, HarnessModelOption, HarnessModelStatus,
        MINIMUM_RUNNING_CONTEXT_WINDOW, ModelCost, ServedModel,
        parse_persisted_session_agent_model, resolve_agent_kind_for_model,
        resolve_agent_selection_for_model, resolve_model_for_available_agent_kinds,
        resolve_prompt_model_agent_kind,
    };
}

/// Agent permission mode metadata.
pub mod permission {
    pub use ag_contracts::PermissionMode;
}

/// Canonical turn prompt payload types.
pub mod turn_prompt {
    pub use ag_protocol::{
        TurnPrompt, TurnPromptAttachment, TurnPromptContentPart, TurnPromptTextSource,
        render_prompt_text_for_agent, split_turn_prompt_content,
    };
}
