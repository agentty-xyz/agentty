//! `SettingsManager` tests for settings rows, defaults, persisted values, and
//! role model selection.

use ag_contracts::{ContextCompaction, HostCacheSharing};
use ag_session::{AgentSelectionMetadata, test_support as model_fixture};

use super::super::{
    SettingsManager, load_default_fast_agent_setting, load_default_smart_agent_setting,
    load_default_smart_model_setting, load_max_concurrent_subagents_setting,
    load_session_context_compaction, normalized_speed_mode, selectable_model_options,
};
use super::support::{
    assert_role_defaults_persisted, new_settings_manager, select_row, settings_manager,
    test_services, test_services_with_available_agent_kinds,
};
use crate::app::AppServices;
use crate::db::AppRepositories;
use crate::domain::agent::{
    AgentKind, AgentModel, AgentSelection, HarnessModelStatus, ModelCost, ReasoningLevel, SpeedMode,
};
use crate::domain::graph_resource::{DiskSpaceFloor, GraphWriterLimit};
use crate::domain::setting::SettingName;
use crate::domain::subagent::SubagentLimit;
use crate::domain::theme::ColorTheme;
use crate::presentation::setting::SettingsOperation;
use crate::test_support::enable_tracing_log_fallback;

/// Ensures Fast survives only on models that support it; other models keep
/// `Normal` instead of switching to a Fast-capable model.
#[test]
fn speed_defaults_keep_fast_only_on_models_with_fast_support() {
    // Arrange
    let codex_sol = AgentSelection::new(AgentKind::Codex, AgentModel::Gpt61Sol);
    let codex_spark = AgentSelection::new(AgentKind::Codex, AgentModel::Gpt53CodexSpark);
    let claude_fable = AgentSelection::new(AgentKind::Claude, AgentModel::ClaudeFable52);
    let antigravity = AgentSelection::new(AgentKind::Antigravity, AgentModel::Gemini4Argon);

    // Act
    let fast_sol = normalized_speed_mode(codex_sol, SpeedMode::Fast);
    let fast_spark = normalized_speed_mode(codex_spark, SpeedMode::Fast);
    let fast_fable = normalized_speed_mode(claude_fable, SpeedMode::Fast);
    let fast_antigravity = normalized_speed_mode(antigravity, SpeedMode::Fast);
    let normal_sol = normalized_speed_mode(codex_sol, SpeedMode::Normal);

    // Assert
    assert_eq!(fast_sol, SpeedMode::Fast);
    assert_eq!(fast_spark, SpeedMode::Normal);
    assert_eq!(fast_fable, SpeedMode::Normal);
    assert_eq!(fast_antigravity, SpeedMode::Normal);
    assert_eq!(normal_sol, SpeedMode::Normal);
}

#[test]
fn settings_rows_include_role_model_coauthor_launch_and_auto_address_options() {
    // Arrange
    let manager = new_settings_manager();

    // Act
    let rows = manager.settings_rows();

    // Assert
    assert_eq!(rows.len(), 12);
    assert_eq!(rows[0].0, "Theme");
    assert_eq!(rows[1].0, "Max Subagents");
    assert_eq!(rows[2], ("Graph Writers", "Auto".to_string()));
    assert_eq!(rows[3], ("Free Disk Floor", "20 GiB".to_string()));
    assert_eq!(rows[4].0, "Default Smart Model");
    assert_eq!(rows[5].0, "Default Fast Model");
    assert_eq!(rows[6].0, "Default Review Model");
    assert_eq!(rows[7].0, "Coauthored by Agentty");
    assert_eq!(rows[8].0, "Launch Configurations");
    assert_eq!(rows[9].0, "Default Response Style");
    assert_eq!(rows[10].0, "Auto Address Comments");
    assert_eq!(rows[11].0, "Share Host Caches");
}

#[test]
fn settings_rows_show_empty_placeholder_for_launch_configuration() {
    // Arrange
    let manager = new_settings_manager();

    // Act
    let rows = manager.settings_rows();

    // Assert
    assert_eq!(rows[8].1, "(none)");
}

#[test]
fn settings_rows_show_single_launch_configuration_summary() {
    // Arrange
    let mut manager = new_settings_manager();
    manager.fixture_view_mut().launch_configuration = "http://localhost:5173".to_string();

    // Act
    let rows = manager.settings_rows();

    // Assert
    assert_eq!(rows[8].1, "http://localhost:5173");
}

#[test]
fn settings_rows_show_multiple_launch_configuration_summary() {
    // Arrange
    let mut manager = new_settings_manager();
    manager.fixture_view_mut().launch_configuration =
        "cargo test\nnpm run dev\nlazygit".to_string();

    // Act
    let rows = manager.settings_rows();

    // Assert
    assert_eq!(rows[8].1, "cargo test (+2 more)");
}

#[test]
fn settings_rows_show_last_used_model_as_default_value_when_enabled() {
    // Arrange
    let mut manager = new_settings_manager();
    manager.fixture_view_mut().use_last_used_model_as_default = true;

    // Act
    let rows = manager.settings_rows();

    // Assert
    assert_eq!(rows[4].1, "Last used model as default [high]");
}

#[test]
fn settings_rows_show_default_smart_model_with_agent_prefix() {
    // Arrange
    let mut manager = new_settings_manager();
    manager.fixture_view_mut().default_smart_selection =
        AgentSelection::new(AgentKind::Antigravity, AgentModel::Gemini4Argon);

    // Act
    let rows = manager.settings_rows();

    // Assert
    assert_eq!(rows[4].1, "antigravity/gemini-4-argon [high]");
}

#[test]
fn settings_rows_show_default_fast_model_value() {
    // Arrange
    let mut manager = new_settings_manager();
    manager.fixture_view_mut().default_fast_selection = model_fixture::codex_selection();

    // Act
    let rows = manager.settings_rows();

    // Assert
    assert_eq!(
        rows[5].1,
        format!("codex/{} [low, Normal]", model_fixture::CODEX_MODEL_ID)
    );
}

#[test]
fn settings_rows_show_coauthored_by_agentty_value() {
    // Arrange
    let mut manager = new_settings_manager();
    manager.fixture_view_mut().include_coauthored_by_agentty = false;

    // Act
    let rows = manager.settings_rows();

    // Assert
    assert_eq!(rows[7].1, "Disabled");
}

#[test]
fn settings_rows_show_theme_value() {
    // Arrange
    let mut manager = new_settings_manager();
    manager.fixture_view_mut().theme = ColorTheme::Green;

    // Act
    let rows = manager.settings_rows();

    // Assert
    assert_eq!(rows[0].1, "Agentty Green");
}

#[tokio::test]
async fn settings_manager_new_persists_replacements_for_retired_model_defaults() {
    // Arrange
    let available_agent_kinds = vec![AgentKind::Codex, AgentKind::Antigravity, AgentKind::Claude];
    let (services, project_id) =
        test_services_with_available_agent_kinds(available_agent_kinds).await;
    services
        .db()
        .settings()
        .upsert_project_settings(
            project_id,
            vec![
                (SettingName::DefaultSmartModel, "gemini-3.1-pro".to_string()),
                (
                    SettingName::DefaultFastModel,
                    "gemini-3-flash-preview".to_string(),
                ),
                (
                    SettingName::DefaultReviewModel,
                    "claude-opus-4-6".to_string(),
                ),
            ],
        )
        .await
        .expect("failed to persist retired model defaults");

    // Act
    let manager = settings_manager(&services, project_id).await;
    let settings = manager.settings();

    // Assert
    assert_eq!(
        settings.default_smart_selection,
        AgentSelection::new(AgentKind::Antigravity, AgentModel::Gemini4Argon)
    );
    assert_eq!(
        settings.default_fast_selection,
        AgentSelection::new(AgentKind::Antigravity, AgentModel::Gemini38Flash)
    );
    assert_eq!(
        settings.default_review_selection,
        AgentSelection::new(AgentKind::Claude, AgentModel::ClaudeOpus55)
    );

    let expected_persisted_settings = [
        (
            SettingName::DefaultSmartModel,
            AgentModel::Gemini4Argon.as_str(),
        ),
        (
            SettingName::DefaultSmartAgent,
            AgentKind::Antigravity.name(),
        ),
        (
            SettingName::DefaultFastModel,
            AgentModel::Gemini38Flash.as_str(),
        ),
        (SettingName::DefaultFastAgent, AgentKind::Antigravity.name()),
        (
            SettingName::DefaultReviewModel,
            AgentModel::ClaudeOpus55.as_str(),
        ),
        (SettingName::DefaultReviewAgent, AgentKind::Claude.name()),
    ];

    for (setting_name, expected_value) in expected_persisted_settings {
        assert_eq!(
            services
                .db()
                .settings()
                .get_project_setting(project_id, setting_name)
                .await
                .expect("failed to load migrated project setting"),
            Some(expected_value.to_string())
        );
    }
}

#[tokio::test]
async fn settings_manager_preserves_retired_default_when_provider_is_unavailable() {
    // Arrange
    let repositories = AppRepositories::in_memory().await.expect("db should open");
    let project_id = repositories
        .projects()
        .upsert_project("/tmp/test", None)
        .await
        .expect("failed to upsert project");
    repositories
        .settings()
        .upsert_project_setting(project_id, SettingName::DefaultSmartModel, "gpt-5.5")
        .await
        .expect("failed to persist retired smart model");

    // Act
    let unavailable_manager = SettingsManager::from_repositories(
        repositories.clone(),
        vec![AgentKind::Claude],
        Vec::new(),
        project_id,
    )
    .await;
    let persisted_model = repositories
        .settings()
        .get_project_setting(project_id, SettingName::DefaultSmartModel)
        .await
        .expect("failed to load migrated smart model");
    let persisted_agent = repositories
        .settings()
        .get_project_setting(project_id, SettingName::DefaultSmartAgent)
        .await
        .expect("failed to load migrated smart agent");

    // Assert
    assert_eq!(
        unavailable_manager.default_smart_selection,
        AgentSelection::new(AgentKind::Claude, AgentModel::ClaudeFable52)
    );
    assert_eq!(
        persisted_model.as_deref(),
        Some(model_fixture::CODEX_MODEL.as_str())
    );
    assert_eq!(persisted_agent.as_deref(), Some(AgentKind::Codex.name()));

    // Act
    let available_manager = SettingsManager::from_repositories(
        repositories,
        vec![AgentKind::Codex, AgentKind::Claude],
        Vec::new(),
        project_id,
    )
    .await;

    // Assert
    assert_eq!(
        available_manager.default_smart_selection,
        model_fixture::codex_selection()
    );
}

#[tokio::test]
async fn settings_manager_new_defaults_invalid_last_used_model_flag_to_false() {
    // Arrange
    let (services, project_id) = test_services().await;
    services
        .db()
        .settings()
        .upsert_project_setting(
            project_id,
            SettingName::LastUsedModelAsDefault,
            "invalid-bool",
        )
        .await
        .expect("failed to persist invalid flag");

    // Act
    let manager = settings_manager(&services, project_id).await;

    // Assert
    assert!(!manager.settings().use_last_used_model_as_default);
}

#[tokio::test]
async fn settings_manager_new_defaults_invalid_coauthor_flag_to_false() {
    // Arrange
    let (services, project_id) = test_services().await;
    services
        .db()
        .settings()
        .upsert_project_setting(
            project_id,
            SettingName::IncludeCoauthoredByAgentty,
            "invalid-bool",
        )
        .await
        .expect("failed to persist invalid coauthor flag");

    // Act
    let manager = settings_manager(&services, project_id).await;

    // Assert
    assert!(!manager.settings().include_coauthored_by_agentty);
}

#[tokio::test]
async fn settings_manager_new_defaults_invalid_theme_to_current() {
    // Arrange
    let (services, project_id) = test_services().await;
    services
        .db()
        .settings()
        .upsert_setting(SettingName::Theme, "invalid-theme")
        .await
        .expect("failed to persist invalid theme");

    // Act
    let manager = settings_manager(&services, project_id).await;

    // Assert
    assert_eq!(manager.settings().theme, ColorTheme::Current);
}

#[tokio::test]
async fn settings_manager_new_loads_persisted_dark_horizon_theme() {
    // Arrange
    let (services, project_id) = test_services().await;
    services
        .db()
        .settings()
        .upsert_setting(SettingName::Theme, ColorTheme::DarkHorizon.as_str())
        .await
        .expect("failed to persist theme setting");

    // Act
    let manager = settings_manager(&services, project_id).await;

    // Assert
    assert_eq!(manager.settings().theme, ColorTheme::DarkHorizon);
}

#[tokio::test]
async fn selector_dropdown_selects_coauthor_setting_and_persists_value() {
    // Arrange
    let (services, project_id) = test_services().await;
    let mut manager = settings_manager(&services, project_id).await;
    select_row(&mut manager, "Coauthored by Agentty");

    // Act
    manager.handle_enter();
    manager.next_selector_dropdown_option();
    manager.select_selector_dropdown_option().await;

    // Assert
    assert!(manager.settings().include_coauthored_by_agentty);
    assert!(!manager.is_selector_dropdown_open());
    assert_eq!(
        services
            .db()
            .settings()
            .get_project_setting(project_id, SettingName::IncludeCoauthoredByAgentty)
            .await
            .expect("failed to load coauthor setting"),
        Some("true".to_string())
    );
}

#[tokio::test]
async fn share_host_caches_starts_disabled_and_persists_each_change() {
    // Arrange
    let (services, project_id) = test_services().await;
    services
        .db()
        .settings()
        .upsert_project_setting(project_id, SettingName::ShareHostCaches, "invalid-bool")
        .await
        .expect("failed to persist invalid host-cache flag");
    let mut manager = settings_manager(&services, project_id).await;
    let initially = manager.settings().host_caches;
    let persisted = || async {
        services
            .db()
            .settings()
            .get_project_setting(project_id, SettingName::ShareHostCaches)
            .await
            .expect("failed to load host-cache setting")
    };

    // Act
    select_row(&mut manager, "Share Host Caches");
    manager.handle_enter();
    manager.next_selector_dropdown_option();
    manager.select_selector_dropdown_option().await;
    let enabled = persisted().await;
    let reloaded = settings_manager(&services, project_id)
        .await
        .settings()
        .host_caches;
    manager.handle_enter();
    manager.next_selector_dropdown_option();
    manager.select_selector_dropdown_option().await;
    let disabled = persisted().await;

    // Assert
    assert_eq!(
        initially,
        HostCacheSharing::PerSession,
        "an invalid value never enables sharing"
    );
    assert_eq!(enabled, Some("true".to_string()));
    assert_eq!(reloaded, HostCacheSharing::Shared);
    assert_eq!(disabled, Some("false".to_string()));
    assert_eq!(manager.settings().host_caches, HostCacheSharing::PerSession);
}

#[test]
fn settings_rows_show_share_host_caches_with_its_risk() {
    // Arrange
    let mut manager = new_settings_manager();

    // Act
    let disabled = manager.settings_rows()[11].clone();
    manager.fixture_view_mut().host_caches = HostCacheSharing::Shared;
    let enabled = manager.settings_rows()[11].clone();

    // Assert
    assert_eq!(
        disabled,
        (
            "Share Host Caches",
            "Disabled (per-session caches)".to_string()
        )
    );
    assert_eq!(
        enabled,
        (
            "Share Host Caches",
            "Enabled (sessions can tamper with caches all your builds use)".to_string()
        )
    );
}

#[test]
fn settings_rows_show_auto_address_review_comments_value() {
    // Arrange
    let mut manager = new_settings_manager();
    manager.fixture_view_mut().auto_address_review_comments = false;

    // Act
    let rows = manager.settings_rows();

    // Assert
    assert_eq!(rows[10], ("Auto Address Comments", "Disabled".to_string()));
}

#[tokio::test]
async fn settings_manager_new_enables_auto_address_without_valid_persisted_flag() {
    // Arrange
    let (services, project_id) = test_services().await;
    let missing_manager = settings_manager(&services, project_id).await;
    services
        .db()
        .settings()
        .upsert_project_setting(
            project_id,
            SettingName::AutoAddressReviewComments,
            "invalid-bool",
        )
        .await
        .expect("failed to persist invalid auto-address flag");

    // Act
    let invalid_manager = settings_manager(&services, project_id).await;

    // Assert
    assert!(missing_manager.settings().auto_address_review_comments());
    assert!(invalid_manager.settings().auto_address_review_comments());
}

#[tokio::test]
async fn selector_dropdown_disables_auto_address_setting_and_persists_value() {
    // Arrange
    let (services, project_id) = test_services().await;
    let mut manager = settings_manager(&services, project_id).await;
    select_row(&mut manager, "Auto Address Comments");

    // Act
    manager.handle_enter();
    manager.previous();
    manager.select_selector_dropdown_option().await;
    let reloaded_manager = settings_manager(&services, project_id).await;

    // Assert
    assert!(!manager.settings().auto_address_review_comments());
    assert!(!manager.is_selector_dropdown_open());
    assert_eq!(
        services
            .db()
            .settings()
            .get_project_setting(project_id, SettingName::AutoAddressReviewComments)
            .await
            .expect("failed to load auto-address setting"),
        Some("false".to_string())
    );
    assert!(!reloaded_manager.settings().auto_address_review_comments());
}

#[tokio::test]
async fn selector_dropdown_selects_theme_setting_and_persists_value() {
    // Arrange
    let (services, project_id) = test_services().await;
    let mut manager = settings_manager(&services, project_id).await;
    select_row(&mut manager, "Theme");

    // Act
    manager.handle_enter();
    let dropdown = manager
        .selector_dropdown()
        .expect("expected theme selector dropdown");
    assert_eq!(dropdown.row_index, 0);
    assert_eq!(dropdown.selected_index, 0);
    assert_eq!(dropdown.options.len(), 3);
    assert_eq!(dropdown.options[1].label, "Agentty Green");
    assert_eq!(dropdown.options[2].label, "Dark Horizon");

    manager.next_selector_dropdown_option();
    manager.select_selector_dropdown_option().await;
    let selected_theme = manager.settings().theme;
    let persisted_theme = services
        .db()
        .settings()
        .get_setting(SettingName::Theme)
        .await
        .expect("failed to load theme setting");

    // Assert
    assert_eq!(selected_theme, ColorTheme::Green);
    assert_eq!(
        persisted_theme,
        Some(ColorTheme::Green.as_str().to_string())
    );
}

#[tokio::test]
async fn selector_dropdown_selects_max_subagents_and_persists_global_value() {
    // Arrange
    let (services, project_id) = test_services().await;
    let mut manager = settings_manager(&services, project_id).await;
    select_row(&mut manager, "Max Subagents");

    // Act
    manager.handle_enter();
    let dropdown = manager
        .selector_dropdown()
        .expect("expected max subagents selector dropdown");
    let option_labels = dropdown
        .options
        .iter()
        .map(|option| option.label.clone())
        .collect::<Vec<_>>();
    let initial_index = dropdown.selected_index;
    manager.next_selector_dropdown_option();
    manager.select_selector_dropdown_option().await;
    let persisted_limit = services
        .db()
        .settings()
        .get_setting(SettingName::MaxConcurrentSubagents)
        .await
        .expect("failed to load max subagents setting");
    let reloaded = load_max_concurrent_subagents_setting(services.db()).await;

    // Assert
    assert_eq!(option_labels, ["1", "2", "4", "8"]);
    assert_eq!(initial_index, 1);
    assert_eq!(
        manager.settings().max_concurrent_subagents,
        SubagentLimit::Four
    );
    assert_eq!(persisted_limit, Some("4".to_string()));
    assert_eq!(reloaded, SubagentLimit::Four);
}

#[tokio::test]
async fn graph_resource_settings_persist_and_fall_back_from_invalid_values() {
    // Arrange
    let (services, project_id) = test_services().await;
    for label in ["Graph Writers", "Free Disk Floor"] {
        let mut manager = settings_manager(&services, project_id).await;
        select_row(&mut manager, label);
        manager.handle_enter();
        manager.next_selector_dropdown_option();
        manager.select_selector_dropdown_option().await;
    }

    // Act
    let saved = settings_manager(&services, project_id).await;
    let mut invalid_loads = Vec::new();
    for (writers, floor) in [("0", "-5"), ("9", "1025")] {
        for (name, invalid) in [
            (SettingName::GraphWriterLimit, writers),
            (SettingName::FreeDiskFloor, floor),
        ] {
            services
                .db()
                .settings()
                .upsert_setting(name, invalid)
                .await
                .expect("persist invalid value");
        }
        let invalid = settings_manager(&services, project_id).await;
        invalid_loads.push((
            invalid.settings().graph_writer_limit,
            invalid.settings().disk_space_floor,
        ));
    }

    // Assert
    assert_eq!(
        (
            saved.settings().graph_writer_limit,
            saved.settings().disk_space_floor
        ),
        (
            GraphWriterLimit::Fixed(std::num::NonZeroUsize::MIN),
            DiskSpaceFloor::ALL[3]
        )
    );
    assert_eq!(
        invalid_loads,
        [(GraphWriterLimit::default(), DiskSpaceFloor::default()); 2]
    );
}

#[tokio::test]
async fn max_subagents_setting_defaults_when_unset_or_invalid() {
    // Arrange
    let (services, _project_id) = test_services().await;
    let unset = load_max_concurrent_subagents_setting(services.db()).await;
    services
        .db()
        .settings()
        .upsert_setting(SettingName::MaxConcurrentSubagents, "3")
        .await
        .expect("failed to persist invalid max subagents");

    // Act
    let invalid = load_max_concurrent_subagents_setting(services.db()).await;

    // Assert
    assert_eq!(unset, SubagentLimit::Two);
    assert_eq!(invalid, SubagentLimit::Two);
}

#[tokio::test]
async fn selector_dropdown_persists_last_used_flag_and_explicit_smart_model() {
    // Arrange
    let (services, project_id) = test_services().await;
    let options = selectable_model_options(AgentKind::ALL);
    let last_option = *options.last().expect("model options should not be empty");
    services
        .db()
        .settings()
        .upsert_project_settings(
            project_id,
            vec![
                (
                    SettingName::DefaultSmartAgent,
                    last_option.agent_kind.name().to_string(),
                ),
                (
                    SettingName::DefaultSmartModel,
                    last_option.model.as_str().to_string(),
                ),
                (SettingName::LastUsedModelAsDefault, "false".to_string()),
                (
                    SettingName::DefaultSmartReasoningLevel,
                    ReasoningLevel::Max.as_str().to_string(),
                ),
            ],
        )
        .await
        .expect("failed to persist smart selector fixture");
    let mut manager = settings_manager(&services, project_id).await;
    select_row(&mut manager, "Default Smart Model");

    // Act
    manager.handle_enter();
    let dropdown = manager
        .selector_dropdown()
        .expect("expected smart model selector dropdown");
    assert_eq!(dropdown.title, "Select model");
    assert_eq!(dropdown.selected_index, options.len() - 1);
    manager.next_selector_dropdown_option();
    manager.select_selector_dropdown_option().await;
    manager.next_selector_dropdown_option();
    manager.select_selector_dropdown_option().await;
    manager.select_selector_dropdown_option().await;

    // Assert
    assert!(manager.settings().use_last_used_model_as_default);
    assert_eq!(
        services
            .db()
            .settings()
            .get_project_setting(project_id, SettingName::LastUsedModelAsDefault)
            .await
            .expect("failed to load last-used flag"),
        Some("true".to_string())
    );
    assert_eq!(
        services
            .db()
            .settings()
            .load_project_reasoning_level(project_id, SettingName::DefaultSmartReasoningLevel,)
            .await
            .expect("failed to load smart reasoning level"),
        ReasoningLevel::Low
    );

    // Act
    manager.handle_enter();
    manager.next_selector_dropdown_option();
    manager.select_selector_dropdown_option().await;
    manager.select_selector_dropdown_option().await;
    manager.select_selector_dropdown_option().await;

    // Assert
    assert!(!manager.settings().use_last_used_model_as_default);
    assert_eq!(
        manager.settings().default_smart_selection,
        options[0].selection()
    );
    assert_eq!(
        manager.settings().default_smart_reasoning_level,
        ReasoningLevel::Low
    );
    assert_eq!(
        services
            .db()
            .settings()
            .get_project_setting(project_id, SettingName::DefaultSmartModel)
            .await
            .expect("failed to load smart model"),
        Some(options[0].model.as_str().to_string())
    );
    assert_eq!(
        services
            .db()
            .settings()
            .get_project_setting(project_id, SettingName::DefaultSmartAgent)
            .await
            .expect("failed to load smart agent"),
        Some(options[0].agent_kind.name().to_string())
    );
    assert_eq!(
        services
            .db()
            .settings()
            .get_project_setting(project_id, SettingName::LastUsedModelAsDefault)
            .await
            .expect("failed to load last-used flag"),
        Some("false".to_string())
    );
}

#[tokio::test]
async fn apply_operation_persists_role_model_reasoning_and_speed_settings() {
    // Arrange
    let (services, project_id) = test_services().await;
    let mut manager = settings_manager(&services, project_id).await;
    let fast_selection = model_fixture::codex_selection();
    let review_selection = AgentSelection::new(AgentKind::Claude, AgentModel::ClaudeOpus55);

    // Act
    manager
        .persist_operation(SettingsOperation::DefaultFastSelection {
            reasoning_level: ReasoningLevel::Low,
            selection: fast_selection,
            speed_mode: SpeedMode::Fast,
        })
        .await;
    manager
        .persist_operation(SettingsOperation::DefaultReviewSelection {
            reasoning_level: ReasoningLevel::XHigh,
            selection: review_selection,
            speed_mode: SpeedMode::Fast,
        })
        .await;

    // Assert
    assert_eq!(manager.settings().default_fast_selection, fast_selection);
    assert_eq!(
        manager.settings().default_review_selection,
        review_selection
    );
    assert_eq!(
        manager.settings().default_fast_reasoning_level,
        ReasoningLevel::Low
    );
    assert_eq!(
        manager.settings().default_review_reasoning_level,
        ReasoningLevel::XHigh
    );
    assert_eq!(manager.settings().default_fast_speed_mode, SpeedMode::Fast);
    assert_eq!(
        manager.settings().default_review_speed_mode,
        SpeedMode::Fast
    );
    assert_role_defaults_persisted(
        &services,
        project_id,
        (
            SettingName::DefaultFastAgent,
            SettingName::DefaultFastModel,
            SettingName::DefaultFastReasoningLevel,
            SettingName::DefaultFastSpeedMode,
        ),
        (fast_selection, ReasoningLevel::Low, SpeedMode::Fast),
    )
    .await;
    assert_role_defaults_persisted(
        &services,
        project_id,
        (
            SettingName::DefaultReviewAgent,
            SettingName::DefaultReviewModel,
            SettingName::DefaultReviewReasoningLevel,
            SettingName::DefaultReviewSpeedMode,
        ),
        (review_selection, ReasoningLevel::XHigh, SpeedMode::Fast),
    )
    .await;
}

#[tokio::test]
async fn apply_operation_keeps_role_selections_when_persistence_fails() {
    // Arrange
    let (repositories, pool) = AppRepositories::in_memory_with_pool()
        .await
        .expect("db should open");
    let project_id = repositories
        .projects()
        .upsert_project("/tmp/project", Some("main".to_string()))
        .await
        .expect("failed to create project");
    let mut manager = SettingsManager::from_repositories(
        repositories.clone(),
        AgentKind::ALL.to_vec(),
        Vec::new(),
        project_id,
    )
    .await;
    sqlx::query(
        "CREATE TRIGGER reject_project_setting BEFORE INSERT ON project_setting BEGIN SELECT \
         RAISE(ABORT, 'setting rejected'); END",
    )
    .execute(&pool)
    .await
    .expect("trigger");
    let selection = AgentSelection::new(AgentKind::Claude, AgentModel::ClaudeOpus55);
    enable_tracing_log_fallback();

    // Act
    manager
        .apply_operation(SettingsOperation::DefaultFastSelection {
            reasoning_level: ReasoningLevel::Low,
            selection,
            speed_mode: SpeedMode::Normal,
        })
        .await;
    manager
        .apply_operation(SettingsOperation::DefaultReviewSelection {
            reasoning_level: ReasoningLevel::XHigh,
            selection,
            speed_mode: SpeedMode::Normal,
        })
        .await;
    manager
        .apply_operation(SettingsOperation::DefaultSmartSelection {
            reasoning_level: ReasoningLevel::Max,
            selection,
            speed_mode: SpeedMode::Normal,
            use_last_used_model_as_default: true,
        })
        .await;

    // Assert
    let view = manager.view();
    assert_eq!(view.default_fast_selection, selection);
    assert_eq!(view.default_review_selection, selection);
    assert_eq!(view.default_smart_selection, selection);
    assert!(view.use_last_used_model_as_default);
    for setting_name in [
        SettingName::DefaultFastModel,
        SettingName::DefaultReviewModel,
        SettingName::DefaultSmartModel,
    ] {
        assert_eq!(
            repositories
                .settings()
                .get_project_setting(project_id, setting_name)
                .await
                .expect("setting should load"),
            None
        );
    }
}

#[test]
fn setting_name_as_str_returns_default_fast_model() {
    // Arrange

    // Act
    let setting_name = SettingName::DefaultFastModel.as_str();

    // Assert
    assert_eq!(setting_name, "DefaultFastModel");
}

#[test]
fn setting_name_as_str_returns_default_fast_agent() {
    // Arrange

    // Act
    let setting_name = SettingName::DefaultFastAgent.as_str();

    // Assert
    assert_eq!(setting_name, "DefaultFastAgent");
}

#[test]
fn setting_name_as_str_returns_default_role_reasoning_levels() {
    // Arrange

    // Act
    let setting_names = [
        SettingName::DefaultSmartReasoningLevel.as_str(),
        SettingName::DefaultFastReasoningLevel.as_str(),
        SettingName::DefaultReviewReasoningLevel.as_str(),
    ];

    // Assert
    assert_eq!(
        setting_names,
        [
            "DefaultSmartReasoningLevel",
            "DefaultFastReasoningLevel",
            "DefaultReviewReasoningLevel",
        ]
    );
}

#[test]
fn setting_name_as_str_returns_default_smart_model() {
    // Arrange

    // Act
    let setting_name = SettingName::DefaultSmartModel.as_str();

    // Assert
    assert_eq!(setting_name, "DefaultSmartModel");
}

#[test]
fn setting_name_as_str_returns_default_smart_agent() {
    // Arrange

    // Act
    let setting_name = SettingName::DefaultSmartAgent.as_str();

    // Assert
    assert_eq!(setting_name, "DefaultSmartAgent");
}

#[test]
fn setting_name_as_str_returns_include_coauthored_by_agentty() {
    // Arrange

    // Act
    let setting_name = SettingName::IncludeCoauthoredByAgentty.as_str();

    // Assert
    assert_eq!(setting_name, "IncludeCoauthoredByAgentty");
}

#[test]
fn setting_name_as_str_returns_launch_configuration() {
    // Arrange

    // Act
    let setting_name = SettingName::LaunchConfiguration.as_str();

    // Assert
    assert_eq!(setting_name, "LaunchConfiguration");
}

#[test]
fn setting_name_as_str_returns_last_used_model_as_default() {
    // Arrange

    // Act
    let setting_name = SettingName::LastUsedModelAsDefault.as_str();

    // Assert
    assert_eq!(setting_name, "LastUsedModelAsDefault");
}

#[test]
fn setting_name_as_str_returns_theme() {
    // Arrange

    // Act
    let setting_name = SettingName::Theme.as_str();

    // Assert
    assert_eq!(setting_name, "Theme");
}

#[tokio::test]
async fn load_default_smart_agent_setting_prefers_persisted_agent() {
    // Arrange
    let (services, project_id) = test_services().await;
    services
        .db()
        .settings()
        .upsert_project_setting(project_id, SettingName::DefaultSmartAgent, "claude")
        .await
        .expect("failed to persist smart agent");
    services
        .db()
        .settings()
        .upsert_project_setting(
            project_id,
            SettingName::DefaultSmartModel,
            AgentModel::ClaudeOpus55.as_str(),
        )
        .await
        .expect("failed to persist smart model");

    // Act
    let loaded_selection = load_default_smart_agent_setting(
        &services,
        Some(project_id),
        AgentSelection::new(AgentKind::Antigravity, AgentModel::Gemini38Flash),
    )
    .await;

    // Assert
    assert_eq!(
        loaded_selection,
        AgentSelection::new(AgentKind::Claude, AgentModel::ClaudeOpus55)
    );
}

#[tokio::test]
async fn load_default_smart_model_setting_falls_back_to_default() {
    // Arrange
    let (services, project_id) = test_services().await;
    services
        .db()
        .settings()
        .upsert_project_setting(
            project_id,
            SettingName::DefaultSmartModel,
            "not-a-valid-model",
        )
        .await
        .expect("failed to persist invalid smart model");

    // Act
    let fallback_loaded_model =
        load_default_smart_model_setting(&services, Some(project_id), AgentModel::ClaudeHaiku55)
            .await;

    // Assert
    assert_eq!(fallback_loaded_model, AgentModel::ClaudeHaiku55);
}

#[tokio::test]
async fn load_default_fast_agent_setting_migrates_retired_claude_opus_46_setting() {
    // Arrange
    let (services, project_id) = test_services().await;
    services
        .db()
        .settings()
        .upsert_project_setting(
            project_id,
            SettingName::DefaultSmartModel,
            "claude-opus-4-6",
        )
        .await
        .expect("failed to persist smart model");

    // Act
    let fallback_fast_selection = load_default_fast_agent_setting(
        &services,
        Some(project_id),
        AgentSelection::new(AgentKind::Codex, AgentModel::Gpt53CodexSpark),
    )
    .await;

    // Assert
    assert_eq!(
        fallback_fast_selection,
        AgentSelection::new(AgentKind::Claude, AgentModel::ClaudeOpus55)
    );

    // Arrange
    services
        .db()
        .settings()
        .upsert_project_setting(
            project_id,
            SettingName::DefaultFastModel,
            model_fixture::CODEX_MODEL.as_str(),
        )
        .await
        .expect("failed to persist fast model");

    // Act
    let explicit_fast_selection = load_default_fast_agent_setting(
        &services,
        Some(project_id),
        AgentSelection::new(AgentKind::Codex, AgentModel::Gpt53CodexSpark),
    )
    .await;

    // Assert
    assert_eq!(explicit_fast_selection, model_fixture::codex_selection());
}

#[tokio::test]
async fn load_default_smart_model_setting_falls_back_to_available_backend() {
    // Arrange
    let (services, project_id) =
        test_services_with_available_agent_kinds(vec![AgentKind::Codex]).await;
    services
        .db()
        .settings()
        .upsert_project_setting(
            project_id,
            SettingName::DefaultSmartModel,
            AgentModel::Gemini4Argon.as_str(),
        )
        .await
        .expect("failed to persist unavailable smart model");

    // Act
    let loaded_model = load_default_smart_model_setting(
        &services,
        Some(project_id),
        AgentKind::Antigravity.default_model(),
    )
    .await;

    // Assert
    assert_eq!(loaded_model, AgentKind::Codex.default_model());
}

/// Persists `model` as the project's Fast default on the native harness.
async fn persist_harness_fast_default(services: &AppServices, project_id: i64, model: &str) {
    services
        .db()
        .settings()
        .upsert_project_settings(
            project_id,
            vec![
                (
                    SettingName::DefaultFastAgent,
                    AgentKind::Harness.name().to_string(),
                ),
                (SettingName::DefaultFastModel, model.to_string()),
            ],
        )
        .await
        .expect("failed to persist harness fast default");
}

#[tokio::test]
async fn load_default_fast_agent_setting_uses_a_ready_harness_fast_default() {
    // Arrange
    let (mut services, project_id) =
        test_services_with_available_agent_kinds(vec![AgentKind::Codex]).await;
    let qwen_flash = AgentSelection::new(AgentKind::Harness, AgentModel::Qwen38Flash);
    persist_harness_fast_default(&services, project_id, AgentModel::Qwen38Flash.as_str()).await;
    let fallback = model_fixture::codex_selection();

    // Act
    let without_harness =
        load_default_fast_agent_setting(&services, Some(project_id), fallback).await;
    crate::test_support::set_test_harness_models(&mut services, Some(AgentModel::Qwen38Flash));
    let ready = load_default_fast_agent_setting(&services, Some(project_id), fallback).await;
    let without_project = load_default_fast_agent_setting(&services, None, fallback).await;
    persist_harness_fast_default(&services, project_id, "kimi-k9").await;
    let unknown_model =
        load_default_fast_agent_setting(&services, Some(project_id), fallback).await;
    let agent_only_project_id = services
        .db()
        .projects()
        .upsert_project("/tmp/agent-only", None)
        .await
        .expect("failed to create project");
    services
        .db()
        .settings()
        .upsert_project_setting(
            agent_only_project_id,
            SettingName::DefaultFastAgent,
            AgentKind::Harness.name(),
        )
        .await
        .expect("failed to persist harness fast agent");
    let missing_model =
        load_default_fast_agent_setting(&services, Some(agent_only_project_id), fallback).await;

    // Assert
    assert_eq!(without_harness, fallback);
    assert_eq!(ready, qwen_flash);
    assert_eq!(without_project, fallback);
    assert_eq!(unknown_model, fallback);
    assert_eq!(missing_model, fallback);
}

#[tokio::test]
async fn harness_sessions_compact_on_a_harness_fast_default_only() {
    // Arrange
    let (services, project_id) =
        test_services_with_available_agent_kinds(vec![AgentKind::Codex]).await;
    let harness_session = AgentSelection::new(AgentKind::Harness, AgentModel::MuseSpark13);
    let compaction_model = |project_id, session_agent| {
        load_session_context_compaction(services.db(), project_id, session_agent)
    };
    let automatic = |summary_model: Option<&str>| ContextCompaction::Automatic {
        summary_model: summary_model.map(str::to_string),
    };

    // Act
    let unset = compaction_model(Some(project_id), harness_session).await;
    persist_harness_fast_default(&services, project_id, AgentModel::Qwen38Flash.as_str()).await;
    let harness_fast = compaction_model(Some(project_id), harness_session).await;
    let without_project = compaction_model(None, harness_session).await;
    let cli_session = compaction_model(Some(project_id), model_fixture::codex_selection()).await;
    services
        .db()
        .settings()
        .upsert_project_settings(
            project_id,
            vec![
                (
                    SettingName::DefaultFastAgent,
                    AgentKind::Claude.name().to_string(),
                ),
                (
                    SettingName::DefaultFastModel,
                    AgentModel::ClaudeHaiku55.as_str().to_string(),
                ),
            ],
        )
        .await
        .expect("failed to persist CLI fast default");
    let cli_fast = compaction_model(Some(project_id), harness_session).await;

    // Assert
    assert_eq!(unset, automatic(None));
    assert_eq!(
        harness_fast,
        automatic(Some(AgentModel::Qwen38Flash.provider_model_str()))
    );
    assert_eq!(without_project, automatic(None));
    // Other agents manage their own context.
    assert_eq!(cli_session, ContextCompaction::Off);
    // A Fast default on an agent CLI never summarizes a Harness session.
    assert_eq!(cli_fast, automatic(None));
}

#[tokio::test]
async fn shared_claude_fast_defaults_keep_the_backend_they_were_saved_on() {
    // Arrange
    let (mut services, project_id) =
        test_services_with_available_agent_kinds(vec![AgentKind::Claude]).await;
    crate::test_support::set_test_harness_models(&mut services, Some(AgentModel::ClaudeHaiku55));
    let fallback = AgentSelection::new(AgentKind::Claude, AgentModel::ClaudeOpus55);
    let claude_haiku = AgentSelection::new(AgentKind::Claude, AgentModel::ClaudeHaiku55);
    let harness_haiku = AgentSelection::new(AgentKind::Harness, AgentModel::ClaudeHaiku55);
    services
        .db()
        .settings()
        .upsert_project_settings(
            project_id,
            vec![
                (
                    SettingName::DefaultFastAgent,
                    AgentKind::Claude.name().to_string(),
                ),
                (
                    SettingName::DefaultFastModel,
                    AgentModel::ClaudeHaiku55.as_str().to_string(),
                ),
            ],
        )
        .await
        .expect("failed to persist Claude fast default");
    let mut unready = crate::test_support::ready_harness_model(AgentModel::ClaudeHaiku55);
    unready.status = HarnessModelStatus::MissingConfiguration("ANTHROPIC_API_KEY");

    // Act
    let saved_on_claude =
        load_default_fast_agent_setting(&services, Some(project_id), fallback).await;
    persist_harness_fast_default(&services, project_id, AgentModel::ClaudeHaiku55.as_str()).await;
    let saved_on_harness =
        load_default_fast_agent_setting(&services, Some(project_id), fallback).await;
    services.replace_harness_model_options(vec![unready]);
    let harness_without_key =
        load_default_fast_agent_setting(&services, Some(project_id), fallback).await;

    // Assert
    // A ready `harness/claude-haiku-5-5` never takes over a Claude Code
    // default of the same model, nor the reverse, and a harness default
    // whose key is gone falls back as if unset.
    assert_eq!(saved_on_claude, claude_haiku);
    assert_eq!(saved_on_harness, harness_haiku);
    assert_eq!(harness_without_key, fallback);
}

#[tokio::test]
async fn shared_harness_models_report_ready_models_as_the_list_changes() {
    // Arrange
    let (mut services, _project_id) =
        test_services_with_available_agent_kinds(vec![AgentKind::Codex]).await;
    let harness_models = services.harness_models();
    let mut unready = crate::test_support::ready_harness_model(AgentModel::KimiK3);
    unready.status = HarnessModelStatus::ApiKeyRequired("kimi");

    // Act
    let without_models = harness_models.ready_models();
    crate::test_support::set_test_harness_models(&mut services, Some(AgentModel::Qwen38Flash));
    let after_listing = harness_models.ready_models();
    services.replace_harness_model_options(vec![unready]);
    let after_refresh = harness_models.ready_models();

    // Assert
    assert_eq!(without_models, []);
    assert_eq!(after_listing, [AgentModel::Qwen38Flash]);
    assert_eq!(after_refresh, []);
}

#[tokio::test]
async fn shared_harness_models_report_local_models_by_cost() {
    // Arrange
    let (services, _project_id) =
        test_services_with_available_agent_kinds(vec![AgentKind::Codex]).await;
    let mut local = crate::test_support::ready_harness_model(AgentModel::Qwen38Flash);
    local.cost = ModelCost::Local;
    let hosted = crate::test_support::ready_harness_model(AgentModel::KimiK3);

    // Act
    services.replace_harness_model_options(vec![local, hosted]);
    let local_models = services.harness_models().local_models();

    // Assert
    assert_eq!(local_models, [AgentModel::Qwen38Flash]);
}

#[tokio::test]
async fn settings_offer_ready_harness_models_for_the_fast_default() {
    // Arrange
    let (mut services, project_id) =
        test_services_with_available_agent_kinds(vec![AgentKind::Codex]).await;
    crate::test_support::set_test_harness_models(&mut services, Some(AgentModel::Qwen38Flash));
    persist_harness_fast_default(&services, project_id, AgentModel::Qwen38Flash.as_str()).await;
    let qwen_flash = AgentSelection::new(AgentKind::Harness, AgentModel::Qwen38Flash);
    let mut unready = crate::test_support::ready_harness_model(AgentModel::KimiK3);
    unready.status = HarnessModelStatus::ApiKeyRequired("kimi");

    // Act
    let mut manager = SettingsManager::from_repositories(
        services.db().clone(),
        services.available_agent_kinds(),
        services.harness_model_options(),
        project_id,
    )
    .await;
    let loaded_view = manager.view();
    manager.replace_harness_models(vec![unready]).await;
    let unready_view = manager.view();
    manager
        .replace_harness_models(services.harness_model_options())
        .await;
    let ready_again_view = manager.view();

    // Assert
    assert_eq!(loaded_view.default_fast_selection, qwen_flash);
    assert_eq!(
        loaded_view.fast_harness_models,
        services.harness_model_options()
    );
    // While the saved model is not ready, settings show the model utility
    // work falls back to, and show the saved one again once it is.
    assert_eq!(unready_view.fast_harness_models, []);
    assert_eq!(unready_view.default_fast_selection.kind(), AgentKind::Codex);
    assert_eq!(ready_again_view.default_fast_selection, qwen_flash);
}
