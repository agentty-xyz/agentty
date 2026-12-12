//! Codex thread and turn payload construction unit tests.

use std::path::PathBuf;

use ag_contracts::{PermissionMode, ReasoningLevel, SpeedMode};
use ag_protocol::{
    ProtocolRequestProfile, SessionTurnKind, TurnPrompt, TurnPromptAttachment, TurnPromptTextSource,
};
use ag_session::test_support as model_fixture;
use serde_json::Value;

use crate::agent::app_server::codex::lifecycle::{
    CodexTurnStartPayloadInput, build_local_image_input_item, build_thread_resume_payload,
    build_thread_start_payload, build_turn_input_items, build_turn_start_payload,
    push_text_input_item,
};
use crate::agent::app_server::codex::policy;

#[test]
fn build_thread_start_payload_carries_method_id_cwd_and_model() {
    // Arrange
    let folder = PathBuf::from("/tmp/agentty-codex-thread-start");
    let model = model_fixture::CODEX_MODEL.as_str();

    // Act
    let payload = build_thread_start_payload(
        &folder,
        model,
        PermissionMode::AutoEdit,
        ReasoningLevel::High,
        SpeedMode::Fast,
        "thread-start-1",
    );

    // Assert
    assert_eq!(
        payload.get("method").and_then(Value::as_str),
        Some("thread/start")
    );
    assert_eq!(
        payload.get("id").and_then(Value::as_str),
        Some("thread-start-1")
    );
    let params = payload
        .get("params")
        .expect("thread/start params should be present");
    assert_eq!(params.get("model").and_then(Value::as_str), Some(model));
    assert_eq!(
        params.get("serviceTier").and_then(Value::as_str),
        Some("fast")
    );
    assert_eq!(
        params.get("cwd").and_then(Value::as_str),
        Some(folder.to_string_lossy().as_ref())
    );
    assert_eq!(
        params.get("experimentalRawEvents").and_then(Value::as_bool),
        Some(false)
    );
    assert_eq!(
        params
            .get("persistExtendedHistory")
            .and_then(Value::as_bool),
        Some(false)
    );
    assert!(params.get("config").is_some());
    assert_eq!(
        params["developerInstructions"],
        ag_protocol::workspace_instructions(&folder)
    );
    assert!(params.get("baseInstructions").is_none());
}

#[test]
fn build_thread_resume_payload_uses_thread_id_for_resume() {
    // Arrange
    let model = model_fixture::CODEX_MODEL.as_str();

    // Act
    let payload = build_thread_resume_payload(
        std::path::Path::new("workspace"),
        "thread-resume-1",
        "existing-thread",
        model,
        PermissionMode::AutoEdit,
        ReasoningLevel::Medium,
        SpeedMode::default(),
    );

    // Assert
    assert_eq!(
        payload.get("method").and_then(Value::as_str),
        Some("thread/resume")
    );
    assert_eq!(
        payload.get("id").and_then(Value::as_str),
        Some("thread-resume-1")
    );
    let params = payload.get("params").expect("resume params present");
    assert_eq!(
        params["developerInstructions"],
        ag_protocol::workspace_instructions(std::path::Path::new("workspace"))
    );
    assert!(params.get("baseInstructions").is_none());
    assert_eq!(
        params.get("threadId").and_then(Value::as_str),
        Some("existing-thread")
    );
    assert_eq!(params.get("model").and_then(Value::as_str), Some(model));
    assert_eq!(
        params.get("serviceTier").and_then(Value::as_str),
        Some("default")
    );
}

#[test]
fn build_turn_start_payload_uses_full_access_for_auto_edit() {
    // Arrange
    let folder = PathBuf::from("/tmp/agentty-codex-turn-start");

    // Act
    let payload = build_turn_start_payload(&CodexTurnStartPayloadInput {
        folder: &folder,
        model: model_fixture::CODEX_MODEL.as_str(),
        permission_mode: PermissionMode::AutoEdit,
        prompt: "Update the repository instructions".into(),
        protocol_profile: ProtocolRequestProfile::SessionTurn,
        reasoning_level: ReasoningLevel::Medium,
        session_turn_kind: Some(SessionTurnKind::Orchestrator),
        speed_mode: SpeedMode::default(),
        thread_id: "thread-1",
        turn_start_id: "turn-start-1",
    });

    // Assert
    let schema_properties = payload
        .pointer("/params/outputSchema/properties")
        .and_then(Value::as_object)
        .expect("turn/start should carry the turn kind's output schema");
    assert!(schema_properties.contains_key("graph_directives"));
    assert!(!schema_properties.contains_key("review_comment_outcomes"));
    let sandbox_policy = payload
        .pointer("/params/sandboxPolicy")
        .expect("turn/start sandbox policy should be present");
    assert_eq!(
        sandbox_policy,
        &serde_json::json!({
            "type": "dangerFullAccess",
        })
    );
    assert_eq!(
        payload
            .pointer("/params/serviceTier")
            .and_then(Value::as_str),
        Some("default")
    );
}

#[test]
fn read_only_payloads_allow_network_and_deny_writes_and_pre_action_requests() {
    // Arrange
    let folder = PathBuf::from("/tmp/agentty-codex-research");
    let approval_requests = [
        "item/commandExecution/requestApproval",
        "item/fileChange/requestApproval",
    ]
    .map(|method| serde_json::json!({ "id": "approval-1", "method": method }));

    // Act
    let thread_payload = build_thread_start_payload(
        &folder,
        model_fixture::CODEX_MODEL.as_str(),
        PermissionMode::ReadOnly,
        ReasoningLevel::Medium,
        SpeedMode::default(),
        "thread-start-1",
    );
    let turn_payload = build_turn_start_payload(&CodexTurnStartPayloadInput {
        folder: &folder,
        model: model_fixture::CODEX_MODEL.as_str(),
        permission_mode: PermissionMode::ReadOnly,
        prompt: "Inspect the architecture".into(),
        protocol_profile: ProtocolRequestProfile::SessionTurn,
        reasoning_level: ReasoningLevel::Medium,
        session_turn_kind: Some(SessionTurnKind::Chat),
        speed_mode: SpeedMode::default(),
        thread_id: "thread-1",
        turn_start_id: "turn-start-1",
    });
    let approval_responses = approval_requests.map(|request| {
        policy::build_server_request_response(&request, PermissionMode::ReadOnly, &folder)
            .expect("approval response should be generated")
    });

    // Assert
    assert_eq!(
        thread_payload.pointer("/params/sandbox"),
        Some(&Value::String("read-only".to_string()))
    );
    assert_eq!(
        turn_payload.pointer("/params/sandboxPolicy"),
        Some(&serde_json::json!({
            "type": "readOnly",
            "networkAccess": true
        }))
    );
    assert_eq!(
        turn_payload.pointer("/params/approvalPolicy"),
        Some(&Value::String("never".to_string()))
    );
    for response in approval_responses {
        assert_eq!(
            response.pointer("/result/decision"),
            Some(&Value::String("reject".to_string()))
        );
    }
}

#[test]
fn offline_payloads_disable_web_search_and_network_and_stay_read_only() {
    // Arrange
    let folder = PathBuf::from("/tmp/agentty-codex-offline");
    let modes = [PermissionMode::ReadOnly, PermissionMode::ReadOnlyOffline];

    // Act
    let payloads = modes.map(|permission_mode| {
        let thread_payload = build_thread_start_payload(
            &folder,
            model_fixture::CODEX_MODEL.as_str(),
            permission_mode,
            ReasoningLevel::Medium,
            SpeedMode::default(),
            "thread-start-1",
        );
        // An automatic turn resumes the session's thread.
        let resume_payload = build_thread_resume_payload(
            &folder,
            "thread-resume-1",
            "thread-1",
            model_fixture::CODEX_MODEL.as_str(),
            permission_mode,
            ReasoningLevel::Medium,
            SpeedMode::default(),
        );
        let turn_payload = build_turn_start_payload(&CodexTurnStartPayloadInput {
            folder: &folder,
            model: model_fixture::CODEX_MODEL.as_str(),
            permission_mode,
            prompt: "Direct the graphs".into(),
            protocol_profile: ProtocolRequestProfile::SessionTurn,
            reasoning_level: ReasoningLevel::Medium,
            session_turn_kind: Some(SessionTurnKind::Orchestrator),
            speed_mode: SpeedMode::default(),
            thread_id: "thread-1",
            turn_start_id: "turn-start-1",
        });

        (
            thread_payload.pointer("/params/sandbox").cloned(),
            thread_payload.pointer("/params/config/web_search").cloned(),
            resume_payload.pointer("/params/sandbox").cloned(),
            resume_payload.pointer("/params/config/web_search").cloned(),
            turn_payload.pointer("/params/sandboxPolicy").cloned(),
        )
    });

    // Assert
    assert_eq!(
        payloads,
        [
            (
                Some(serde_json::json!("read-only")),
                Some(serde_json::json!("live")),
                Some(serde_json::json!("read-only")),
                Some(serde_json::json!("live")),
                Some(serde_json::json!({"type": "readOnly", "networkAccess": true})),
            ),
            (
                Some(serde_json::json!("read-only")),
                Some(serde_json::json!("disabled")),
                Some(serde_json::json!("read-only")),
                Some(serde_json::json!("disabled")),
                Some(serde_json::json!({"type": "readOnly", "networkAccess": false})),
            ),
        ]
    );
}

#[test]
fn build_turn_input_items_emits_single_text_item_when_no_attachments_present() {
    // Arrange
    let prompt = TurnPrompt::from_text("Hello, agent.".to_string());

    // Act
    let items = build_turn_input_items(&prompt);

    // Assert
    assert_eq!(items.len(), 1);
    assert_eq!(items[0].get("type").and_then(Value::as_str), Some("text"));
    assert_eq!(
        items[0].get("text").and_then(Value::as_str),
        Some("Hello, agent.")
    );
    assert!(
        items[0]
            .get("text_elements")
            .and_then(Value::as_array)
            .is_some_and(Vec::is_empty)
    );
}

#[test]
fn build_turn_input_items_interleaves_text_and_local_image_items_in_placeholder_order() {
    // Arrange
    let attachment_path = PathBuf::from("/tmp/agentty-codex-test/sample.png");
    let prompt = TurnPrompt {
        attachments: vec![TurnPromptAttachment {
            placeholder: "[Image #1]".to_string(),
            local_image_path: attachment_path.clone(),
        }],
        text: "Describe [Image #1] please".to_string(),
        text_source: TurnPromptTextSource::UserPrompt,
    };

    // Act
    let items = build_turn_input_items(&prompt);

    // Assert
    assert_eq!(items.len(), 3);
    assert_eq!(items[0].get("type").and_then(Value::as_str), Some("text"));
    assert_eq!(
        items[0].get("text").and_then(Value::as_str),
        Some("Describe ")
    );
    assert_eq!(
        items[1].get("type").and_then(Value::as_str),
        Some("localImage")
    );
    assert_eq!(
        items[1].get("path").and_then(Value::as_str),
        Some(attachment_path.to_string_lossy().as_ref())
    );
    assert_eq!(items[2].get("type").and_then(Value::as_str), Some("text"));
    assert_eq!(
        items[2].get("text").and_then(Value::as_str),
        Some(" please")
    );
}

#[test]
fn push_text_input_item_skips_empty_fragments() {
    // Arrange
    let mut input_items = Vec::new();

    // Act
    push_text_input_item(&mut input_items, "");
    push_text_input_item(&mut input_items, "Compare");

    // Assert
    assert_eq!(
        input_items,
        vec![serde_json::json!({"type": "text", "text": "Compare", "text_elements": []})]
    );
}

#[test]
fn build_local_image_input_item_serializes_local_image_type_and_path() {
    // Arrange
    let path = PathBuf::from("/tmp/agentty-codex-test/picture.png");

    // Act
    let item = build_local_image_input_item(&path);

    // Assert
    assert_eq!(item.get("type").and_then(Value::as_str), Some("localImage"));
    assert_eq!(
        item.get("path").and_then(Value::as_str),
        Some(path.to_string_lossy().as_ref())
    );
}
