//! Presentation-owned settings screen state and input translation.

use ag_contracts::HostCacheSharing;

use crate::domain::agent::{
    AgentKind, AgentSelection, HarnessModelOption, ReasoningLevel, ResponseStyle, SpeedMode,
};
use crate::domain::graph_resource::{DiskSpaceFloor, GraphWriterLimit};
use crate::domain::input::{InputCommand, InputState};
use crate::domain::selection::SelectionState;
use crate::domain::subagent::SubagentLimit;
use crate::domain::theme::ColorTheme;

/// Immutable setting values and available choices required by the settings
/// screen.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct SettingsView {
    pub(crate) available_model_selections: Vec<AgentSelection>,
    /// Whether completed turns automatically address focused-review
    /// suggestions for the active project.
    pub(crate) auto_address_review_comments: bool,
    pub(crate) default_fast_reasoning_level: ReasoningLevel,
    pub(crate) default_fast_selection: AgentSelection,
    pub(crate) default_fast_speed_mode: SpeedMode,
    pub(crate) default_response_style: ResponseStyle,
    pub(crate) default_review_reasoning_level: ReasoningLevel,
    pub(crate) default_review_selection: AgentSelection,
    pub(crate) default_review_speed_mode: SpeedMode,
    pub(crate) default_smart_reasoning_level: ReasoningLevel,
    pub(crate) default_smart_selection: AgentSelection,
    pub(crate) default_smart_speed_mode: SpeedMode,
    /// Free disk space below which the host creates no further graph
    /// worktree.
    pub(crate) disk_space_floor: DiskSpaceFloor,
    /// Graph writer nodes that run at once across every session.
    pub(crate) graph_writer_limit: GraphWriterLimit,
    /// Ready harness models the Fast and Review models may use.
    pub(crate) harness_models: Vec<HarnessModelOption>,
    /// Which dependency caches the active project's sandboxed harness
    /// sessions use.
    pub(crate) host_caches: HostCacheSharing,
    pub(crate) include_coauthored_by_agentty: bool,
    pub(crate) launch_configuration: String,
    pub(crate) max_concurrent_subagents: SubagentLimit,
    pub(crate) theme: ColorTheme,
    pub(crate) use_last_used_model_as_default: bool,
}

/// One persistence operation requested by the settings screen.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum SettingsOperation {
    AutoAddressReviewComments(bool),
    DefaultFastSelection {
        reasoning_level: ReasoningLevel,
        selection: AgentSelection,
        speed_mode: SpeedMode,
    },
    DefaultReviewSelection {
        reasoning_level: ReasoningLevel,
        selection: AgentSelection,
        speed_mode: SpeedMode,
    },
    DefaultResponseStyle(ResponseStyle),
    DefaultSmartSelection {
        reasoning_level: ReasoningLevel,
        selection: AgentSelection,
        speed_mode: SpeedMode,
        use_last_used_model_as_default: bool,
    },
    DiskSpaceFloor(DiskSpaceFloor),
    GraphWriterLimit(GraphWriterLimit),
    IncludeCoauthoredByAgentty(bool),
    LaunchConfiguration(String),
    MaxConcurrentSubagents(SubagentLimit),
    ShareHostCaches(HostCacheSharing),
    Theme(ColorTheme),
}

/// A key-independent action supported by the settings screen.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum SettingsAction {
    Activate,
    Cancel,
    Confirm,
    DeleteLaunchConfiguration,
    EditLaunchConfiguration,
    Input(InputCommand),
    MoveLaunchConfigurationDown,
    MoveLaunchConfigurationUp,
    Next,
    Previous,
    StartAddingLaunchConfiguration,
}

/// One frontend-neutral input received while a settings overlay is active.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum SettingsInput {
    Cancel,
    Character(char),
    Confirm,
    Edit(InputCommand),
    MoveDown,
    MoveUp,
}

/// Render-ready option for an open settings selector dropdown.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct SettingsSelectorDropdownOption {
    pub label: String,
}

/// Render-ready snapshot for the currently open settings selector dropdown.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct SettingsSelectorDropdown {
    pub options: Vec<SettingsSelectorDropdownOption>,
    pub row_index: usize,
    pub selected_index: usize,
    pub title: &'static str,
}

/// Active interaction mode for the `Launch Configurations` list editor.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum LaunchConfigurationListEditorMode {
    Add,
    Browse,
    Edit,
}

/// Render-ready snapshot for the `Launch Configurations` list editor overlay.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct LaunchConfigurationListEditorSnapshot {
    pub commands: Vec<String>,
    pub input: Option<InputState>,
    pub mode: LaunchConfigurationListEditorMode,
    pub selected_index: usize,
}

/// Immutable data required to render one settings screen frame.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct SettingsScreenSnapshot {
    pub(crate) global_rows: Vec<(&'static str, String)>,
    pub(crate) launch_configuration_list_editor: Option<LaunchConfigurationListEditorSnapshot>,
    pub(crate) project_rows: Vec<(&'static str, String)>,
    pub(crate) selected_row_index: Option<usize>,
    pub(crate) selector_dropdown: Option<SettingsSelectorDropdown>,
}

impl Default for SettingsPresentationState {
    fn default() -> Self {
        let mut table_state = SelectionState::default();
        table_state.select(Some(0));

        Self {
            launch_configuration_list_editor: None,
            selector_dropdown: None,
            table_state,
        }
    }
}

/// Presentation-owned interaction state for the settings tab.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct SettingsPresentationState {
    launch_configuration_list_editor: Option<LaunchConfigurationListEditorState>,
    selector_dropdown: Option<SelectorDropdownState>,
    table_state: SelectionState,
}

impl SettingsPresentationState {
    /// Applies one semantic settings action and returns the persistence
    /// request, if the action changed a setting value.
    pub(crate) fn apply(
        &mut self,
        view: &SettingsView,
        action: SettingsAction,
    ) -> Option<SettingsOperation> {
        match action {
            SettingsAction::Activate => self.activate(view),
            SettingsAction::Cancel => self.cancel(),
            SettingsAction::Confirm => self.confirm(view),
            SettingsAction::DeleteLaunchConfiguration => self.delete_launch_configuration(),
            SettingsAction::EditLaunchConfiguration => self.edit_launch_configuration(),
            SettingsAction::Input(command) => {
                self.apply_launch_configuration_input(command);

                None
            }
            SettingsAction::MoveLaunchConfigurationDown => {
                self.move_launch_configuration(LaunchConfigurationReorderDirection::Down)
            }
            SettingsAction::MoveLaunchConfigurationUp => {
                self.move_launch_configuration(LaunchConfigurationReorderDirection::Up)
            }
            SettingsAction::Next => {
                self.next(view);

                None
            }
            SettingsAction::Previous => {
                self.previous(view);

                None
            }
            SettingsAction::StartAddingLaunchConfiguration => {
                self.start_adding_launch_configuration();

                None
            }
        }
    }

    /// Reduces one frontend-neutral input into the semantic action accepted by
    /// the active settings overlay.
    pub(crate) fn action_for_input(&self, input: SettingsInput) -> Option<SettingsAction> {
        if self.is_selector_dropdown_open() {
            return match input {
                SettingsInput::Cancel => Some(SettingsAction::Cancel),
                SettingsInput::Character(character) if character.eq_ignore_ascii_case(&'q') => {
                    Some(SettingsAction::Cancel)
                }
                SettingsInput::Character('j') | SettingsInput::MoveDown => {
                    Some(SettingsAction::Next)
                }
                SettingsInput::Character('k') | SettingsInput::MoveUp => {
                    Some(SettingsAction::Previous)
                }
                SettingsInput::Confirm => Some(SettingsAction::Confirm),
                _ => None,
            };
        }

        if self.is_launch_configuration_list_editor_input_active() {
            return match input {
                SettingsInput::Cancel => Some(SettingsAction::Cancel),
                SettingsInput::Character(character) => {
                    Some(SettingsAction::Input(InputCommand::Insert(character)))
                }
                SettingsInput::Confirm => Some(SettingsAction::Confirm),
                SettingsInput::Edit(command) => Some(SettingsAction::Input(command)),
                SettingsInput::MoveDown => Some(SettingsAction::Input(InputCommand::MoveDown)),
                SettingsInput::MoveUp => Some(SettingsAction::Input(InputCommand::MoveUp)),
            };
        }

        if self.is_launch_configuration_list_editor_open() {
            return match input {
                SettingsInput::Cancel => Some(SettingsAction::Cancel),
                SettingsInput::Character(character) if character.eq_ignore_ascii_case(&'q') => {
                    Some(SettingsAction::Cancel)
                }
                SettingsInput::Character('j') | SettingsInput::MoveDown => {
                    Some(SettingsAction::Next)
                }
                SettingsInput::Character('k') | SettingsInput::MoveUp => {
                    Some(SettingsAction::Previous)
                }
                SettingsInput::Character('J') => Some(SettingsAction::MoveLaunchConfigurationDown),
                SettingsInput::Character('K') => Some(SettingsAction::MoveLaunchConfigurationUp),
                SettingsInput::Character('a') => {
                    Some(SettingsAction::StartAddingLaunchConfiguration)
                }
                SettingsInput::Character('e') | SettingsInput::Confirm => {
                    Some(SettingsAction::EditLaunchConfiguration)
                }
                SettingsInput::Character('d') => Some(SettingsAction::DeleteLaunchConfiguration),
                _ => None,
            };
        }

        None
    }

    /// Translates pasted text into a single-line input action when the launch
    /// configuration editor currently accepts text.
    pub(crate) fn action_for_paste(&self, pasted_text: &str) -> Option<SettingsAction> {
        if !self.is_launch_configuration_list_editor_input_active() {
            return None;
        }

        let normalized_text = pasted_text.replace("\r\n", "\n").replace('\r', "\n");
        let first_line = normalized_text
            .lines()
            .next()
            .unwrap_or_default()
            .to_string();

        Some(SettingsAction::Input(InputCommand::InsertText(first_line)))
    }

    /// Returns whether the launch-configuration editor is open.
    pub(crate) fn is_launch_configuration_list_editor_open(&self) -> bool {
        self.launch_configuration_list_editor.is_some()
    }

    /// Returns whether the launch-configuration editor accepts text input.
    pub(crate) fn is_launch_configuration_list_editor_input_active(&self) -> bool {
        self.launch_configuration_list_editor
            .as_ref()
            .is_some_and(LaunchConfigurationListEditorState::is_input_mode)
    }

    /// Returns whether a setting selector is open.
    pub(crate) fn is_selector_dropdown_open(&self) -> bool {
        self.selector_dropdown.is_some()
    }

    /// Creates the immutable settings-screen projection consumed by the UI.
    pub(crate) fn snapshot(&self, view: &SettingsView) -> SettingsScreenSnapshot {
        SettingsScreenSnapshot {
            global_rows: SettingRow::GLOBAL
                .iter()
                .map(|row| (row.label(), display_value_for_row(view, *row)))
                .collect(),
            launch_configuration_list_editor: self.launch_configuration_list_editor(),
            project_rows: SettingRow::PROJECT
                .iter()
                .map(|row| (row.label(), display_value_for_row(view, *row)))
                .collect(),
            selected_row_index: self.table_state.selected(),
            selector_dropdown: self.selector_dropdown(view),
        }
    }

    fn activate(&mut self, view: &SettingsView) -> Option<SettingsOperation> {
        if self.is_launch_configuration_list_editor_open() {
            return self.edit_launch_configuration();
        }

        if self.is_selector_dropdown_open() {
            return self.select_selector_dropdown_option(view);
        }

        match self.selected_row().control() {
            SettingControl::CommandList => {
                self.launch_configuration_list_editor = Some(
                    LaunchConfigurationListEditorState::from_launch_configuration(
                        view.launch_configuration.as_str(),
                    ),
                );
            }
            SettingControl::Selector => self.open_selector_dropdown(view, self.selected_row()),
        }

        None
    }

    fn cancel(&mut self) -> Option<SettingsOperation> {
        if self.is_selector_dropdown_open() {
            self.selector_dropdown = None;
        } else if let Some(editor) = &mut self.launch_configuration_list_editor
            && editor.is_input_mode()
        {
            editor.input = InputState::default();
            editor.mode = LaunchConfigurationListEditorMode::Browse;
        } else {
            self.launch_configuration_list_editor = None;
        }

        None
    }

    fn confirm(&mut self, view: &SettingsView) -> Option<SettingsOperation> {
        if self.is_selector_dropdown_open() {
            return self.select_selector_dropdown_option(view);
        }

        let Some(editor) = &mut self.launch_configuration_list_editor else {
            return None;
        };

        if editor.is_input_mode() {
            return Some(apply_launch_configuration_input(editor));
        }

        self.edit_launch_configuration()
    }

    fn delete_launch_configuration(&mut self) -> Option<SettingsOperation> {
        let editor = self.launch_configuration_list_editor.as_mut()?;
        if editor.commands.is_empty() || editor.is_input_mode() {
            return None;
        }

        editor.commands.remove(editor.selected_index());
        editor.clamp_selected_index();

        Some(SettingsOperation::LaunchConfiguration(
            join_launch_configurations(&editor.commands),
        ))
    }

    fn edit_launch_configuration(&mut self) -> Option<SettingsOperation> {
        let Some(editor) = &mut self.launch_configuration_list_editor else {
            return None;
        };

        if editor.commands.is_empty() {
            editor.input = InputState::default();
            editor.mode = LaunchConfigurationListEditorMode::Add;

            return None;
        }

        let selected_index = editor.selected_index();
        editor.input = InputState::with_text(editor.commands[selected_index].clone());
        editor.mode = LaunchConfigurationListEditorMode::Edit;

        None
    }

    fn apply_launch_configuration_input(&mut self, command: InputCommand) {
        let Some(editor) = &mut self.launch_configuration_list_editor else {
            return;
        };

        if editor.is_input_mode() {
            editor.input.apply(command);
        }
    }

    fn launch_configuration_list_editor(&self) -> Option<LaunchConfigurationListEditorSnapshot> {
        let editor = self.launch_configuration_list_editor.as_ref()?;

        Some(LaunchConfigurationListEditorSnapshot {
            commands: editor.commands.clone(),
            input: editor.is_input_mode().then(|| editor.input.clone()),
            mode: editor.mode,
            selected_index: editor.selected_index(),
        })
    }

    fn move_launch_configuration(
        &mut self,
        direction: LaunchConfigurationReorderDirection,
    ) -> Option<SettingsOperation> {
        let editor = self.launch_configuration_list_editor.as_mut()?;
        if editor.commands.len() < 2 || editor.is_input_mode() {
            return None;
        }

        let selected_index = editor.selected_index();
        let next_index = match direction {
            LaunchConfigurationReorderDirection::Down
                if selected_index + 1 < editor.commands.len() =>
            {
                selected_index + 1
            }
            LaunchConfigurationReorderDirection::Up if selected_index > 0 => selected_index - 1,
            _ => return None,
        };
        editor.commands.swap(selected_index, next_index);
        editor.selected_index = next_index;

        Some(SettingsOperation::LaunchConfiguration(
            join_launch_configurations(&editor.commands),
        ))
    }

    fn next(&mut self, view: &SettingsView) {
        if let Some(selector_dropdown) = self.selector_dropdown {
            self.move_selector_dropdown_option(view, selector_dropdown, true);
        } else if let Some(editor) = &mut self.launch_configuration_list_editor {
            move_launch_configuration_list_editor_selection(editor, true);
        } else {
            let selected_index = self.selected_row_index();
            self.table_state
                .select(Some((selected_index + 1) % SettingRow::ROW_COUNT));
        }
    }

    fn previous(&mut self, view: &SettingsView) {
        if let Some(selector_dropdown) = self.selector_dropdown {
            self.move_selector_dropdown_option(view, selector_dropdown, false);
        } else if let Some(editor) = &mut self.launch_configuration_list_editor {
            move_launch_configuration_list_editor_selection(editor, false);
        } else {
            let selected_index = self.selected_row_index();
            let previous_index = selected_index
                .checked_sub(1)
                .unwrap_or(SettingRow::ROW_COUNT - 1);
            self.table_state.select(Some(previous_index));
        }
    }

    fn open_selector_dropdown(&mut self, view: &SettingsView, row: SettingRow) {
        let mut selector_dropdown = SelectorDropdownState {
            row,
            selected_index: 0,
            stage: SelectorDropdownStage::Primary,
        };
        let options = selector_options_for_row(view, row);
        if options.is_empty() {
            return;
        }

        selector_dropdown.selected_index = options
            .iter()
            .position(|option| option.is_current_for(view, row))
            .unwrap_or_default();
        self.selector_dropdown = Some(selector_dropdown);
    }

    fn move_selector_dropdown_option(
        &mut self,
        view: &SettingsView,
        selector_dropdown: SelectorDropdownState,
        is_next: bool,
    ) {
        let option_count = selector_dropdown.option_count(view);
        if option_count == 0 {
            self.selector_dropdown = None;

            return;
        }

        let selected_index = if is_next {
            (selector_dropdown.selected_index + 1) % option_count
        } else {
            selector_dropdown
                .selected_index
                .checked_sub(1)
                .unwrap_or(option_count - 1)
        };
        self.selector_dropdown = Some(SelectorDropdownState {
            selected_index,
            ..selector_dropdown
        });
    }

    fn select_selector_dropdown_option(
        &mut self,
        view: &SettingsView,
    ) -> Option<SettingsOperation> {
        let selector_dropdown = self.selector_dropdown?;
        match selector_dropdown.stage {
            SelectorDropdownStage::Primary => {
                let options = selector_options_for_row(view, selector_dropdown.row);
                let value = options
                    .get(
                        selector_dropdown
                            .selected_index
                            .min(options.len().saturating_sub(1)),
                    )?
                    .value;

                match value {
                    SettingSelectorValue::ModelSelection(selection) => {
                        self.open_reasoning_selector(selector_dropdown.row, selection, false, view);

                        None
                    }
                    SettingSelectorValue::LastUsedModel => {
                        self.open_reasoning_selector(
                            selector_dropdown.row,
                            view.default_smart_selection,
                            true,
                            view,
                        );

                        None
                    }
                    value => {
                        self.selector_dropdown = None;

                        settings_operation_for_primary_selector(selector_dropdown.row, value)
                    }
                }
            }
            SelectorDropdownStage::Reasoning {
                selection,
                use_last_used_model_as_default,
            } => {
                let reasoning_level = ReasoningLevel::ALL
                    .get(
                        selector_dropdown
                            .selected_index
                            .min(ReasoningLevel::ALL.len().saturating_sub(1)),
                    )
                    .copied()?;
                // Only models with Fast support offer a speed choice, so the
                // chosen model is never swapped for a Fast-capable one.
                if selection.supports_fast_mode() {
                    self.open_speed_selector(
                        selector_dropdown.row,
                        selection,
                        reasoning_level,
                        use_last_used_model_as_default,
                        view,
                    );

                    None
                } else {
                    self.selector_dropdown = None;

                    settings_operation_for_model_selector(
                        selector_dropdown.row,
                        selection,
                        reasoning_level,
                        SpeedMode::Normal,
                        use_last_used_model_as_default,
                    )
                }
            }
            SelectorDropdownStage::Speed {
                reasoning_level,
                selection,
                use_last_used_model_as_default,
            } => {
                let speed_mode = SpeedMode::ALL
                    .get(
                        selector_dropdown
                            .selected_index
                            .min(SpeedMode::ALL.len().saturating_sub(1)),
                    )
                    .copied()?;
                self.selector_dropdown = None;

                settings_operation_for_model_selector(
                    selector_dropdown.row,
                    selection,
                    reasoning_level,
                    speed_mode,
                    use_last_used_model_as_default,
                )
            }
        }
    }

    fn open_reasoning_selector(
        &mut self,
        row: SettingRow,
        selection: AgentSelection,
        use_last_used_model_as_default: bool,
        view: &SettingsView,
    ) {
        let reasoning_level = row.reasoning_level(view).unwrap_or_default();
        let selected_index = ReasoningLevel::ALL
            .iter()
            .position(|level| *level == reasoning_level)
            .unwrap_or_default();

        self.selector_dropdown = Some(SelectorDropdownState {
            row,
            selected_index,
            stage: SelectorDropdownStage::Reasoning {
                selection,
                use_last_used_model_as_default,
            },
        });
    }

    fn open_speed_selector(
        &mut self,
        row: SettingRow,
        selection: AgentSelection,
        reasoning_level: ReasoningLevel,
        use_last_used_model_as_default: bool,
        view: &SettingsView,
    ) {
        let speed_mode = row.speed_mode(view).unwrap_or_default();
        let selected_index = SpeedMode::ALL
            .iter()
            .position(|mode| *mode == speed_mode)
            .unwrap_or_default();

        self.selector_dropdown = Some(SelectorDropdownState {
            row,
            selected_index,
            stage: SelectorDropdownStage::Speed {
                reasoning_level,
                selection,
                use_last_used_model_as_default,
            },
        });
    }

    fn selected_row_index(&self) -> usize {
        self.table_state
            .selected()
            .unwrap_or_default()
            .min(SettingRow::ROW_COUNT - 1)
    }

    fn selected_row(&self) -> SettingRow {
        SettingRow::from_index(self.selected_row_index())
    }

    fn selector_dropdown(&self, view: &SettingsView) -> Option<SettingsSelectorDropdown> {
        let selector_dropdown = self.selector_dropdown?;
        let options = selector_dropdown.option_labels(view);
        let selected_index = selector_dropdown
            .selected_index
            .min(options.len().saturating_sub(1));

        Some(SettingsSelectorDropdown {
            options: options
                .into_iter()
                .map(|label| SettingsSelectorDropdownOption { label })
                .collect(),
            row_index: selector_dropdown.row.table_index(),
            selected_index,
            title: selector_dropdown.title(),
        })
    }

    fn start_adding_launch_configuration(&mut self) {
        let Some(editor) = &mut self.launch_configuration_list_editor else {
            return;
        };

        editor.input = InputState::default();
        editor.mode = LaunchConfigurationListEditorMode::Add;
    }
}

fn settings_operation_for_model_selector(
    row: SettingRow,
    selection: AgentSelection,
    reasoning_level: ReasoningLevel,
    speed_mode: SpeedMode,
    use_last_used_model_as_default: bool,
) -> Option<SettingsOperation> {
    match row {
        SettingRow::DefaultSmartModel => Some(SettingsOperation::DefaultSmartSelection {
            reasoning_level,
            selection,
            speed_mode,
            use_last_used_model_as_default,
        }),
        SettingRow::DefaultFastModel => Some(SettingsOperation::DefaultFastSelection {
            reasoning_level,
            selection,
            speed_mode,
        }),
        SettingRow::DefaultReviewModel => Some(SettingsOperation::DefaultReviewSelection {
            reasoning_level,
            selection,
            speed_mode,
        }),
        _ => None,
    }
}

fn settings_operation_for_primary_selector(
    row: SettingRow,
    value: SettingSelectorValue,
) -> Option<SettingsOperation> {
    match (row, value) {
        (SettingRow::AutoAddressReviewComments, SettingSelectorValue::Bool(value)) => {
            Some(SettingsOperation::AutoAddressReviewComments(value))
        }
        (SettingRow::IncludeCoauthoredByAgentty, SettingSelectorValue::Bool(value)) => {
            Some(SettingsOperation::IncludeCoauthoredByAgentty(value))
        }
        (SettingRow::DefaultResponseStyle, SettingSelectorValue::ResponseStyle(value)) => {
            Some(SettingsOperation::DefaultResponseStyle(value))
        }
        (SettingRow::MaxConcurrentSubagents, SettingSelectorValue::SubagentLimit(value)) => {
            Some(SettingsOperation::MaxConcurrentSubagents(value))
        }
        (SettingRow::GraphWriterLimit, SettingSelectorValue::GraphWriterLimit(value)) => {
            Some(SettingsOperation::GraphWriterLimit(value))
        }
        (SettingRow::DiskSpaceFloor, SettingSelectorValue::DiskSpaceFloor(value)) => {
            Some(SettingsOperation::DiskSpaceFloor(value))
        }
        (SettingRow::ShareHostCaches, SettingSelectorValue::Bool(value)) => Some(
            SettingsOperation::ShareHostCaches(HostCacheSharing::from_enabled(value)),
        ),
        (SettingRow::Theme, SettingSelectorValue::Theme(value)) => {
            Some(SettingsOperation::Theme(value))
        }
        _ => None,
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum SettingControl {
    CommandList,
    Selector,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum SettingRow {
    AutoAddressReviewComments,
    DefaultSmartModel,
    DefaultFastModel,
    DefaultReviewModel,
    DefaultResponseStyle,
    DiskSpaceFloor,
    GraphWriterLimit,
    IncludeCoauthoredByAgentty,
    LaunchConfiguration,
    MaxConcurrentSubagents,
    ShareHostCaches,
    Theme,
}

impl SettingRow {
    const ALL: [Self; 12] = [
        Self::Theme,
        Self::MaxConcurrentSubagents,
        Self::GraphWriterLimit,
        Self::DiskSpaceFloor,
        Self::DefaultSmartModel,
        Self::DefaultFastModel,
        Self::DefaultReviewModel,
        Self::IncludeCoauthoredByAgentty,
        Self::LaunchConfiguration,
        Self::DefaultResponseStyle,
        Self::AutoAddressReviewComments,
        Self::ShareHostCaches,
    ];
    const GLOBAL: [Self; 4] = [
        Self::Theme,
        Self::MaxConcurrentSubagents,
        Self::GraphWriterLimit,
        Self::DiskSpaceFloor,
    ];
    const PROJECT: [Self; 8] = [
        Self::DefaultSmartModel,
        Self::DefaultFastModel,
        Self::DefaultReviewModel,
        Self::IncludeCoauthoredByAgentty,
        Self::LaunchConfiguration,
        Self::DefaultResponseStyle,
        Self::AutoAddressReviewComments,
        Self::ShareHostCaches,
    ];
    const ROW_COUNT: usize = Self::ALL.len();

    fn from_index(index: usize) -> Self {
        Self::ALL
            .get(index)
            .copied()
            .unwrap_or(Self::DefaultSmartModel)
    }

    fn control(self) -> SettingControl {
        match self {
            Self::LaunchConfiguration => SettingControl::CommandList,
            _ => SettingControl::Selector,
        }
    }

    fn label(self) -> &'static str {
        match self {
            Self::AutoAddressReviewComments => "Auto Address Comments",
            Self::DefaultSmartModel => "Default Smart Model",
            Self::DefaultFastModel => "Default Fast Model",
            Self::DefaultReviewModel => "Default Review Model",
            Self::DefaultResponseStyle => "Default Response Style",
            Self::DiskSpaceFloor => "Free Disk Floor",
            Self::GraphWriterLimit => "Graph Writers",
            Self::IncludeCoauthoredByAgentty => "Coauthored by Agentty",
            Self::LaunchConfiguration => "Launch Configurations",
            Self::MaxConcurrentSubagents => "Max Subagents",
            Self::ShareHostCaches => "Share Host Caches",
            Self::Theme => "Theme",
        }
    }

    fn is_model_selector(self) -> bool {
        matches!(
            self,
            Self::DefaultSmartModel | Self::DefaultFastModel | Self::DefaultReviewModel
        )
    }

    fn reasoning_level(self, view: &SettingsView) -> Option<ReasoningLevel> {
        match self {
            Self::DefaultSmartModel => Some(view.default_smart_reasoning_level),
            Self::DefaultFastModel => Some(view.default_fast_reasoning_level),
            Self::DefaultReviewModel => Some(view.default_review_reasoning_level),
            _ => None,
        }
    }

    fn speed_mode(self, view: &SettingsView) -> Option<SpeedMode> {
        match self {
            Self::DefaultSmartModel => Some(view.default_smart_speed_mode),
            Self::DefaultFastModel => Some(view.default_fast_speed_mode),
            Self::DefaultReviewModel => Some(view.default_review_speed_mode),
            _ => None,
        }
    }

    fn table_index(self) -> usize {
        Self::ALL
            .iter()
            .position(|row| *row == self)
            .unwrap_or_default()
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct SelectorDropdownState {
    row: SettingRow,
    selected_index: usize,
    stage: SelectorDropdownStage,
}

impl SelectorDropdownState {
    fn option_count(self, view: &SettingsView) -> usize {
        match self.stage {
            SelectorDropdownStage::Primary => selector_options_for_row(view, self.row).len(),
            SelectorDropdownStage::Reasoning { .. } => ReasoningLevel::ALL.len(),
            SelectorDropdownStage::Speed { .. } => SpeedMode::ALL.len(),
        }
    }

    fn option_labels(self, view: &SettingsView) -> Vec<String> {
        match self.stage {
            SelectorDropdownStage::Primary => selector_options_for_row(view, self.row)
                .into_iter()
                .map(|option| option.label)
                .collect(),
            SelectorDropdownStage::Reasoning { .. } => reasoning_selector_option_labels(),
            SelectorDropdownStage::Speed { .. } => speed_selector_option_labels(),
        }
    }

    fn title(self) -> &'static str {
        match self.stage {
            SelectorDropdownStage::Primary if self.row.is_model_selector() => "Select model",
            SelectorDropdownStage::Primary => "Select setting value",
            SelectorDropdownStage::Reasoning { .. } => "Select reasoning level",
            SelectorDropdownStage::Speed { .. } => "Select response speed",
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum SelectorDropdownStage {
    Primary,
    Reasoning {
        selection: AgentSelection,
        use_last_used_model_as_default: bool,
    },
    Speed {
        reasoning_level: ReasoningLevel,
        selection: AgentSelection,
        use_last_used_model_as_default: bool,
    },
}

#[derive(Clone, Debug, Eq, PartialEq)]
struct LaunchConfigurationListEditorState {
    commands: Vec<String>,
    input: InputState,
    mode: LaunchConfigurationListEditorMode,
    selected_index: usize,
}

impl LaunchConfigurationListEditorState {
    fn from_launch_configuration(launch_configuration: &str) -> Self {
        Self {
            commands: parse_launch_configurations(launch_configuration),
            input: InputState::default(),
            mode: LaunchConfigurationListEditorMode::Browse,
            selected_index: 0,
        }
    }

    fn is_input_mode(&self) -> bool {
        matches!(
            self.mode,
            LaunchConfigurationListEditorMode::Add | LaunchConfigurationListEditorMode::Edit
        )
    }

    fn selected_index(&self) -> usize {
        self.selected_index
            .min(self.commands.len().saturating_sub(1))
    }

    fn clamp_selected_index(&mut self) {
        self.selected_index = self.selected_index();
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum LaunchConfigurationReorderDirection {
    Down,
    Up,
}

#[derive(Clone, Debug, Eq, PartialEq)]
struct SettingSelectorOption {
    label: String,
    value: SettingSelectorValue,
}

impl SettingSelectorOption {
    fn is_current_for(&self, view: &SettingsView, row: SettingRow) -> bool {
        match (row, self.value) {
            (SettingRow::DefaultSmartModel, SettingSelectorValue::LastUsedModel) => {
                view.use_last_used_model_as_default
            }
            (SettingRow::DefaultSmartModel, SettingSelectorValue::ModelSelection(selection)) => {
                !view.use_last_used_model_as_default && view.default_smart_selection == selection
            }
            (SettingRow::DefaultFastModel, SettingSelectorValue::ModelSelection(selection)) => {
                view.default_fast_selection == selection
            }
            (SettingRow::DefaultReviewModel, SettingSelectorValue::ModelSelection(selection)) => {
                view.default_review_selection == selection
            }
            (SettingRow::DefaultResponseStyle, SettingSelectorValue::ResponseStyle(value)) => {
                view.default_response_style == value
            }
            (SettingRow::AutoAddressReviewComments, SettingSelectorValue::Bool(value)) => {
                view.auto_address_review_comments == value
            }
            (SettingRow::IncludeCoauthoredByAgentty, SettingSelectorValue::Bool(value)) => {
                view.include_coauthored_by_agentty == value
            }
            (SettingRow::MaxConcurrentSubagents, SettingSelectorValue::SubagentLimit(value)) => {
                view.max_concurrent_subagents == value
            }
            (SettingRow::GraphWriterLimit, SettingSelectorValue::GraphWriterLimit(value)) => {
                view.graph_writer_limit == value
            }
            (SettingRow::DiskSpaceFloor, SettingSelectorValue::DiskSpaceFloor(value)) => {
                view.disk_space_floor == value
            }
            (SettingRow::ShareHostCaches, SettingSelectorValue::Bool(value)) => {
                view.host_caches.is_shared() == value
            }
            (SettingRow::Theme, SettingSelectorValue::Theme(value)) => view.theme == value,
            _ => false,
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum SettingSelectorValue {
    Bool(bool),
    DiskSpaceFloor(DiskSpaceFloor),
    GraphWriterLimit(GraphWriterLimit),
    LastUsedModel,
    ModelSelection(AgentSelection),
    ResponseStyle(ResponseStyle),
    SubagentLimit(SubagentLimit),
    Theme(ColorTheme),
}

fn apply_launch_configuration_input(
    editor: &mut LaunchConfigurationListEditorState,
) -> SettingsOperation {
    let command = editor.input.text().trim().to_string();
    match editor.mode {
        LaunchConfigurationListEditorMode::Add if !command.is_empty() => {
            editor.commands.push(command);
            editor.selected_index = editor.commands.len().saturating_sub(1);
        }
        LaunchConfigurationListEditorMode::Edit
            if editor.commands.is_empty() && !command.is_empty() =>
        {
            editor.commands.push(command);
            editor.selected_index = 0;
        }
        LaunchConfigurationListEditorMode::Edit if !editor.commands.is_empty() => {
            let selected_index = editor.selected_index();
            if command.is_empty() {
                editor.commands.remove(selected_index);
                editor.clamp_selected_index();
            } else {
                editor.commands[selected_index] = command;
            }
        }
        _ => {}
    }
    editor.input = InputState::default();
    editor.mode = LaunchConfigurationListEditorMode::Browse;

    SettingsOperation::LaunchConfiguration(join_launch_configurations(&editor.commands))
}

fn move_launch_configuration_list_editor_selection(
    editor: &mut LaunchConfigurationListEditorState,
    is_next: bool,
) {
    if editor.commands.is_empty() || editor.is_input_mode() {
        return;
    }

    editor.selected_index = if is_next {
        (editor.selected_index + 1) % editor.commands.len()
    } else {
        editor
            .selected_index
            .checked_sub(1)
            .unwrap_or(editor.commands.len() - 1)
    };
}

fn selector_options_for_row(view: &SettingsView, row: SettingRow) -> Vec<SettingSelectorOption> {
    match row {
        SettingRow::AutoAddressReviewComments | SettingRow::IncludeCoauthoredByAgentty => {
            bool_selector_options()
        }
        SettingRow::ShareHostCaches => [false, true]
            .into_iter()
            .map(|value| SettingSelectorOption {
                label: share_host_caches_display(value),
                value: SettingSelectorValue::Bool(value),
            })
            .collect(),
        SettingRow::DefaultSmartModel => {
            let mut options = model_selector_options(view);
            options.push(SettingSelectorOption {
                label: "Last used model as default".to_string(),
                value: SettingSelectorValue::LastUsedModel,
            });

            options
        }
        SettingRow::DefaultFastModel | SettingRow::DefaultReviewModel => {
            let mut options = model_selector_options(view);
            options.extend(harness_model_selector_options(view));

            options
        }
        SettingRow::DefaultResponseStyle => ResponseStyle::ALL
            .iter()
            .copied()
            .map(|value| SettingSelectorOption {
                label: value.name().to_string(),
                value: SettingSelectorValue::ResponseStyle(value),
            })
            .collect(),
        SettingRow::LaunchConfiguration => Vec::new(),
        SettingRow::MaxConcurrentSubagents => SubagentLimit::ALL
            .iter()
            .copied()
            .map(|value| SettingSelectorOption {
                label: value.as_str().to_string(),
                value: SettingSelectorValue::SubagentLimit(value),
            })
            .collect(),
        SettingRow::GraphWriterLimit => GraphWriterLimit::ALL
            .into_iter()
            .map(|value| SettingSelectorOption {
                label: value.label(),
                value: SettingSelectorValue::GraphWriterLimit(value),
            })
            .collect(),
        SettingRow::DiskSpaceFloor => DiskSpaceFloor::ALL
            .into_iter()
            .map(|value| SettingSelectorOption {
                label: disk_space_floor_display(value),
                value: SettingSelectorValue::DiskSpaceFloor(value),
            })
            .collect(),
        SettingRow::Theme => ColorTheme::ALL
            .iter()
            .copied()
            .map(|value| SettingSelectorOption {
                label: value.label().to_string(),
                value: SettingSelectorValue::Theme(value),
            })
            .collect(),
    }
}

fn bool_selector_options() -> Vec<SettingSelectorOption> {
    [false, true]
        .into_iter()
        .map(|value| SettingSelectorOption {
            label: bool_setting_display(value),
            value: SettingSelectorValue::Bool(value),
        })
        .collect()
}

fn model_selector_options(view: &SettingsView) -> Vec<SettingSelectorOption> {
    view.available_model_selections
        .iter()
        .copied()
        .map(|selection| SettingSelectorOption {
            label: display_model_selector_value(selection),
            value: SettingSelectorValue::ModelSelection(selection),
        })
        .collect()
}

/// Returns one option per ready harness model, labeled with its price class
/// and whether the provider trains on prompts.
fn harness_model_selector_options(
    view: &SettingsView,
) -> impl Iterator<Item = SettingSelectorOption> + '_ {
    view.harness_models.iter().map(|option| {
        let selection = AgentSelection::new(AgentKind::Harness, option.model);
        let mut label = format!(
            "{} · {}",
            display_model_selector_value(selection),
            option.cost.label()
        );
        if option.trains_on_prompts {
            label.push_str(" · trains on prompts");
        }

        SettingSelectorOption {
            label,
            value: SettingSelectorValue::ModelSelection(selection),
        }
    })
}

fn reasoning_selector_option_labels() -> Vec<String> {
    ReasoningLevel::ALL
        .iter()
        .map(|reasoning_level| reasoning_level.as_str().to_string())
        .collect()
}

fn speed_selector_option_labels() -> Vec<String> {
    SpeedMode::ALL
        .iter()
        .map(|speed_mode| speed_mode.name().to_string())
        .collect()
}

fn display_value_for_row(view: &SettingsView, row: SettingRow) -> String {
    match row {
        SettingRow::DefaultSmartModel if view.use_last_used_model_as_default => {
            display_last_used_model_value(
                view.default_smart_selection,
                view.default_smart_reasoning_level,
                view.default_smart_speed_mode,
            )
        }
        SettingRow::DefaultSmartModel => display_model_selector_value_with_reasoning(
            view.default_smart_selection,
            view.default_smart_reasoning_level,
            view.default_smart_speed_mode,
        ),
        SettingRow::DefaultFastModel => display_model_selector_value_with_reasoning(
            view.default_fast_selection,
            view.default_fast_reasoning_level,
            view.default_fast_speed_mode,
        ),
        SettingRow::DefaultReviewModel => display_model_selector_value_with_reasoning(
            view.default_review_selection,
            view.default_review_reasoning_level,
            view.default_review_speed_mode,
        ),
        SettingRow::DefaultResponseStyle => view.default_response_style.name().to_string(),
        SettingRow::AutoAddressReviewComments => {
            bool_setting_display(view.auto_address_review_comments)
        }
        SettingRow::IncludeCoauthoredByAgentty => {
            bool_setting_display(view.include_coauthored_by_agentty)
        }
        SettingRow::LaunchConfiguration => {
            display_launch_configuration_summary(&view.launch_configuration)
        }
        SettingRow::MaxConcurrentSubagents => format!(
            "{} (applies after restart)",
            view.max_concurrent_subagents.as_str()
        ),
        SettingRow::GraphWriterLimit => view.graph_writer_limit.label(),
        SettingRow::DiskSpaceFloor => disk_space_floor_display(view.disk_space_floor),
        SettingRow::ShareHostCaches => share_host_caches_display(view.host_caches.is_shared()),
        SettingRow::Theme => view.theme.label().to_string(),
    }
}

fn bool_setting_display(value: bool) -> String {
    if value {
        "Enabled".to_string()
    } else {
        "Disabled".to_string()
    }
}

/// Words the host-cache sharing toggle with its risk, so enabling it is
/// never a blind choice.
fn share_host_caches_display(value: bool) -> String {
    if value {
        "Enabled (sessions can tamper with caches all your builds use)".to_string()
    } else {
        "Disabled (per-session caches)".to_string()
    }
}

/// Words the free disk floor in GiB.
fn disk_space_floor_display(value: DiskSpaceFloor) -> String {
    format!("{} GiB", value.gib())
}

fn display_launch_configuration_summary(value: &str) -> String {
    let commands = parse_launch_configurations(value);
    let Some(first_command) = commands.first() else {
        return "(none)".to_string();
    };
    if commands.len() == 1 {
        return first_command.clone();
    }

    format!("{} (+{} more)", first_command, commands.len() - 1)
}

fn display_model_selector_value(selection: AgentSelection) -> String {
    format!("{}/{}", selection.kind(), selection.model().as_str())
}

fn display_model_selector_value_with_reasoning(
    selection: AgentSelection,
    reasoning_level: ReasoningLevel,
    speed_mode: SpeedMode,
) -> String {
    let display_value = display_model_selector_value(selection);
    if !selection.supports_fast_mode() {
        return format!("{display_value} [{}]", reasoning_level.as_str());
    }

    format!(
        "{display_value} [{}, {}]",
        reasoning_level.as_str(),
        speed_mode.name()
    )
}

fn display_last_used_model_value(
    selection: AgentSelection,
    reasoning_level: ReasoningLevel,
    speed_mode: SpeedMode,
) -> String {
    if selection.supports_fast_mode() {
        return format!(
            "Last used model as default [{}, {}]",
            reasoning_level.as_str(),
            speed_mode.name()
        );
    }

    format!("Last used model as default [{}]", reasoning_level.as_str())
}

fn join_launch_configurations(commands: &[String]) -> String {
    commands
        .iter()
        .map(|command| command.trim())
        .filter(|command| !command.is_empty())
        .collect::<Vec<_>>()
        .join("\n")
}

fn parse_launch_configurations(value: &str) -> Vec<String> {
    value
        .lines()
        .map(str::trim)
        .filter(|command| !command.is_empty())
        .map(ToString::to_string)
        .collect()
}

#[cfg(test)]
#[path = "setting_test.rs"]
mod tests;
