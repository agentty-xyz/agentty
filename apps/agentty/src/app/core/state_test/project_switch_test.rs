//! App project switch tests covering what the opened project shows: its
//! sessions, and the work a sync that finished meanwhile left for it.

use std::collections::HashMap;

use super::support::successful_manual_sync;
use crate::app::test_support::{add_listed_project, insert_loadable_session};
use crate::app::{AppEvent, ProjectSyncPhase, session};
use crate::domain::session::{
    ForgeKind, ReviewRequest, ReviewRequestState, ReviewRequestSummary, SessionId, Status,
};

#[tokio::test]
async fn opening_a_project_loads_its_sessions_and_reports_the_sync_that_finished_meanwhile() {
    // Arrange
    let (mut app, directory) = crate::test_support::new_test_app().await;
    let active_project_id = app.active_project_id();
    insert_loadable_session(&app, "active1", Status::Review, active_project_id).await;
    app.refresh_sessions_now().await;
    let other_project_id = add_listed_project(&mut app, &directory, "other").await;
    insert_loadable_session(&app, "merged1", Status::Merged, other_project_id).await;
    app.services
        .db()
        .reviews()
        .update_session_review_request("merged1", Some(merged_review_request()))
        .await
        .expect("review request should persist");
    let loaded_ids = |app: &crate::app::App| {
        app.sessions
            .sessions()
            .iter()
            .map(|session| session.id.clone())
            .collect::<Vec<_>>()
    };

    // Act
    app.apply_app_events(successful_manual_sync(other_project_id, "main", 2))
        .await;
    let ids_before = loaded_ids(&app);
    let is_deferred = app
        .pending_project_sync_completions
        .contains_key(&other_project_id);
    let status_before = stored_status(&app, "merged1").await;
    app.switch_project(other_project_id)
        .await
        .expect("listed project should open");

    // Assert
    assert_eq!(ids_before, [SessionId::from("active1")]);
    assert!(is_deferred);
    assert_eq!(status_before, "Merged");
    assert_eq!(loaded_ids(&app), [SessionId::from("merged1")]);
    assert!(app.pending_project_sync_completions.is_empty());
    assert!(matches!(
        app.active_project_sync_status().map(|status| &status.phase),
        Some(ProjectSyncPhase::Complete {
            pulled_commits: Some(2),
            ..
        })
    ));
    assert_eq!(stored_status(&app, "merged1").await, "Done");
    assert!(
        session::session_folder(app.services.base_path(), "active1").is_dir(),
        "the project left behind should keep its session"
    );
}

#[tokio::test]
async fn a_git_status_read_before_a_switch_is_ignored_in_the_opened_project() {
    // Arrange
    let (mut app, directory) = crate::test_support::new_test_app().await;
    insert_loadable_session(&app, "active1", Status::Review, app.active_project_id()).await;
    app.refresh_sessions_now().await;
    let other_project_id = add_listed_project(&mut app, &directory, "other").await;
    insert_loadable_session(&app, "other1", Status::Review, other_project_id).await;
    let status_update = |generation, status| AppEvent::GitStatusUpdated {
        generation,
        session_statuses: HashMap::new(),
        status: Some(status),
    };
    let generation_before = app.sync_handle.current_generation();
    app.apply_app_events(status_update(generation_before, (3, 1)))
        .await;
    let status_before = app.projects.render_parts().git_status;

    // Act
    app.switch_project(other_project_id)
        .await
        .expect("listed project should open");
    let status_opened = app.projects.render_parts().git_status;
    app.apply_app_events(status_update(generation_before, (9, 9)))
        .await;
    let status_after_late_update = app.projects.render_parts().git_status;
    let context = app.sync_handle.context_snapshot();
    app.apply_app_events(status_update(context.generation, (2, 0)))
        .await;

    // Assert
    assert_eq!(status_before, Some((3, 1)));
    assert_eq!(status_opened, None);
    assert_eq!(status_after_late_update, None);
    assert_eq!(context.project_id, other_project_id);
    assert_eq!(
        context.node_pull_requests.session_ids,
        [SessionId::from("other1")]
    );
    assert_eq!(app.projects.render_parts().git_status, Some((2, 0)));
}

/// Builds the merged pull request of the session `merged1`.
fn merged_review_request() -> ReviewRequest {
    ReviewRequest {
        last_refreshed_at: 1,
        summary: ReviewRequestSummary {
            display_id: "#7".to_string(),
            forge_kind: ForgeKind::GitHub,
            source_branch: "wt/merged1".to_string(),
            state: ReviewRequestState::Merged,
            status_summary: None,
            target_branch: "main".to_string(),
            title: "Merged work".to_string(),
            web_url: "https://example.test/pull/7".to_string(),
        },
    }
}

/// Returns the stored status of `session_id`.
async fn stored_status(app: &crate::app::App, session_id: &str) -> String {
    app.services
        .db()
        .sessions()
        .load_session(session_id)
        .await
        .expect("session read")
        .expect("stored session")
        .status
}
