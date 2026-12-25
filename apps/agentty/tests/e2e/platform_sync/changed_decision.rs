//! A done session whose task Sync does not finish yet, since a person changed
//! what an agent decided on it.

use ag_session::test_support as model_fixture;
use ag_store::{NewPlatformTask, PlatformTaskName};
use serde_json::json;
use testty::assertion;
use testty::region::Region;
use wiremock::matchers::{body_partial_json, method, path};
use wiremock::{Mock, ResponseTemplate};

use super::{E2eResult, MESSAGE, PROJECT, fake_platform, seed_sync_repository, sync_feature, task};
use crate::common;
use crate::common::{BuilderEnv, SessionSeed};

/// The seeded session.
const SESSION: &str = "changed-decision";

/// Seeds a done session that still holds task 12 of `platform_url`.
async fn seed_done_session_with_task(env: &BuilderEnv, platform_url: &str) -> E2eResult {
    common::seed_active_project_setting(env).await?;
    common::seed_session(
        env,
        SessionSeed::regular(SESSION, model_fixture::CODEX_MODEL_ID, "main", "Done")
            .with_title(MESSAGE),
    )
    .await?;
    let database = common::open_database(env).await?;
    let tasks = database.platform_tasks();
    tasks
        .begin_platform_task(NewPlatformTask {
            brief: MESSAGE,
            platform_url,
            session_id: SESSION,
            title: MESSAGE,
        })
        .await?;
    tasks
        .hold_platform_task(
            SESSION,
            PlatformTaskName {
                milestone: None,
                number: 12,
                project: PROJECT,
                task_context: None,
                title: MESSAGE,
                url: None,
            },
            "clm_e2e",
        )
        .await?;

    Ok(())
}

/// Verify a done session shows the answer that changed a decision, sends no
/// confirmation by itself, and finishes its task once the user presses `y`.
#[tokio::test]
async fn platform_sync_changed_decision_confirmed() -> E2eResult {
    // Arrange
    let server = fake_platform(true).await;
    let uri = server.uri();
    let finish = "/api/v1/sync/projects/agentty/tasks/12/finish";
    Mock::given(method("POST"))
        .and(path(finish))
        .and(body_partial_json(json!({ "work_follows_change": true })))
        .respond_with(ResponseTemplate::new(200))
        .expect(1)
        .with_priority(1)
        .mount(&server)
        .await;
    // The launch asks once, and the key once more before it confirms.
    Mock::given(method("POST"))
        .and(path(finish))
        .respond_with(ResponseTemplate::new(409).set_body_json(json!({
            "error": "decision_changed",
            "message": "A person changed a decision",
            "task": task(&uri),
            "answers": [{
                "question": "Keep the old flag as an alias?",
                "answer": "Remove it at once.",
            }],
        })))
        .expect(2)
        .mount(&server)
        .await;

    // Act, Assert
    sync_feature("platform_sync_changed_decision_confirmed", &server)
        .setup(move |env| {
            Box::pin(async move {
                seed_done_session_with_task(env, &uri).await?;

                seed_sync_repository(env, uri).await
            })
        })
        .run(
            |scenario| {
                scenario
                    .compose(&common::wait_for_agentty_startup())
                    .wait_for_text(MESSAGE, 5000)
                    .press_key("Enter")
                    .wait_for_text("New answer: Remove it at once.", 10000)
                    .capture_labeled("changed", "The session shows the new answer")
                    .press_key("y")
                    .wait_for_text("Task #12 is now finished", 10000)
                    .capture_labeled("finished", "y confirms and finishes the task")
            },
            |_frame, report| {
                Box::pin(async move {
                    let changed = common::frame_from_capture(&report.captures[0]);
                    let full = Region::full(changed.cols(), changed.rows());
                    for text in ["Keep the old flag as an alias?", "press y to confirm"] {
                        assertion::assert_text_in_region(&changed, text, &full);
                    }
                })
            },
        )
        .await?;
    server.verify().await;

    Ok(())
}
