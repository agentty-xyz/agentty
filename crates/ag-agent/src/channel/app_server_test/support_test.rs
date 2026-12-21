//! Turn-request, response, and PID-event fixtures shared by the app-server
//! channel tests.

use std::path::PathBuf;

use ag_contracts::test_support::token_usage;
use ag_contracts::{AgentRequestKind, ReasoningLevel, TurnEvent, TurnRequest};
use ag_session::test_support as model_fixture;
use tokio::sync::mpsc;

use crate::app_server::AppServerTurnResponse;

pub(super) fn make_turn_request() -> TurnRequest {
    TurnRequest {
        base_commit: None,
        context_compaction: ag_contracts::ContextCompaction::Off,
        delegation: ag_contracts::Delegation::Off,
        provider_call_budget: None,
        execution_policy: ag_contracts::ExecutionPolicy::default(),
        continuation: ag_contracts::TurnContinuation::fresh(),
        folder: PathBuf::from("/tmp"),
        main_checkout_root: Some(PathBuf::from("/tmp/main")),
        model: model_fixture::CODEX_MODEL_ID.to_string(),
        permission_mode: ag_contracts::PermissionMode::AutoEdit,
        agent_profile: ag_contracts::AgentDefinitionPrompt::default(),
        prompt: "Do something".into(),
        reasoning_level: ReasoningLevel::default(),
        request_kind: AgentRequestKind::SessionStart,
        response_style: ag_contracts::ResponseStyle::default(),
        sandbox_escapes: ag_contracts::SandboxEscapes::Unavailable,
        session_turn_kind: ag_protocol::SessionTurnKind::Chat,
        host_caches: ag_contracts::HostCacheSharing::PerSession,
        speed_mode: ag_contracts::SpeedMode::default(),
        sync_mcp: None,
        orchestrator_brief: None,
        task_context: None,
        task_milestone: None,
        tool_environment: ag_contracts::ToolEnvironment::default(),
    }
}

pub(super) fn make_ok_response(assistant_message: &str) -> AppServerTurnResponse {
    AppServerTurnResponse {
        assistant_message: assistant_message.to_string(),
        context_reset: false,
        pid: None,
        provider_conversation_id: None,
        usage: token_usage(model_fixture::CODEX_MODEL_ID, 10, 5),
    }
}

pub(super) fn collect_pid_updates(
    events: &mut mpsc::UnboundedReceiver<TurnEvent>,
) -> Vec<Option<u32>> {
    let mut pids = Vec::new();
    while let Ok(event) = events.try_recv() {
        if let TurnEvent::PidUpdate(pid) = event {
            pids.push(pid);
        }
    }

    pids
}
