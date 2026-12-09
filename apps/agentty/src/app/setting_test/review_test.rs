//! Default review model and review agent setting tests.

use ag_session::{AgentSelectionMetadata, test_support as model_fixture};

use super::super::{SettingsManager, load_default_review_agent_setting};
use super::support::{
    new_settings_manager, test_services, test_services_with_available_agent_kinds,
};
use crate::app::AppServices;
use crate::domain::agent::{
    AgentKind, AgentModel, AgentSelection, HarnessModelStatus, ReasoningLevel, SpeedMode,
};
use crate::domain::setting::SettingName;
use crate::presentation::setting::SettingsOperation;

#[test]
fn settings_rows_show_default_review_model_value() {
    // Arrange
    let mut manager = new_settings_manager();
    manager.fixture_view_mut().default_review_selection =
        AgentSelection::new(AgentKind::Claude, AgentModel::ClaudeOpus55);

    // Act
    let rows = manager.settings_rows();

    // Assert
    assert_eq!(rows[6].1, "claude/claude-opus-5-5 [xhigh, Normal]");
}

#[test]
fn setting_name_as_str_returns_default_review_model() {
    // Arrange

    // Act
    let setting_name = SettingName::DefaultReviewModel.as_str();

    // Assert
    assert_eq!(setting_name, "DefaultReviewModel");
}

#[test]
fn setting_name_as_str_returns_default_review_agent() {
    // Arrange

    // Act
    let setting_name = SettingName::DefaultReviewAgent.as_str();

    // Assert
    assert_eq!(setting_name, "DefaultReviewAgent");
}

#[tokio::test]
async fn load_default_review_agent_setting_uses_inactive_project_baseline() {
    // Arrange
    let (services, active_project_id) = test_services().await;
    let inactive_project_id = services
        .db()
        .projects()
        .upsert_project("/tmp/inactive-project", Some("main".to_string()))
        .await
        .expect("failed to create inactive project");
    services
        .db()
        .settings()
        .upsert_project_settings(
            active_project_id,
            vec![
                (
                    SettingName::DefaultSmartAgent,
                    AgentKind::Codex.name().to_string(),
                ),
                (
                    SettingName::DefaultSmartModel,
                    model_fixture::CODEX_MODEL.as_str().to_string(),
                ),
            ],
        )
        .await
        .expect("failed to persist active project smart default");
    services
        .db()
        .settings()
        .set_active_project_id(active_project_id)
        .await
        .expect("failed to set active project");

    // Act
    let (selection, reasoning_level, speed_mode) =
        load_default_review_agent_setting(&services, inactive_project_id).await;

    // Assert
    assert_eq!(
        selection,
        AgentSelection::new(AgentKind::Antigravity, AgentModel::Gemini4Neon)
    );
    assert_eq!(reasoning_level, ReasoningLevel::default());
    assert_eq!(speed_mode, SpeedMode::default());
}

/// Loads the active project's settings from `services`.
async fn load_settings_manager(services: &AppServices, project_id: i64) -> SettingsManager {
    SettingsManager::from_repositories(
        services.db().clone(),
        services.available_agent_kinds(),
        services.harness_model_options(),
        project_id,
    )
    .await
}

#[tokio::test]
async fn review_default_uses_a_saved_harness_model_while_it_is_ready() {
    // Arrange
    let (mut services, project_id) =
        test_services_with_available_agent_kinds(vec![AgentKind::Codex]).await;
    crate::test_support::set_test_harness_models(&mut services, Some(AgentModel::Qwen38Flash));
    let qwen_flash = AgentSelection::new(AgentKind::Harness, AgentModel::Qwen38Flash);
    let ready = crate::test_support::ready_harness_model(AgentModel::Qwen38Flash);
    let mut unready = ready.clone();
    unready.status = HarnessModelStatus::ApiKeyRequired("qwen");
    let mut manager = load_settings_manager(&services, project_id).await;

    // Act
    let offered = manager.view().harness_models;
    manager
        .apply_operation(SettingsOperation::DefaultReviewSelection {
            reasoning_level: ReasoningLevel::High,
            selection: qwen_flash,
            speed_mode: SpeedMode::Normal,
        })
        .await;
    let reloaded = load_settings_manager(&services, project_id).await.view();
    let background = load_default_review_agent_setting(&services, project_id).await;
    manager.replace_harness_models(vec![unready.clone()]).await;
    let unready_view = manager.view();
    services.replace_harness_model_options(vec![unready]);
    let background_unready = load_default_review_agent_setting(&services, project_id).await;
    manager.replace_harness_models(vec![ready]).await;
    let ready_again_view = manager.view();

    // Assert
    assert_eq!(
        offered,
        [crate::test_support::ready_harness_model(
            AgentModel::Qwen38Flash
        )]
    );
    assert_eq!(reloaded.default_review_selection, qwen_flash);
    assert_eq!(
        background,
        (qwen_flash, ReasoningLevel::High, SpeedMode::Normal)
    );
    // While the saved model is not ready, review falls back to the Smart
    // default as if unset, and uses the saved model again once it is.
    assert_eq!(
        unready_view.default_review_selection.kind(),
        AgentKind::Codex
    );
    assert_eq!(background_unready.0.kind(), AgentKind::Codex);
    assert_eq!(ready_again_view.default_review_selection, qwen_flash);
}
