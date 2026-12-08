//! Application snapshot projection at the UI boundary.

use ratatui::Frame;
use ratatui::widgets::TableState;

use crate::app::AppViewSnapshot;
use crate::ui::{RenderCacheStore, RenderContext, SessionReviewSnapshot, style};

/// Projects application data into one terminal frame.
///
/// `color_support` reports whether the terminal renders colors.
pub(crate) fn render_app(
    snapshot: &AppViewSnapshot<'_>,
    frame: &mut Frame,
    color_support: style::ColorSupport,
    project_table_state: &mut TableState,
    render_cache_store: &RenderCacheStore,
    session_table_state: &mut TableState,
) {
    project_table_state.select(snapshot.project_selected_index);
    session_table_state.select(snapshot.session_selected_index);
    let session_review_snapshot =
        snapshot
            .session_review
            .as_ref()
            .map(|review| SessionReviewSnapshot {
                session_id: review.session_id,
                text: review.text,
            });
    let _theme_scope = style::scoped_active_theme(snapshot.theme);

    super::render(
        frame,
        RenderContext {
            active_project_id: snapshot.active_project_id,
            available_agent_clis: &snapshot.available_agent_clis,
            available_agent_kinds: &snapshot.available_agent_kinds,
            color_support,
            current_tab: snapshot.current_tab,
            current_version_display_text: snapshot.current_version_display_text,
            default_reasoning_level: snapshot.default_reasoning_level,
            export_failure_notices: snapshot.export_failure_notices,
            export_route_notice: snapshot.export_route_notice,
            frame_time: snapshot.frame_time,
            git_branch: snapshot.git_branch,
            git_upstream_ref: snapshot.git_upstream_ref,
            git_status: snapshot.git_status,
            harness_availability: snapshot.harness_availability,
            archived_session_count: snapshot.archived_session_count,
            has_more_archived_sessions: snapshot.has_more_archived_sessions,
            is_archive_expanded: snapshot.is_archive_expanded,
            latest_available_version: snapshot.latest_available_version,
            local_harness_models: &snapshot.local_harness_models,
            update_status: snapshot.update_status,
            restart_notice: snapshot.restart_notice.as_deref(),
            mode: snapshot.mode,
            mru_project_order: snapshot.mru_project_order,
            platform: snapshot.platform,
            process_resources: snapshot.process_resources,
            render_cache_store,
            project_table_state,
            projects: snapshot.projects,
            project_sync_status: snapshot.project_sync_status,
            session_review_snapshot: session_review_snapshot.as_ref(),
            active_prompt_outputs: snapshot.active_prompt_outputs,
            session_branch_names: snapshot.session_branch_names,
            session_git_statuses: snapshot.session_git_statuses,
            session_index_by_id: snapshot.session_index_by_id,
            session_live_usage: snapshot.session_live_usage,
            session_progress_messages: snapshot.session_progress_messages,
            session_update_versions: snapshot.session_update_versions,
            session_usage_totals: snapshot.session_usage_totals,
            settings_screen: snapshot.settings_screen.as_ref(),
            stats_activity: snapshot.stats_activity,
            sessions: snapshot.sessions,
            table_state: session_table_state,
            graph_chat: snapshot.graph_chat,
            graph_reply: snapshot.graph_reply,
            working_dir: snapshot.working_dir,
        },
    );
}
