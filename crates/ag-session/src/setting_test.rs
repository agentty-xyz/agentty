//! Setting name persisted-key and display unit tests.

use crate::setting::SettingName;

/// Ensures every setting key keeps its persisted wire value.
#[test]
fn test_as_str_returns_persisted_keys() {
    // Arrange
    let settings = [
        (SettingName::ActiveProjectId, "ActiveProjectId"),
        (SettingName::ActiveTab, "ActiveTab"),
        (
            SettingName::AutoAddressReviewComments,
            "AutoAddressReviewComments",
        ),
        (SettingName::DefaultFastAgent, "DefaultFastAgent"),
        (SettingName::DefaultFastModel, "DefaultFastModel"),
        (SettingName::DefaultHarnessModel, "DefaultHarnessModel"),
        (
            SettingName::DefaultFastReasoningLevel,
            "DefaultFastReasoningLevel",
        ),
        (SettingName::DefaultFastSpeedMode, "DefaultFastSpeedMode"),
        (SettingName::DefaultReviewAgent, "DefaultReviewAgent"),
        (SettingName::DefaultReviewModel, "DefaultReviewModel"),
        (
            SettingName::DefaultReviewReasoningLevel,
            "DefaultReviewReasoningLevel",
        ),
        (
            SettingName::DefaultReviewSpeedMode,
            "DefaultReviewSpeedMode",
        ),
        (SettingName::DefaultResponseStyle, "DefaultResponseStyle"),
        (SettingName::DefaultSmartAgent, "DefaultSmartAgent"),
        (SettingName::DefaultSmartModel, "DefaultSmartModel"),
        (
            SettingName::DefaultSmartReasoningLevel,
            "DefaultSmartReasoningLevel",
        ),
        (SettingName::DefaultSmartSpeedMode, "DefaultSmartSpeedMode"),
        (SettingName::FreeDiskFloor, "FreeDiskFloor"),
        (SettingName::GraphWriterLimit, "GraphWriterLimit"),
        (
            SettingName::IncludeCoauthoredByAgentty,
            "IncludeCoauthoredByAgentty",
        ),
        (SettingName::LaunchConfiguration, "LaunchConfiguration"),
        (
            SettingName::LastUsedModelAsDefault,
            "LastUsedModelAsDefault",
        ),
        (
            SettingName::MaxConcurrentSubagents,
            "MaxConcurrentSubagents",
        ),
        (
            SettingName::TelemetryInstallationId,
            "TelemetryInstallationId",
        ),
        (
            SettingName::ProjectDiscoveryPromptSeen,
            "ProjectDiscoveryPromptSeen",
        ),
        (SettingName::ProjectCatalogVisible, "ProjectCatalogVisible"),
        (SettingName::PlatformSignIn, "PlatformSignIn"),
        (SettingName::RemoteInstanceKey, "RemoteInstanceKey"),
        (SettingName::ShareHostCaches, "ShareHostCaches"),
        (SettingName::SyncProject, "SyncProject"),
        (SettingName::Theme, "Theme"),
    ];

    // Act & Assert
    for (setting_name, expected_key) in settings {
        assert_eq!(setting_name.as_str(), expected_key);
    }
}

/// Ensures the display output stays aligned with the persisted key.
#[test]
fn test_display_matches_as_str() {
    // Arrange
    let settings = [
        SettingName::ActiveProjectId,
        SettingName::ActiveTab,
        SettingName::AutoAddressReviewComments,
        SettingName::DefaultFastAgent,
        SettingName::DefaultFastModel,
        SettingName::DefaultFastReasoningLevel,
        SettingName::DefaultFastSpeedMode,
        SettingName::DefaultReviewAgent,
        SettingName::DefaultReviewModel,
        SettingName::DefaultReviewReasoningLevel,
        SettingName::DefaultReviewSpeedMode,
        SettingName::DefaultResponseStyle,
        SettingName::DefaultSmartAgent,
        SettingName::DefaultSmartModel,
        SettingName::DefaultSmartReasoningLevel,
        SettingName::DefaultSmartSpeedMode,
        SettingName::IncludeCoauthoredByAgentty,
        SettingName::LaunchConfiguration,
        SettingName::LastUsedModelAsDefault,
        SettingName::MaxConcurrentSubagents,
        SettingName::PlatformSignIn,
        SettingName::ProjectCatalogVisible,
        SettingName::RemoteInstanceKey,
        SettingName::ShareHostCaches,
        SettingName::SyncProject,
        SettingName::TelemetryInstallationId,
        SettingName::Theme,
    ];

    // Act & Assert
    for setting_name in settings {
        assert_eq!(setting_name.to_string(), setting_name.as_str());
    }
}
