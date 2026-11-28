//! Admission decorator tests: forwarding the session store contract, host
//! recovery, and command ownership.

use std::sync::{Arc, Mutex};

use super::fixture::AcquiredTurnFixture as _;
use crate::TurnInput;
use crate::bash::CommandIntent;
use crate::model_profile_fixture::unbounded_model_profile;
use crate::recovery::{HostRequest, HostTurnAcquisition, HostTurnStatus};
use crate::reservation::{AdmittedStore, admit};
use crate::store::{AcquiredTurn, ModelSwitch, NewSession, SessionStore};
use crate::store_fixture::{lifecycle, options, schema, stores};

#[tokio::test]
async fn admission_decorator_forwards_the_complete_store_contract() {
    // Arrange
    for store in stores().await {
        let admission = admit(store.identity(), "session").expect("admission");
        let decorated: Arc<dyn SessionStore> = Arc::new(AdmittedStore {
            admission: Mutex::new(Some(Arc::new(admission))),
            lease: Mutex::new(None),
            settlement: None,
            store,
        });

        // Act / Assert
        lifecycle(Arc::clone(&decorated)).await;
        decorated
            .switch_model(
                "session",
                &ModelSwitch::new(
                    crate::recovery::ExecutionIdentity::new("next", "1").expect("identity"),
                    None,
                    crate::model::ModelCapabilities {
                        image_input: false,
                        profile: unbounded_model_profile(),
                        tool_calls: true,
                    },
                    0,
                ),
            )
            .await
            .expect("switch through decorator");
        let checkpoint = crate::store::SessionCheckpoint::new(
            0,
            1,
            None,
            None,
            serde_json::json!({"context": "c", "decisions": [], "state": "s"}),
        )
        .expect("checkpoint");
        decorated
            .publish_checkpoint("session", &checkpoint)
            .await
            .expect("publish through decorator");
        let loaded = decorated.load_session("session").await.expect("load");
        let source = decorated
            .load_compaction_source("session", loaded.max_history_bytes)
            .await
            .expect("source through decorator");
        let backoff = crate::compaction::CompactionBackoff::default().after_failure(1);
        decorated
            .record_compaction_backoff("session", backoff)
            .await
            .expect("backoff through decorator");
        assert_eq!(loaded.checkpoint, Some(checkpoint.clone()));
        assert_eq!(source.checkpoint, Some(checkpoint));
        assert_eq!(
            decorated
                .load_session("session")
                .await
                .expect("load")
                .compaction_backoff,
            backoff
        );
    }
}

#[tokio::test]
async fn admission_decorator_forwards_host_recovery() {
    // Arrange
    for store in stores().await {
        let admission = admit(store.identity(), "session").expect("admission");
        let decorated: Arc<dyn SessionStore> = Arc::new(AdmittedStore {
            admission: Mutex::new(Some(Arc::new(admission))),
            lease: Mutex::new(None),
            settlement: None,
            store,
        });
        decorated
            .create_session(&NewSession::new("session", schema()), None, 1024)
            .await
            .expect("session");
        let request =
            HostRequest::from_configuration("id".into(), serde_json::json!({})).expect("request");

        // Act
        let turn = AcquiredTurn::begin_request(
            Arc::clone(&decorated),
            "session",
            &TurnInput::from("prompt"),
            &options(),
            &request,
            0,
        )
        .await
        .expect("turn");
        let record = decorated
            .load_request("session", "id")
            .await
            .expect("lookup")
            .expect("record");

        // Assert
        assert!(matches!(turn, HostTurnAcquisition::Acquired(_)));
        assert!(matches!(record.status, HostTurnStatus::InProgress));
        assert_eq!(record.request, request);
    }
}

#[tokio::test]
async fn admission_decorator_preserves_command_owner_and_unknown_outcome() {
    // Arrange
    for store in stores().await.into_iter().skip(1) {
        let guard = admit(store.identity(), "commands").expect("admission");
        let decorated: Arc<dyn SessionStore> = Arc::new(AdmittedStore {
            admission: Mutex::new(Some(Arc::new(guard))),
            lease: Mutex::new(None),
            settlement: None,
            store: Arc::clone(&store),
        });
        decorated
            .create_session(&NewSession::new("commands", schema()), None, 1024)
            .await
            .expect("session");
        let mut turn = AcquiredTurn::begin(
            Arc::clone(&decorated),
            "commands",
            &TurnInput::from("run"),
            &options(),
            0,
        )
        .await
        .expect("turn");
        let intent = CommandIntent {
            call_id: "call".into(),
            command: "effect".into(),
            policy: serde_json::json!({}),
            workspace: "/workspace".into(),
        };
        let id = decorated
            .command_intent(turn.owner(), &intent)
            .await
            .expect("intent");

        // Act
        decorated.interrupt(turn.owner()).await.expect("interrupt");
        decorated
            .reconcile_command(turn.owner(), id)
            .await
            .expect("reconcile");
        turn.guard.disarm();
        let records = decorated.load_commands("commands").await.expect("records");

        // Assert
        assert_eq!(
            records,
            store
                .load_commands("commands")
                .await
                .expect("underlying records")
        );
        assert_eq!(records[0].intent, intent);
        assert_eq!(records[0].owner(), turn.owner());
        assert!(records[0].outcome.is_none());
        assert!(records[0].reconciled);
    }
}
