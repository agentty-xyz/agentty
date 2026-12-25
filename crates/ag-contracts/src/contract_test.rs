//! Agent contract tests covering profile prompts, turn continuations,
//! conversation-id normalization, and request-kind protocol profiles.

use ag_protocol::{ProtocolRequestProfile, TurnPrompt};
use tokio::sync::mpsc;

use crate::contract::{
    AgentChannel, AgentDefinitionPrompt, AgentDefinitionPromptUpdate, AgentError, AgentFuture,
    AgentRequestKind, BaseCommit, Delegation, HostCacheSharing, SessionRef, StartSessionRequest,
    TaskContext, TaskContextDependency, TaskContextHumanInput, TaskContextLink, TurnContinuation,
    TurnEvent, TurnRequest, TurnResult, normalize_instruction_conversation_id,
};

#[test]
fn test_host_cache_sharing_defaults_to_per_session_caches() {
    // Arrange, Act, Assert
    assert_eq!(HostCacheSharing::default(), HostCacheSharing::PerSession);
    assert_eq!(
        HostCacheSharing::from_enabled(false),
        HostCacheSharing::PerSession
    );
    assert_eq!(
        HostCacheSharing::from_enabled(true),
        HostCacheSharing::Shared
    );
    assert!(!HostCacheSharing::PerSession.is_shared());
    assert!(HostCacheSharing::Shared.is_shared());
}

#[test]
fn test_delegation_is_off_by_default_and_names_its_model_only_when_on() {
    // Arrange
    let same_model = Delegation::On { model: None };
    let named = Delegation::On {
        model: Some("claude-haiku-5-5".to_string()),
    };

    // Act, Assert
    assert_eq!(Delegation::default(), Delegation::Off);
    assert!(!Delegation::Off.is_on());
    assert_eq!(Delegation::Off.model(), None);
    assert!(same_model.is_on());
    assert_eq!(same_model.model(), None);
    assert!(named.is_on());
    assert_eq!(named.model(), Some("claude-haiku-5-5"));
}

#[test]
fn test_agent_profile_prompt_tracks_active_change_and_clear_state() {
    // Arrange / Act
    let changed = AgentDefinitionPrompt::active("Review carefully.".to_string(), true);
    let unchanged = AgentDefinitionPrompt::active("Review carefully.".to_string(), false);
    let cleared = AgentDefinitionPrompt::cleared(true);
    let empty = AgentDefinitionPrompt::cleared(false);

    // Assert
    assert_eq!(changed.current(), Some("Review carefully."));
    assert_eq!(
        changed.update(),
        &AgentDefinitionPromptUpdate::Set("Review carefully.".to_string())
    );
    assert_eq!(unchanged.update(), &AgentDefinitionPromptUpdate::Unchanged);
    assert_eq!(cleared.current(), None);
    assert_eq!(cleared.update(), &AgentDefinitionPromptUpdate::Clear);
    assert_eq!(empty.update(), &AgentDefinitionPromptUpdate::Unchanged);
}

#[test]
fn test_base_commit_keeps_the_object_id_it_was_given() {
    // Arrange
    let oid = "0123456789abcdef0123456789abcdef01234567";

    // Act
    let base = BaseCommit::new(oid);

    // Assert
    assert_eq!(base.oid(), oid);
    assert_eq!(base, BaseCommit::new(oid.to_string()));
}

#[test]
fn test_turn_continuation_fresh_has_no_context() {
    // Arrange / Act
    let continuation = TurnContinuation::fresh();
    let parts = continuation.clone().into_parts();

    // Assert
    assert_eq!(continuation.replay_transcript(), None);
    assert_eq!(continuation.provider_conversation_id(), None);
    assert_eq!(continuation.persisted_instruction_conversation_id(), None);
    assert_eq!(continuation.usage_checkpoint(), None);
    assert!(parts.live_transcript.is_none());
    assert_eq!(parts.persisted_instruction_conversation_id, None);
    assert_eq!(parts.provider_conversation_id, None);
    assert_eq!(parts.replay_transcript, None);
}

#[test]
fn test_normalize_instruction_conversation_id_trims_and_drops_blank_ids() {
    // Arrange
    let cases = [
        (None, None),
        (Some("  "), None),
        (Some(" thread-1 "), Some("thread-1".to_string())),
    ];

    for (provider_conversation_id, expected) in cases {
        // Act
        let normalized = normalize_instruction_conversation_id(provider_conversation_id);

        // Assert
        assert_eq!(normalized, expected);
    }
}

#[test]
fn turn_continuation_carries_the_usage_checkpoint() {
    // Arrange
    let continuation = TurnContinuation::replaying("prior turn".to_string());

    // Act
    let continuation = continuation.with_usage_checkpoint(Some("{}".to_string()));

    // Assert
    assert_eq!(continuation.usage_checkpoint(), Some("{}"));
    assert_eq!(continuation.replay_transcript(), Some("prior turn"));
}

#[test]
fn turn_continuation_carries_the_host_request_id_only_when_one_is_assigned() {
    // Arrange
    let fresh = TurnContinuation::fresh();
    let provider = TurnContinuation::provider(None, None, Some("thread".to_string()), None);

    // Act
    let identified = provider
        .clone()
        .with_host_request_id(Some("operation:0".to_string()));

    // Assert
    assert_eq!(fresh.host_request_id(), None);
    assert_eq!(provider.host_request_id(), None);
    assert_eq!(identified.host_request_id(), Some("operation:0"));
    assert_eq!(identified.provider_conversation_id(), Some("thread"));
}

#[test]
fn test_turn_continuation_replaying_exposes_transcript_only() {
    // Arrange
    let continuation = TurnContinuation::replaying("prior turn".to_string());

    // Act
    let parts = continuation.clone().into_parts();

    // Assert
    assert_eq!(continuation.replay_transcript(), Some("prior turn"));
    assert_eq!(continuation.provider_conversation_id(), None);
    assert!(parts.live_transcript.is_none());
    assert_eq!(parts.persisted_instruction_conversation_id, None);
    assert_eq!(parts.provider_conversation_id, None);
    assert_eq!(parts.replay_transcript.as_deref(), Some("prior turn"));
}

#[test]
fn test_turn_continuation_provider_exposes_persisted_context() {
    // Arrange / Act
    let continuation = TurnContinuation::provider(
        None,
        Some("instruction-1".to_string()),
        Some("thread-1".to_string()),
        Some("prior turn".to_string()),
    );
    let parts = continuation.clone().into_parts();

    // Assert
    assert_eq!(continuation.replay_transcript(), Some("prior turn"));
    assert_eq!(continuation.provider_conversation_id(), Some("thread-1"));
    assert_eq!(
        continuation.persisted_instruction_conversation_id(),
        Some("instruction-1")
    );
    assert!(parts.live_transcript.is_none());
    assert_eq!(
        parts.persisted_instruction_conversation_id.as_deref(),
        Some("instruction-1")
    );
    assert_eq!(parts.provider_conversation_id.as_deref(), Some("thread-1"));
    assert_eq!(parts.replay_transcript.as_deref(), Some("prior turn"));
}

#[test]
/// Ensures session request kinds derive the session-turn protocol
/// profile.
fn test_agent_request_kind_session_variants_use_session_protocol_profile() {
    // Arrange
    let start = AgentRequestKind::SessionStart;
    let resume = AgentRequestKind::SessionResume;

    // Act
    let start_profile = start.protocol_profile();
    let resume_profile = resume.protocol_profile();

    // Assert
    assert_eq!(start_profile, ProtocolRequestProfile::SessionTurn);
    assert_eq!(resume_profile, ProtocolRequestProfile::SessionTurn);
}

#[test]
/// Ensures utility prompts derive the utility protocol profile.
fn test_agent_request_kind_utility_prompt_uses_utility_protocol_profile() {
    // Arrange
    let request_kind = AgentRequestKind::UtilityPrompt;

    // Act
    let protocol_profile = request_kind.protocol_profile();

    // Assert
    assert_eq!(protocol_profile, ProtocolRequestProfile::UtilityPrompt);
}

#[test]
fn focused_review_request_uses_focused_review_protocol_profile() {
    // Arrange
    let request_kind = AgentRequestKind::FocusedReview;

    // Act
    let protocol_profile = request_kind.protocol_profile();

    // Assert
    assert_eq!(protocol_profile, ProtocolRequestProfile::FocusedReview);
}

#[test]
/// Ensures account-read requests are non-session utility requests.
fn test_agent_request_kind_account_read_uses_utility_protocol_profile() {
    // Arrange
    let request_kind = AgentRequestKind::AccountRead;

    // Act
    let protocol_profile = request_kind.protocol_profile();

    // Assert
    assert_eq!(protocol_profile, ProtocolRequestProfile::UtilityPrompt);
}

#[test]
fn text_generation_uses_the_utility_profile_without_the_workspace() {
    // Arrange
    let text_generation = AgentRequestKind::TextGeneration;
    let utility_prompt = AgentRequestKind::UtilityPrompt;

    // Act / Assert
    assert_eq!(
        text_generation.protocol_profile(),
        ProtocolRequestProfile::UtilityPrompt
    );
    assert!(!text_generation.uses_workspace());
    assert!(utility_prompt.uses_workspace());
    assert!(!text_generation.is_resume());
}

#[test]
fn metadata_requests_select_the_direct_wire_profile() {
    // Arrange
    let kind = AgentRequestKind::ReviewMetadata;

    // Act / Assert
    assert_eq!(
        kind.protocol_profile(),
        ProtocolRequestProfile::ReviewMetadata
    );
    assert!(!kind.is_resume());
}

/// Channel relying on every default [`AgentChannel`] behavior.
struct DefaultSteeringChannel;

impl AgentChannel for DefaultSteeringChannel {
    fn start_session(
        &self,
        req: StartSessionRequest,
    ) -> AgentFuture<Result<SessionRef, AgentError>> {
        Box::pin(async move {
            Ok(SessionRef {
                session_id: req.session_id,
            })
        })
    }

    fn run_turn(
        &self,
        _session_id: String,
        _req: TurnRequest,
        _events: mpsc::UnboundedSender<TurnEvent>,
    ) -> AgentFuture<Result<TurnResult, AgentError>> {
        Box::pin(async { Err(AgentError::Runtime("unused".to_string())) })
    }

    fn shutdown_session(&self, _session_id: String) -> AgentFuture<Result<(), AgentError>> {
        Box::pin(async { Ok(()) })
    }
}

#[tokio::test]
async fn channels_without_steering_reject_mid_turn_prompts() {
    // Arrange
    let channel = DefaultSteeringChannel;

    // Act
    let result = channel
        .steer_turn("session-1".to_string(), TurnPrompt::from("also run tests"))
        .await;

    // Assert
    assert!(matches!(
        result,
        Err(AgentError::Runtime(message))
            if message == "This agent cannot receive messages during a turn"
    ));
}

#[test]
fn task_context_is_empty_only_when_every_field_is_empty() {
    // Arrange
    let empty = TaskContext {
        acceptance_criteria: Vec::new(),
        brief: "   \n ".to_string(),
        depends_on: Vec::new(),
        human_input: None,
        links: Vec::new(),
        number: Some(12),
    };
    let with_brief = TaskContext {
        brief: "Details".to_string(),
        ..empty.clone()
    };
    let with_criteria = TaskContext {
        acceptance_criteria: vec!["Done".to_string()],
        ..empty.clone()
    };
    let with_dep = TaskContext {
        depends_on: vec![TaskContextDependency {
            number: 1,
            state: "done".to_string(),
            title: "Prior".to_string(),
        }],
        ..empty.clone()
    };
    let with_link = TaskContext {
        links: vec![TaskContextLink {
            label: None,
            target: "https://example.com".to_string(),
        }],
        ..empty.clone()
    };
    let with_input = TaskContext {
        human_input: Some(TaskContextHumanInput {
            recorded_at_ms: 1,
            recorded_by: "octocat".to_string(),
            text: "Approved".to_string(),
        }),
        ..empty.clone()
    };

    // Act & Assert
    assert!(empty.is_empty());
    assert!(!with_brief.is_empty());
    assert!(!with_criteria.is_empty());
    assert!(!with_dep.is_empty());
    assert!(!with_link.is_empty());
    assert!(!with_input.is_empty());
}
