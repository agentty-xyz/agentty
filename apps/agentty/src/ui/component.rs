//! Reusable UI components.

/// Masked harness provider API key popup.
pub mod api_key_overlay;
/// Prompt text input and suggestion-dropdown component.
pub mod chat_input;
/// Generic binary-choice confirmation popup.
pub mod confirmation_overlay;
/// Leave-diff comment submission popup with a comment preview.
pub mod diff_comment_submit_overlay;
/// Hierarchical changed-file explorer.
pub mod file_explorer;
/// Context-sensitive footer keybindings.
pub mod footer_bar;
/// Scrollable keybinding help popup.
pub mod help_overlay;
/// Informational loading and outcome popup.
pub mod info_overlay;
/// Editable launch-configuration list body.
pub mod launch_configuration_list_editor;
/// Launch-configuration selection popup.
pub mod launch_configuration_overlay;
/// Pixel-art nerpa shown above the composer before the first message.
pub mod nerpa_greeting;
/// Per-session timing of the nerpa greeting's surfacing and dive.
pub mod nerpa_timeline;
/// Popup that asks to allow publishing a session's node branches.
pub(crate) mod node_publish_consent_overlay;
/// Explicit project discovery invitation, input, and result selection.
pub mod project_catalog_overlay;
/// Most-recently-opened project switcher popup.
pub mod project_switcher_overlay;
/// Remote branch name input popup.
pub mod publish_branch_overlay;
/// Calm pulse for queued-action indicators.
pub mod queue_pulse;
/// Popup that confirms where a project's sessions publish.
pub(crate) mod remote_confirmation_overlay;
/// New-session action selector popup.
pub mod session_creation_overlay;
/// Session notes popup and its clear confirmation.
pub(crate) mod session_document_overlay;
/// Session transcript, progress, and result rendering.
pub mod session_output;
/// Application and session status header.
pub mod status_bar;
/// Platform Sync project picker popup.
pub(crate) mod sync_project_overlay;
/// Platform Sync queue picker popup.
pub(crate) mod sync_queue_overlay;
/// Top-level navigation tabs.
pub mod tab;
/// Animated terminal loading indicator.
pub mod tachyon_loader;
/// Status line above the composer while a turn runs.
pub(crate) mod turn_status;
/// Column layout of a finished turn's summary.
pub(crate) mod turn_summary;
/// Live timeline rows of a running turn.
pub(crate) mod turn_timeline;
/// Per-session token usage and estimated cost popup.
pub mod usage_overlay;
/// Reusable terminal scrollbar component.
pub mod vertical_scrollbar;
