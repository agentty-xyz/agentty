//! Verifies native subagent limits and the tool environment of build job
//! caps at the public provider command boundary.

use std::collections::BTreeMap;
use std::ffi::OsStr;
use std::num::NonZeroUsize;

use ag_agent::{BuildCommandRequest, create_backend};
use ag_contracts::{AgentRequestKind, PermissionMode, ReasoningLevel, SpeedMode, ToolEnvironment};
use ag_session::{AgentKind, test_support as model_fixture};
use tempfile::tempdir;

#[test]
fn build_job_caps_reach_the_provider_process_and_codex_shell_commands() {
    // Arrange
    let workspace = tempdir().expect("workspace should exist");
    let inherited = BTreeMap::from([
        ("CARGO_BUILD_JOBS".to_string(), "8".to_string()),
        ("MAKEFLAGS".to_string(), "-k -j8".to_string()),
        ("RUST_TEST_THREADS".to_string(), "2".to_string()),
    ]);
    let tool_environment =
        ToolEnvironment::with_build_jobs(NonZeroUsize::new(3).expect("job cap"), |name| {
            inherited.get(name).cloned()
        });
    // The user's lower `RUST_TEST_THREADS` is left alone, so it is not set.
    let expected = BTreeMap::from([
        ("AGENTTY_BUILD_JOBS", "3"),
        ("CARGO_BUILD_JOBS", "3"),
        ("MAKEFLAGS", "-k -j8 -j3"),
        ("NEXTEST_TEST_THREADS", "3"),
    ]);

    for (kind, model) in [
        (AgentKind::Codex, model_fixture::CODEX_MODEL_ID),
        (AgentKind::Claude, "claude-sonnet-5-5"),
    ] {
        // Act
        let command = create_backend(kind)
            .build_command(BuildCommandRequest {
                execution_policy: &ag_contracts::ExecutionPolicy::default(),
                attachments: &[],
                folder: workspace.path(),
                main_checkout_root: None,
                model,
                permission_mode: PermissionMode::AutoEdit,
                agent_profile_prompt: None,
                agent_profile_update: &ag_contracts::AgentDefinitionPromptUpdate::Unchanged,
                prompt: "Build the project",
                reasoning_level: ReasoningLevel::default(),
                replay_transcript: None,
                request_kind: &AgentRequestKind::SessionStart,
                session_turn_kind: Some(ag_protocol::SessionTurnKind::Chat),
                speed_mode: SpeedMode::default(),
                sync_mcp_config_path: None,
                sync_mcp_name: None,
                tool_environment: &tool_environment,
            })
            .expect("provider command should build");

        // Assert
        let environment = command
            .get_envs()
            .filter_map(|(name, value)| Some((name.to_str()?, value?.to_str()?)))
            .filter(|(name, _)| ag_contracts::BUILD_JOB_VARIABLES.contains(name))
            .collect::<BTreeMap<_, _>>();
        assert_eq!(environment, expected, "{kind}");
        let arguments = command
            .get_args()
            .filter_map(OsStr::to_str)
            .collect::<Vec<_>>();
        let policy_sets = arguments
            .windows(2)
            .filter(|pair| pair[0] == "-c")
            .filter_map(|pair| pair[1].strip_prefix("shell_environment_policy.set."))
            .collect::<Vec<_>>();
        if kind == AgentKind::Codex {
            assert_eq!(
                policy_sets,
                [
                    r#"AGENTTY_BUILD_JOBS="3""#,
                    r#"CARGO_BUILD_JOBS="3""#,
                    r#"MAKEFLAGS="-k -j8 -j3""#,
                    r#"NEXTEST_TEST_THREADS="3""#,
                ]
            );
        } else {
            assert_eq!(policy_sets, Vec::<&str>::new());
        }
    }
}

#[test]
fn native_subagent_limits_apply_to_new_resumed_and_utility_sessions() {
    // Arrange
    let workspace = tempdir().expect("workspace should exist");
    let request_kinds = [
        AgentRequestKind::SessionStart,
        AgentRequestKind::SessionResume,
        AgentRequestKind::UtilityPrompt,
        AgentRequestKind::FocusedReview,
    ];

    for (kind, model) in [
        (AgentKind::Codex, model_fixture::CODEX_MODEL_ID),
        (AgentKind::Claude, "claude-sonnet-5-5"),
    ] {
        let backend = create_backend(kind);
        for request_kind in &request_kinds {
            for permission_mode in PermissionMode::ALL {
                // Act
                let command = backend
                    .build_command(BuildCommandRequest {
                        execution_policy: &ag_contracts::ExecutionPolicy {
                            max_concurrent_subagents: std::num::NonZeroUsize::new(3),
                            ..ag_contracts::ExecutionPolicy::default()
                        },
                        attachments: &[],
                        folder: workspace.path(),
                        main_checkout_root: None,
                        model,
                        permission_mode,
                        agent_profile_prompt: None,
                        agent_profile_update: &ag_contracts::AgentDefinitionPromptUpdate::Unchanged,
                        prompt: "Inspect this project",
                        reasoning_level: ReasoningLevel::default(),
                        replay_transcript: None,
                        request_kind,
                        session_turn_kind: Some(ag_protocol::SessionTurnKind::Chat),
                        speed_mode: SpeedMode::default(),
                        sync_mcp_config_path: None,
                        sync_mcp_name: None,
                        tool_environment: &ToolEnvironment::default(),
                    })
                    .expect("provider command should build");

                // Assert
                assert_eq!(command.get_current_dir(), Some(workspace.path()));
                if kind == AgentKind::Codex {
                    let arguments = command.get_args().collect::<Vec<_>>();
                    assert!(arguments.windows(2).any(|pair| {
                        pair[0] == "-c" && pair[1] == "agents.max_concurrent_threads_per_session=3"
                    }));
                } else {
                    assert!(command.get_envs().any(|(key, value)| {
                        key == "CLAUDE_CODE_MAX_CONCURRENT_SUBAGENTS"
                            && value == Some(OsStr::new("3"))
                    }));
                }
            }
        }
    }
}
