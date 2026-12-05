//! Draw helpers and render-facing accessors for the app core module.

use super::state::{App, UpdateStatus};
use crate::app::tab::Tab;
use crate::domain::agent::AgentKind;
use crate::domain::session::{Session, Status};
use crate::presentation::app_mode::{AppMode, ConfirmationViewMode, HelpContext};
use crate::presentation::graph_chat::GraphChatSnapshot;
use crate::presentation::session_document::SessionDocumentRestore;

impl App {
    /// Returns the active project identifier.
    pub fn active_project_id(&self) -> i64 {
        self.projects.active_project_id()
    }

    /// Returns the working directory for the active project.
    pub fn working_dir(&self) -> &std::path::Path {
        self.projects.working_dir()
    }

    /// Returns the git branch of the active project, when available.
    pub fn git_branch(&self) -> Option<&str> {
        self.projects.git_branch()
    }

    /// Returns the upstream reference tracked by the active project branch,
    /// when available.
    pub fn git_upstream_ref(&self) -> Option<&str> {
        self.projects.git_upstream_ref()
    }

    /// Builds prompt slash-menu state for one session.
    ///
    /// `/model` offers the cached machine-scoped agent CLIs, followed by the
    /// in-process harness and its cached models.
    pub(crate) fn prompt_slash_state(&self) -> crate::presentation::prompt::PromptSlashState {
        let mut available_agent_kinds = self.services.available_agent_kinds();
        available_agent_kinds.push(AgentKind::Harness);

        let mut slash_state =
            crate::presentation::prompt::PromptSlashState::with_available_agent_kinds(
                available_agent_kinds,
            );
        slash_state.harness_models = self.services.harness_model_options();

        slash_state
    }

    /// Returns the newer stable `agentty` version when an update is available.
    pub fn latest_available_version(&self) -> Option<&str> {
        self.latest_available_version.as_deref()
    }

    /// Returns the current background auto-update status, if any.
    pub fn update_status(&self) -> Option<&UpdateStatus> {
        self.update_status.as_ref()
    }

    /// Returns whether the visible UI contains spinner or timer state that
    /// should force periodic redraws even when no new events arrive.
    pub(crate) fn has_visible_tick_driven_ui(&self) -> bool {
        match &self.mode {
            AppMode::List
            | AppMode::SessionCreation { .. }
            | AppMode::PreCommitHookWarning { .. }
            | AppMode::ProjectCatalog { .. }
            | AppMode::ProjectSwitcher { .. }
            | AppMode::SyncProjectPicker { .. }
            | AppMode::SyncQueuePicker { .. }
            | AppMode::ProjectRemoteConfirmation { .. }
            | AppMode::Confirmation { .. }
            | AppMode::SyncBlockedPopup { .. } => {
                self.list_background_has_tick_driven_ui()
                    || matches!(
                        &self.mode,
                        AppMode::SyncBlockedPopup {
                            is_loading: true,
                            ..
                        }
                    )
            }
            AppMode::Prompt {
                attachment_state,
                session_id,
                ..
            } => attachment_state.is_pasting_image() || self.session_has_tick_driven_ui(session_id),
            AppMode::Question {
                attachment_state,
                session_id,
                ..
            } => {
                attachment_state.composer.is_pasting_image()
                    || self.session_has_tick_driven_ui(session_id)
            }
            AppMode::View { session_id, .. }
            | AppMode::LaunchConfigurationSelector {
                restore_view: ConfirmationViewMode { session_id, .. },
                ..
            }
            | AppMode::PublishBranchInput {
                restore_view: ConfirmationViewMode { session_id, .. },
                ..
            }
            | AppMode::RemoteConfirmation {
                restore_view: ConfirmationViewMode { session_id, .. },
                ..
            } => self.session_has_tick_driven_ui(session_id),
            AppMode::NodePublishConsent { restore, .. } => {
                self.session_has_tick_driven_ui(restore.session_id())
            }
            AppMode::ViewInfoPopup {
                is_loading,
                restore_view,
                ..
            } => *is_loading || self.session_has_tick_driven_ui(&restore_view.session_id),
            AppMode::ChatGptSignIn { dialog } => {
                dialog.is_loading() || self.session_has_tick_driven_ui(dialog.session_id())
            }
            AppMode::ApiKeyInput { dialog } => self.session_has_tick_driven_ui(dialog.session_id()),
            AppMode::Usage(panel) => self.session_has_tick_driven_ui(panel.restore.session_id()),
            // The graph inspector behind the panel never ticks.
            AppMode::SessionDocument(panel) => {
                matches!(panel.restore, SessionDocumentRestore::View(_))
                    && self.session_has_tick_driven_ui(panel.restore.session_id())
            }
            AppMode::ExecutionGraph(_)
            | AppMode::Trajectory(_)
            | AppMode::DiffLoading { .. }
            | AppMode::Diff { .. } => false,
            AppMode::Help { context, .. } => self.help_overlay_has_tick_driven_ui(context),
        }
    }

    /// Returns whether the visible UI can hold a smooth animation, such as
    /// the nerpa greeting, that should redraw on every frame tick rather than
    /// at the slower spinner cadence.
    ///
    /// Only the full session chat in view or prompt mode qualifies; overlays
    /// keep the spinner cadence because they cover most of the greeting. The
    /// greeting also dives after the first message, so the session's state
    /// does not matter here; the draw reports whether it painted one.
    pub(crate) fn has_visible_frame_animation(&self) -> bool {
        matches!(self.mode, AppMode::Prompt { .. } | AppMode::View { .. })
    }

    /// Returns whether the currently visible list background contains any
    /// spinner or timer-driven session rows.
    fn list_background_has_tick_driven_ui(&self) -> bool {
        self.tabs.current() == Tab::Sessions
            && self
                .sessions
                .state()
                .sessions()
                .iter()
                .any(Self::session_tick_driven_ui_active)
    }

    /// Returns whether the help overlay keeps a dynamic background visible.
    fn help_overlay_has_tick_driven_ui(&self, context: &HelpContext) -> bool {
        match context {
            HelpContext::List { .. } => self.list_background_has_tick_driven_ui(),
            HelpContext::View { session_id, .. } => self.session_has_tick_driven_ui(session_id),
            HelpContext::Diff { .. } => false,
        }
    }

    /// Returns whether the visible session view for `session_id` contains any
    /// spinner, elapsed-timer, animated nerpa-greeting, or animated graph
    /// sidebar state.
    fn session_has_tick_driven_ui(&self, session_id: &str) -> bool {
        self.graph_chat
            .snapshot(session_id)
            .is_some_and(GraphChatSnapshot::is_animating)
            || self
                .sessions
                .state()
                .session_for_id(session_id)
                .is_some_and(|session| {
                    session.awaits_first_message() || Self::session_tick_driven_ui_active(session)
                })
    }

    /// Returns whether one session snapshot currently renders any time-driven
    /// indicator.
    fn session_tick_driven_ui_active(session: &Session) -> bool {
        session.in_progress_started_at.is_some()
            || matches!(
                session.status,
                Status::AgentReview | Status::InProgress | Status::Merging | Status::Rebasing
            )
            || session
                .transient_messages
                .messages()
                .iter()
                .any(|message| message.body.is_pending_indicator())
            || session
                .queued_messages
                .iter()
                .any(|message| !message.is_held())
    }
}
