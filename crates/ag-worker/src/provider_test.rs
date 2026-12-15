//! Runtime configuration, provider discovery, and native harness unit tests.

use std::env;
use std::num::{NonZeroU64, NonZeroUsize};
use std::process::Command;

use ag_contracts::{
    AgentDefinitionPrompt, AgentError, AgentRequestKind, CommandScope, ExecutionPolicy,
    HostCacheSharing, McpPolicy, OneShotRequest, PermissionMode, ReasoningLevel, ResponseStyle,
    SandboxEscapes, SessionCommandRequest, SpeedMode, ToolPolicy, TurnContinuation, TurnRequest,
};
use ag_session::{AgentAvailabilityProbe, AgentCliInfo, AgentKind, AgentModel, HarnessModelStatus};

use crate::{
    HarnessCostCap, RealAgentAvailabilityProbe, RuntimeConfig, cleanup_session_worktree_artifacts,
    setup_backend, supports_turn_steering, uses_persistent_session,
};

#[tokio::test]
async fn session_commands_run_in_the_native_harness_sandbox_or_fail_without_it() {
    // Arrange
    let data_root = tempfile::tempdir().expect("data root");
    let workspace = tempfile::tempdir().expect("workspace");
    let status = Command::new("git")
        .args(["init", "-q"])
        .current_dir(workspace.path())
        .status()
        .expect("git init");
    assert!(status.success());
    let request = SessionCommandRequest {
        command: "printf hook; exit 1".to_string(),
        folder: workspace.path().to_path_buf(),
        scope: CommandScope::Session {
            host_caches: HostCacheSharing::PerSession,
            session_id: "session-1".to_string(),
        },
    };

    // Act
    let configured = RuntimeConfig::default()
        .with_native_harness(data_root.path().to_path_buf())
        .session_commands()
        .run(request.clone())
        .await
        .expect("command runs");
    let unconfigured = RuntimeConfig::default()
        .session_commands()
        .run(request)
        .await;

    // Assert
    assert_eq!(configured.exit_code, Some(1));
    assert_eq!(configured.output, "hook");
    assert!(matches!(
        unconfigured,
        Err(AgentError::Runtime(message)) if message.contains("in-process harness")
    ));
}

#[tokio::test]
async fn session_transcripts_read_native_history_or_nothing_without_it() {
    // Arrange
    let data_root = tempfile::tempdir().expect("data root");
    let configured = RuntimeConfig::default()
        .with_native_harness(data_root.path().to_path_buf())
        .session_transcripts();
    let unconfigured = RuntimeConfig::default().session_transcripts();

    // Act
    let never_ran = configured.load("session-1".to_string()).await;
    let invalid = configured.load("../escape".to_string()).await;
    let without_harness = unconfigured.load("session-1".to_string()).await;

    // Assert
    assert_eq!(never_ran.expect("no history"), Vec::new());
    assert!(matches!(
        invalid,
        Err(AgentError::Runtime(message)) if message.contains("Invalid harness session id")
    ));
    assert_eq!(without_harness.expect("no harness"), Vec::new());
}

#[test]
fn subagent_limit_replaces_only_policies_that_enforce_one() {
    // Arrange
    let original = RuntimeConfig::default()
        .with_execution_policy(AgentKind::Antigravity, ExecutionPolicy::default());
    let limit = NonZeroUsize::new(8).expect("limit is non-zero");

    // Act
    let changed = original.clone().with_max_concurrent_subagents(limit);

    // Assert
    for kind in [AgentKind::Claude, AgentKind::Codex] {
        let policy = changed.execution_policy(kind);
        assert_eq!(policy.max_concurrent_subagents, Some(limit));
        assert_eq!(policy.tools, original.execution_policy(kind).tools);
    }
    assert_eq!(
        changed.execution_policy(AgentKind::Antigravity),
        ExecutionPolicy::default()
    );
}

#[test]
fn worker_defaults_preserve_provider_policy_and_overrides_are_isolated() {
    // Arrange
    let original = RuntimeConfig::default();
    let selected = ExecutionPolicy {
        max_concurrent_subagents: NonZeroUsize::new(5),
        mcp: McpPolicy::Disabled,
        tools: ToolPolicy::AllowOnly(vec!["Read".into()]),
    };
    // Act
    let changed = original
        .clone()
        .with_execution_policy(AgentKind::Claude, selected.clone());
    // Assert
    assert_eq!(changed.execution_policy(AgentKind::Claude), selected);
    let claude = original.execution_policy(AgentKind::Claude);
    assert_eq!(claude.max_concurrent_subagents, NonZeroUsize::new(2));
    assert_eq!(claude.mcp, McpPolicy::Inherit);
    assert_eq!(
        claude.tools,
        ToolPolicy::AutoApprove(
            [
                "Bash",
                "Edit",
                "MultiEdit",
                "Write",
                "WebSearch",
                "WebFetch",
                "EnterPlanMode",
                "ExitPlanMode"
            ]
            .into_iter()
            .map(String::from)
            .collect()
        )
    );
    let codex = original.execution_policy(AgentKind::Codex);
    assert_eq!(codex.max_concurrent_subagents, NonZeroUsize::new(2));
    assert_eq!(changed.execution_policy(AgentKind::Codex), codex);
    assert_eq!(
        original.execution_policy(AgentKind::Antigravity),
        ExecutionPolicy::default()
    );
}

#[tokio::test]
async fn provider_discovery_uses_the_runtime_with_an_isolated_empty_search_path() {
    // Arrange: isolate PATH in a child so discovery never updates installed
    // CLIs.
    const MARKER: &str = "AG_WORKER_EMPTY_PROVIDER_PATH";
    if env::var_os(MARKER).is_some() {
        // Act / Assert
        assert_eq!(
            RealAgentAvailabilityProbe.available_agent_kinds(),
            [] as [AgentKind; 0]
        );
        assert_eq!(
            RealAgentAvailabilityProbe.available_agent_clis(),
            [] as [AgentCliInfo; 0]
        );
        assert!(matches!(
            setup_backend(AgentKind::Antigravity, std::path::Path::new(".")),
            Err(ag_contracts::AgentError::Backend(_))
        ));
        let harness_models = RealAgentAvailabilityProbe.native_harness_models().await;
        let muse = harness_models
            .iter()
            .find(|option| option.model == AgentModel::MuseSpark13)
            .expect("Muse is listed");
        assert_eq!(muse.status, HarnessModelStatus::Ready);
        assert!(harness_models.iter().all(|option| option.cost.is_paid()));
        let opened_urls = std::sync::Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
        let recorder = std::sync::Arc::clone(&opened_urls);
        let sign_in = RealAgentAvailabilityProbe
            .sign_in_chatgpt(Box::new(move |url| {
                recorder.lock().expect("opened lock").push(url);
            }))
            .await;
        assert!(sign_in.is_err_and(|error| !error.is_empty()));
        assert!(opened_urls.lock().expect("opened lock").is_empty());
        let saved = RealAgentAvailabilityProbe
            .save_harness_api_key("chatgpt", "key")
            .await;
        assert_eq!(
            saved,
            Err("The `chatgpt` provider takes no API key.".to_string())
        );
        return;
    }
    let auth_directory = tempfile::tempdir().expect("auth directory");
    let unreadable_auth_file = auth_directory.path().join("chatgpt.json");
    std::fs::write(&unreadable_auth_file, "not json").expect("unreadable sign-in");
    // Act
    let output = Command::new(env::current_exe().expect("test executable"))
        .args(["--exact", "provider::tests::provider_discovery_uses_the_runtime_with_an_isolated_empty_search_path"])
        .env("AGENTTY_ROOT", auth_directory.path())
        .env("CHATGPT_AUTH_FILE", &unreadable_auth_file)
        .env(MARKER, "1").env("PATH", "").env("MODEL_API_KEY", "test-key")
        .env("OPENAI_COMPATIBLE_BASE_URL", "http://127.0.0.1:9/v1").env_remove("OPENAI_COMPATIBLE_MODEL")
        .output().expect("isolated discovery");
    // Assert
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
}

#[test]
fn workspace_services_preserve_provider_capabilities_and_cleanup() {
    // Arrange
    let directory = tempfile::tempdir().expect("workspace");
    for kind in AgentKind::ALL {
        // Act
        let persistent = uses_persistent_session(*kind);
        // Assert: Antigravity readiness requires a discovered executable and
        // is tested separately with an isolated empty PATH.
        if *kind != AgentKind::Antigravity {
            assert!(setup_backend(*kind, directory.path()).is_ok());
        }
        assert_eq!(persistent, *kind != AgentKind::Claude);
        assert_eq!(
            supports_turn_steering(*kind),
            matches!(kind, AgentKind::Claude | AgentKind::Codex)
        );
    }
    // Act / Assert
    assert!(cleanup_session_worktree_artifacts(directory.path()).is_ok());
}

#[tokio::test]
async fn native_harness_configuration_runs_harness_work_in_process() {
    // Arrange
    let data_root = tempfile::tempdir().expect("data root");
    let config = RuntimeConfig::default()
        .with_native_harness(data_root.path().to_path_buf())
        .with_trusted_cargo_cache(data_root.path().join("cache"))
        .with_harness_cost_cap(HarnessCostCap::new(NonZeroU64::MIN));
    let (events, _events_rx) = tokio::sync::mpsc::unbounded_channel();
    let turn = TurnRequest {
        base_commit: None,
        context_compaction: ag_contracts::ContextCompaction::Off,
        delegation: ag_contracts::Delegation::Off,
        provider_call_budget: None,
        continuation: TurnContinuation::fresh(),
        execution_policy: ExecutionPolicy::default(),
        folder: data_root.path().to_path_buf(),
        main_checkout_root: None,
        model: "unlisted-model".to_string(),
        permission_mode: PermissionMode::ReadOnly,
        agent_profile: AgentDefinitionPrompt::default(),
        prompt: ag_protocol::TurnPrompt::from_text("Hi".to_string()),
        reasoning_level: ReasoningLevel::Low,
        request_kind: AgentRequestKind::SessionStart,
        response_style: ResponseStyle::Concise,
        sandbox_escapes: SandboxEscapes::Unavailable,
        session_turn_kind: ag_protocol::SessionTurnKind::Chat,
        host_caches: HostCacheSharing::PerSession,
        speed_mode: SpeedMode::Normal,
        sync_mcp: None,
        orchestrator_brief: None,
        task_context: None,
        task_milestone: None,
        tool_environment: ag_contracts::ToolEnvironment::default(),
    };
    let utility = OneShotRequest {
        activity_tx: None,
        attachments: Vec::new(),
        child_pid: None,
        execution_policy: ExecutionPolicy::default(),
        folder: data_root.path().to_path_buf(),
        harness: AgentKind::Harness.to_string(),
        instruction: None,
        model: "unlisted-model".to_string(),
        permission_mode: PermissionMode::ReadOnly,
        prompt: "Hi".to_string(),
        provider_call_budget: None,
        reasoning_level: ReasoningLevel::Low,
        request_kind: AgentRequestKind::UtilityPrompt,
        speed_mode: SpeedMode::Normal,
    };

    // Act
    let turn = config
        .factory
        .session(AgentKind::Harness)
        .run_turn("session".to_string(), turn, events)
        .await;
    let utility = config
        .factory
        .utility()
        .submit_cancellable(utility, tokio_util::sync::CancellationToken::new())
        .await;

    // Assert
    assert!(
        turn.expect_err("unlisted model should fail")
            .to_string()
            .contains("does not serve model")
    );
    assert!(
        utility
            .expect_err("unlisted model should fail")
            .to_string()
            .contains("does not serve model")
    );
    assert!(!uses_persistent_session(AgentKind::Harness));
}
