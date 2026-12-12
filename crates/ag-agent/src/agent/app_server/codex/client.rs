//! Codex app-server client orchestration.

use std::sync::Arc;

use ag_contracts::TurnUsage;
use ag_protocol::{ProtocolSchemaInstructionMode, TurnPrompt};
use ag_session::AgentKind;
use tokio::sync::mpsc;

use super::super::client::{
    ProviderRuntimeClient, RuntimeClientProvider, RuntimeClientRuntime, RuntimeTurnOptions,
};
use super::super::stdio_transport::AppServerStdioTransport;
use super::lifecycle::{self, CodexRuntimeState};
use crate::app_server::{
    AppServerError, AppServerFuture, AppServerStreamEvent, AppServerTurnRequest,
    BorrowedAppServerFuture, TurnSteeringInbox,
};
use crate::{agent, app_server_transport};

/// Production [`AppServerClient`] backed by `codex app-server` process
/// instances.
pub(crate) type RealCodexAppServerClient = ProviderRuntimeClient<CodexRuntimeProvider>;

/// Codex hooks used by the shared app-server runtime client.
pub(crate) struct CodexRuntimeProvider;

impl RuntimeClientProvider for CodexRuntimeProvider {
    type Runtime = CodexSessionRuntime;

    fn label() -> &'static str {
        "Codex"
    }

    fn schema_instruction_mode() -> ProtocolSchemaInstructionMode {
        agent::protocol_schema_instruction_mode(AgentKind::Codex)
    }

    fn retain_runtime_after_turn() -> bool {
        true
    }

    fn supports_steering() -> bool {
        true
    }

    fn reset_context<'scope>(
        runtime: &'scope mut Self::Runtime,
        request: &'scope AppServerTurnRequest,
    ) -> BorrowedAppServerFuture<'scope, Result<bool, AppServerError>> {
        Box::pin(async move {
            runtime.state.thread_id = lifecycle::start_thread(
                &mut runtime.transport,
                &request.folder,
                &request.model,
                request.permission_mode,
                request.reasoning_level,
                request.speed_mode,
            )
            .await?;
            runtime.state.latest_input_tokens = 0;
            runtime.state.restored_context = false;
            runtime.state.usage = super::usage::UsageTracker::default();

            Ok(true)
        })
    }

    fn start_runtime(
        request: AppServerTurnRequest,
    ) -> AppServerFuture<Result<Self::Runtime, AppServerError>> {
        Box::pin(async move {
            lifecycle::start_runtime(&request)
                .await
                .map(CodexSessionRuntime::from_parts)
        })
    }

    fn run_turn<'scope>(
        runtime: &'scope mut Self::Runtime,
        prompt: &'scope TurnPrompt,
        options: RuntimeTurnOptions,
        stream_tx: mpsc::UnboundedSender<AppServerStreamEvent>,
        steering: Option<Arc<TurnSteeringInbox>>,
    ) -> BorrowedAppServerFuture<'scope, Result<(String, TurnUsage), AppServerError>> {
        Box::pin(async move {
            lifecycle::run_turn_with_runtime(
                &mut runtime.transport,
                &mut runtime.state,
                prompt,
                lifecycle::CodexTurnOptions {
                    protocol_profile: options.protocol_profile,
                    reasoning_level: options.reasoning_level,
                    session_turn_kind: options.session_turn_kind,
                    speed_mode: options.speed_mode,
                    steering: steering.as_deref(),
                },
                stream_tx,
            )
            .await
        })
    }
}

/// Active Codex app-server session runtime.
pub(crate) struct CodexSessionRuntime {
    child: app_server_transport::AppServerRuntimeChild,
    state: CodexRuntimeState,
    transport: AppServerStdioTransport,
}

impl CodexSessionRuntime {
    /// Wraps one bootstrapped Codex app-server process with its transport and
    /// thread state.
    fn from_parts(
        (child, transport, state): (
            app_server_transport::AppServerRuntimeChild,
            AppServerStdioTransport,
            CodexRuntimeState,
        ),
    ) -> Self {
        Self {
            child,
            state,
            transport,
        }
    }
}

impl RuntimeClientRuntime for CodexSessionRuntime {
    fn matches_request(&self, request: &AppServerTurnRequest) -> bool {
        self.state.execution_policy == request.execution_policy
            && self.state.folder == request.folder
            && self.state.model == request.model
            && self.state.permission_mode == request.permission_mode
            && self.state.sync_mcp.as_ref()
                == crate::agent::sync_mcp::effective_sync_mcp(
                    request.sync_mcp.as_ref(),
                    &request.execution_policy,
                    request.permission_mode,
                )
            && self.state.tool_environment == request.tool_environment
    }

    fn pid(&self) -> Option<u32> {
        self.child.id()
    }

    fn provider_conversation_id(&self) -> Option<String> {
        if self.state.thread_id.is_empty() {
            None
        } else {
            Some(self.state.thread_id.clone())
        }
    }

    fn restored_context(&self) -> bool {
        self.state.restored_context
    }

    fn shutdown_runtime(&mut self) -> BorrowedAppServerFuture<'_, ()> {
        Box::pin(async move {
            self.transport.close_stdin();
            app_server_transport::shutdown_child(&mut self.child).await;
        })
    }
}

#[cfg(test)]
#[path = "client_test.rs"]
mod tests;
