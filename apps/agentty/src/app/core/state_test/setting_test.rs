//! `App` subagent limit, Harness cost cap, and `tmux` launch configuration
//! setting unit tests.

use std::num::NonZeroU64;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use ag_contracts::CostCap;
use mockall::predicate::eq;

use super::super::AppClients;
use super::support::new_test_app_with_selected_session;
use crate::domain::agent::AgentKind;
use crate::domain::subagent::SubagentLimit;
use crate::infra::tmux::MockTmuxClient;

#[test]
/// Keeps a trusted Cargo cache only for a launch that names its Agentty
/// home.
fn trusted_cargo_cache_is_kept_only_when_composed() {
    // Arrange
    let clients = AppClients::new(Path::new("/agentty-home"));
    let without_cache = clients.cargo_cache_client.is_none();

    // Act
    let clients = clients.with_trusted_cargo_cache(Path::new("/agentty-home"));

    // Assert
    assert!(without_cache);
    assert!(clients.cargo_cache_client.is_some());
}

#[test]
fn max_concurrent_subagents_caps_every_harness_that_enforces_a_limit() {
    // Arrange
    let clients = AppClients::new(Path::new("/agentty-home"));

    // Act
    let clients = clients.with_max_concurrent_subagents(SubagentLimit::Eight);

    // Assert
    for kind in [AgentKind::Claude, AgentKind::Codex] {
        assert_eq!(
            clients
                .runtime_config
                .execution_policy(kind)
                .max_concurrent_subagents,
            Some(SubagentLimit::Eight.limit())
        );
    }
    assert_eq!(
        clients
            .runtime_config
            .execution_policy(AgentKind::Antigravity)
            .max_concurrent_subagents,
        None
    );
}

#[test]
fn harness_cost_cap_applies_only_to_the_harness_and_only_when_given() {
    // Arrange
    let cap = CostCap::new(NonZeroU64::MIN);
    let clients = AppClients::new(Path::new("/agentty-home"));

    // Act
    let uncapped = clients.with_harness_cost_cap(None);
    let capped = AppClients::new(Path::new("/agentty-home"))
        .with_max_concurrent_subagents(SubagentLimit::Eight)
        .with_harness_cost_cap(Some(cap.clone()));

    // Assert
    let harness = capped.runtime_config.execution_policy(AgentKind::Harness);
    assert_eq!(harness.cost_cap, Some(cap));
    assert_eq!(
        uncapped
            .runtime_config
            .execution_policy(AgentKind::Harness)
            .cost_cap,
        None
    );
    for kind in [AgentKind::Claude, AgentKind::Codex] {
        let policy = capped.runtime_config.execution_policy(kind);
        assert_eq!(policy.cost_cap, None);
        assert_eq!(
            policy.max_concurrent_subagents,
            Some(SubagentLimit::Eight.limit())
        );
    }
}

#[tokio::test]
async fn open_session_worktree_in_tmux_with_command_skips_blank_command() {
    // Arrange
    let session_folder = PathBuf::from("/tmp/session-empty-launch-configuration");
    let mut mock_tmux_client = MockTmuxClient::new();
    mock_tmux_client
        .expect_open_window_for_folder()
        .with(eq(session_folder))
        .times(1)
        .returning(|_| Box::pin(async { Some("@42".to_string()) }));
    mock_tmux_client.expect_run_command_in_window().times(0);
    let mut app = new_test_app_with_selected_session(
        PathBuf::from("/tmp/session-empty-launch-configuration"),
        "",
        Arc::new(mock_tmux_client),
    )
    .await;

    // Act
    app.open_session_worktree_in_tmux_with_command(Some("   "))
        .await;

    // Assert
    // Expectations are validated by `mockall`.
}
