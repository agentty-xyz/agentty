//! Tests of the staged prompts that wait in a project's unstarted drafts.

use crate::AppRepositories;

const MODEL: &str = "gpt-6.1-sol";

#[tokio::test]
async fn staged_drafts_cover_only_unstarted_drafts_with_a_prompt_of_the_project() {
    // Arrange
    let db = AppRepositories::in_memory().await.expect("database");
    let mut project_ids = Vec::new();
    for path in ["/project", "/other"] {
        let project_id = db
            .projects()
            .upsert_project(path, None)
            .await
            .expect("project");
        project_ids.push(project_id);
    }
    let sessions = db.sessions();
    for (id, status, project_id) in [
        ("staged", "Draft", project_ids[0]),
        ("empty", "Draft", project_ids[0]),
        ("started", "InProgress", project_ids[0]),
        ("elsewhere", "Draft", project_ids[1]),
    ] {
        sessions
            .insert_draft_session(id, MODEL, "main", status, project_id)
            .await
            .expect("draft");
    }
    sessions
        .insert_session("regular", MODEL, "main", "Draft", project_ids[0])
        .await
        .expect("session");
    for id in ["staged", "started", "elsewhere", "regular"] {
        sessions
            .update_session_prompt(id, "first prompt")
            .await
            .expect("prompt");
    }
    sessions
        .update_session_draft_attachments("staged", Some("[]"))
        .await
        .expect("attachments");

    // Act
    let staged_drafts = sessions
        .load_staged_drafts(project_ids[0])
        .await
        .expect("staged drafts");

    // Assert
    let loaded = staged_drafts
        .iter()
        .map(|(id, detail)| {
            (
                id.as_str(),
                detail.prompt.as_str(),
                detail.draft_attachments.as_deref(),
                detail.questions.as_deref(),
            )
        })
        .collect::<Vec<_>>();
    assert_eq!(loaded, [("staged", "first prompt", Some("[]"), None)]);
}

#[tokio::test]
async fn an_unreadable_staged_draft_does_not_hide_the_other_drafts() {
    // Arrange
    let (db, pool) = AppRepositories::in_memory_with_pool()
        .await
        .expect("database");
    let project_id = db
        .projects()
        .upsert_project("/project", None)
        .await
        .expect("project");
    let sessions = db.sessions();
    for id in ["unreadable", "readable"] {
        sessions
            .insert_draft_session(id, MODEL, "main", "Draft", project_id)
            .await
            .expect("draft");
        sessions
            .update_session_prompt(id, "first prompt")
            .await
            .expect("prompt");
    }
    sqlx::query("UPDATE session SET draft_attachments = X'FF' WHERE id = 'unreadable'")
        .execute(&pool)
        .await
        .expect("corrupt attachments");

    // Act
    let staged_drafts = sessions
        .load_staged_drafts(project_id)
        .await
        .expect("staged drafts");

    // Assert
    let ids = staged_drafts
        .iter()
        .map(|(id, _)| id.as_str())
        .collect::<Vec<_>>();
    assert_eq!(ids, ["readable"]);
}
