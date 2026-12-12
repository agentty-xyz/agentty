//! Worker runtime configuration and provider setup, discovery, and cleanup
//! entry points.

use std::collections::BTreeMap;
use std::num::NonZeroUsize;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use ag_contracts::{
    AgentError, ExecutionPolicy, McpPolicy, SessionCommandClient, SessionTranscriptClient,
    ToolPolicy,
};
use ag_scheduler::SessionAdmission;
use ag_session::{
    AgentAvailabilityProbe, AgentCliInfo, AgentKind, ChatGptSignInOutcome, ChatGptSignInUrlHandler,
    HarnessModelOption,
};
use async_trait::async_trait;

/// Provider configuration used by the worker to compose its runtimes.
#[derive(Clone)]
pub struct RuntimeConfig {
    pub(crate) factory: ag_runtime::RuntimeFactory,
    pub(crate) policies: BTreeMap<String, ExecutionPolicy>,
    pub(crate) session_admission: SessionAdmission,
}

impl RuntimeConfig {
    /// Sets the concurrency limit shared by session clients built from this
    /// configuration. Existing clients retain their original admission pool.
    #[must_use]
    pub fn with_session_parallelism(mut self, limit: NonZeroUsize) -> Self {
        self.session_admission = SessionAdmission::new(limit);

        self
    }

    /// Enables in-process [`AgentKind::Harness`] sessions and utilities for
    /// subsequently constructed workers.
    ///
    /// Each session keeps its durable harness history in
    /// `<data_root>/<session id>/`; hosts remove that directory when they
    /// delete the session. Without this, harness work fails before execution.
    #[must_use]
    pub fn with_native_harness(mut self, data_root: PathBuf) -> Self {
        self.factory = self.factory.with_native_harness(data_root);

        self
    }

    /// Makes in-process [`AgentKind::Harness`] session turns of subsequently
    /// constructed workers copy from the per-project Cargo caches under
    /// `cache_root`, which the host fills with [`crate::TrustedCargoCache`]
    /// under the same root. Call it after [`Self::with_native_harness`],
    /// without which it has no effect.
    #[must_use]
    pub fn with_trusted_cargo_cache(mut self, cache_root: PathBuf) -> Self {
        self.factory = self.factory.with_trusted_cargo_cache(cache_root);

        self
    }

    /// Makes every in-process [`AgentKind::Harness`] session turn and
    /// utility run of subsequently constructed workers draw its model
    /// requests from `cost_cap`, whose clones share one account: the host
    /// keeps a clone to read what they spent. Call it after
    /// [`Self::with_native_harness`], without which it has no effect.
    #[must_use]
    pub fn with_harness_cost_cap(mut self, cost_cap: crate::HarnessCostCap) -> Self {
        self.factory = self.factory.with_harness_cost_cap(cost_cap);

        self
    }

    /// Replaces one harness's execution policy for subsequently constructed
    /// session and utility workers. Existing workers retain their snapshot.
    #[must_use]
    pub fn with_execution_policy(mut self, kind: AgentKind, policy: ExecutionPolicy) -> Self {
        self.policies.insert(kind.to_string(), policy);

        self
    }

    /// Replaces the subagent concurrency cap for every harness whose policy
    /// already enforces one, for subsequently constructed workers. Harnesses
    /// without subagent concurrency support keep inheriting their own
    /// configuration.
    #[must_use]
    pub fn with_max_concurrent_subagents(mut self, limit: NonZeroUsize) -> Self {
        for policy in self.policies.values_mut() {
            policy.max_concurrent_subagents = policy.max_concurrent_subagents.map(|_| limit);
        }

        self
    }

    /// Returns the client that runs host commands, such as a repository's
    /// Git hooks, inside the sandbox of a session's own commands. Commands
    /// need [`Self::with_native_harness`], which owns that sandbox and the
    /// session directories; without it, each fails before it runs.
    pub fn session_commands(&self) -> Arc<dyn SessionCommandClient> {
        self.factory.session_commands()
    }

    /// Returns the client that reads the durable transcripts of in-process
    /// [`AgentKind::Harness`] sessions; without
    /// [`Self::with_native_harness`], every read returns no turns.
    pub fn session_transcripts(&self) -> Arc<dyn SessionTranscriptClient> {
        self.factory.session_transcripts()
    }

    /// Returns the configured controls for one harness.
    pub fn execution_policy(&self, kind: AgentKind) -> ExecutionPolicy {
        self.policies
            .get(&kind.to_string())
            .cloned()
            .unwrap_or_default()
    }
}

impl Default for RuntimeConfig {
    fn default() -> Self {
        let subagents = NonZeroUsize::new(2);
        Self {
            factory: ag_runtime::RuntimeFactory::default(),
            session_admission: SessionAdmission::new(
                NonZeroUsize::new(8).unwrap_or(NonZeroUsize::MIN),
            ),
            policies: BTreeMap::from([
                (
                    AgentKind::Codex.to_string(),
                    ExecutionPolicy {
                        max_concurrent_subagents: subagents,
                        ..ExecutionPolicy::default()
                    },
                ),
                (
                    AgentKind::Claude.to_string(),
                    ExecutionPolicy {
                        max_concurrent_subagents: subagents,
                        mcp: McpPolicy::Inherit,
                        tools: ToolPolicy::AutoApprove(
                            [
                                "Bash",
                                "Edit",
                                "MultiEdit",
                                "Write",
                                "WebSearch",
                                "WebFetch",
                                "EnterPlanMode",
                                "ExitPlanMode",
                            ]
                            .into_iter()
                            .map(String::from)
                            .collect(),
                        ),
                    },
                ),
            ]),
        }
    }
}

/// Discovery boundary for applications; provider details stay in the runtime.
pub struct RealAgentAvailabilityProbe;

#[async_trait]
impl AgentAvailabilityProbe for RealAgentAvailabilityProbe {
    fn available_agent_kinds(&self) -> Vec<AgentKind> {
        ag_runtime::RealAgentAvailabilityProbe.available_agent_kinds()
    }

    fn available_agent_clis(&self) -> Vec<AgentCliInfo> {
        ag_runtime::RealAgentAvailabilityProbe.available_agent_clis()
    }

    async fn native_harness_models(&self) -> Vec<HarnessModelOption> {
        ag_runtime::RealAgentAvailabilityProbe
            .native_harness_models()
            .await
    }

    async fn sign_in_chatgpt(
        &self,
        on_url: ChatGptSignInUrlHandler,
    ) -> Result<ChatGptSignInOutcome, String> {
        ag_runtime::RealAgentAvailabilityProbe
            .sign_in_chatgpt(on_url)
            .await
    }

    async fn save_harness_api_key(&self, provider: &str, api_key: &str) -> Result<(), String> {
        ag_runtime::RealAgentAvailabilityProbe
            .save_harness_api_key(provider, api_key)
            .await
    }
}

/// Prepares a provider's workspace before work is admitted.
///
/// # Errors
/// Returns the runtime's normalized setup error.
pub fn setup_backend(kind: AgentKind, folder: &Path) -> Result<(), AgentError> {
    ag_runtime::setup_backend(kind, folder)
}

/// Whether resource accounting follows a retained provider process.
pub fn uses_persistent_session(kind: AgentKind) -> bool {
    ag_runtime::uses_persistent_session(kind)
}

/// Whether [`crate::SessionRunClient::steer`] can deliver prompts into this
/// harness's running session turns. Hosts queue prompts as later turns for
/// other harnesses.
pub fn supports_turn_steering(kind: AgentKind) -> bool {
    ag_runtime::supports_turn_steering(kind)
}

/// Reclaims runtime artifacts while deleting a settled session workspace.
///
/// # Errors
/// Returns the runtime artifact cleanup failure.
pub fn cleanup_session_worktree_artifacts(folder: &Path) -> Result<(), AgentError> {
    ag_runtime::cleanup_session_worktree_artifacts(folder)
}

#[cfg(test)]
#[path = "provider_test.rs"]
mod tests;
