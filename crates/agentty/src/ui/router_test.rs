//! Frame routing, surface classification, and overlay rendering unit tests.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, LazyLock};

use ag_remote::RelayStatus;
use ratatui::widgets::{Paragraph, TableState};

use super::{
    DiffSurfaceInput, FrameResources, RouteSharedContext, SessionSurfaceMode, Surface, SurfaceKind,
    UsageSources, active_project_name, render_diff_surface, render_list_background,
    render_mode_overlay, render_session_surface, render_surface, surface_for_help_context,
    surface_for_mode,
};
use crate::app::Tab;
use crate::app::session_state::SessionGitStatus;
use crate::domain::agent::{AgentKind, ReasoningLevel};
use crate::domain::harness::HarnessAvailability;
use crate::domain::input::InputState;
use crate::domain::project::{Project, ProjectListItem};
use crate::domain::question::{QuestionAttachmentState, QuestionItem};
use crate::domain::session::{Session, SessionId, Status};
use crate::domain::session_message::{SessionMessage, SessionMessageKind, SessionTranscript};
use crate::domain::session_usage::{ContextNow, LiveUsageKey, SessionUsage, UsageRecord};
use crate::domain::transient_message::{
    TransientMessage, TransientMessageAnchor, TransientMessageBody, TransientMessageLifecycle,
    TransientMessageSlot,
};
use crate::domain::turn_timeline::TurnTimeline;
use crate::presentation::app_mode::{
    AppMode, ChatFocus, ConfirmationIntent, ConfirmationViewMode, DiffCommentTarget, DiffFocus,
    DiffLineComments, DiffPreview, DiffReviewComments, DiffSidebarFocus, HelpContext,
};
use crate::presentation::frame_time::FrameTime;
use crate::presentation::graph_chat::GraphChatSnapshot;
use crate::presentation::platform::{PlatformTabView, PlatformView, SyncProjectRow};
use crate::presentation::prompt::{PromptAttachmentState, PromptHistoryState, PromptSlashState};
use crate::presentation::remote_control::{RemoteControlView, RemoteDeviceView, RemoteRelayView};
use crate::presentation::session_document::{SessionDocumentPanel, SessionDocumentRestore};
use crate::presentation::setting::{
    LaunchConfigurationListEditorMode, LaunchConfigurationListEditorSnapshot,
    SettingsScreenSnapshot, SettingsSelectorDropdown, SettingsSelectorDropdownOption,
};
use crate::test_support::SessionFixtureBuilder;
use crate::ui::component::nerpa_timeline::NerpaTimeline;
use crate::ui::{component, markdown, page, style};

/// Returns readout sources with no recorded or live usage.
fn no_usage() -> UsageSources<'static> {
    static LIVE: LazyLock<HashMap<LiveUsageKey, ag_contracts::TurnUsage>> =
        LazyLock::new(HashMap::new);
    static TOTALS: LazyLock<HashMap<SessionId, SessionUsage>> = LazyLock::new(HashMap::new);

    UsageSources {
        live: &LIVE,
        local_models: &[],
        totals: &TOTALS,
    }
}

/// Renders `session` in view mode at 130 columns, wide enough for the turn
/// status line's full readout slot, with `usage`, returning the buffer
/// text.
fn render_session_with_usage(session: Session, usage: UsageSources<'_>) -> String {
    let backend = ratatui::backend::TestBackend::new(130, 20);
    let mut terminal = ratatui::Terminal::new(backend).expect("failed to create terminal");
    let session_id = session.id.to_string();
    let sessions = vec![session];
    let cache = markdown::MarkdownRenderCache::default();
    let diff_layout_cache = page::diff::DiffLayoutCache::default();
    let output_layout_cache = component::session_output::SessionOutputLayoutCache::default();

    terminal
        .draw(|frame| {
            render_session_surface(
                frame,
                frame.area(),
                SessionSurfaceMode::View,
                None,
                &session_id,
                &sessions,
                FrameResources {
                    active_prompt_outputs: &HashMap::new(),
                    color_support: style::ColorSupport::Enabled,
                    diff_layout_cache: &diff_layout_cache,
                    nerpa_timeline: &NerpaTimeline::default(),
                    markdown_render_cache: &cache,
                    output_layout_cache: &output_layout_cache,
                    review_snapshot: None,
                    session_git_statuses: &HashMap::new(),
                    session_progress_messages: &HashMap::new(),
                    session_update_versions: &HashMap::new(),
                    usage,
                    frame_time: FrameTime::new(0, 0, 0),
                    graph_chat: None,
                    graph_reply: None,
                },
            );
        })
        .expect("failed to draw");

    buffer_text(terminal.backend().buffer())
}

/// Returns stored usage of one turn on `model` with a 38% context fill,
/// priced at `cost_micro_usd` when given.
fn stored_usage(model: &str, cost_micro_usd: Option<u64>) -> SessionUsage {
    SessionUsage {
        context: Some(ContextNow {
            tokens: 380_000,
            window_tokens: Some(1_000_000),
        }),
        records: vec![UsageRecord {
            api_equivalent_login: None,
            api_equivalent_micro_usd: None,
            api_equivalent_upper_bound: false,
            cache_read_tokens: Some(0),
            cache_write_tokens: Some(0),
            context_peak_tokens: Some(380_000),
            context_window_tokens: Some(1_000_000),
            cost_basis: cost_micro_usd.map(|_| ag_contracts::CostBasis::ListPrice),
            cost_micro_usd,
            cost_upper_bound: false,
            detailed_invocation_count: 1,
            input_tokens: 380_000,
            invocation_count: 1,
            model: model.to_string(),
            output_tokens: 1_000,
            purpose: ag_contracts::UsagePurpose::Turn,
            reasoning_tokens: Some(0),
            request_count: 1,
            unpriced_invocation_count: u64::from(cost_micro_usd.is_none()),
            unreported_request_count: 0,
        }],
        turn_count: 1,
    }
}

#[test]
fn render_session_surface_shows_recorded_usage_in_the_running_turn_status_line() {
    // Arrange
    let session = running_session_fixture("session-usage");
    let totals = HashMap::from([(
        session.id.clone(),
        stored_usage("claude-opus-5-5", Some(3_270_000)),
    )]);
    let usage = UsageSources {
        totals: &totals,
        ..no_usage()
    };

    // Act
    let text = render_session_with_usage(session, usage);

    // Assert
    assert!(text.contains("ctx 38% · $3.27 session"), "{text}");
    assert!(!text.contains("session │"), "{text}");
}

#[test]
fn render_session_surface_keeps_recorded_usage_out_of_the_idle_composer() {
    // Arrange
    let session = session_fixture("session-idle-usage");
    let totals = HashMap::from([(
        session.id.clone(),
        stored_usage("claude-opus-5-5", Some(3_270_000)),
    )]);
    let usage = UsageSources {
        totals: &totals,
        ..no_usage()
    };

    // Act
    let text = render_session_with_usage(session, usage);

    // Assert
    assert!(!text.contains("ctx"), "{text}");
    assert!(!text.contains("$3.27"), "{text}");
}

#[test]
fn render_session_surface_reads_local_for_an_unpriced_local_model() {
    // Arrange
    let session = running_session_fixture("session-local");
    let model = session.agent.model();
    let totals = HashMap::from([(session.id.clone(), stored_usage("qwen", None))]);
    let local_models = [model];
    let usage = UsageSources {
        local_models: &local_models,
        totals: &totals,
        ..no_usage()
    };
    let remote_usage = UsageSources {
        totals: &totals,
        ..no_usage()
    };

    // Act
    let local_text = render_session_with_usage(session, usage);
    let remote_text =
        render_session_with_usage(running_session_fixture("session-local"), remote_usage);

    // Assert
    assert!(local_text.contains("ctx 38% · local"), "{local_text}");
    assert!(
        remote_text.contains("ctx 38% · $? session"),
        "{remote_text}"
    );
}

#[test]
fn render_session_surface_hides_the_readout_before_any_usage() {
    // Arrange
    let session = running_session_fixture("session-fresh");

    // Act
    let text = render_session_with_usage(session, no_usage());

    // Assert
    assert!(!text.contains("ctx"), "{text}");
    assert!(text.contains("Timer:"), "{text}");
}

/// Builds one deterministic session fixture for router render tests.
fn session_fixture(session_id: &str) -> Session {
    let transcript = SessionTranscript::new(vec![SessionMessage::conversation(
        0,
        SessionMessageKind::AssistantAnswer,
        "Captured output",
    )]);
    let mut session = SessionFixtureBuilder::new()
        .id(session_id)
        .folder(PathBuf::from(format!("/tmp/{session_id}")))
        .prompt("Prompt")
        .status(Status::Review)
        .title(Some("Router Session".to_string()))
        .build();
    session.transcript = Some(transcript);

    session
}

/// Builds an in-progress session fixture whose live timeline shows a turn
/// status line.
fn running_session_fixture(session_id: &str) -> Session {
    let mut session = session_fixture(session_id);
    session.status = Status::InProgress;
    let mut timeline = TurnTimeline::default();
    timeline.observe_activity(crate::test_support::activity_event("call"), 0);
    session.transient_messages.upsert(TransientMessage {
        anchor: TransientMessageAnchor::AfterActiveTurn,
        body: TransientMessageBody::Timeline(Arc::new(timeline.snapshot())),
        lifecycle: TransientMessageLifecycle::ClearOnNewTurn,
        slot: TransientMessageSlot::Turn,
        turn_position: None,
    });

    session
}

/// Flattens a rendered test buffer into a plain string for text assertions.
fn buffer_text(buffer: &ratatui::buffer::Buffer) -> String {
    buffer
        .content()
        .iter()
        .map(ratatui::buffer::Cell::symbol)
        .collect()
}

fn settings_screen_with_overlays() -> SettingsScreenSnapshot {
    SettingsScreenSnapshot {
        global_rows: vec![("Theme", "Agentty Default".to_string())],
        launch_configuration_list_editor: Some(LaunchConfigurationListEditorSnapshot {
            commands: vec!["cargo test".to_string()],
            input: None,
            mode: LaunchConfigurationListEditorMode::Browse,
            selected_index: 0,
        }),
        project_rows: vec![("Launch Configurations", "cargo test".to_string())],
        selected_row_index: Some(0),
        selector_dropdown: Some(SettingsSelectorDropdown {
            options: vec![SettingsSelectorDropdownOption {
                label: "Agentty Default".to_string(),
            }],
            row_index: 0,
            selected_index: 0,
            title: "Select setting value",
        }),
    }
}

fn render_list_tab(
    current_tab: Tab,
    settings_screen: Option<&SettingsScreenSnapshot>,
) -> (String, ReasoningLevel) {
    render_list_tab_with_platform(current_tab, settings_screen, None)
}

/// Renders one list tab, offering the Platform tab when `platform` is
/// present.
fn render_list_tab_with_platform(
    current_tab: Tab,
    settings_screen: Option<&SettingsScreenSnapshot>,
    platform: Option<PlatformTabView<'_>>,
) -> (String, ReasoningLevel) {
    let backend = ratatui::backend::TestBackend::new(120, 30);
    let mut terminal = ratatui::Terminal::new(backend).expect("failed to create terminal");
    let available_agent_clis = Vec::new();
    let mut project_table_state = TableState::default();
    let projects = Vec::new();
    let sessions = Vec::new();
    let stats_activity = Vec::new();
    let mut table_state = TableState::default();
    let mut shared = RouteSharedContext {
        active_project_id: 1,
        archived_session_count: 0,
        available_agent_clis: &available_agent_clis,
        current_tab,
        default_reasoning_level: ReasoningLevel::Max,
        harness_availability: HarnessAvailability::MissingCredentials,
        available_agent_kinds: AgentKind::ALL,
        has_more_archived_sessions: false,
        is_archive_expanded: false,
        mru_project_order: &[],
        platform,
        process_resources: None,
        project_table_state: &mut project_table_state,
        projects: &projects,
        session_git_statuses: &HashMap::new(),
        session_live_usage: &HashMap::new(),
        sessions: &sessions,
        settings_screen,
        stats_activity: &stats_activity,
        table_state: &mut table_state,
    };
    let default_reasoning_level = shared.default_reasoning_level;

    terminal
        .draw(|frame| {
            render_list_background(frame, frame.area(), &mut shared, FrameTime::new(0, 0, 0));
        })
        .expect("failed to draw list tab");

    (
        buffer_text(terminal.backend().buffer()),
        default_reasoning_level,
    )
}

/// Renders one list-backed mode through the production router.
fn render_list_backed_mode(mode: &AppMode) -> (bool, String) {
    render_list_backed_mode_with_live_usage(mode, &HashMap::new())
}

/// Renders one list-backed mode with running turns' `live_usage`.
fn render_list_backed_mode_with_live_usage(
    mode: &AppMode,
    live_usage: &HashMap<crate::domain::session_usage::LiveUsageKey, ag_contracts::TurnUsage>,
) -> (bool, String) {
    let backend = ratatui::backend::TestBackend::new(120, 40);
    let mut terminal = ratatui::Terminal::new(backend).expect("failed to create terminal");
    let mut project_table_state = TableState::default();
    let sessions = vec![session_fixture("session-overlay")];
    let mut table_state = TableState::default();
    let mut shared = RouteSharedContext {
        active_project_id: 1,
        archived_session_count: 0,
        available_agent_clis: &[],
        current_tab: Tab::Sessions,
        default_reasoning_level: ReasoningLevel::High,
        harness_availability: HarnessAvailability::MissingCredentials,
        available_agent_kinds: AgentKind::ALL,
        has_more_archived_sessions: false,
        is_archive_expanded: false,
        mru_project_order: &[],
        platform: None,
        process_resources: None,
        project_table_state: &mut project_table_state,
        projects: &[],
        session_git_statuses: &HashMap::new(),
        session_live_usage: live_usage,
        sessions: &sessions,
        settings_screen: None,
        stats_activity: &[],
        table_state: &mut table_state,
    };
    let diff_layout_cache = page::diff::DiffLayoutCache::default();
    let markdown_render_cache = markdown::MarkdownRenderCache::default();
    let output_layout_cache = component::session_output::SessionOutputLayoutCache::default();
    let active_prompt_outputs = HashMap::new();
    let session_progress_messages = HashMap::new();
    let session_update_versions = HashMap::new();
    let mut handled = false;

    terminal
        .draw(|frame| {
            render_surface(
                frame,
                frame.area(),
                surface_for_mode(mode),
                &mut shared,
                FrameResources {
                    active_prompt_outputs: &active_prompt_outputs,
                    color_support: style::ColorSupport::Enabled,
                    diff_layout_cache: &diff_layout_cache,
                    nerpa_timeline: &NerpaTimeline::default(),
                    markdown_render_cache: &markdown_render_cache,
                    output_layout_cache: &output_layout_cache,
                    review_snapshot: None,
                    session_git_statuses: &HashMap::new(),
                    session_progress_messages: &session_progress_messages,
                    session_update_versions: &session_update_versions,
                    usage: no_usage(),
                    frame_time: FrameTime::new(90, 90_000, -28_800),
                    graph_chat: None,
                    graph_reply: None,
                },
            );
            render_mode_overlay(
                frame,
                frame.area(),
                mode,
                &shared,
                FrameResources {
                    active_prompt_outputs: &active_prompt_outputs,
                    color_support: style::ColorSupport::Enabled,
                    diff_layout_cache: &diff_layout_cache,
                    nerpa_timeline: &NerpaTimeline::default(),
                    markdown_render_cache: &markdown_render_cache,
                    output_layout_cache: &output_layout_cache,
                    review_snapshot: None,
                    session_git_statuses: &HashMap::new(),
                    session_progress_messages: &session_progress_messages,
                    session_update_versions: &session_update_versions,
                    usage: no_usage(),
                    frame_time: FrameTime::new(90, 90_000, -28_800),
                    graph_chat: None,
                    graph_reply: None,
                },
            );
            handled = true;
        })
        .expect("failed to draw list-backed mode");

    (handled, buffer_text(terminal.backend().buffer()))
}

#[test]
fn surface_for_help_context_classifies_each_restored_page() {
    // Arrange
    let list_context = HelpContext::List {
        keybindings: vec![],
    };
    let view_context = HelpContext::View {
        can_fork_session: true,
        can_merge_session_branch: true,
        can_open_worktree: true,
        can_remove_held_queued_messages: false,
        can_start_staged_session: false,
        can_steer_queued_messages: false,
        platform_task_choice: None,
        can_view_review_comments: false,
        publish_pull_request_action: None,
        review_request_merge_action: None,
        review_watch_toggle: None,
        scroll_offset: Some(3),
        session_id: "session-help".into(),
        session_state: crate::presentation::help_action::ViewSessionState::Review,
    };
    let diff_context = HelpContext::Diff {
        can_comment: true,
        can_reply_review_comments: false,
        diff: "diff --git a/file b/file".to_string(),
        file_explorer_selected_index: 0,
        focus: DiffFocus::Files,
        line_comments: DiffLineComments::default(),
        selected_diff_line_index: 0,
        preview: DiffPreview::default(),
        review_comments: Some(Box::new(DiffReviewComments {
            sidebar_focus: DiffSidebarFocus::Comments,
            ..DiffReviewComments::loading(1)
        })),
        restore: None,
        scroll_offset: 2,
        session_id: "session-help".into(),
    };

    // Act
    let list_surface = surface_for_help_context(&list_context);
    let view_surface = surface_for_help_context(&view_context);
    let diff_surface = surface_for_help_context(&diff_context);

    // Assert
    assert!(matches!(list_surface, Surface::List));
    assert!(matches!(view_surface, Surface::Session { .. }));
    assert!(matches!(
        diff_surface,
        Surface::Diff {
            sidebar_focus: DiffSidebarFocus::Comments,
            ..
        }
    ));
}

#[test]
fn surface_kind_classifies_each_base_page() {
    // Arrange
    let diff = String::new();
    let line_comments = DiffLineComments::default();
    let preview = DiffPreview::default();
    let surfaces = [
        Surface::Diff {
            diff: &diff,
            file_explorer_selected_index: 0,
            focus: DiffFocus::Files,
            line_comments: &line_comments,
            selected_diff_line_index: 0,
            preview: &preview,
            review_comments: None,
            restore: None,
            scroll_offset: 0,
            session_id: "session-surface-kind",
            sidebar_focus: DiffSidebarFocus::Files,
        },
        Surface::DiffLoading {
            session_id: "session-surface-kind",
            sidebar_focus: DiffSidebarFocus::Comments,
        },
        Surface::List,
        Surface::Session {
            mode: SessionSurfaceMode::View,
            scroll_offset: None,
            session_id: "session-surface-kind",
        },
    ];

    // Act
    let surface_kinds = surfaces.map(Surface::kind);

    // Assert
    assert_eq!(
        surface_kinds,
        [
            SurfaceKind::Diff,
            SurfaceKind::Diff,
            SurfaceKind::List,
            SurfaceKind::Session,
        ]
    );
}

#[test]
fn surface_for_mode_uses_confirmation_restore_only_for_session_intents() {
    // Arrange
    let session_confirmation = AppMode::Confirmation {
        confirmation_intent: ConfirmationIntent::MergeSession,
        confirmation_message: "Merge?".to_string(),
        confirmation_title: "Confirm".to_string(),
        restore_view: Some(ConfirmationViewMode {
            scroll_offset: Some(4),
            session_id: "session-confirm".into(),
        }),
        selected_confirmation_index: 0,
        session_id: Some("session-confirm".into()),
    };
    let list_confirmation = AppMode::Confirmation {
        confirmation_intent: ConfirmationIntent::Quit,
        confirmation_message: "Quit?".to_string(),
        confirmation_title: "Confirm".to_string(),
        restore_view: None,
        selected_confirmation_index: 1,
        session_id: None,
    };

    // Act
    let session_surface = surface_for_mode(&session_confirmation);
    let list_surface = surface_for_mode(&list_confirmation);

    // Assert
    assert!(matches!(session_surface, Surface::Session { .. }));
    assert!(matches!(list_surface, Surface::List));
}

#[test]
fn surface_for_mode_keeps_the_session_surface_behind_the_trajectory_page() {
    // Arrange
    let mode = AppMode::Trajectory(Box::new(
        crate::presentation::trajectory::TrajectoryPanel::new(
            Ok(crate::domain::trajectory::Trajectory::new(Vec::new())),
            ConfirmationViewMode {
                scroll_offset: Some(5),
                session_id: "session-trajectory".into(),
            },
        ),
    ));

    // Act
    let surface = surface_for_mode(&mode);

    // Assert
    assert!(matches!(
        surface,
        Surface::Session {
            scroll_offset: Some(5),
            session_id: "session-trajectory",
            ..
        }
    ));
}

#[test]
fn surface_for_mode_classifies_primary_page_modes() {
    // Arrange
    let help_mode = AppMode::Help {
        context: HelpContext::List {
            keybindings: vec![],
        },
        scroll_offset: 0,
    };
    let view_mode = AppMode::View {
        scroll_offset: Some(1),
        session_id: "session-overlay".into(),
    };
    let prompt_mode = AppMode::Prompt {
        at_mention_state: None,
        attachment_state: PromptAttachmentState::default(),
        focus: ChatFocus::Input,
        history_state: PromptHistoryState::new(Vec::new()),
        input: InputState::default(),
        scroll_offset: Some(2),
        session_id: "session-overlay".into(),
        slash_state: PromptSlashState::default(),
    };
    let question_mode = AppMode::Question {
        at_mention_state: None,
        attachment_state: QuestionAttachmentState::default(),
        current_index: 0,
        focus: ChatFocus::Input,
        input: InputState::default(),
        questions: vec![QuestionItem {
            options: vec![],
            text: "Which path?".to_string(),
        }],
        responses: vec![],
        scroll_offset: Some(3),
        selected_option_index: None,
        session_id: "session-overlay".into(),
    };
    let diff_mode = AppMode::Diff {
        diff: String::new(),
        file_explorer_selected_index: 0,
        focus: DiffFocus::Files,
        line_comments: DiffLineComments::default(),
        selected_diff_line_index: 0,
        preview: DiffPreview::default(),
        review_comments: Some(DiffReviewComments {
            sidebar_focus: DiffSidebarFocus::Comments,
            ..DiffReviewComments::loading(1)
        }),
        restore: None,
        scroll_cache: None,
        scroll_offset: 4,
        session_id: "session-overlay".into(),
    };
    let diff_loading_mode = AppMode::DiffLoading {
        fallback_view_scroll_offset: Some(4),
        request_id: 1,
        restore: None,
        session_id: "session-overlay".into(),
        sidebar_focus: DiffSidebarFocus::Comments,
    };

    // Act
    let help_is_list = matches!(surface_for_mode(&help_mode), Surface::List);
    let view_is_session = matches!(surface_for_mode(&view_mode), Surface::Session { .. });
    let graph_mode = AppMode::ExecutionGraph(Box::new(
        crate::presentation::execution_graph::tests::graph_view(),
    ));
    let graph_is_session = matches!(surface_for_mode(&graph_mode), Surface::Session { .. });
    let _ = render_list_backed_mode(&graph_mode);
    let prompt_is_session = matches!(surface_for_mode(&prompt_mode), Surface::Session { .. });
    let question_is_session = matches!(surface_for_mode(&question_mode), Surface::Session { .. });
    let diff_is_diff = matches!(surface_for_mode(&diff_mode), Surface::Diff { .. });
    let (_, comments_text) = render_list_backed_mode(&diff_mode);
    let diff_loading_is_diff = matches!(
        surface_for_mode(&diff_loading_mode),
        Surface::DiffLoading {
            sidebar_focus: DiffSidebarFocus::Comments,
            ..
        }
    );
    let (_, loading_text) = render_list_backed_mode(&diff_loading_mode);

    // Assert
    assert!(help_is_list);
    assert!(view_is_session);
    assert!(graph_is_session);
    assert!(prompt_is_session);
    assert!(question_is_session);
    assert!(diff_is_diff);
    assert!(diff_loading_is_diff);
    assert!(comments_text.contains("Comment — Router Session"));
    assert!(loading_text.contains("Loading diff..."));
    assert!(!loading_text.contains("No files"));
}

#[test]
fn render_list_background_renders_settings_snapshot_and_overlays() {
    // Arrange
    let settings_screen = settings_screen_with_overlays();

    // Act
    let (text, _) = render_list_tab(Tab::Settings, Some(&settings_screen));

    // Assert
    assert!(text.contains("Launch Configurations"));
    assert!(text.contains("cargo test"));
}

#[test]
fn render_list_background_leaves_settings_tab_blank_without_snapshot() {
    // Arrange
    let settings_screen = None;

    // Act
    let (text, _) = render_list_tab(Tab::Settings, settings_screen);

    // Assert
    assert!(!text.contains("settings"));
    assert!(!text.contains("Launch Configurations"));
}

#[test]
fn render_list_background_renders_the_platform_tab_only_when_offered() {
    // Arrange
    let platform = PlatformView::new("https://platform.example".to_string());
    let remote_control = RemoteControlView::default();
    let view = PlatformTabView {
        platform: &platform,
        remote_control: &remote_control,
        sync_project: SyncProjectRow::default(),
    };

    // Act
    let (offered, _) = render_list_tab_with_platform(Tab::Platform, None, Some(view));
    let (hidden, _) = render_list_tab(Tab::Platform, None);

    // Assert
    assert!(offered.contains(" Settings | Platform "));
    assert!(offered.contains("Agentty Platform"));
    assert!(offered.contains("https://platform.example"));
    assert!(!hidden.contains("Platform"));
}

#[test]
fn render_list_background_keeps_the_platform_label_plain_while_devices_connect() {
    // Arrange
    let platform = PlatformView::new("https://platform.example".to_string());
    let remote_control = RemoteControlView {
        devices: vec![RemoteDeviceView {
            id: "phone".to_string(),
            is_connected: true,
            name: "Phone".to_string(),
        }],
        relay: Some(RemoteRelayView::new(
            "https://platform.example/sessions/#code=ABCD".to_string(),
            RelayStatus::Connected,
        )),
        ..RemoteControlView::default()
    };
    let view = PlatformTabView {
        platform: &platform,
        remote_control: &remote_control,
        sync_project: SyncProjectRow::default(),
    };

    // Act
    let (rendered, _) = render_list_tab_with_platform(Tab::Sessions, None, Some(view));

    // Assert
    assert!(rendered.contains(" Settings | Platform "));
    assert!(!rendered.contains("online"));
}

#[test]
fn active_project_name_labels_only_the_matching_project() {
    // Arrange
    let projects = vec![
        project_list_item(1, Some("Agentty Docs"), "/tmp/docs"),
        project_list_item(2, None, "/tmp/agentty"),
    ];

    // Act
    let named_project = active_project_name(1, &projects);
    let path_project = active_project_name(2, &projects);
    let missing_project = active_project_name(3, &projects);

    // Assert
    assert_eq!(named_project, Some("Agentty Docs".to_string()));
    assert_eq!(path_project, Some("agentty".to_string()));
    assert_eq!(missing_project, None);
}

/// Builds one project list item for router project-label tests.
fn project_list_item(id: i64, display_name: Option<&str>, path: &str) -> ProjectListItem {
    ProjectListItem {
        active_session_count: 0,
        input_tokens: 0,
        last_session_updated_at: None,
        output_tokens: 0,
        project: Project {
            created_at: 0,
            display_name: display_name.map(ToString::to_string),
            git_branch: None,
            id,
            is_favorite: false,
            last_opened_at: None,
            path: PathBuf::from(path),
            updated_at: 0,
        },
        session_count: 0,
    }
}

#[test]
fn render_list_background_projects_reasoning_into_sessions_page() {
    // Arrange

    // Act
    let (_, default_reasoning_level) = render_list_tab(Tab::Sessions, None);

    // Assert
    assert_eq!(default_reasoning_level, ReasoningLevel::Max);
}

#[test]
fn render_help_mode_restores_markdown_diff_preview_background() {
    // Arrange
    let backend = ratatui::backend::TestBackend::new(120, 30);
    let mut terminal = ratatui::Terminal::new(backend).expect("failed to create terminal");
    let session_id = "session-help-diff";
    let sessions = vec![session_fixture(session_id)];
    let mode = AppMode::Help {
        context: crate::presentation::app_mode::HelpContext::Diff {
            can_comment: true,
            can_reply_review_comments: false,
            diff: "diff --git a/README.md b/README.md\n+# Preview".to_string(),
            file_explorer_selected_index: 0,
            focus: DiffFocus::Files,
            line_comments: DiffLineComments::default(),
            selected_diff_line_index: 0,
            preview: crate::presentation::app_mode::DiffPreview::Ready {
                content: "# Preview".to_string(),
                path: "README.md".to_string(),
                request_id: 1,
            },
            review_comments: None,
            restore: None,
            scroll_offset: 0,
            session_id: session_id.into(),
        },
        scroll_offset: 0,
    };
    let mut project_table_state = TableState::default();
    let mut table_state = TableState::default();
    let mut shared = RouteSharedContext {
        active_project_id: 1,
        archived_session_count: 0,
        available_agent_clis: &[],
        current_tab: Tab::Sessions,
        default_reasoning_level: ReasoningLevel::default(),
        harness_availability: HarnessAvailability::MissingCredentials,
        available_agent_kinds: AgentKind::ALL,
        has_more_archived_sessions: false,
        is_archive_expanded: false,
        mru_project_order: &[],
        platform: None,
        process_resources: None,
        project_table_state: &mut project_table_state,
        projects: &[],
        session_git_statuses: &HashMap::new(),
        session_live_usage: &HashMap::new(),
        sessions: &sessions,
        settings_screen: None,
        stats_activity: &[],
        table_state: &mut table_state,
    };
    let diff_layout_cache = page::diff::DiffLayoutCache::default();
    let markdown_render_cache = markdown::MarkdownRenderCache::default();
    let output_layout_cache = component::session_output::SessionOutputLayoutCache::default();

    // Act
    let mut handled = false;
    terminal
        .draw(|frame| {
            let resources = FrameResources {
                active_prompt_outputs: &HashMap::new(),
                color_support: style::ColorSupport::Enabled,
                diff_layout_cache: &diff_layout_cache,
                nerpa_timeline: &NerpaTimeline::default(),
                markdown_render_cache: &markdown_render_cache,
                output_layout_cache: &output_layout_cache,
                review_snapshot: None,
                session_git_statuses: &HashMap::new(),
                session_progress_messages: &HashMap::new(),
                session_update_versions: &HashMap::new(),
                usage: no_usage(),
                frame_time: FrameTime::new(0, 0, 0),
                graph_chat: None,
                graph_reply: None,
            };
            render_surface(
                frame,
                frame.area(),
                surface_for_mode(&mode),
                &mut shared,
                resources,
            );
            render_mode_overlay(frame, frame.area(), &mode, &shared, resources);
            handled = true;
        })
        .expect("failed to draw diff help mode");

    // Assert
    assert!(handled);
    assert!(buffer_text(terminal.backend().buffer()).contains("Keybindings"));
}

#[test]
fn render_usage_panel_above_its_session_view() {
    // Arrange
    let mode = AppMode::Usage(Box::new(crate::presentation::app_mode::UsagePanel {
        restore: crate::presentation::app_mode::UsageRestore::View(ConfirmationViewMode {
            scroll_offset: None,
            session_id: "session-overlay".into(),
        }),
        scroll_offset: 0,
        usage: crate::domain::session_usage::SessionUsage {
            context: None,
            records: vec![crate::domain::session_usage::UsageRecord::from_model_usage(
                ag_contracts::UsagePurpose::Turn,
                &ag_contracts::ModelUsage {
                    input_tokens: 1_200,
                    output_tokens: 300,
                    requests: 1,
                    ..ag_contracts::ModelUsage::new("model-a")
                },
            )],
            turn_count: 1,
        },
    }));

    let live_turn = |session_id: &str, model: &str| {
        (
            crate::domain::session_usage::LiveUsageKey {
                run: crate::domain::session_usage::LiveUsageRun::Rebase,
                session_id: session_id.into(),
            },
            ag_contracts::test_support::token_usage(model, 10, 1),
        )
    };
    let live_usage = HashMap::from([
        live_turn("session-overlay", "model-live"),
        live_turn("other-session", "model-elsewhere"),
    ]);

    // Act
    let (handled, text) = render_list_backed_mode_with_live_usage(&mode, &live_usage);

    // Assert
    assert!(handled);
    assert_eq!(surface_for_mode(&mode).kind(), SurfaceKind::Session);
    assert!(text.contains("Usage · Router Session"));
    assert!(text.contains("model-a"));
    assert!(text.contains("model-live rebase"));
    assert!(!text.contains("model-elsewhere"));
    assert!(text.contains("Session total"));
}

#[test]
fn notes_panels_keep_the_session_view_surface_of_the_page_that_opened_them() {
    // Arrange
    let view = ConfirmationViewMode {
        scroll_offset: Some(5),
        session_id: "session-overlay".into(),
    };
    let panel = |restore| {
        AppMode::SessionDocument(Box::new(SessionDocumentPanel::new(
            Ok(ag_session::SessionDocument::default()),
            restore,
        )))
    };
    let over_view = panel(SessionDocumentRestore::View(view.clone()));
    let over_graph = panel(SessionDocumentRestore::Graph(Box::new(
        crate::presentation::execution_graph::GraphView::new(view),
    )));

    // Act
    let (handled, _) = render_list_backed_mode(&over_view);

    // Assert
    for mode in [&over_view, &over_graph] {
        assert!(matches!(
            surface_for_mode(mode),
            Surface::Session {
                mode: SessionSurfaceMode::View,
                scroll_offset: Some(5),
                session_id: "session-overlay",
            }
        ));
    }
    assert!(handled);
}

#[test]
fn render_chatgpt_sign_in_popup_above_its_session() {
    // Arrange
    let mode = crate::test_support::chatgpt_sign_in_mode("session-overlay");

    // Act
    let (handled, text) = render_list_backed_mode(&mode);

    // Assert
    assert!(handled);
    assert!(text.contains("Sign in with ChatGPT"));
    assert!(text.contains("Enter: Sign in · Esc: Cancel"));
}

#[test]
fn render_api_key_popup_masks_the_key_then_shows_the_outcome() {
    // Arrange
    let mut editing = crate::test_support::api_key_input_mode("session-overlay");
    if let AppMode::ApiKeyInput { dialog } = &mut editing {
        dialog.input = crate::domain::input::InputState::with_text("sk-secret".to_string());
    }
    let mut saved = crate::test_support::api_key_input_mode("session-overlay");
    if let AppMode::ApiKeyInput { dialog } = &mut saved {
        dialog.phase = crate::presentation::api_key::ApiKeyPhase::Saved {
            message: "Saved your Kimi API key.".to_string(),
        };
    }

    // Act
    let (editing_handled, editing_text) = render_list_backed_mode(&editing);
    let (saved_handled, saved_text) = render_list_backed_mode(&saved);

    // Assert
    assert!(editing_handled);
    assert!(editing_text.contains("Paste API Key"));
    assert!(editing_text.contains("•••••••••"));
    assert!(!editing_text.contains("sk-secret"));
    assert!(editing_text.contains("Enter: save | Esc: cancel"));
    assert!(saved_handled);
    assert!(saved_text.contains("Saved your Kimi API key."));
    assert!(saved_text.contains("OK"));
}

#[test]
fn render_list_backed_modes_forward_frame_time_to_every_overlay() {
    // Arrange
    let restore_view = ConfirmationViewMode {
        scroll_offset: None,
        session_id: "session-overlay".into(),
    };
    let modes = [
        (
            AppMode::SessionCreation {
                selected_option_index: 0,
            },
            "New Session",
        ),
        (
            AppMode::PreCommitHookWarning {
                message: "Install the hook".to_string(),
            },
            "Pre-commit hook warning",
        ),
        (
            AppMode::ProjectSwitcher {
                selected_option_index: 0,
            },
            "Switch project",
        ),
        (
            AppMode::Confirmation {
                confirmation_intent: ConfirmationIntent::Quit,
                confirmation_message: "Quit now?".to_string(),
                confirmation_title: "Confirm Quit".to_string(),
                restore_view: None,
                session_id: None,
                selected_confirmation_index: 0,
            },
            "Confirm Quit",
        ),
        (
            AppMode::Confirmation {
                confirmation_intent: ConfirmationIntent::MergeSession,
                confirmation_message: "Merge now?".to_string(),
                confirmation_title: "Confirm Merge".to_string(),
                restore_view: Some(restore_view.clone()),
                session_id: Some("session-overlay".into()),
                selected_confirmation_index: 0,
            },
            "Confirm Merge",
        ),
        (
            AppMode::SyncBlockedPopup {
                default_branch: Some("main".to_string()),
                is_loading: true,
                message: "Waiting for sync".to_string(),
                project_name: Some("agentty".to_string()),
                title: "Syncing".to_string(),
            },
            "Syncing",
        ),
        (
            AppMode::ViewInfoPopup {
                is_loading: true,
                loading_label: "Publishing branch".to_string(),
                message: "Waiting for forge".to_string(),
                restore_view,
                title: "Publishing".to_string(),
            },
            "Publishing",
        ),
        (
            AppMode::LaunchConfigurationSelector {
                commands: vec!["cargo test".to_string()],
                restore_view: ConfirmationViewMode {
                    scroll_offset: None,
                    session_id: "session-overlay".into(),
                },
                selected_command_index: 0,
            },
            "Launch Configuration",
        ),
        (
            crate::test_support::node_publish_consent_mode("session-overlay"),
            "Publish node branches to GitHub?",
        ),
    ];

    // Act
    let rendered_modes = modes
        .iter()
        .map(|(mode, expected_text)| {
            let (handled, text) = render_list_backed_mode(mode);

            (handled, text, *expected_text)
        })
        .collect::<Vec<_>>();

    // Assert
    for (handled, text, expected_text) in rendered_modes {
        assert!(handled);
        assert!(
            text.contains(expected_text),
            "rendered output should contain `{expected_text}`"
        );
    }
}

#[test]
fn render_pull_request_merge_confirmation_over_its_session() {
    // Arrange
    let mode = AppMode::Confirmation {
        confirmation_intent: ConfirmationIntent::MergeReviewRequest { bypass: true },
        confirmation_message: "Bypass branch protections?".to_string(),
        confirmation_title: "Bypass Merge PR #42".to_string(),
        restore_view: Some(ConfirmationViewMode {
            scroll_offset: None,
            session_id: "session-overlay".into(),
        }),
        session_id: Some("session-overlay".into()),
        selected_confirmation_index: 0,
    };

    // Act
    let (handled, text) = render_list_backed_mode(&mode);

    // Assert
    assert!(handled);
    assert!(text.contains("Bypass Merge PR #42"), "{text}");
}

#[test]
fn render_help_modes_forward_frame_time_to_list_and_view_backgrounds() {
    // Arrange
    let modes = [
        (
            AppMode::Help {
                context: crate::presentation::app_mode::HelpContext::List {
                    keybindings: vec![],
                },
                scroll_offset: 0,
            },
            "Keybindings",
        ),
        (
            AppMode::Help {
                context: crate::presentation::app_mode::HelpContext::View {
                    can_fork_session: true,
                    can_merge_session_branch: true,
                    can_open_worktree: true,
                    can_remove_held_queued_messages: false,
                    can_start_staged_session: false,
                    can_steer_queued_messages: false,
                    platform_task_choice: None,
                    can_view_review_comments: false,
                    publish_pull_request_action: None,
                    review_request_merge_action: None,
                    review_watch_toggle: None,
                    session_id: "session-overlay".into(),
                    session_state: crate::presentation::help_action::ViewSessionState::Review,
                    scroll_offset: None,
                },
                scroll_offset: 0,
            },
            "Keybindings",
        ),
    ];

    // Act
    let rendered_modes = modes
        .iter()
        .map(|(mode, expected_text)| {
            let (handled, text) = render_list_backed_mode(mode);

            (handled, text, *expected_text)
        })
        .collect::<Vec<_>>();

    // Assert
    for (handled, text, expected_text) in rendered_modes {
        assert!(handled);
        assert!(
            text.contains(expected_text),
            "rendered output should contain `{expected_text}`"
        );
    }
}

#[test]
fn render_session_surface_renders_view_session_content() {
    // Arrange
    let backend = ratatui::backend::TestBackend::new(120, 30);
    let mut terminal = ratatui::Terminal::new(backend).expect("failed to create terminal");
    let session_id = "session-1234";
    let graph_chat = GraphChatSnapshot {
        error: None,
        graphs: Vec::new(),
        progress: None,
        proposal: ag_session::test_support::graph_proposal_state("proposal", session_id),
    };
    let sessions = vec![session_fixture(session_id)];
    let mode = AppMode::View {
        session_id: session_id.into(),
        scroll_offset: None,
    };
    let progress_messages = HashMap::new();
    let cache = markdown::MarkdownRenderCache::default();
    let diff_layout_cache = page::diff::DiffLayoutCache::default();
    let output_layout_cache = component::session_output::SessionOutputLayoutCache::default();
    let session_git_statuses = HashMap::from([(
        session_id.into(),
        SessionGitStatus {
            base_status: Some((1, 1)),
            has_merge_conflict: Some(true),
            remote_status: None,
        },
    )]);
    let session_update_versions = HashMap::new();

    // Act
    terminal
        .draw(|frame| {
            render_session_surface(
                frame,
                frame.area(),
                SessionSurfaceMode::Interactive(&mode),
                None,
                session_id,
                &sessions,
                FrameResources {
                    active_prompt_outputs: &HashMap::new(),
                    color_support: style::ColorSupport::Enabled,
                    diff_layout_cache: &diff_layout_cache,
                    nerpa_timeline: &NerpaTimeline::default(),
                    markdown_render_cache: &cache,
                    output_layout_cache: &output_layout_cache,
                    review_snapshot: None,
                    session_git_statuses: &session_git_statuses,
                    session_progress_messages: &progress_messages,
                    session_update_versions: &session_update_versions,
                    usage: no_usage(),
                    frame_time: FrameTime::new(0, 0, 0),
                    graph_chat: Some(&graph_chat),
                    graph_reply: None,
                },
            );
        })
        .expect("failed to draw");

    // Assert
    let text = buffer_text(terminal.backend().buffer());
    assert!(text.contains("Router Session"));
    assert!(text.contains("Execution graph"));
    assert!(text.contains("Captured output"));
    assert!(text.contains("Merge conflict with main"));
}

#[test]
fn render_session_surface_keeps_background_when_session_is_missing() {
    // Arrange
    let backend = ratatui::backend::TestBackend::new(80, 20);
    let mut terminal = ratatui::Terminal::new(backend).expect("failed to create terminal");
    let mode = AppMode::View {
        session_id: "missing-session".into(),
        scroll_offset: None,
    };
    let progress_messages = HashMap::new();
    let sessions = Vec::new();
    let cache = markdown::MarkdownRenderCache::default();
    let diff_layout_cache = page::diff::DiffLayoutCache::default();
    let output_layout_cache = component::session_output::SessionOutputLayoutCache::default();
    let session_update_versions = HashMap::new();

    // Act
    terminal
        .draw(|frame| {
            let area = frame.area();
            frame.render_widget(Paragraph::new("sentinel"), area);
            render_session_surface(
                frame,
                area,
                SessionSurfaceMode::Interactive(&mode),
                None,
                "missing-session",
                &sessions,
                FrameResources {
                    active_prompt_outputs: &HashMap::new(),
                    color_support: style::ColorSupport::Enabled,
                    diff_layout_cache: &diff_layout_cache,
                    nerpa_timeline: &NerpaTimeline::default(),
                    markdown_render_cache: &cache,
                    output_layout_cache: &output_layout_cache,
                    review_snapshot: None,
                    session_git_statuses: &HashMap::new(),
                    session_progress_messages: &progress_messages,
                    session_update_versions: &session_update_versions,
                    usage: no_usage(),
                    frame_time: FrameTime::new(0, 0, 0),
                    graph_chat: None,
                    graph_reply: None,
                },
            );
        })
        .expect("failed to draw");

    // Assert
    let text = buffer_text(terminal.backend().buffer());
    assert!(text.contains("sentinel"));
}

#[test]
fn render_diff_surface_renders_page_for_matching_session() {
    // Arrange
    let backend = ratatui::backend::TestBackend::new(120, 30);
    let mut terminal = ratatui::Terminal::new(backend).expect("failed to create terminal");
    let session_id = "session-diff";
    let mut session = session_fixture(session_id);
    session.title = Some("Diff Session".to_string());
    let sessions = vec![session];
    let progress_messages = HashMap::new();
    let cache = markdown::MarkdownRenderCache::default();
    let diff_layout_cache = page::diff::DiffLayoutCache::default();
    let output_layout_cache = component::session_output::SessionOutputLayoutCache::default();
    let session_update_versions = HashMap::new();

    // Act
    terminal
        .draw(|frame| {
            render_diff_surface(
                frame,
                frame.area(),
                DiffSurfaceInput {
                    diff: "",
                    file_explorer_selected_index: 0,
                    focus: DiffFocus::Files,
                    is_loading: false,
                    line_comments: &DiffLineComments::default(),
                    selected_diff_line_index: 0,
                    preview: &DiffPreview::default(),
                    review_comments: None,
                    restore: None,
                    scroll_offset: 0,
                    session_id,
                    sidebar_focus: DiffSidebarFocus::Files,
                },
                &sessions,
                FrameResources {
                    active_prompt_outputs: &HashMap::new(),
                    color_support: style::ColorSupport::Enabled,
                    diff_layout_cache: &diff_layout_cache,
                    nerpa_timeline: &NerpaTimeline::default(),
                    markdown_render_cache: &cache,
                    output_layout_cache: &output_layout_cache,
                    review_snapshot: None,
                    session_git_statuses: &HashMap::new(),
                    session_progress_messages: &progress_messages,
                    session_update_versions: &session_update_versions,
                    usage: no_usage(),
                    frame_time: FrameTime::new(0, 0, 0),
                    graph_chat: None,
                    graph_reply: None,
                },
            );
        })
        .expect("failed to draw");

    // Assert
    let text = buffer_text(terminal.backend().buffer());
    assert!(text.contains("Diff Session"));
    assert!(text.contains("No changes found."));
}

#[test]
fn render_diff_surface_preserves_frame_for_missing_session() {
    // Arrange
    let backend = ratatui::backend::TestBackend::new(80, 20);
    let mut terminal = ratatui::Terminal::new(backend).expect("failed to create terminal");
    let diff_layout_cache = page::diff::DiffLayoutCache::default();
    let markdown_render_cache = markdown::MarkdownRenderCache::default();
    let output_layout_cache = component::session_output::SessionOutputLayoutCache::default();

    // Act
    terminal
        .draw(|frame| {
            frame.render_widget(Paragraph::new("sentinel"), frame.area());
            render_diff_surface(
                frame,
                frame.area(),
                DiffSurfaceInput {
                    diff: "",
                    file_explorer_selected_index: 0,
                    focus: DiffFocus::Files,
                    is_loading: false,
                    line_comments: &DiffLineComments::default(),
                    selected_diff_line_index: 0,
                    preview: &DiffPreview::default(),
                    review_comments: None,
                    restore: None,
                    scroll_offset: 0,
                    session_id: "missing-session",
                    sidebar_focus: DiffSidebarFocus::Files,
                },
                &[],
                FrameResources {
                    active_prompt_outputs: &HashMap::new(),
                    color_support: style::ColorSupport::Enabled,
                    diff_layout_cache: &diff_layout_cache,
                    nerpa_timeline: &NerpaTimeline::default(),
                    markdown_render_cache: &markdown_render_cache,
                    output_layout_cache: &output_layout_cache,
                    review_snapshot: None,
                    session_git_statuses: &HashMap::new(),
                    session_progress_messages: &HashMap::new(),
                    session_update_versions: &HashMap::new(),
                    usage: no_usage(),
                    frame_time: FrameTime::new(0, 0, 0),
                    graph_chat: None,
                    graph_reply: None,
                },
            );
        })
        .expect("failed to draw");

    // Assert
    assert!(buffer_text(terminal.backend().buffer()).contains("sentinel"));
}

#[test]
fn render_diff_surface_renders_linked_comments_for_matching_session() {
    // Arrange
    let backend = ratatui::backend::TestBackend::new(120, 30);
    let mut terminal = ratatui::Terminal::new(backend).expect("failed to create terminal");
    let session_id = "session-comments";
    let sessions = vec![session_fixture(session_id)];
    let review_comments = DiffReviewComments {
        sidebar_focus: DiffSidebarFocus::Comments,
        ..DiffReviewComments::loading(1)
    };
    let progress_messages = HashMap::new();
    let cache = markdown::MarkdownRenderCache::default();
    let diff_layout_cache = page::diff::DiffLayoutCache::default();
    let output_layout_cache = component::session_output::SessionOutputLayoutCache::default();
    let session_update_versions = HashMap::new();

    // Act
    terminal
        .draw(|frame| {
            render_diff_surface(
                frame,
                frame.area(),
                DiffSurfaceInput {
                    diff: "",
                    file_explorer_selected_index: 0,
                    focus: DiffFocus::Files,
                    is_loading: false,
                    line_comments: &DiffLineComments::default(),
                    selected_diff_line_index: 0,
                    preview: &DiffPreview::default(),
                    review_comments: Some(&review_comments),
                    restore: None,
                    scroll_offset: 0,
                    session_id,
                    sidebar_focus: DiffSidebarFocus::Comments,
                },
                &sessions,
                FrameResources {
                    active_prompt_outputs: &HashMap::new(),
                    color_support: style::ColorSupport::Enabled,
                    diff_layout_cache: &diff_layout_cache,
                    nerpa_timeline: &NerpaTimeline::default(),
                    markdown_render_cache: &cache,
                    output_layout_cache: &output_layout_cache,
                    review_snapshot: None,
                    session_git_statuses: &HashMap::new(),
                    session_progress_messages: &progress_messages,
                    session_update_versions: &session_update_versions,
                    usage: no_usage(),
                    frame_time: FrameTime::new(0, 0, 0),
                    graph_chat: None,
                    graph_reply: None,
                },
            );
        })
        .expect("failed to draw");

    // Assert
    let text = buffer_text(terminal.backend().buffer());
    assert!(text.contains("Comment — Router Session"));
    assert!(text.contains("Loading review comments..."));
}

#[test]
fn render_mode_overlay_renders_publish_input() {
    // Arrange
    let session_id = "session-publish";
    let mode = AppMode::PublishBranchInput {
        default_branch_name: "wt/session-publish".to_string(),
        input: InputState::default(),
        locked_upstream_ref: None,
        publish_branch_action: crate::domain::session::PublishBranchAction::PublishPullRequest,
        restore_view: ConfirmationViewMode {
            scroll_offset: None,
            session_id: session_id.into(),
        },
    };

    // Act
    let (_, text) = render_list_backed_mode(&mode);

    // Assert
    assert!(text.contains("Publish Review Request"));
    assert!(text.contains("wt/session-publish"));
}

#[test]
fn render_mode_overlay_renders_remote_confirmation() {
    // Arrange
    let address = "https://example.com/team/repo.git".to_string();
    let mode = AppMode::RemoteConfirmation {
        confirmation: Box::new(
            crate::presentation::remote_confirmation::RemoteConfirmation::new(
                "session-remote".into(),
                (
                    Some(ag_git::RemoteAddresses {
                        fetch_url: address.clone(),
                        push_urls: vec![address],
                    }),
                    None,
                ),
                false,
                crate::presentation::remote_confirmation::RemoteConfirmedAction::Sync,
            ),
        ),
        restore_view: ConfirmationViewMode {
            scroll_offset: None,
            session_id: "session-remote".into(),
        },
    };

    // Act
    let (_, text) = render_list_backed_mode(&mode);

    // Assert
    assert!(text.contains("Confirm where this project publishes"));
    assert!(text.contains("https://example.com/team/repo.git"));
}

#[test]
fn render_mode_overlay_renders_project_remote_confirmation() {
    // Arrange
    let address = "https://example.com/team/repo.git".to_string();
    let mode = AppMode::ProjectRemoteConfirmation {
        project_id: 1,
        prompt: Box::new(
            crate::presentation::remote_confirmation::RemotePrompt::for_project((
                Some(ag_git::RemoteAddresses {
                    fetch_url: address.clone(),
                    push_urls: vec![address],
                }),
                None,
            )),
        ),
    };

    // Act
    let (_, text) = render_list_backed_mode(&mode);

    // Assert
    assert!(text.contains("branch sync will pull from and push to"));
    assert!(text.contains("https://example.com/team/repo.git"));
}

#[test]
fn render_mode_overlay_previews_diff_comments_only_while_confirming_exit() {
    // Arrange
    let mut line_comments = DiffLineComments::default();
    line_comments.start_editing_target(DiffCommentTarget::file("src/main.rs"));
    line_comments
        .editing_input_mut()
        .expect("file comment should be editable")
        .insert_text("Split this module");
    line_comments.finish_editing();
    let diff_mode = |line_comments: DiffLineComments| AppMode::Diff {
        diff: String::new(),
        file_explorer_selected_index: 0,
        focus: DiffFocus::Files,
        line_comments,
        preview: DiffPreview::default(),
        review_comments: None,
        restore: None,
        scroll_cache: None,
        scroll_offset: 0,
        selected_diff_line_index: 0,
        session_id: "session-overlay".into(),
    };
    let browsing_mode = diff_mode(line_comments.clone());
    line_comments.submit_confirmation_index = Some(0);
    let confirming_mode = diff_mode(line_comments);

    // Act
    let (_, browsing_text) = render_list_backed_mode(&browsing_mode);
    let (_, confirming_text) = render_list_backed_mode(&confirming_mode);

    // Assert
    assert!(!browsing_text.contains("Submit diff comments?"));
    assert!(confirming_text.contains("Submit diff comments?"));
    assert!(confirming_text.contains("File comments:"));
    assert!(confirming_text.contains("Split this module"));
}

#[test]
fn render_project_catalog_keeps_list_background_and_explicit_scope() {
    // Arrange
    let mode = AppMode::ProjectCatalog {
        dialog: crate::presentation::project_catalog::ProjectCatalogDialog::Message {
            message: "Explicit project access".to_string(),
        },
    };
    // Act
    let (handled, text) = render_list_backed_mode(&mode);
    // Assert
    assert!(handled);
    assert!(text.contains("Explicit project access"));
}

#[test]
fn render_sync_project_picker_keeps_list_background_and_names_the_project() {
    // Arrange
    let mode = AppMode::SyncProjectPicker {
        picker: Box::new(
            crate::presentation::sync_project_picker::SyncProjectPicker::loading(
                1,
                1,
                "agentty".to_string(),
                None,
                false,
            ),
        ),
    };

    // Act
    let (handled, text) = render_list_backed_mode(&mode);

    // Assert
    assert!(handled);
    assert!(text.contains("Project: agentty"));
}

#[test]
fn render_sync_queue_picker_keeps_list_background_and_names_the_project() {
    // Arrange
    let mode = AppMode::SyncQueuePicker {
        picker: Box::new(
            crate::presentation::sync_queue_picker::SyncQueuePicker::loading(
                1,
                1,
                "agentty".to_string(),
                "agentty".to_string(),
                None,
                false,
            ),
        ),
    };

    // Act
    let (handled, text) = render_list_backed_mode(&mode);

    // Assert
    assert!(handled);
    assert!(text.contains("Sync queue"));
}
