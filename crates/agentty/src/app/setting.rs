//! Application settings manager and loaders for persisted defaults such as
//! role models, speed mode, theme, and launch configurations.

use ag_contracts::{ContextCompaction, HostCacheSharing};
use tracing::warn;

use crate::app::{App, AppServices};
use crate::domain::agent::{
    AgentKind, AgentModel, AgentSelection, AgentSelectionMetadata, HarnessModelOption,
    ReasoningLevel, ResponseStyle, SpeedMode,
};
use crate::domain::graph_resource::{DiskSpaceFloor, GraphWriterLimit};
use crate::domain::setting::SettingName;
use crate::domain::subagent::SubagentLimit;
use crate::domain::theme::ColorTheme;
use crate::infra::db::AppRepositories;
use crate::presentation::setting::{SettingsOperation, SettingsView};

/// Loads the persisted smart-model default used for new sessions.
///
/// This returns the model from the project-scoped smart agent/model selection
/// and otherwise falls back to `fallback_model`.
pub(crate) async fn load_default_smart_model_setting(
    services: &AppServices,
    project_id: Option<i64>,
    fallback_model: AgentModel,
) -> AgentModel {
    let available_agent_kinds = services.available_agent_kinds();

    load_default_smart_agent_setting(
        services,
        project_id,
        fallback_selection_for_available_model(fallback_model, &available_agent_kinds),
    )
    .await
    .model()
}

/// Loads the persisted smart-model default as an agent/model selection.
///
/// This prefers the project-scoped `DefaultSmartAgent` and
/// `DefaultSmartModel` keys, then falls back to `fallback_selection`. Legacy
/// projects that only have `DefaultSmartModel` still resolve the owning agent
/// from the currently available provider list.
pub(crate) async fn load_default_smart_agent_setting(
    services: &AppServices,
    project_id: Option<i64>,
    fallback_selection: AgentSelection,
) -> AgentSelection {
    let available_agent_kinds = services.available_agent_kinds();
    load_default_smart_agent_selection_from_repositories(
        services.db(),
        project_id,
        fallback_selection,
        &available_agent_kinds,
    )
    .await
}

/// Loads the persisted fast-model default as an agent/model selection.
///
/// This prefers `DefaultFastAgent` and `DefaultFastModel`, then falls back to
/// the resolved smart-model default when the fast-model setting is missing.
/// A Fast default naming a Harness model applies while this launch lists that
/// model as ready, and otherwise counts as missing.
pub(crate) async fn load_default_fast_agent_setting(
    services: &AppServices,
    project_id: Option<i64>,
    fallback_selection: AgentSelection,
) -> AgentSelection {
    if let Some(selection) = load_harness_fast_selection(services.db(), project_id).await
        && services
            .harness_models()
            .ready_models()
            .contains(&selection.model())
    {
        return selection;
    }
    let available_agent_kinds = services.available_agent_kinds();
    load_default_fast_agent_selection_from_repositories(
        services.db(),
        project_id,
        fallback_selection,
        &available_agent_kinds,
    )
    .await
}

/// Loads the persisted review-agent defaults for one project.
///
/// Background review workflows use this when the owning project is not the
/// active UI project, so generation keeps the model, reasoning, and speed
/// configured for the session's project. Unconfigured projects use the same
/// provider-aware baseline as normal project loading, independent of the
/// active project's defaults. A Review default naming a Harness model applies
/// while this launch lists that model as ready.
pub(crate) async fn load_default_review_agent_setting(
    services: &AppServices,
    project_id: i64,
) -> crate::app::review::ReviewAgent {
    let available_agent_kinds = services.available_agent_kinds();
    let fallback_selection = default_smart_fallback_selection(&available_agent_kinds);
    let default_smart_agent = load_default_smart_agent_selection_from_repositories(
        services.db(),
        Some(project_id),
        fallback_selection,
        &available_agent_kinds,
    )
    .await;
    let default_review_agent = load_default_review_selection(
        services.db(),
        project_id,
        default_smart_agent,
        &available_agent_kinds,
        &services.harness_models().ready_models(),
    )
    .await;
    let defaults = load_model_role_defaults(
        services.db(),
        project_id,
        SettingName::DefaultReviewReasoningLevel,
        SettingName::DefaultReviewSpeedMode,
        default_review_agent,
    )
    .await;

    (
        defaults.selection,
        defaults.reasoning_level,
        defaults.speed_mode,
    )
}

/// Loads the persisted fast-model default from repositories as an agent/model
/// selection.
///
/// This is used by background workflows that only have repository access.
/// Legacy model-only settings still resolve ownership from the fallback
/// selection and available-provider order. A Fast default naming a Harness
/// model counts as missing here; callers that know which harness models are
/// ready apply it first.
pub(crate) async fn load_default_fast_agent_selection_from_repositories(
    repositories: &AppRepositories,
    project_id: Option<i64>,
    fallback_selection: AgentSelection,
    available_agent_kinds: &[AgentKind],
) -> AgentSelection {
    let fallback_selection = resolve_available_selection(fallback_selection, available_agent_kinds);

    if load_harness_fast_selection(repositories, project_id)
        .await
        .is_none()
        && let Some(selection) = load_model_selection_setting(
            repositories,
            project_id,
            SettingName::DefaultFastAgent,
            SettingName::DefaultFastModel,
            fallback_selection,
            available_agent_kinds,
        )
        .await
    {
        return selection;
    }

    load_default_smart_agent_selection_from_repositories(
        repositories,
        project_id,
        fallback_selection,
        available_agent_kinds,
    )
    .await
}

/// Loads the Fast-role selection used by one session's utility work, such as
/// title generation and auto-commit messages.
///
/// A Fast default naming a Harness model, which only the settings screen
/// saves, applies while `ready_harness_models` lists that model, so simple
/// utility work can run on a cheap harness model. Other persisted Fast and
/// Smart defaults apply only when they resolve to an installed agent CLI in
/// `available_agent_kinds`. Otherwise the session keeps its own selection, so
/// a Harness session in a launch without CLIs never routes utility work to a
/// missing CLI, and no fallback ever moves utility work onto a harness model
/// the user did not pick.
pub(crate) async fn load_session_utility_agent_selection_from_repositories(
    repositories: &AppRepositories,
    project_id: Option<i64>,
    session_agent: AgentSelection,
    available_agent_kinds: &[AgentKind],
    ready_harness_models: &[AgentModel],
) -> AgentSelection {
    if let Some(selection) = load_harness_fast_selection(repositories, project_id).await
        && ready_harness_models.contains(&selection.model())
    {
        return selection;
    }
    let allowed_agent_kinds = [available_agent_kinds, &[session_agent.kind()]].concat();
    let selection = load_default_fast_agent_selection_from_repositories(
        repositories,
        project_id,
        session_agent,
        &allowed_agent_kinds,
    )
    .await;

    if available_agent_kinds.contains(&selection.kind()) {
        return selection;
    }

    session_agent
}

/// Loads how a session turn compacts the session's earlier context: a
/// Harness `session_agent` compacts automatically, summarizing on the
/// project's Default Fast Model when it names a Harness model, and other
/// agents manage their own context. A Fast default on an agent CLI never
/// summarizes a Harness session, and the harness summarizes on the session's
/// own model when the Fast model cannot serve summaries.
pub(crate) async fn load_session_context_compaction(
    repositories: &AppRepositories,
    project_id: Option<i64>,
    session_agent: AgentSelection,
) -> ContextCompaction {
    if session_agent.kind() != AgentKind::Harness {
        return ContextCompaction::Off;
    }
    let summary_model = load_harness_fast_selection(repositories, project_id)
        .await
        .map(|selection| selection.model().provider_model_str().to_string());

    ContextCompaction::Automatic { summary_model }
}

/// Loads the persisted smart-model default from repositories as an agent/model
/// selection.
///
/// This preserves explicit provider settings for shared model ids while
/// retaining model-only fallback behavior for older projects.
pub(crate) async fn load_default_smart_agent_selection_from_repositories(
    repositories: &AppRepositories,
    project_id: Option<i64>,
    fallback_selection: AgentSelection,
    available_agent_kinds: &[AgentKind],
) -> AgentSelection {
    let fallback_selection = resolve_available_selection(fallback_selection, available_agent_kinds);

    if let Some(selection) = load_model_selection_setting(
        repositories,
        project_id,
        SettingName::DefaultSmartAgent,
        SettingName::DefaultSmartModel,
        fallback_selection,
        available_agent_kinds,
    )
    .await
    {
        return selection;
    }

    fallback_selection
}

/// Loads one project-scoped role response-speed default.
pub(crate) async fn load_project_speed_mode_setting(
    repositories: &AppRepositories,
    project_id: Option<i64>,
    setting_name: SettingName,
) -> SpeedMode {
    let Some(project_id) = project_id else {
        return SpeedMode::Normal;
    };

    repositories
        .settings()
        .load_project_speed_mode(project_id, setting_name)
        .await
        .unwrap_or_default()
}

/// Normalizes one role speed default so a model without Fast support keeps
/// `Normal` responses instead of switching to a Fast-capable model.
///
/// Settings and every workflow that launches a role selection share this
/// rule, so the configured model is the model that runs.
pub(crate) fn normalized_speed_mode(selection: AgentSelection, speed_mode: SpeedMode) -> SpeedMode {
    if selection.supports_fast_mode() {
        return speed_mode;
    }

    SpeedMode::Normal
}

/// Loads and normalizes one project-scoped role speed default.
async fn load_normalized_speed_mode(
    repositories: &AppRepositories,
    project_id: i64,
    setting_name: SettingName,
    selection: AgentSelection,
) -> SpeedMode {
    let speed_mode =
        load_project_speed_mode_setting(repositories, Some(project_id), setting_name).await;

    normalized_speed_mode(selection, speed_mode)
}

/// Model, reasoning, and speed defaults for one settings role.
struct ModelRoleDefaults {
    reasoning_level: ReasoningLevel,
    selection: AgentSelection,
    speed_mode: SpeedMode,
}

async fn load_model_role_defaults(
    repositories: &AppRepositories,
    project_id: i64,
    reasoning_setting_name: SettingName,
    speed_setting_name: SettingName,
    selection: AgentSelection,
) -> ModelRoleDefaults {
    let reasoning_level = repositories
        .settings()
        .load_project_reasoning_level(project_id, reasoning_setting_name)
        .await
        .unwrap_or_default();
    let speed_mode =
        load_normalized_speed_mode(repositories, project_id, speed_setting_name, selection).await;

    ModelRoleDefaults {
        reasoning_level,
        selection,
        speed_mode,
    }
}

impl App {
    /// Applies and persists one settings-screen change, then resizes the
    /// writer pool every graph shares and sets the disk floor, so a new
    /// `Graph Writers` or `Free Disk Floor` value applies at once.
    pub(crate) async fn apply_settings_operation(&mut self, operation: SettingsOperation) {
        self.settings.apply_operation(operation).await;
        self.services.set_graph_resource_limits(
            self.settings.graph_writer_limit,
            self.settings.disk_space_floor,
        );
    }
}

/// Manages user-configurable application settings.
pub struct SettingsManager {
    /// Default reasoning level used by fast-path workflows.
    pub default_fast_reasoning_level: ReasoningLevel,
    /// Default agent/model selection used by fast-path workflows.
    pub default_fast_selection: AgentSelection,
    /// Default response speed used by fast-path workflows.
    pub default_fast_speed_mode: SpeedMode,
    /// Default response style used when creating new sessions.
    pub default_response_style: ResponseStyle,
    /// Default reasoning level used by review workflows.
    pub default_review_reasoning_level: ReasoningLevel,
    /// Default agent/model selection used by review workflows.
    pub default_review_selection: AgentSelection,
    /// Default response speed used by review workflows.
    pub default_review_speed_mode: SpeedMode,
    /// Default reasoning level used when creating new sessions.
    pub default_smart_reasoning_level: ReasoningLevel,
    /// Default agent/model selection used when creating new sessions.
    pub default_smart_selection: AgentSelection,
    /// Default response speed used when creating new sessions.
    pub default_smart_speed_mode: SpeedMode,
    /// Free disk space below which the host creates no further graph
    /// worktree.
    pub disk_space_floor: DiskSpaceFloor,
    /// Graph writer nodes that run at once across every session; a change
    /// resizes the shared writer pool at once.
    pub graph_writer_limit: GraphWriterLimit,
    /// Optional command run in tmux when opening a session worktree.
    pub launch_configuration: String,
    /// Saved cap on concurrent provider-native subagents; workers read it
    /// at startup, so a change applies after restart.
    pub max_concurrent_subagents: SubagentLimit,
    /// Active terminal color theme for the whole application.
    pub theme: ColorTheme,
    /// Whether completed turns automatically address focused-review
    /// suggestions, up to the iteration limit, for the active project.
    ///
    /// New projects start with this enabled until the user disables it.
    auto_address_review_comments: bool,
    available_agent_kinds: Vec<AgentKind>,
    /// Harness models this launch lists; ready ones are Fast- and
    /// Review-model choices.
    harness_models: Vec<HarnessModelOption>,
    /// Which dependency caches the active project's sandboxed harness
    /// sessions use; per session until the user enables sharing.
    host_caches: HostCacheSharing,
    /// Whether generated session commit messages append the Agentty coauthor
    /// trailer for the active project.
    ///
    /// New projects start with this disabled until the user explicitly enables
    /// it.
    include_coauthored_by_agentty: bool,
    /// Active project identifier that owns these persisted settings.
    project_id: i64,
    repositories: AppRepositories,
    use_last_used_model_as_default: bool,
}

impl SettingsManager {
    /// Loads persisted settings using only the repositories and available
    /// provider capability required by this feature. A Fast or Review default
    /// naming a Harness model applies while `harness_models` lists it as
    /// ready.
    pub async fn from_repositories(
        repositories: AppRepositories,
        available_agent_kinds: Vec<AgentKind>,
        harness_models: Vec<HarnessModelOption>,
        project_id: i64,
    ) -> Self {
        let default_smart_fallback = default_smart_fallback_selection(&available_agent_kinds);
        let default_smart_agent = load_default_smart_agent_selection_from_repositories(
            &repositories,
            Some(project_id),
            default_smart_fallback,
            &available_agent_kinds,
        )
        .await;
        let default_fast_agent = Self::load_default_fast_selection(
            &repositories,
            project_id,
            default_smart_agent,
            &available_agent_kinds,
            &harness_models,
        )
        .await;
        let default_review_agent = load_default_review_selection(
            &repositories,
            project_id,
            default_smart_agent,
            &available_agent_kinds,
            &ready_harness_models(&harness_models),
        )
        .await;
        let default_smart = load_model_role_defaults(
            &repositories,
            project_id,
            SettingName::DefaultSmartReasoningLevel,
            SettingName::DefaultSmartSpeedMode,
            default_smart_agent,
        )
        .await;
        let default_fast = load_model_role_defaults(
            &repositories,
            project_id,
            SettingName::DefaultFastReasoningLevel,
            SettingName::DefaultFastSpeedMode,
            default_fast_agent,
        )
        .await;
        let default_review = load_model_role_defaults(
            &repositories,
            project_id,
            SettingName::DefaultReviewReasoningLevel,
            SettingName::DefaultReviewSpeedMode,
            default_review_agent,
        )
        .await;
        let default_response_style =
            load_default_response_style_setting_from_repositories(&repositories, project_id).await;

        let launch_configuration = repositories
            .settings()
            .get_project_setting(project_id, SettingName::LaunchConfiguration)
            .await
            .unwrap_or(None)
            .unwrap_or_default();

        let toggles = ProjectToggles::load(&repositories, project_id).await;
        let theme = load_theme_setting_from_repositories(&repositories).await;
        let max_concurrent_subagents = load_max_concurrent_subagents_setting(&repositories).await;
        let disk_space_floor = load_global_setting(
            &repositories,
            SettingName::FreeDiskFloor,
            DiskSpaceFloor::parse_persisted,
        )
        .await;
        let graph_writer_limit = load_global_setting(
            &repositories,
            SettingName::GraphWriterLimit,
            GraphWriterLimit::parse_persisted,
        )
        .await;

        Self {
            default_fast_reasoning_level: default_fast.reasoning_level,
            default_fast_selection: default_fast.selection,
            default_fast_speed_mode: default_fast.speed_mode,
            default_review_reasoning_level: default_review.reasoning_level,
            default_review_selection: default_review.selection,
            default_review_speed_mode: default_review.speed_mode,
            default_response_style,
            default_smart_reasoning_level: default_smart.reasoning_level,
            default_smart_selection: default_smart.selection,
            default_smart_speed_mode: default_smart.speed_mode,
            disk_space_floor,
            graph_writer_limit,
            launch_configuration,
            max_concurrent_subagents,
            theme,
            auto_address_review_comments: toggles.auto_address_review_comments,
            available_agent_kinds,
            harness_models,
            host_caches: toggles.host_caches,
            include_coauthored_by_agentty: toggles.include_coauthored_by_agentty,
            project_id,
            repositories,
            use_last_used_model_as_default: toggles.use_last_used_model_as_default,
        }
    }

    /// Returns configured launch configurations in persisted order.
    ///
    /// Commands are split by newlines and trimmed.
    #[must_use]
    pub fn launch_configurations(&self) -> Vec<String> {
        parse_launch_configurations(self.launch_configuration.as_str())
    }

    /// Replaces the listed harness models after a background refresh, which
    /// changes the Fast- and Review-model choices, and reloads both defaults,
    /// so a saved Harness model shows once it becomes ready and stops showing
    /// once it is not.
    pub(crate) async fn replace_harness_models(&mut self, harness_models: Vec<HarnessModelOption>) {
        self.harness_models = harness_models;
        let fast_selection = Self::load_default_fast_selection(
            &self.repositories,
            self.project_id,
            self.default_smart_selection,
            &self.available_agent_kinds,
            &self.harness_models,
        )
        .await;
        self.default_fast_speed_mode =
            normalized_speed_mode(fast_selection, self.default_fast_speed_mode);
        self.default_fast_selection = fast_selection;

        let review_selection = load_default_review_selection(
            &self.repositories,
            self.project_id,
            self.default_smart_selection,
            &self.available_agent_kinds,
            &ready_harness_models(&self.harness_models),
        )
        .await;
        self.default_review_speed_mode =
            normalized_speed_mode(review_selection, self.default_review_speed_mode);
        self.default_review_selection = review_selection;
    }

    /// Returns whether completed turns automatically address focused-review
    /// suggestions for the active project.
    pub(crate) fn auto_address_review_comments(&self) -> bool {
        self.auto_address_review_comments
    }

    /// Returns an immutable projection for the settings screen.
    pub(crate) fn view(&self) -> SettingsView {
        SettingsView {
            auto_address_review_comments: self.auto_address_review_comments,
            available_model_selections: selectable_model_options(&self.available_agent_kinds)
                .into_iter()
                .map(ModelSelectorOption::selection)
                .collect(),
            harness_models: self
                .harness_models
                .iter()
                .filter(|option| option.is_ready())
                .cloned()
                .collect(),
            host_caches: self.host_caches,
            default_fast_reasoning_level: self.default_fast_reasoning_level,
            default_fast_selection: self.default_fast_selection,
            default_fast_speed_mode: self.default_fast_speed_mode,
            default_review_reasoning_level: self.default_review_reasoning_level,
            default_review_selection: self.default_review_selection,
            default_review_speed_mode: self.default_review_speed_mode,
            default_response_style: self.default_response_style,
            default_smart_reasoning_level: self.default_smart_reasoning_level,
            default_smart_selection: self.default_smart_selection,
            default_smart_speed_mode: self.default_smart_speed_mode,
            disk_space_floor: self.disk_space_floor,
            graph_writer_limit: self.graph_writer_limit,
            include_coauthored_by_agentty: self.include_coauthored_by_agentty,
            launch_configuration: self.launch_configuration.clone(),
            max_concurrent_subagents: self.max_concurrent_subagents,
            theme: self.theme,
            use_last_used_model_as_default: self.use_last_used_model_as_default,
        }
    }

    /// Applies and persists one value change requested by the settings screen.
    pub(crate) async fn apply_operation(&mut self, operation: SettingsOperation) {
        match operation {
            SettingsOperation::AutoAddressReviewComments(value) => {
                self.auto_address_review_comments = value;
                self.persist_auto_address_review_comments_setting().await;
            }
            SettingsOperation::DefaultFastSelection {
                reasoning_level,
                selection,
                speed_mode,
            } => {
                self.default_fast_reasoning_level = reasoning_level;
                self.default_fast_selection = selection;
                self.default_fast_speed_mode = normalized_speed_mode(selection, speed_mode);
                self.persist_default_fast_model_setting().await;
            }
            SettingsOperation::DefaultReviewSelection {
                reasoning_level,
                selection,
                speed_mode,
            } => {
                self.default_review_reasoning_level = reasoning_level;
                self.default_review_selection = selection;
                self.default_review_speed_mode = normalized_speed_mode(selection, speed_mode);
                self.persist_default_review_model_setting().await;
            }
            SettingsOperation::DefaultResponseStyle(value) => {
                self.default_response_style = value;
                self.persist_default_response_style_setting().await;
            }
            SettingsOperation::DefaultSmartSelection {
                reasoning_level,
                selection,
                speed_mode,
                use_last_used_model_as_default,
            } => {
                self.default_smart_reasoning_level = reasoning_level;
                self.default_smart_selection = selection;
                self.default_smart_speed_mode = normalized_speed_mode(selection, speed_mode);
                self.use_last_used_model_as_default = use_last_used_model_as_default;
                self.persist_default_smart_model_settings().await;
            }
            SettingsOperation::DiskSpaceFloor(value) => {
                self.disk_space_floor = value;
                self.persist_global_setting(SettingName::FreeDiskFloor, &value.to_persisted())
                    .await;
            }
            SettingsOperation::GraphWriterLimit(value) => {
                self.graph_writer_limit = value;
                self.persist_global_setting(SettingName::GraphWriterLimit, &value.to_persisted())
                    .await;
            }
            SettingsOperation::IncludeCoauthoredByAgentty(value) => {
                self.include_coauthored_by_agentty = value;
                self.persist_include_coauthored_by_agentty_setting().await;
            }
            SettingsOperation::LaunchConfiguration(value) => {
                self.launch_configuration = value;
                self.persist_launch_configuration_setting().await;
            }
            SettingsOperation::MaxConcurrentSubagents(value) => {
                self.max_concurrent_subagents = value;
                self.persist_max_concurrent_subagents_setting().await;
            }
            SettingsOperation::ShareHostCaches(value) => {
                self.host_caches = value;
                self.persist_share_host_caches_setting().await;
            }
            SettingsOperation::Theme(value) => {
                self.theme = value;
                self.persist_theme_setting().await;
            }
        }
    }

    /// Loads the Fast default: a Harness model while `harness_models` lists
    /// it as ready, otherwise the persisted CLI selection or the Smart
    /// default.
    async fn load_default_fast_selection(
        repositories: &AppRepositories,
        project_id: i64,
        default_smart_agent: AgentSelection,
        available_agent_kinds: &[AgentKind],
        harness_models: &[HarnessModelOption],
    ) -> AgentSelection {
        if let Some(selection) = load_harness_fast_selection(repositories, Some(project_id)).await
            && ready_harness_models(harness_models).contains(&selection.model())
        {
            return selection;
        }

        load_default_fast_agent_selection_from_repositories(
            repositories,
            Some(project_id),
            default_smart_agent,
            available_agent_kinds,
        )
        .await
    }

    /// Persists the current `LaunchConfiguration` setting value.
    async fn persist_launch_configuration_setting(&self) {
        let _ = self
            .repositories
            .settings()
            .upsert_project_setting(
                self.project_id,
                SettingName::LaunchConfiguration,
                &self.launch_configuration,
            )
            .await;
    }

    /// Persists the default response style used by new sessions.
    async fn persist_default_response_style_setting(&self) {
        let _ = self
            .repositories
            .settings()
            .upsert_project_setting(
                self.project_id,
                SettingName::DefaultResponseStyle,
                self.default_response_style.as_str(),
            )
            .await;
    }

    /// Atomically persists smart-model selector values (`DefaultSmartAgent`,
    /// `DefaultSmartModel`, `DefaultSmartReasoningLevel`,
    /// `DefaultSmartSpeedMode`, and
    /// `LastUsedModelAsDefault`).
    async fn persist_default_smart_model_settings(&self) {
        let last_used_model_as_default_value = self.use_last_used_model_as_default.to_string();

        if let Err(error) = self
            .repositories
            .settings()
            .upsert_project_settings(
                self.project_id,
                vec![
                    (
                        SettingName::DefaultSmartModel,
                        self.default_smart_selection.model().as_str().to_string(),
                    ),
                    (
                        SettingName::DefaultSmartAgent,
                        self.default_smart_selection.kind().name().to_string(),
                    ),
                    (
                        SettingName::DefaultSmartReasoningLevel,
                        self.default_smart_reasoning_level.as_str().to_string(),
                    ),
                    (
                        SettingName::DefaultSmartSpeedMode,
                        self.default_smart_speed_mode.as_str().to_string(),
                    ),
                    (
                        SettingName::LastUsedModelAsDefault,
                        last_used_model_as_default_value,
                    ),
                ],
            )
            .await
        {
            warn!(
                project_id = self.project_id,
                error = %error,
                "failed to persist default smart model settings"
            );
        }
    }

    /// Atomically persists the fast-model selector values (`DefaultFastAgent`,
    /// `DefaultFastModel`, `DefaultFastReasoningLevel`, and
    /// `DefaultFastSpeedMode`).
    async fn persist_default_fast_model_setting(&self) {
        if let Err(error) = self
            .repositories
            .settings()
            .upsert_project_settings(
                self.project_id,
                vec![
                    (
                        SettingName::DefaultFastModel,
                        self.default_fast_selection.model().as_str().to_string(),
                    ),
                    (
                        SettingName::DefaultFastAgent,
                        self.default_fast_selection.kind().name().to_string(),
                    ),
                    (
                        SettingName::DefaultFastReasoningLevel,
                        self.default_fast_reasoning_level.as_str().to_string(),
                    ),
                    (
                        SettingName::DefaultFastSpeedMode,
                        self.default_fast_speed_mode.as_str().to_string(),
                    ),
                ],
            )
            .await
        {
            warn!(
                project_id = self.project_id,
                error = %error,
                "failed to persist default fast model settings"
            );
        }
    }

    /// Atomically persists the review-model selector values
    /// (`DefaultReviewAgent`, `DefaultReviewModel`, and
    /// `DefaultReviewReasoningLevel`, and `DefaultReviewSpeedMode`).
    async fn persist_default_review_model_setting(&self) {
        if let Err(error) = self
            .repositories
            .settings()
            .upsert_project_settings(
                self.project_id,
                vec![
                    (
                        SettingName::DefaultReviewModel,
                        self.default_review_selection.model().as_str().to_string(),
                    ),
                    (
                        SettingName::DefaultReviewAgent,
                        self.default_review_selection.kind().name().to_string(),
                    ),
                    (
                        SettingName::DefaultReviewReasoningLevel,
                        self.default_review_reasoning_level.as_str().to_string(),
                    ),
                    (
                        SettingName::DefaultReviewSpeedMode,
                        self.default_review_speed_mode.as_str().to_string(),
                    ),
                ],
            )
            .await
        {
            warn!(
                project_id = self.project_id,
                error = %error,
                "failed to persist default review model settings"
            );
        }
    }

    /// Persists the automatic focused-review addressing toggle.
    async fn persist_auto_address_review_comments_setting(&self) {
        let auto_address_review_comments = self.auto_address_review_comments.to_string();

        // Best-effort: settings persistence failure is non-critical.
        let _ = self
            .repositories
            .settings()
            .upsert_project_setting(
                self.project_id,
                SettingName::AutoAddressReviewComments,
                &auto_address_review_comments,
            )
            .await;
    }

    /// Persists the coauthor-trailer toggle for generated session commit
    /// messages.
    async fn persist_include_coauthored_by_agentty_setting(&self) {
        let include_coauthored_by_agentty = self.include_coauthored_by_agentty.to_string();

        // Best-effort: settings persistence failure is non-critical.
        let _ = self
            .repositories
            .settings()
            .upsert_project_setting(
                self.project_id,
                SettingName::IncludeCoauthoredByAgentty,
                &include_coauthored_by_agentty,
            )
            .await;
    }

    /// Persists the host-cache sharing toggle, which each later turn of the
    /// project's sessions reads.
    async fn persist_share_host_caches_setting(&self) {
        let share_host_caches = self.host_caches.is_shared().to_string();

        // Best-effort: settings persistence failure is non-critical.
        let _ = self
            .repositories
            .settings()
            .upsert_project_setting(
                self.project_id,
                SettingName::ShareHostCaches,
                &share_host_caches,
            )
            .await;
    }

    /// Persists the global subagent concurrency cap.
    async fn persist_max_concurrent_subagents_setting(&self) {
        // Best-effort: settings persistence failure is non-critical.
        let _ = self
            .repositories
            .settings()
            .upsert_setting(
                SettingName::MaxConcurrentSubagents,
                self.max_concurrent_subagents.as_str(),
            )
            .await;
    }

    /// Persists `value` as the global setting `name`.
    async fn persist_global_setting(&self, name: SettingName, value: &str) {
        // Best-effort: settings persistence failure is non-critical.
        let _ = self
            .repositories
            .settings()
            .upsert_setting(name, value)
            .await;
    }

    /// Persists the global terminal color theme selection.
    async fn persist_theme_setting(&self) {
        // Best-effort: settings persistence failure is non-critical.
        let _ = self
            .repositories
            .settings()
            .upsert_setting(SettingName::Theme, self.theme.as_str())
            .await;
    }
}

/// Project-scoped on/off settings loaded together with their defaults.
struct ProjectToggles {
    auto_address_review_comments: bool,
    host_caches: HostCacheSharing,
    include_coauthored_by_agentty: bool,
    use_last_used_model_as_default: bool,
}

impl ProjectToggles {
    /// Loads each toggle, using its default when the persisted value is
    /// missing or invalid: automatic review addressing starts enabled and
    /// the others start disabled.
    async fn load(repositories: &AppRepositories, project_id: i64) -> Self {
        let load = |setting_name, default_value| {
            load_project_bool_setting_from_repositories(
                repositories,
                project_id,
                setting_name,
                default_value,
            )
        };

        Self {
            auto_address_review_comments: load(SettingName::AutoAddressReviewComments, true).await,
            include_coauthored_by_agentty: load(SettingName::IncludeCoauthoredByAgentty, false)
                .await,
            host_caches: HostCacheSharing::from_enabled(
                load(SettingName::ShareHostCaches, false).await,
            ),
            use_last_used_model_as_default: load(SettingName::LastUsedModelAsDefault, false).await,
        }
    }
}

/// One provider-owned model option shown by settings selectors.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct ModelSelectorOption {
    agent_kind: AgentKind,
    model: AgentModel,
}

impl ModelSelectorOption {
    /// Returns this provider-owned option as a coherent agent/model
    /// selection.
    fn selection(self) -> AgentSelection {
        AgentSelection::new(self.agent_kind, self.model)
    }
}

/// Parses the persisted settings value into executable launch-configuration
/// entries.
fn parse_launch_configurations(launch_configuration_setting: &str) -> Vec<String> {
    launch_configuration_setting
        .lines()
        .map(str::trim)
        .filter(|command| !command.is_empty())
        .map(std::string::ToString::to_string)
        .collect()
}

/// Loads one project-scoped boolean setting through the narrow repository
/// dependency used by [`SettingsManager`].
pub(crate) async fn load_project_bool_setting_from_repositories(
    repositories: &AppRepositories,
    project_id: i64,
    setting_name: SettingName,
    default_value: bool,
) -> bool {
    repositories
        .settings()
        .get_project_setting(project_id, setting_name)
        .await
        .unwrap_or(None)
        .and_then(|setting_value| setting_value.parse::<bool>().ok())
        .unwrap_or(default_value)
}

/// Returns the models `harness_models` lists as ready to run.
fn ready_harness_models(harness_models: &[HarnessModelOption]) -> Vec<AgentModel> {
    harness_models
        .iter()
        .filter(|option| option.is_ready())
        .map(|option| option.model)
        .collect()
}

/// Loads the Review default: a Harness model while `ready_harness_models`
/// lists it, otherwise the persisted CLI selection or `default_smart_agent`.
/// A saved Harness model that is not ready falls back to
/// `default_smart_agent` as if unset, so review never moves to a CLI the
/// user did not pick.
async fn load_default_review_selection(
    repositories: &AppRepositories,
    project_id: i64,
    default_smart_agent: AgentSelection,
    available_agent_kinds: &[AgentKind],
    ready_harness_models: &[AgentModel],
) -> AgentSelection {
    if let Some(selection) = load_harness_role_selection(
        repositories,
        Some(project_id),
        SettingName::DefaultReviewAgent,
        SettingName::DefaultReviewModel,
    )
    .await
    {
        if ready_harness_models.contains(&selection.model()) {
            return selection;
        }

        return default_smart_agent;
    }

    load_model_selection_setting(
        repositories,
        Some(project_id),
        SettingName::DefaultReviewAgent,
        SettingName::DefaultReviewModel,
        default_smart_agent,
        available_agent_kinds,
    )
    .await
    .unwrap_or(default_smart_agent)
}

/// Returns all selectable model options in settings display order for the
/// locally available providers.
fn selectable_model_options(available_agent_kinds: &[AgentKind]) -> Vec<ModelSelectorOption> {
    available_agent_kinds
        .iter()
        .copied()
        .flat_map(|agent_kind| {
            agent_kind
                .models()
                .iter()
                .copied()
                .map(move |model| ModelSelectorOption { agent_kind, model })
        })
        .collect()
}

/// Resolves one stored model against the currently available agent kinds.
fn resolve_available_model(
    model: AgentModel,
    available_agent_kinds: &[AgentKind],
    fallback_model: AgentModel,
) -> AgentModel {
    ag_session::resolve_model_for_available_agent_kinds(
        model,
        available_agent_kinds,
        fallback_model,
    )
}

/// Resolves one stored agent/model selection against the currently available
/// agent kinds.
fn resolve_available_selection(
    selection: AgentSelection,
    available_agent_kinds: &[AgentKind],
) -> AgentSelection {
    if available_agent_kinds.contains(&selection.kind())
        && selection.kind().supports_model(selection.model())
    {
        return selection;
    }

    let model =
        resolve_available_model(selection.model(), available_agent_kinds, selection.model());
    let fallback_agent_kind = available_agent_kinds
        .first()
        .copied()
        .unwrap_or(selection.kind());
    let agent_kind =
        ag_session::resolve_agent_kind_for_model(model, available_agent_kinds, fallback_agent_kind);

    AgentSelection::new(agent_kind, model)
}

/// Loads one project-scoped model setting and its owning agent setting.
///
/// Older projects may only have a model key; in that case the fallback
/// selection and available-provider resolution decide ownership. Retired
/// model ids are atomically replaced before runtime availability fallback is
/// applied. Explicit providers are preserved, while ambiguous model-only
/// settings use an available provider that supports the replacement.
async fn load_model_selection_setting(
    repositories: &AppRepositories,
    project_id: Option<i64>,
    agent_setting_name: SettingName,
    model_setting_name: SettingName,
    fallback_selection: AgentSelection,
    available_agent_kinds: &[AgentKind],
) -> Option<AgentSelection> {
    let project_id = project_id?;
    let setting_value = repositories
        .settings()
        .get_project_setting(project_id, model_setting_name)
        .await
        .unwrap_or(None)?;
    let is_retired = AgentModel::retired_replacement(&setting_value).is_some();
    let model = AgentModel::parse_persisted(&setting_value).ok()?;
    let persisted_agent_kind =
        load_agent_setting(repositories, Some(project_id), agent_setting_name)
            .await
            .filter(|agent_kind| agent_kind.supports_model(model));
    let agent_kind = persisted_agent_kind
        .unwrap_or_else(|| fallback_agent_kind_for_model(model, fallback_selection.kind()));
    let persisted_selection = AgentSelection::new(agent_kind, model);
    let resolved_selection =
        resolve_available_selection(persisted_selection, available_agent_kinds);

    if is_retired {
        let replacement_agent_kind = persisted_agent_kind.unwrap_or_else(|| {
            if resolved_selection.kind().supports_model(model) {
                resolved_selection.kind()
            } else {
                agent_kind
            }
        });

        let _ = repositories
            .settings()
            .upsert_project_settings(
                project_id,
                vec![
                    (model_setting_name, model.as_str().to_string()),
                    (
                        agent_setting_name,
                        replacement_agent_kind.name().to_string(),
                    ),
                ],
            )
            .await;
    }

    Some(resolved_selection)
}

/// Loads the project's Fast default when it names a Harness model, or `None`
/// for any other Fast default or a project without one.
async fn load_harness_fast_selection(
    repositories: &AppRepositories,
    project_id: Option<i64>,
) -> Option<AgentSelection> {
    load_harness_role_selection(
        repositories,
        project_id,
        SettingName::DefaultFastAgent,
        SettingName::DefaultFastModel,
    )
    .await
}

/// Loads one project role default when its agent and model settings name a
/// Harness model, or `None` for any other default or a project without one.
async fn load_harness_role_selection(
    repositories: &AppRepositories,
    project_id: Option<i64>,
    agent_setting_name: SettingName,
    model_setting_name: SettingName,
) -> Option<AgentSelection> {
    let project_id = project_id?;
    if load_agent_setting(repositories, Some(project_id), agent_setting_name).await?
        != AgentKind::Harness
    {
        return None;
    }
    let model = repositories
        .settings()
        .get_project_setting(project_id, model_setting_name)
        .await
        .ok()
        .flatten()?;
    let model = AgentKind::Harness.parse_model(&model)?;

    Some(AgentSelection::new(AgentKind::Harness, model))
}

/// Loads one project-scoped agent setting.
async fn load_agent_setting(
    repositories: &AppRepositories,
    project_id: Option<i64>,
    setting_name: SettingName,
) -> Option<AgentKind> {
    let project_id = project_id?;

    repositories
        .settings()
        .get_project_setting(project_id, setting_name)
        .await
        .unwrap_or(None)
        .and_then(|setting_value| setting_value.parse::<AgentKind>().ok())
}

/// Returns a compatible provider for model-only legacy settings.
///
/// Models owned by a CLI provider stay with it, so shared Claude ids do not
/// move to Antigravity. Harness-owned models keep `fallback_agent_kind`.
fn fallback_agent_kind_for_model(model: AgentModel, fallback_agent_kind: AgentKind) -> AgentKind {
    ag_session::resolve_agent_kind_for_model(model, AgentKind::ALL, fallback_agent_kind)
}

/// Returns a coherent fallback selection for one model-only caller using
/// available provider order.
fn fallback_selection_for_available_model(
    model: AgentModel,
    available_agent_kinds: &[AgentKind],
) -> AgentSelection {
    let fallback_agent_kind = fallback_agent_kind_for_model(model, AgentKind::Antigravity);
    let agent_kind =
        ag_session::resolve_agent_kind_for_model(model, available_agent_kinds, fallback_agent_kind);

    AgentSelection::new(agent_kind, model)
}

/// Returns the owner-independent smart-model baseline for one provider set.
fn default_smart_fallback_selection(available_agent_kinds: &[AgentKind]) -> AgentSelection {
    fallback_selection_for_available_model(
        AgentKind::Antigravity.default_model(),
        available_agent_kinds,
    )
}

/// Loads the saved subagent concurrency cap, falling back to the default when
/// it is unset, unknown, or storage is unavailable.
pub(crate) async fn load_max_concurrent_subagents_setting(
    repositories: &AppRepositories,
) -> SubagentLimit {
    repositories
        .settings()
        .get_setting(SettingName::MaxConcurrentSubagents)
        .await
        .unwrap_or(None)
        .and_then(|setting_value| SubagentLimit::parse_persisted(&setting_value))
        .unwrap_or_default()
}

/// Loads the global setting `name` through `parse`, falling back to the
/// default when it is unset, invalid, or storage is unavailable.
async fn load_global_setting<T: Default>(
    repositories: &AppRepositories,
    name: SettingName,
    parse: impl FnOnce(&str) -> Option<T>,
) -> T {
    repositories
        .settings()
        .get_setting(name)
        .await
        .unwrap_or(None)
        .and_then(|setting_value| parse(&setting_value))
        .unwrap_or_default()
}

/// Loads the persisted terminal color theme through the settings repository.
async fn load_theme_setting_from_repositories(repositories: &AppRepositories) -> ColorTheme {
    repositories
        .settings()
        .get_setting(SettingName::Theme)
        .await
        .unwrap_or(None)
        .and_then(|setting_value| ColorTheme::parse_persisted(&setting_value))
        .unwrap_or_default()
}

/// Loads the project response style, falling back when storage is unavailable.
async fn load_default_response_style_setting_from_repositories(
    repositories: &AppRepositories,
    project_id: i64,
) -> ResponseStyle {
    repositories
        .settings()
        .load_project_response_style(project_id, SettingName::DefaultResponseStyle)
        .await
        .unwrap_or_default()
}

#[cfg(test)]
#[path = "setting_test.rs"]
mod tests;
