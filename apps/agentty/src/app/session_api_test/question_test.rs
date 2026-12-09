//! Session API question-answer tests covering claim restoration, persistence
//! failures, and answer validation.

use std::collections::BTreeSet;

use ag_contracts::SandboxEscapeRequest;
use ag_protocol::QuestionItem;
use ag_session::{
    AnswerQuestionsRequest, CreateSessionMode, CreateSessionRequest, QuestionAnswer,
    SessionError as ApiSessionError, SessionId, SessionStatus,
};

use super::super::{question_restore_error, validate_question_answers};
use super::support::{request_question_answers, request_session, request_session_creation};

#[tokio::test]
async fn runtime_backend_restores_claimed_questions_when_resume_is_rejected() {
    // Arrange
    let (mut app, _temp_dir) = crate::test_support::new_git_test_app().await;
    let project_id = app.active_project_id();
    let session_id = request_session_creation(
        &mut app,
        CreateSessionRequest {
            inherit_from_session_id: None,
            mode: CreateSessionMode::Draft,
            project_id,
        },
    )
    .await
    .expect("draft session should be created");
    app.services
        .db()
        .sessions()
        .update_session_questions(
            &session_id,
            r#"[{"text":"Current question?","options":[]}]"#,
        )
        .await
        .expect("current questions should persist");
    crate::test_support::set_session_status_for_test(&mut app, &session_id, SessionStatus::Merged);

    // Act
    let answer_error = request_question_answers(
        &mut app,
        session_id.clone(),
        AnswerQuestionsRequest {
            answers: vec![QuestionAnswer {
                answer: "Current answer".to_string(),
                question: "Current question?".to_string(),
            }],
            attachments: Vec::new(),
            graph_question_target: None,
        },
    )
    .await
    .expect_err("a read-only session should reject question answers");
    let session = request_session(&mut app, session_id.clone())
        .await
        .expect("session should load")
        .expect("session should exist");

    // Assert
    assert_eq!(
        answer_error,
        ApiSessionError::Operation(format!(
            "Session `{session_id}` cannot accept question answers in status `Merged`"
        ))
    );
    assert_eq!(session.questions, [QuestionItem::new("Current question?")]);
}

#[tokio::test]
async fn question_answers_report_claim_and_restore_persistence_failures() {
    // Arrange
    for (trigger_sql, expected_error) in [
        (
            "CREATE TRIGGER reject_claim BEFORE UPDATE OF questions ON session WHEN NEW.questions \
             = '' BEGIN SELECT RAISE(ABORT, 'claim rejected'); END",
            "claim rejected",
        ),
        (
            "CREATE TRIGGER reject_restore BEFORE UPDATE OF questions ON session WHEN \
             NEW.questions <> '' BEGIN SELECT RAISE(ABORT, 'restore rejected'); END",
            "failed to restore session questions",
        ),
    ] {
        let (mut app, _temp_dir, pool) = crate::test_support::new_git_test_app_with_pool().await;
        let project_id = app.active_project_id();
        let session_id = request_session_creation(
            &mut app,
            CreateSessionRequest {
                inherit_from_session_id: None,
                mode: CreateSessionMode::Draft,
                project_id,
            },
        )
        .await
        .expect("draft session should be created");
        app.services
            .db()
            .sessions()
            .update_session_questions(
                &session_id,
                r#"[{"text":"Current question?","options":[]}]"#,
            )
            .await
            .expect("current questions should persist");
        crate::test_support::set_session_status_for_test(
            &mut app,
            &session_id,
            SessionStatus::Merged,
        );
        sqlx::query(trigger_sql)
            .execute(&pool)
            .await
            .expect("trigger");

        // Act
        let answer_error = app
            .answer_api_questions(
                &session_id,
                AnswerQuestionsRequest {
                    answers: vec![QuestionAnswer {
                        answer: "Current answer".to_string(),
                        question: "Current question?".to_string(),
                    }],
                    attachments: Vec::new(),
                    graph_question_target: None,
                },
            )
            .await
            .expect_err("question answers should fail");

        // Assert
        assert!(
            matches!(&answer_error, ApiSessionError::Operation(message) if message.contains(expected_error)),
            "{answer_error:?}"
        );
    }
}

#[tokio::test]
async fn sandbox_escape_answers_approve_only_the_commands_their_questions_show() {
    // Arrange
    let (mut app, _temp_dir) = crate::test_support::new_git_test_app().await;
    let session_id = draft_session(&mut app).await;
    let questions = [
        escape_question("podman ps"),
        escape_question("prek run e2e-container"),
        escape_question("rm -rf build"),
        QuestionItem::with_options("Run outside the sandbox?", vec!["yes".to_string()]),
    ];
    let answers = [
        "Run it outside the sandbox",
        "Always run this command outside the sandbox in this session",
        "Keep it in the sandbox",
        "Run it outside the sandbox",
    ];
    persist_questions(&app, &session_id, &questions).await;

    // Act
    let answer_error = app
        .answer_api_questions(&session_id, answer_request(&questions, &answers))
        .await
        .expect_err("a read-only session should reject question answers");
    let escapes = app.services.db().sandbox_escapes();
    let first_turn = escapes
        .take_sandbox_escapes(&session_id)
        .await
        .expect("first turn");
    let second_turn = escapes
        .take_sandbox_escapes(&session_id)
        .await
        .expect("second turn");

    // Assert
    assert!(
        matches!(&answer_error, ApiSessionError::Operation(message) if message.contains("Merged")),
        "{answer_error:?}"
    );
    assert_eq!(
        first_turn,
        BTreeSet::from([
            "podman ps".to_string(),
            "prek run e2e-container".to_string()
        ])
    );
    assert_eq!(
        second_turn,
        BTreeSet::from(["prek run e2e-container".to_string()])
    );
}

#[tokio::test]
async fn sandbox_escape_answers_to_restored_questions_replace_earlier_approvals() {
    // Arrange
    let (mut app, _temp_dir) = crate::test_support::new_git_test_app().await;
    let session_id = draft_session(&mut app).await;
    let questions = [
        escape_question("podman ps"),
        escape_question("prek run e2e-container"),
    ];
    persist_questions(&app, &session_id, &questions).await;
    app.answer_api_questions(
        &session_id,
        answer_request(
            &questions,
            &[
                "Run it outside the sandbox",
                "Always run this command outside the sandbox in this session",
            ],
        ),
    )
    .await
    .expect_err("a read-only session should reject question answers");

    // Act
    let answer_error = app
        .answer_api_questions(
            &session_id,
            answer_request(&questions, &["Keep it in the sandbox", "Not now"]),
        )
        .await
        .expect_err("the restored questions should be rejected again");
    let next_turn = app
        .services
        .db()
        .sandbox_escapes()
        .take_sandbox_escapes(&session_id)
        .await
        .expect("next turn");

    // Assert
    assert!(
        matches!(&answer_error, ApiSessionError::Operation(message) if message.contains("Merged")),
        "{answer_error:?}"
    );
    assert_eq!(next_turn, BTreeSet::new());
}

#[tokio::test]
async fn sandbox_escape_answers_keep_the_questions_when_the_approval_cannot_be_saved() {
    // Arrange
    let (mut app, _temp_dir, pool) = crate::test_support::new_git_test_app_with_pool().await;
    let session_id = draft_session(&mut app).await;
    let questions = [escape_question("podman ps")];
    persist_questions(&app, &session_id, &questions).await;
    sqlx::query(
        "CREATE TRIGGER reject_escape BEFORE INSERT ON session_sandbox_escape BEGIN SELECT \
         RAISE(ABORT, 'approval rejected'); END",
    )
    .execute(&pool)
    .await
    .expect("trigger");

    // Act
    let answer_error = app
        .answer_api_questions(
            &session_id,
            answer_request(&questions, &["Run it outside the sandbox"]),
        )
        .await
        .expect_err("question answers should fail");
    let session = request_session(&mut app, session_id.clone())
        .await
        .expect("session should load")
        .expect("session should exist");

    // Assert
    assert!(
        matches!(&answer_error, ApiSessionError::Operation(message) if message.contains("approval rejected")),
        "{answer_error:?}"
    );
    assert_eq!(session.questions, questions);
}

/// Creates a draft session that rejects question answers once it reads
/// as merged.
async fn draft_session(app: &mut crate::app::App) -> SessionId {
    let project_id = app.active_project_id();
    let session_id = request_session_creation(
        app,
        CreateSessionRequest {
            inherit_from_session_id: None,
            mode: CreateSessionMode::Draft,
            project_id,
        },
    )
    .await
    .expect("draft session should be created");
    crate::test_support::set_session_status_for_test(app, &session_id, SessionStatus::Merged);

    session_id
}

/// Persists `questions` as the session's pending questions.
async fn persist_questions(
    app: &crate::app::App,
    session_id: &SessionId,
    questions: &[QuestionItem],
) {
    app.services
        .db()
        .sessions()
        .update_session_questions(
            session_id,
            &serde_json::to_string(questions).expect("questions should encode"),
        )
        .await
        .expect("questions should persist");
}

/// Returns the question asking to run `command` outside the sandbox.
fn escape_question(command: &str) -> QuestionItem {
    SandboxEscapeRequest::new(command, "needs the host")
        .expect("displayable command")
        .question()
}

/// Returns a request answering each of `questions` with `answers`.
fn answer_request(questions: &[QuestionItem], answers: &[&str]) -> AnswerQuestionsRequest {
    AnswerQuestionsRequest {
        answers: questions
            .iter()
            .zip(answers)
            .map(|(question, answer)| QuestionAnswer {
                answer: (*answer).to_string(),
                question: question.text.clone(),
            })
            .collect(),
        attachments: Vec::new(),
        graph_question_target: None,
    }
}

#[tokio::test]
async fn question_answers_report_session_read_failure() {
    // Arrange
    let (mut app, _temp_dir, pool) = crate::test_support::new_git_test_app_with_pool().await;
    sqlx::query("DROP TABLE session")
        .execute(&pool)
        .await
        .expect("session reads should fail");

    // Act
    let answer_error = app
        .answer_api_questions(
            &SessionId::from("missing-session"),
            AnswerQuestionsRequest {
                answers: Vec::new(),
                attachments: Vec::new(),
                graph_question_target: None,
            },
        )
        .await
        .expect_err("question answers should fail");

    // Assert
    assert!(
        matches!(&answer_error, ApiSessionError::Operation(message) if message.contains("session")),
        "{answer_error:?}"
    );
}

#[test]
fn structured_question_answers_require_current_non_empty_pairs() {
    // Arrange
    let questions = vec![
        QuestionItem::new("Which target?"),
        QuestionItem::new("Run tests?"),
    ];
    let valid_answers = vec![
        QuestionAnswer {
            answer: "main".to_string(),
            question: "Which target?".to_string(),
        },
        QuestionAnswer {
            answer: "yes".to_string(),
            question: "Run tests?".to_string(),
        },
    ];
    let mut stale_answers = valid_answers.clone();
    stale_answers[1].question = "Different question".to_string();
    let mut empty_answers = valid_answers.clone();
    empty_answers[0].answer = " ".to_string();

    // Act
    let valid_result = validate_question_answers(&questions, &valid_answers);
    let no_questions_error =
        validate_question_answers(&[], &[]).expect_err("empty question set should fail");
    let missing_error = validate_question_answers(&questions, &valid_answers[..1])
        .expect_err("missing answer should fail");
    let stale_error = validate_question_answers(&questions, &stale_answers)
        .expect_err("stale answer should fail");
    let empty_error = validate_question_answers(&questions, &empty_answers)
        .expect_err("empty answer should fail");

    // Assert
    assert_eq!(valid_result, Ok(()));
    assert_eq!(
        no_questions_error,
        ApiSessionError::Operation("Session has no questions to answer".to_string())
    );
    assert_eq!(
        missing_error,
        ApiSessionError::Operation("Expected 2 question answers, received 1".to_string())
    );
    assert_eq!(
        stale_error,
        ApiSessionError::Operation("Question answer 2 is stale".to_string())
    );
    assert_eq!(
        empty_error,
        ApiSessionError::Operation("Question answer 1 is empty".to_string())
    );
}

#[test]
fn question_restore_error_preserves_both_failures() {
    // Arrange
    let send_error =
        ApiSessionError::Operation("Session cannot accept question answers".to_string());

    // Act
    let error = question_restore_error(&send_error, &"database unavailable");

    // Assert
    assert_eq!(
        error,
        ApiSessionError::Operation(
            "Session cannot accept question answers; failed to restore session questions: \
             database unavailable"
                .to_string()
        )
    );
}
