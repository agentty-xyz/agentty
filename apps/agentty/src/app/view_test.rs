//! Application view projection tests for frame time, visible review
//! sessions, and the settings snapshot.

use std::time::{Duration, Instant, SystemTime};

use super::{read_frame_time, visible_review_session_id};
use crate::app::Tab;
use crate::infra::clock::Clock;
use crate::presentation::app_mode::{AppMode, ConfirmationViewMode, DiffFocus, DiffLineComments};
use crate::presentation::execution_graph::GraphView;
use crate::presentation::session_document::{SessionDocumentPanel, SessionDocumentRestore};

/// Unix timestamp where the test clock's local offset switches from summer to
/// winter time.
const DST_END_UNIX_SECONDS: i64 = 1_792_890_000;

/// Pinned clock whose local offset changes at one daylight-saving boundary.
struct DaylightSavingClock {
    unix_seconds: u64,
}

impl Clock for DaylightSavingClock {
    fn local_utc_offset_seconds(&self, timestamp_seconds: i64) -> i64 {
        if timestamp_seconds < DST_END_UNIX_SECONDS {
            return 7_200;
        }

        3_600
    }

    fn now_instant(&self) -> Instant {
        Instant::now()
    }

    fn now_system_time(&self) -> SystemTime {
        SystemTime::UNIX_EPOCH + Duration::from_secs(self.unix_seconds)
    }
}

#[test]
fn read_frame_time_uses_current_wall_clock_and_offset() {
    // Arrange
    let clock = DaylightSavingClock {
        unix_seconds: 1_793_000_000,
    };

    // Act
    let frame_time = read_frame_time(&clock);

    // Assert
    assert_eq!(frame_time.unix_seconds(), 1_793_000_000);
    assert_eq!(frame_time.unix_millis(), 1_793_000_000_000);
    assert_eq!(frame_time.local_utc_offset_seconds(), 3_600);
}

#[test]
fn visible_review_session_id_includes_the_publish_question_session() {
    // Arrange
    let mode = crate::test_support::node_publish_consent_mode("consent-session");

    // Act
    let session_id = visible_review_session_id(&mode);

    // Assert
    assert_eq!(session_id, Some("consent-session"));
}

#[test]
fn visible_review_session_id_includes_the_usage_panel_session() {
    // Arrange
    let mode = AppMode::Usage(Box::new(crate::presentation::app_mode::UsagePanel {
        restore: crate::presentation::app_mode::UsageRestore::View(ConfirmationViewMode {
            scroll_offset: None,
            session_id: "usage-session".into(),
        }),
        scroll_offset: 0,
        usage: crate::domain::session_usage::SessionUsage::default(),
    }));

    // Act
    let session_id = visible_review_session_id(&mode);

    // Assert
    assert_eq!(session_id, Some("usage-session"));
}

#[test]
fn visible_review_session_id_follows_the_page_behind_the_notes_panel() {
    // Arrange
    let view = ConfirmationViewMode {
        scroll_offset: None,
        session_id: "notes-session".into(),
    };
    let panel = |restore| {
        AppMode::SessionDocument(Box::new(SessionDocumentPanel::new(
            Ok(ag_session::SessionDocument::default()),
            restore,
        )))
    };
    let over_view = panel(SessionDocumentRestore::View(view.clone()));
    let over_graph = panel(SessionDocumentRestore::Graph(Box::new(GraphView::new(
        view,
    ))));

    // Act
    let view_session = visible_review_session_id(&over_view);
    let graph_session = visible_review_session_id(&over_graph);

    // Assert
    assert_eq!(view_session, Some("notes-session"));
    assert_eq!(graph_session, None);
}

#[test]
fn visible_review_session_id_includes_diff_comments() {
    // Arrange
    let mode = AppMode::Diff {
        diff: String::new(),
        file_explorer_selected_index: 0,
        focus: DiffFocus::Files,
        line_comments: DiffLineComments::default(),
        selected_diff_line_index: 0,
        preview: crate::presentation::app_mode::DiffPreview::default(),
        review_comments: Some(crate::presentation::app_mode::DiffReviewComments::loading(
            1,
        )),
        restore: None,
        scroll_cache: None,
        session_id: "session-id".into(),
        scroll_offset: 0,
    };

    // Act
    let session_id = visible_review_session_id(&mode);

    // Assert
    assert_eq!(session_id, Some("session-id"));
}

#[test]
fn visible_review_session_id_includes_chatgpt_sign_in_composer() {
    // Arrange
    let mode = crate::test_support::chatgpt_sign_in_mode("session-id");

    // Act
    let session_id = visible_review_session_id(&mode);

    // Assert
    assert_eq!(session_id, Some("session-id"));
}

#[test]
fn visible_review_session_id_includes_api_key_composer() {
    // Arrange
    let mode = crate::test_support::api_key_input_mode("session-id");

    // Act
    let session_id = visible_review_session_id(&mode);

    // Assert
    assert_eq!(session_id, Some("session-id"));
}

#[test]
fn inspector_does_not_project_the_session_review_over_its_graph_snapshot() {
    // Arrange
    let mode = AppMode::ExecutionGraph(Box::new(
        crate::presentation::execution_graph::tests::graph_view(),
    ));

    // Act / Assert
    assert_eq!(visible_review_session_id(&mode), None);
}

#[test]
fn visible_review_session_id_includes_view_info_popup_restore_target() {
    // Arrange
    let mode = AppMode::ViewInfoPopup {
        is_loading: false,
        loading_label: String::new(),
        message: "Review request published".to_string(),
        restore_view: ConfirmationViewMode {
            scroll_offset: Some(3),
            session_id: "popup-session".into(),
        },
        title: "Review request".to_string(),
    };

    // Act
    let session_id = visible_review_session_id(&mode);

    // Assert
    assert_eq!(session_id, Some("popup-session"));
}

#[test]
fn visible_review_session_id_includes_loading_diff() {
    // Arrange
    let mode = AppMode::DiffLoading {
        fallback_view_scroll_offset: None,
        request_id: 1,
        restore: None,
        session_id: "loading-session".into(),
        sidebar_focus: crate::presentation::app_mode::DiffSidebarFocus::Files,
    };

    // Act
    let session_id = visible_review_session_id(&mode);

    // Assert
    assert_eq!(session_id, Some("loading-session"));
}

#[tokio::test]
async fn view_snapshot_builds_settings_screen_only_for_settings_tab() {
    // Arrange
    let (mut app, _base_dir) = crate::test_support::new_test_app().await;

    // Act
    app.tabs.set(Tab::Sessions);
    let sessions_tab_has_settings_screen = app.view_snapshot().settings_screen.is_some();
    app.tabs.set(Tab::Settings);
    let settings_tab_has_settings_screen = app.view_snapshot().settings_screen.is_some();

    // Assert
    assert!(!sessions_tab_has_settings_screen);
    assert!(settings_tab_has_settings_screen);
}
