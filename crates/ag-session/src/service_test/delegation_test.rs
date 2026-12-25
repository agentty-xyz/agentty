//! Session service delegation tests for backend reads and mutating operations.

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};

use ag_protocol::TurnPrompt;
use async_trait::async_trait;

use super::support::{FakeBackend, FakeBackendState, session_fixture};
use crate::error::SessionError;
use crate::model::{Session, SessionId};
use crate::service::{
    AnswerQuestionsRequest, CreateSessionMode, CreateSessionRequest, DurableMessageRequest,
    DurableMessageVisibility, QuestionAnswer, SessionBackend, SessionService,
    SessionSettingsChange,
};
use crate::{GenerateGraphProposalRequest, ReasoningLevel};

#[tokio::test]
async fn service_delegates_create_and_get() {
    // Arrange
    let expected_session = session_fixture();
    let backend = Arc::new(FakeBackend::from_state(FakeBackendState {
        create_results: VecDeque::from([Ok(SessionId::from("session-1"))]),
        get_result: Some(Ok(Some(expected_session.clone()))),
        ..FakeBackendState::default()
    }));
    let service = SessionService::new(backend.clone());

    // Act
    let session_id = service
        .create_session(CreateSessionRequest {
            inherit_from_session_id: None,
            mode: CreateSessionMode::Regular,
            project_id: 7,
        })
        .await
        .expect("session should be created");
    let loaded_session = service
        .get_session(&session_id)
        .await
        .expect("session should load");

    // Assert
    assert_eq!(loaded_session, Some(expected_session));
    assert_eq!(backend.calls(), ["create:Regular"]);
}

#[tokio::test]
async fn service_delegates_mutating_operations_through_clones() {
    // Arrange
    let backend = Arc::new(FakeBackend::from_state(FakeBackendState {
        unit_results: VecDeque::from([Ok(()), Ok(()), Ok(()), Ok(()), Ok(())]),
        ..FakeBackendState::default()
    }));
    let session_id = SessionId::from("session-1");
    let service = SessionService::new(backend.clone());
    let cloned_service = service.clone();
    let answers = AnswerQuestionsRequest {
        answers: vec![QuestionAnswer {
            answer: "main".to_string(),
            question: "Which branch?".to_string(),
        }],
        attachments: Vec::new(),
        graph_question_target: None,
    };

    // Act
    service
        .send_message(&session_id, "continue")
        .await
        .expect("message should be sent");
    service
        .submit_durable_message(
            &session_id,
            DurableMessageRequest {
                message: "roll up".to_string(),
                operation_id: "rollup-7".to_string(),
                visibility: DurableMessageVisibility::Hidden,
            },
        )
        .await
        .expect("coordinator message should be submitted");
    cloned_service
        .answer_questions(&session_id, answers)
        .await
        .expect("questions should be answered");
    service
        .cancel_session(&session_id)
        .await
        .expect("cancel should be requested");
    cloned_service
        .merge_session(&session_id)
        .await
        .expect("merge should be requested");

    // Assert
    assert_eq!(
        backend.calls(),
        [
            "send:session-1:continue",
            "submit-coordinator:session-1:rollup-7:roll up",
            "answer:session-1:1",
            "cancel:session-1",
            "merge:session-1",
        ]
    );
}

#[tokio::test]
async fn existing_hosts_report_unsupported_session_listing() {
    // Arrange
    let service = SessionService::new(Arc::new(FakeBackend::default()));

    // Act
    let listed = service.list_sessions().await;

    // Assert
    assert_eq!(
        listed,
        Err(SessionError::Operation(
            "Host does not support session listing".to_string()
        ))
    );
}

#[tokio::test]
async fn existing_hosts_report_unsupported_session_diffs() {
    // Arrange
    let service = SessionService::new(Arc::new(FakeBackend::default()));

    // Act
    let diff = service
        .get_session_diff(&SessionId::from("session-1"))
        .await;

    // Assert
    assert_eq!(
        diff,
        Err(SessionError::Operation(
            "Host does not serve session diffs".to_string()
        ))
    );
}

#[tokio::test]
async fn existing_hosts_report_unsupported_settings_changes() {
    // Arrange
    let backend = Arc::new(FakeBackend::default());
    let service = SessionService::new(backend.clone());

    // Act
    let changed = service
        .update_session_settings(
            &SessionId::from("session-1"),
            SessionSettingsChange::default(),
        )
        .await;

    // Assert
    assert_eq!(
        changed,
        Err(SessionError::Operation(
            "Host does not support changing session settings".to_string()
        ))
    );
    assert_eq!(backend.calls(), Vec::<String>::new());
}

#[tokio::test]
async fn service_delegates_settings_changes_to_supporting_hosts() {
    // Arrange
    let backend = Arc::new(OptionalBackend::default());
    let service = SessionService::new(backend.clone());
    let change = SessionSettingsChange {
        reasoning_level: Some(ReasoningLevel::Low),
        ..SessionSettingsChange::default()
    };

    // Act
    let changed = service
        .update_session_settings(&SessionId::from("session-1"), change)
        .await;

    // Assert
    assert_eq!(changed, Ok(()));
    assert_eq!(
        backend
            .settings_changes
            .lock()
            .expect("settings changes")
            .as_slice(),
        [(SessionId::from("session-1"), change)]
    );
}

/// Host that serves the optional operations and records each call.
#[derive(Default)]
struct OptionalBackend {
    /// Graph proposals asked for, in order.
    generations: Mutex<Vec<GenerateGraphProposalRequest>>,
    inner: FakeBackend,
    settings_changes: Mutex<Vec<(SessionId, SessionSettingsChange)>>,
}

#[async_trait]
impl SessionBackend for OptionalBackend {
    async fn generate_graph_proposal(
        &self,
        request: GenerateGraphProposalRequest,
    ) -> Result<(), SessionError> {
        self.generations.lock().expect("generations").push(request);

        Ok(())
    }

    async fn update_session_settings(
        &self,
        session_id: &SessionId,
        change: SessionSettingsChange,
    ) -> Result<(), SessionError> {
        self.settings_changes
            .lock()
            .expect("settings changes")
            .push((session_id.clone(), change));

        Ok(())
    }

    async fn create_session(
        &self,
        request: CreateSessionRequest,
    ) -> Result<SessionId, SessionError> {
        self.inner.create_session(request).await
    }

    async fn get_session(&self, session_id: &SessionId) -> Result<Option<Session>, SessionError> {
        self.inner.get_session(session_id).await
    }

    async fn send_message(
        &self,
        session_id: &SessionId,
        message: String,
    ) -> Result<(), SessionError> {
        self.inner.send_message(session_id, message).await
    }

    async fn submit_durable_message(
        &self,
        session_id: &SessionId,
        request: DurableMessageRequest,
    ) -> Result<(), SessionError> {
        self.inner.submit_durable_message(session_id, request).await
    }

    async fn answer_questions(
        &self,
        session_id: &SessionId,
        request: AnswerQuestionsRequest,
    ) -> Result<(), SessionError> {
        self.inner.answer_questions(session_id, request).await
    }

    async fn cancel_session(&self, session_id: &SessionId) -> Result<(), SessionError> {
        self.inner.cancel_session(session_id).await
    }

    async fn merge_session(&self, session_id: &SessionId) -> Result<(), SessionError> {
        self.inner.merge_session(session_id).await
    }
}

#[tokio::test]
async fn existing_hosts_report_unsupported_host_context() {
    // Arrange
    let service = SessionService::new(Arc::new(FakeBackend::default()));

    // Act
    let host = service.host_context().await;

    // Assert
    assert_eq!(
        host,
        Err(SessionError::Operation(
            "Host does not describe its project".to_string()
        ))
    );
}

#[tokio::test]
async fn service_delegates_graph_proposal_generation_to_supporting_hosts() {
    // Arrange
    let backend = Arc::new(OptionalBackend::default());
    let service = SessionService::new(backend.clone());
    let request = GenerateGraphProposalRequest::from_text(
        "proposal-1".to_string(),
        SessionId::from("session-1"),
        "Split the parser".to_string(),
    );

    // Act
    service
        .generate_graph_proposal(request)
        .await
        .expect("generation should reach the host");

    // Assert
    assert_eq!(
        backend.generations.lock().expect("generations").as_slice(),
        [GenerateGraphProposalRequest {
            id: "proposal-1".to_string(),
            request: TurnPrompt::from_text("Split the parser".to_string()),
            session_id: SessionId::from("session-1"),
        }]
    );
}
