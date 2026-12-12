//! Shared app-server runtime client scaffold.

use std::marker::PhantomData;
use std::sync::Arc;

use ag_contracts::{ReasoningLevel, SpeedMode, TurnUsage};
use ag_protocol::{
    ProtocolRequestProfile, ProtocolSchemaInstructionMode, SessionTurnKind, TurnPrompt,
};
use tokio::sync::mpsc;

use crate::app_server::{
    self, AppServerClient, AppServerError, AppServerFuture, AppServerSessionRegistry,
    AppServerStreamEvent, AppServerTurnRequest, AppServerTurnResponse, BorrowedAppServerFuture,
    TurnSteeringInbox, TurnSteeringRegistration, steering,
};

/// Provider hook surface for the shared app-server client lifecycle.
pub(crate) trait RuntimeClientProvider: Send + Sync + 'static {
    /// Provider-specific runtime state stored per Agentty session.
    type Runtime: RuntimeClientRuntime + 'static;

    /// User-facing provider label used by retry and lock errors.
    fn label() -> &'static str;

    /// Returns whether prompts should include transport-level schema text.
    fn schema_instruction_mode() -> ProtocolSchemaInstructionMode;

    /// Returns whether successful runtimes remain alive between turns.
    fn retain_runtime_after_turn() -> bool;

    /// Returns whether interactive turns accept user prompts while running.
    fn supports_steering() -> bool {
        false
    }

    /// Creates fresh conversation context on a compatible idle process.
    /// Returns false when the provider requires a process restart instead.
    fn reset_context<'scope>(
        _runtime: &'scope mut Self::Runtime,
        _request: &'scope AppServerTurnRequest,
    ) -> BorrowedAppServerFuture<'scope, Result<bool, AppServerError>> {
        Box::pin(async { Ok(false) })
    }

    /// Starts and bootstraps one provider runtime for a request.
    fn start_runtime(
        request: AppServerTurnRequest,
    ) -> AppServerFuture<Result<Self::Runtime, AppServerError>>;

    /// Runs one turn against an already-started provider runtime.
    ///
    /// `steering` is present only for interactive turns of providers that
    /// [support steering](Self::supports_steering); the turn delivers its
    /// prompts while running and answers each acknowledgement. One inbox
    /// spans every attempt of a request, so an attempt that starts over sends
    /// [`TurnSteeringInbox::prompt_with_accepted`] instead of `prompt` alone.
    fn run_turn<'scope>(
        runtime: &'scope mut Self::Runtime,
        prompt: &'scope TurnPrompt,
        options: RuntimeTurnOptions,
        stream_tx: mpsc::UnboundedSender<AppServerStreamEvent>,
        steering: Option<Arc<TurnSteeringInbox>>,
    ) -> BorrowedAppServerFuture<'scope, Result<(String, TurnUsage), AppServerError>>;
}

/// Request settings one provider turn runs with.
#[derive(Clone, Copy)]
pub(crate) struct RuntimeTurnOptions {
    /// Response profile whose schema the turn answers in.
    pub(crate) protocol_profile: ProtocolRequestProfile,
    /// Reasoning effort requested for the turn.
    pub(crate) reasoning_level: ReasoningLevel,
    /// Kind of session turn, which picks the optional fields of its schema;
    /// `None` offers them all.
    pub(crate) session_turn_kind: Option<SessionTurnKind>,
    /// Service speed requested for the turn.
    pub(crate) speed_mode: SpeedMode,
}

/// Runtime query and shutdown hooks shared by provider clients.
pub(crate) trait RuntimeClientRuntime: Send {
    /// Returns whether the runtime can serve one incoming request.
    fn matches_request(&self, request: &AppServerTurnRequest) -> bool;

    /// Returns the runtime OS process id, when available.
    fn pid(&self) -> Option<u32>;

    /// Returns the active provider-native conversation id, when available.
    fn provider_conversation_id(&self) -> Option<String>;

    /// Returns whether runtime startup restored provider-native context.
    fn restored_context(&self) -> bool;

    /// Terminates the runtime and waits for process exit.
    fn shutdown_runtime(&mut self) -> BorrowedAppServerFuture<'_, ()>;
}

/// Generic app-server client backed by provider-specific runtime hooks.
pub(crate) struct ProviderRuntimeClient<Provider: RuntimeClientProvider> {
    provider: PhantomData<Provider>,
    sessions: AppServerSessionRegistry<Provider::Runtime>,
}

impl<Provider: RuntimeClientProvider> ProviderRuntimeClient<Provider> {
    /// Creates an empty runtime registry for one provider.
    pub(crate) fn new() -> Self {
        Self {
            provider: PhantomData,
            sessions: AppServerSessionRegistry::new(Provider::label()),
        }
    }

    /// Runs one turn with automatic restart-and-retry on runtime failures.
    async fn run_turn_internal(
        sessions: &AppServerSessionRegistry<Provider::Runtime>,
        request: AppServerTurnRequest,
        stream_tx: &mpsc::UnboundedSender<AppServerStreamEvent>,
        retain_runtime: bool,
    ) -> Result<AppServerTurnResponse, AppServerError> {
        let stream_tx = stream_tx.clone();
        let shutdown_stream_tx = stream_tx.clone();
        let protocol_profile = request.request_kind.protocol_profile();
        let options = RuntimeTurnOptions {
            protocol_profile,
            reasoning_level: request.reasoning_level,
            session_turn_kind: request.session_turn_kind,
            speed_mode: request.speed_mode,
        };
        // The registration closes the inbox when this request settles.
        let steering = (Provider::supports_steering()
            && protocol_profile == ProtocolRequestProfile::SessionTurn)
            .then(|| sessions.turn_steering().register(&request.session_id));
        let steering_inbox = steering.as_ref().map(TurnSteeringRegistration::inbox);

        app_server::run_turn_with_restart_retry(
            sessions,
            request,
            app_server::RuntimeInspector {
                matches_request: Self::matches_request,
                pid: Self::pid,
                provider_conversation_id: Self::provider_conversation_id,
                retain_runtime_after_turn: retain_runtime || Provider::retain_runtime_after_turn(),
                restored_context: Self::restored_context,
            },
            Provider::schema_instruction_mode(),
            |request| {
                let request = request.clone();

                Provider::start_runtime(request)
            },
            move |runtime, prompt| {
                let stream_tx = stream_tx.clone();
                let _ = stream_tx.send(AppServerStreamEvent::PidUpdate(runtime.pid()));

                Provider::run_turn(runtime, prompt, options, stream_tx, steering_inbox.clone())
            },
            move |runtime| Self::shutdown_runtime(runtime, &shutdown_stream_tx),
        )
        .await
    }

    /// Resets an idle process before an isolated request; failed resets discard
    /// the process so stale conversation state can never reach the next turn.
    async fn prepare_isolated_runtime(
        sessions: &AppServerSessionRegistry<Provider::Runtime>,
        request: &AppServerTurnRequest,
    ) -> Result<(), AppServerError> {
        let Some(mut runtime) = sessions.take_session(&request.session_id)? else {
            return Ok(());
        };
        let reset = if runtime.matches_request(request) {
            Provider::reset_context(&mut runtime, request).await
        } else {
            Ok(false)
        };
        match reset {
            Ok(true) => {
                if let Err((error, mut runtime)) =
                    sessions.store_session_or_recover(request.session_id.clone(), runtime)
                {
                    runtime.shutdown_runtime().await;
                    return Err(error);
                }
            }
            Ok(false) | Err(_) => runtime.shutdown_runtime().await,
        }

        Ok(())
    }

    /// Returns whether the runtime can serve one incoming request.
    fn matches_request(runtime: &Provider::Runtime, request: &AppServerTurnRequest) -> bool {
        runtime.matches_request(request)
    }

    /// Returns the runtime OS process id, when available.
    fn pid(runtime: &Provider::Runtime) -> Option<u32> {
        runtime.pid()
    }

    /// Returns the active provider-native conversation id, when available.
    fn provider_conversation_id(runtime: &Provider::Runtime) -> Option<String> {
        runtime.provider_conversation_id()
    }

    /// Returns whether runtime startup restored provider-native context.
    fn restored_context(runtime: &Provider::Runtime) -> bool {
        runtime.restored_context()
    }

    /// Invalidates accounting before releasing a runtime PID, including while
    /// replacement startup or replay is still pending.
    fn shutdown_runtime<'scope>(
        runtime: &'scope mut Provider::Runtime,
        stream_tx: &mpsc::UnboundedSender<AppServerStreamEvent>,
    ) -> BorrowedAppServerFuture<'scope, ()> {
        let _ = stream_tx.send(AppServerStreamEvent::PidUpdate(None));

        runtime.shutdown_runtime()
    }
}

impl<Provider: RuntimeClientProvider> Default for ProviderRuntimeClient<Provider> {
    fn default() -> Self {
        Self::new()
    }
}

impl<Provider: RuntimeClientProvider> AppServerClient for ProviderRuntimeClient<Provider> {
    fn run_turn(
        &self,
        request: AppServerTurnRequest,
        stream_tx: mpsc::UnboundedSender<AppServerStreamEvent>,
    ) -> AppServerFuture<Result<AppServerTurnResponse, AppServerError>> {
        let sessions = self.sessions.clone();

        Box::pin(
            async move { Self::run_turn_internal(&sessions, request, &stream_tx, false).await },
        )
    }

    fn run_isolated_turn(
        &self,
        request: AppServerTurnRequest,
        stream_tx: mpsc::UnboundedSender<AppServerStreamEvent>,
    ) -> AppServerFuture<Result<AppServerTurnResponse, AppServerError>> {
        let sessions = self.sessions.clone();

        Box::pin(async move {
            Self::prepare_isolated_runtime(&sessions, &request).await?;
            Self::run_turn_internal(&sessions, request, &stream_tx, true).await
        })
    }

    fn run_retained_turn(
        &self,
        request: AppServerTurnRequest,
        stream_tx: mpsc::UnboundedSender<AppServerStreamEvent>,
    ) -> AppServerFuture<Result<AppServerTurnResponse, AppServerError>> {
        let sessions = self.sessions.clone();

        Box::pin(async move { Self::run_turn_internal(&sessions, request, &stream_tx, true).await })
    }

    fn steer_turn(
        &self,
        session_id: String,
        prompt: TurnPrompt,
    ) -> AppServerFuture<Result<(), AppServerError>> {
        let acknowledgement = self.sessions.turn_steering().submit(&session_id, prompt);

        Box::pin(steering::await_acknowledgement(acknowledgement))
    }

    fn shutdown_session(&self, session_id: String) -> AppServerFuture<()> {
        let sessions = self.sessions.clone();

        Box::pin(async move {
            let _ = sessions.cancel_active_turn(&session_id);

            let Ok(Some(mut session_runtime)) = sessions.take_session(&session_id) else {
                return;
            };

            session_runtime.shutdown_runtime().await;
        })
    }
}

#[cfg(test)]
#[path = "client_test.rs"]
mod tests;
