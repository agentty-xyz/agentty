//! Tests of a finish that Sync refuses because a person changed what an agent
//! decided on the task, and of its confirmation, against a fake platform.

use serde_json::{Value, json};
use wiremock::matchers::{body_json, method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

use crate::infra::platform::{
    AccessToken, ChangedAnswer, ClaimId, HttpPlatformClient, PlatformClient, PlatformError,
    SyncError, SyncTask, SyncTaskRef,
};

/// Finishes task 12 on `server`, confirmed when `work_follows_change` is set.
async fn finish(server: &MockServer, work_follows_change: bool) -> Result<(), SyncError> {
    let task = SyncTaskRef {
        number: 12,
        project: "agentty".to_string(),
    };

    HttpPlatformClient::new(&server.uri())
        .expect("client")
        .finish_sync_task(
            &AccessToken::new("agp_test-token".to_string()),
            &task,
            &ClaimId::new("clm_secret".to_string()),
            "Done.",
            None,
            work_follows_change,
        )
        .await
}

/// Answers the finish whose body is `request` with `response`.
async fn answer(server: &MockServer, request: Value, response: ResponseTemplate) {
    Mock::given(method("POST"))
        .and(path("/api/v1/sync/projects/agentty/tasks/12/finish"))
        .and(body_json(request))
        .respond_with(response)
        .mount(server)
        .await;
}

#[tokio::test]
async fn a_changed_decision_names_its_answers_and_the_confirmation_is_sent_only_when_set() {
    // Arrange
    let server = MockServer::start().await;
    let long = "a".repeat(1900);
    answer(
        &server,
        json!({ "claim_id": "clm_secret", "summary": "Done." }),
        ResponseTemplate::new(409).set_body_json(json!({
            "error": "decision_changed",
            "message": "A person changed a decision",
            "task": { "project": "agentty", "number": 12, "title": "Fix" },
            "answers": [
                { "question": "Keep the\u{7} alias?", "answer": "No.\n\nRemove\u{202e} it." },
                { "question": "Which name?", "answer": long },
            ],
        })),
    )
    .await;
    answer(
        &server,
        json!({
            "claim_id": "clm_secret",
            "summary": "Done.",
            "work_follows_change": true,
        }),
        ResponseTemplate::new(200),
    )
    .await;

    // Act
    let refused = finish(&server, false).await;
    let confirmed = finish(&server, true).await;

    // Assert
    let refused = refused.expect_err("the finish should be refused");
    assert_eq!(
        refused,
        SyncError::DecisionChanged {
            answers: vec![
                ChangedAnswer {
                    answer: "No. Remove it.".to_string(),
                    question: "Keep the alias?".to_string(),
                },
                ChangedAnswer {
                    answer: long,
                    question: "Which name?".to_string(),
                },
            ],
            task: Box::new(SyncTask {
                context: None,
                milestone: None,
                number: 12,
                project: "agentty".to_string(),
                title: "Fix".to_string(),
                url: None,
            }),
        }
    );
    assert_eq!(
        refused.to_string(),
        "A person changed what an agent decided on task #12."
    );
    assert_eq!(confirmed, Ok(()));
}

#[tokio::test]
async fn a_changed_decision_that_cannot_be_shown_whole_is_not_understood() {
    let task = json!({ "project": "agentty", "number": 12, "title": "Fix" });
    let shown = json!({ "question": "Keep the alias?", "answer": "No." });
    for body in [
        json!({ "error": "decision_changed", "task": task }),
        json!({ "error": "decision_changed", "task": task, "answers": [] }),
        json!({ "error": "decision_changed", "answers": [shown] }),
        json!({
            "error": "decision_changed",
            "task": task,
            "answers": [shown, { "question": "Which name?", "answer": "\u{7}" }],
        }),
        json!({
            "error": "decision_changed",
            "task": task,
            "answers": [{ "question": " ", "answer": "No." }],
        }),
    ] {
        // Arrange
        let server = MockServer::start().await;
        answer(
            &server,
            json!({ "claim_id": "clm_secret", "summary": "Done." }),
            ResponseTemplate::new(409).set_body_json(body),
        )
        .await;

        // Act
        let refused = finish(&server, false).await;

        // Assert
        assert_eq!(
            refused,
            Err(SyncError::Failed(PlatformError::InvalidResponse))
        );
    }
}
