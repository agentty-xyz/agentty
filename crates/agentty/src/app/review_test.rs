//! Review state unit tests covering progress text, agent labels, review cache
//! hydration, pruning, and update application.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use ag_contracts::OneShotSubmission;
use ag_contracts::test_support::token_usage;
use ag_protocol::AgentResponse;
use ag_session::test_support as model_fixture;
use tokio::sync::mpsc;

use super::{
    FocusedReviewPersistence, FocusedReviewPersistenceRetry, ReviewAgent, ReviewCacheEntry,
    ReviewProgress, ReviewUpdate, apply_review_updates, diff_content_hash,
    hydrate_review_transient, hydrate_review_transients, normalize_review_agent,
    prune_review_cache, review_agent_kind_label, review_cache_from_rows, review_loading_message,
    review_progress_message, review_reasoning_label, review_view_text, session_review_agent,
    shown_focused_review, shown_focused_review_id, start_review_assist, text_hash,
};
use crate::app::AppEvent;
use crate::app::service::{AppServiceDeps, AppServices};
use crate::app::session_state::SessionState;
use crate::app::test_support::persisting_run_worker;
use crate::domain::agent::{
    AgentCliInfo, AgentKind, AgentModel, AgentSelection, ReasoningLevel, SpeedMode,
};
use crate::domain::review::FocusedReviewStatus;
use crate::domain::selection::SelectionState;
use crate::domain::session::{SessionId, Status};
use crate::domain::transient_message::{
    TransientMessage, TransientMessageAnchor, TransientMessageBody, TransientMessageLifecycle,
    TransientMessageSlot,
};
use crate::infra::clock::RealClock;
use crate::infra::db::{AppRepositories, SessionFocusedReviewRow};
use crate::test_support::{SessionFixtureBuilder, session_usage_by_purpose};

/// Builds empty session state for review reducer tests that only need mode
/// field updates.
fn empty_session_state() -> SessionState {
    SessionState::new(
        HashMap::new(),
        1,
        Vec::new(),
        SelectionState::default(),
        Arc::new(RealClock),
        0,
        0,
    )
}

/// Builds a normal-speed review profile for hydration tests whose status
/// text is not under test.
fn test_review_agent() -> ReviewAgent {
    (
        model_fixture::codex_selection(),
        ReasoningLevel::High,
        SpeedMode::Normal,
    )
}

#[test]
fn progress_formats_each_phase_and_survives_transient_hydration() {
    // Arrange
    let id = SessionId::from("progress");
    let mut cache = loading_review_cache(&id, 42);
    let mut state = session_state_with_stale_review(&id);

    // Act / Assert
    for (progress, expected) in [
        (None, "Reviewing changes"),
        (
            Some(ReviewProgress::SummarizingHistory),
            "Summarizing session history",
        ),
        (
            Some(ReviewProgress::Batches {
                completed: 3,
                total: 8,
            }),
            "3/8 batches complete",
        ),
        (
            Some(ReviewProgress::CrossFile),
            "Checking cross-file interactions",
        ),
        (
            Some(ReviewProgress::Reducing),
            "Consolidating review findings",
        ),
    ] {
        let text = review_progress_message(test_review_agent(), progress);
        assert!(text.contains(expected));
        if let Some(ReviewCacheEntry::Loading {
            progress: current, ..
        }) = cache.get_mut(&id)
        {
            *current = progress;
        }
        hydrate_review_transients(&cache, &mut state);
        let session = state
            .sessions()
            .iter()
            .find(|session| session.id == id)
            .expect("session");
        assert_eq!(
            session
                .transient_messages
                .get(TransientMessageSlot::Review)
                .expect("review progress")
                .body
                .text(),
            text
        );
    }
}

/// Builds a single loading review cache entry for one session.
fn loading_review_cache(
    session_id: &SessionId,
    diff_hash: u64,
) -> HashMap<SessionId, ReviewCacheEntry> {
    HashMap::from([(
        session_id.clone(),
        ReviewCacheEntry::Loading {
            request_id: uuid::Uuid::nil(),
            progress: None,
            diff_hash,
            review_agent: test_review_agent(),
        },
    )])
}

#[test]
fn loading_review_hydration_restores_status_after_sync_without_interrupting_workflows() {
    // Arrange / Act / Assert
    for hydrate_all in [false, true] {
        for (status, expected_status) in [
            (Status::Review, Status::AgentReview),
            (Status::AgentReview, Status::AgentReview),
            (Status::Rebasing, Status::Rebasing),
            (Status::Question, Status::Question),
            (Status::InProgress, Status::InProgress),
            (Status::Done, Status::Done),
        ] {
            // Arrange
            let session_id = SessionId::from("session-id");
            let cache = loading_review_cache(&session_id, 42);
            let mut state = session_state_with_stale_review(&session_id);
            state.sessions_mut()[0].status = status;

            // Act
            if hydrate_all {
                hydrate_review_transients(&cache, &mut state);
            } else {
                hydrate_review_transient(&cache, &mut state, &session_id);
            }

            // Assert
            let session = &state.sessions()[0];
            assert_eq!(session.status, expected_status);
            assert_eq!(
                matches!(
                    session.transient_messages.get(TransientMessageSlot::Review),
                    Some(TransientMessage {
                        body: TransientMessageBody::Loading(_),
                        ..
                    })
                ),
                matches!(
                    expected_status,
                    Status::AgentReview | Status::Rebasing | Status::Question
                )
            );
            assert_eq!(
                cache
                    .get(&session_id)
                    .and_then(ReviewCacheEntry::request_id),
                Some(uuid::Uuid::nil())
            );
        }
    }
}

/// Builds a single successful review update for one session.
fn successful_review_update(
    session_id: &SessionId,
    diff_hash: u64,
    review_text: &str,
) -> Vec<(SessionId, ReviewUpdate)> {
    vec![(
        session_id.clone(),
        ReviewUpdate {
            request_id: uuid::Uuid::nil(),
            diff_hash,
            result: Ok(review_text.to_string()),
        },
    )]
}

/// Builds one review-ready session with stale focused-review display text.
fn session_state_with_stale_review(session_id: &SessionId) -> SessionState {
    let mut session = SessionFixtureBuilder::new()
        .id(session_id.as_str())
        .status(Status::Review)
        .build();
    session.transient_messages.upsert(TransientMessage {
        anchor: TransientMessageAnchor::AfterCompletedTurn,
        body: TransientMessageBody::Markdown("stale review".to_string()),
        lifecycle: TransientMessageLifecycle::ClearOnNewTurn,
        slot: TransientMessageSlot::Review,
        turn_position: None,
    });

    SessionState::new(
        HashMap::new(),
        1,
        vec![session],
        SelectionState::default(),
        Arc::new(RealClock),
        0,
        0,
    )
}

/// Builds one file diff whose base-dependent parts vary independently of the
/// session's changed lines.
fn file_diff(index: &str, hunk_start: u32, context: &str, changes: &str) -> String {
    format!(
        "diff --git a/src/lib.rs b/src/lib.rs\nsimilarity index 90%\nindex {index} 100644\n--- \
         a/src/lib.rs\n+++ b/src/lib.rs\n@@ -{hunk_start},3 +{hunk_start},3 @@ fn {context}()\n \
         {context}\n{changes} {context}\n"
    )
}

#[test]
fn diff_content_hash_ignores_rebase_only_changes() {
    // Arrange
    let changes = "-old\n+new\n\\ No newline at end of file\n";
    let reviewed_diff = file_diff("1111111..2222222", 10, "before", changes);
    let rebased_diff = file_diff("3333333..4444444", 40, "after", changes);
    let trailing_context = format!("{rebased_diff}\\ No newline at end of file\n");

    // Act
    let reviewed_hash = diff_content_hash(&reviewed_diff);

    // Assert
    assert_eq!(diff_content_hash(&rebased_diff), reviewed_hash);
    assert_eq!(diff_content_hash(&trailing_context), reviewed_hash);
}

#[test]
fn diff_content_hash_tracks_session_changes() {
    // Arrange
    let reviewed_diff = file_diff("1111111..2222222", 10, "same", "-old\n+new\n");
    let binary_diff = |index: &str| {
        format!(
            "diff --git a/logo.png b/logo.png\nindex {index} 100644\nBinary files a/logo.png and \
             b/logo.png differ\n"
        )
    };

    // Act
    let reviewed_hash = diff_content_hash(&reviewed_diff);

    // Assert
    assert_ne!(
        diff_content_hash(&file_diff("1111111..2222222", 10, "same", "-old\n+newer\n")),
        reviewed_hash
    );
    assert_ne!(
        diff_content_hash(&reviewed_diff.replace("src/lib.rs", "src/main.rs")),
        reviewed_hash
    );
    assert_ne!(
        diff_content_hash(&binary_diff("1111111..2222222")),
        diff_content_hash(&binary_diff("1111111..3333333"))
    );
    assert_eq!(
        diff_content_hash("Binary files a/x and b/x differ\n"),
        text_hash("Binary files a/x and b/x differ\n")
    );
    assert_eq!(
        diff_content_hash("diff --git a/x b/x\nBinary files a/x and b/x differ\n"),
        text_hash("diff --git a/x b/x\nBinary files a/x and b/x differ\n")
    );
}

#[test]
fn review_loading_message_uses_normalized_agent_profile() {
    // Arrange
    let review_agent = (
        AgentSelection::new(AgentKind::Codex, AgentModel::Gpt53CodexSpark),
        ReasoningLevel::XHigh,
        SpeedMode::Fast,
    );

    // Act
    let message = review_loading_message(review_agent);

    // Assert
    assert_eq!(
        message,
        "Reviewing changes\nCodex · gpt-5.3-codex-spark · Extra-high reasoning · Normal"
    );
}

#[test]
fn review_agent_kind_labels_are_title_cased() {
    // Arrange
    let cases = [
        (AgentKind::Antigravity, "Antigravity"),
        (AgentKind::Claude, "Claude"),
        (AgentKind::Codex, "Codex"),
        (AgentKind::Harness, "Harness"),
    ];

    // Act
    let labels = cases
        .into_iter()
        .map(|(agent_kind, expected)| (review_agent_kind_label(agent_kind), expected))
        .collect::<Vec<_>>();

    // Assert
    assert!(labels.iter().all(|(actual, expected)| actual == expected));
}

#[test]
fn review_reasoning_labels_are_human_readable() {
    // Arrange
    let cases = [
        (ReasoningLevel::Low, "Low reasoning"),
        (ReasoningLevel::Medium, "Medium reasoning"),
        (ReasoningLevel::High, "High reasoning"),
        (ReasoningLevel::XHigh, "Extra-high reasoning"),
        (ReasoningLevel::Max, "Maximum reasoning"),
    ];

    // Act
    let labels = cases
        .into_iter()
        .map(|(reasoning_level, expected)| (review_reasoning_label(reasoning_level), expected))
        .collect::<Vec<_>>();

    // Assert
    assert!(labels.iter().all(|(actual, expected)| actual == expected));
}

#[test]
fn review_agent_speed_normalization_preserves_only_supported_speed() {
    // Arrange
    let supported_selection = model_fixture::codex_selection();
    let model_without_fast = AgentSelection::new(AgentKind::Codex, AgentModel::Gpt53CodexSpark);
    let unsupported_selection = AgentSelection::new(
        AgentKind::Antigravity,
        AgentKind::Antigravity.default_model(),
    );

    // Act
    let supported =
        normalize_review_agent((supported_selection, ReasoningLevel::XHigh, SpeedMode::Fast));
    let kept_model =
        normalize_review_agent((model_without_fast, ReasoningLevel::High, SpeedMode::Fast));
    let unsupported = normalize_review_agent((
        unsupported_selection,
        ReasoningLevel::Medium,
        SpeedMode::Fast,
    ));

    // Assert
    assert_eq!(
        supported,
        (supported_selection, ReasoningLevel::XHigh, SpeedMode::Fast)
    );
    assert_eq!(
        kept_model,
        (model_without_fast, ReasoningLevel::High, SpeedMode::Normal)
    );
    assert_eq!(
        unsupported,
        (
            unsupported_selection,
            ReasoningLevel::Medium,
            SpeedMode::Normal,
        )
    );
}

#[test]
fn review_view_text_hides_cached_review_generation() {
    // Arrange
    let mut review_cache = HashMap::new();
    review_cache.insert(
        "session-id".into(),
        ReviewCacheEntry::Loading {
            request_id: uuid::Uuid::nil(),
            progress: None,
            diff_hash: 7,
            review_agent: test_review_agent(),
        },
    );

    // Act
    let review_text = review_view_text(&review_cache, "session-id");

    // Assert
    assert_eq!(review_text, None);
}

#[test]
fn review_view_text_hides_suppressed_auto_review() {
    // Arrange
    let mut review_cache = HashMap::new();
    review_cache.insert("session-id".into(), ReviewCacheEntry::Suppressed);

    // Act
    let review_text = review_view_text(&review_cache, "session-id");

    // Assert
    assert_eq!(review_text, None);
}

#[test]
fn review_cache_matches_only_current_persistence_state() {
    // Arrange
    let update = |status| FocusedReviewPersistence {
        generation_request_id: None,
        request_id: uuid::Uuid::nil(),
        diff_hash: Some(42),
        session_id: "session-id".into(),
        status,
        text: None,
    };
    let loading = ReviewCacheEntry::Loading {
        request_id: uuid::Uuid::nil(),
        progress: None,
        diff_hash: 42,
        review_agent: test_review_agent(),
    };
    let ready = ReviewCacheEntry::Ready {
        request_id: uuid::Uuid::nil(),
        diff_hash: 42,
        text: "review".to_string(),
    };
    let failed = ReviewCacheEntry::Failed {
        request_id: uuid::Uuid::nil(),
        diff_hash: 42,
        error: "failed".to_string(),
    };

    // Act / Assert
    assert!(loading.matches_persistence(&update(FocusedReviewStatus::Pending)));
    assert!(ready.matches_persistence(&update(FocusedReviewStatus::Ready)));
    assert!(failed.matches_persistence(&update(FocusedReviewStatus::Failed)));
    assert!(!ready.matches_persistence(&update(FocusedReviewStatus::Pending)));
    assert!(
        !ReviewCacheEntry::Suppressed.matches_persistence(&update(FocusedReviewStatus::Failed))
    );
    assert_eq!(ReviewCacheEntry::Suppressed.request_id(), None);
    let mut old_request = update(FocusedReviewStatus::Ready);
    old_request.request_id = uuid::Uuid::new_v4();
    assert!(!ready.matches_persistence(&old_request));

    let mut stale = update(FocusedReviewStatus::Ready);
    stale.diff_hash = Some(41);
    assert!(!ready.matches_persistence(&stale));
}

#[test]
fn focused_review_persistence_retry_stops_after_limit() {
    // Arrange
    let persistence_update = FocusedReviewPersistence {
        generation_request_id: None,
        request_id: uuid::Uuid::nil(),
        diff_hash: Some(42),
        session_id: "session-id".into(),
        status: FocusedReviewStatus::Ready,
        text: Some("review".to_string()),
    };

    // Act
    let first = FocusedReviewPersistenceRetry::initial(persistence_update)
        .next()
        .expect("first retry should exist");
    let second = first.clone().next().expect("second retry should exist");
    let third = second.clone().next().expect("third retry should exist");
    let exhausted = third.clone().next();

    // Assert
    assert_eq!((first.attempt, second.attempt, third.attempt), (1, 2, 3));
    assert_eq!(exhausted, None);
}

#[test]
fn review_cache_from_rows_restores_persisted_ready_review() {
    // Arrange
    let focused_review_rows = vec![SessionFocusedReviewRow {
        diff_hash: "42".to_string(),
        session_id: "session-id".to_string(),
        text: "## Review\nPersisted finding.".to_string(),
    }];

    // Act
    let review_cache = review_cache_from_rows(focused_review_rows);

    // Assert
    assert!(matches!(
        review_cache.get("session-id"),
        Some(ReviewCacheEntry::Ready { diff_hash: 42, text , .. })
            if text == "## Review\nPersisted finding."
    ));
}

#[test]
fn hydrate_review_transients_retracts_terminal_session_review() {
    // Arrange
    let session_id = SessionId::from("session-id");
    let mut session = SessionFixtureBuilder::new()
        .id(session_id.as_str())
        .status(Status::Done)
        .build();
    session.transient_messages.upsert(TransientMessage {
        anchor: TransientMessageAnchor::AfterCompletedTurn,
        body: TransientMessageBody::Markdown("stale review".to_string()),
        lifecycle: TransientMessageLifecycle::ClearOnNewTurn,
        slot: TransientMessageSlot::Review,
        turn_position: None,
    });
    let review_cache = HashMap::from([(
        session_id,
        ReviewCacheEntry::Ready {
            request_id: uuid::Uuid::nil(),
            diff_hash: 42,
            text: "persisted review".to_string(),
        },
    )]);
    let mut session_state = SessionState::new(
        HashMap::new(),
        1,
        vec![session],
        SelectionState::default(),
        Arc::new(RealClock),
        0,
        0,
    );

    // Act
    hydrate_review_transients(&review_cache, &mut session_state);

    // Assert
    assert!(
        session_state.sessions()[0]
            .transient_messages
            .get(TransientMessageSlot::Review)
            .is_none()
    );
}

#[test]
fn hydrate_review_transients_keeps_review_during_rebase() {
    // Arrange
    let session_id = SessionId::from("session-id");
    let session = SessionFixtureBuilder::new()
        .id(session_id.as_str())
        .status(Status::Rebasing)
        .build();
    let review_cache = HashMap::from([(
        session_id,
        ReviewCacheEntry::Ready {
            request_id: uuid::Uuid::nil(),
            diff_hash: 42,
            text: "persisted review".to_string(),
        },
    )]);
    let mut session_state = SessionState::new(
        HashMap::new(),
        1,
        vec![session],
        SelectionState::default(),
        Arc::new(RealClock),
        0,
        0,
    );

    // Act
    hydrate_review_transients(&review_cache, &mut session_state);

    // Assert
    assert!(matches!(
        session_state.sessions()[0]
            .transient_messages
            .get(TransientMessageSlot::Review),
        Some(TransientMessage {
            body: TransientMessageBody::Markdown(text),
            ..
        }) if text == "persisted review"
    ));
}

#[test]
fn hydrate_review_transient_retracts_review_without_cache_entry() {
    // Arrange
    let session_id = SessionId::from("session-id");
    let mut session_state = session_state_with_stale_review(&session_id);

    // Act
    hydrate_review_transient(&HashMap::new(), &mut session_state, &session_id);

    // Assert
    assert!(
        session_state.sessions()[0]
            .transient_messages
            .get(TransientMessageSlot::Review)
            .is_none()
    );
}

#[test]
fn hydrate_review_transient_retracts_suppressed_review() {
    // Arrange
    let session_id = SessionId::from("session-id");
    let review_cache = HashMap::from([(session_id.clone(), ReviewCacheEntry::Suppressed)]);
    let mut session_state = session_state_with_stale_review(&session_id);

    // Act
    hydrate_review_transient(&review_cache, &mut session_state, &session_id);

    // Assert
    assert!(
        session_state.sessions()[0]
            .transient_messages
            .get(TransientMessageSlot::Review)
            .is_none()
    );
}

#[test]
fn hydrate_review_transient_restores_failed_review() {
    // Arrange
    let session_id = SessionId::from("session-id");
    let review_cache = HashMap::from([(
        session_id.clone(),
        ReviewCacheEntry::Failed {
            request_id: uuid::Uuid::nil(),
            diff_hash: 42,
            error: "provider unavailable".to_string(),
        },
    )]);
    let mut session_state = session_state_with_stale_review(&session_id);

    // Act
    hydrate_review_transient(&review_cache, &mut session_state, &session_id);

    // Assert
    assert_eq!(
        session_state.sessions()[0]
            .transient_messages
            .get(TransientMessageSlot::Review)
            .map(|message| &message.body),
        Some(&TransientMessageBody::Plain(
            "Review assist unavailable: provider unavailable".to_string()
        ))
    );
}

#[test]
fn hydrate_review_transient_ignores_missing_session() {
    // Arrange
    let mut session_state = empty_session_state();

    // Act
    hydrate_review_transient(&HashMap::new(), &mut session_state, "missing-session");

    // Assert
    assert!(session_state.sessions().is_empty());
}

#[test]
fn prune_review_cache_retains_active_loading_and_pending_entries() {
    // Arrange
    let active_session_id = SessionId::from("active-session");
    let loading_session_id = SessionId::from("loading-session");
    let pending_session_id = SessionId::from("inactive-ready");
    let mut review_cache = HashMap::from([
        (
            active_session_id.clone(),
            ReviewCacheEntry::Ready {
                request_id: uuid::Uuid::nil(),
                diff_hash: 1,
                text: "active review".to_string(),
            },
        ),
        (
            "inactive-ready".into(),
            ReviewCacheEntry::Ready {
                request_id: uuid::Uuid::nil(),
                diff_hash: 2,
                text: "inactive review".to_string(),
            },
        ),
        (
            "inactive-failed".into(),
            ReviewCacheEntry::Failed {
                request_id: uuid::Uuid::nil(),
                diff_hash: 3,
                error: "failed review".to_string(),
            },
        ),
        ("inactive-suppressed".into(), ReviewCacheEntry::Suppressed),
        (
            loading_session_id.clone(),
            ReviewCacheEntry::Loading {
                request_id: uuid::Uuid::nil(),
                progress: None,
                diff_hash: 4,
                review_agent: test_review_agent(),
            },
        ),
    ]);
    let pending_persistence = HashMap::from([(
        pending_session_id.clone(),
        FocusedReviewPersistence {
            generation_request_id: None,
            request_id: uuid::Uuid::nil(),
            diff_hash: Some(2),
            session_id: pending_session_id.clone(),
            status: FocusedReviewStatus::Ready,
            text: Some("inactive review".to_string()),
        },
    )]);
    let session_state = session_state_with_stale_review(&active_session_id);

    // Act
    prune_review_cache(&mut review_cache, &pending_persistence, &session_state);

    // Assert
    assert_eq!(review_cache.len(), 3);
    assert!(review_cache.contains_key(&active_session_id));
    assert!(review_cache.contains_key(&pending_session_id));
    assert!(matches!(
        review_cache.get(&loading_session_id),
        Some(ReviewCacheEntry::Loading { diff_hash: 4, .. })
    ));
}

#[test]
fn apply_review_updates_retains_inactive_success_until_persistence() {
    // Arrange
    let session_id = SessionId::from("session-persist-review");
    let diff_hash = 19;
    let review_text = "## Review\nPersist this finding.";
    let mut review_cache = loading_review_cache(&session_id, diff_hash);
    let mut session_state = empty_session_state();
    let review_updates = successful_review_update(&session_id, diff_hash, review_text);

    // Act
    let persistence_updates =
        apply_review_updates(&mut review_cache, &mut session_state, review_updates);

    // Assert
    assert_eq!(
        persistence_updates,
        vec![FocusedReviewPersistence {
            generation_request_id: Some(uuid::Uuid::nil()),
            request_id: uuid::Uuid::nil(),
            diff_hash: Some(diff_hash),
            session_id: session_id.clone(),
            status: FocusedReviewStatus::Ready,
            text: Some(review_text.to_string()),
        }]
    );
    assert!(matches!(
        review_cache.get(&session_id),
        Some(ReviewCacheEntry::Ready { diff_hash: 19, text , .. }) if text == review_text
    ));
}

#[test]
fn apply_review_updates_returns_clear_for_failed_regeneration() {
    // Arrange
    let session_id = SessionId::from("session-failed-review");
    let diff_hash = 29;
    let mut review_cache = loading_review_cache(&session_id, diff_hash);
    let mut session_state = empty_session_state();
    let review_updates = vec![(
        session_id.clone(),
        ReviewUpdate {
            request_id: uuid::Uuid::nil(),
            diff_hash,
            result: Err("provider failed".to_string()),
        },
    )];

    // Act
    let persistence_updates =
        apply_review_updates(&mut review_cache, &mut session_state, review_updates);

    // Assert
    assert_eq!(
        persistence_updates,
        vec![FocusedReviewPersistence {
            generation_request_id: Some(uuid::Uuid::nil()),
            request_id: uuid::Uuid::nil(),
            diff_hash: Some(diff_hash),
            session_id,
            status: FocusedReviewStatus::Failed,
            text: None,
        }]
    );
}

#[test]
fn apply_review_updates_writes_success_to_cache() {
    // Arrange
    let session_id = SessionId::from("session-cache-review");
    let diff_hash = 11;
    let review_text = "## Review\nCache-backed finding.";
    let mut review_cache = loading_review_cache(&session_id, diff_hash);
    let mut session_state = session_state_with_stale_review(&session_id);
    let review_updates = successful_review_update(&session_id, diff_hash, review_text);

    // Act
    apply_review_updates(&mut review_cache, &mut session_state, review_updates);

    // Assert
    assert!(matches!(
        review_cache.get(session_id.as_str()),
        Some(ReviewCacheEntry::Ready { text, .. }) if text == review_text
    ));
}

#[test]
fn apply_review_updates_preserves_loading_row_tail_position() {
    // Arrange
    let session_id = SessionId::from("session-tail-review");
    let diff_hash = 17;
    let review_text = "## Review\nChronological finding.";
    let mut review_cache = loading_review_cache(&session_id, diff_hash);
    let mut session = SessionFixtureBuilder::new()
        .id(session_id.as_str())
        .status(Status::AgentReview)
        .build();
    session.transient_messages.upsert(TransientMessage {
        anchor: TransientMessageAnchor::Tail,
        body: TransientMessageBody::Loading("Reviewing changes".to_string()),
        lifecycle: TransientMessageLifecycle::ClearOnNewTurn,
        slot: TransientMessageSlot::Review,
        turn_position: None,
    });
    let mut session_state = SessionState::new(
        HashMap::new(),
        1,
        vec![session],
        SelectionState::default(),
        Arc::new(RealClock),
        0,
        0,
    );
    let review_updates = successful_review_update(&session_id, diff_hash, review_text);

    // Act
    apply_review_updates(&mut review_cache, &mut session_state, review_updates);

    // Assert
    let review_message = session_state.sessions()[0]
        .transient_messages
        .get(TransientMessageSlot::Review)
        .expect("completed review should remain visible");
    assert_eq!(review_message.anchor, TransientMessageAnchor::Tail);
    assert_eq!(
        review_message.body,
        TransientMessageBody::Markdown(review_text.to_string())
    );
}

#[test]
fn apply_review_updates_ignores_suppressed_auto_review_entry() {
    // Arrange
    let session_id = SessionId::from("session-suppressed-review");
    let diff_hash = 23;
    let mut review_cache = HashMap::from([(session_id.clone(), ReviewCacheEntry::Suppressed)]);
    let mut session_state = session_state_with_stale_review(&session_id);
    let review_updates =
        successful_review_update(&session_id, diff_hash, "## Review\nShould not be rendered.");

    // Act
    apply_review_updates(&mut review_cache, &mut session_state, review_updates);

    // Assert
    assert!(matches!(
        review_cache.get(session_id.as_str()),
        Some(ReviewCacheEntry::Suppressed)
    ));
}

#[test]
fn partial_review_persists_structured_status_and_retains_display_text() {
    // Arrange
    let id = SessionId::from("partial");
    let mut cache = loading_review_cache(&id, 42);
    let mut state = empty_session_state();
    let text =
        "## Review\n### Suggestions\n- None\n### Coverage\n\nPartial review: deadline exceeded";
    let updates = vec![(
        id.clone(),
        ReviewUpdate {
            request_id: uuid::Uuid::nil(),
            diff_hash: 42,
            result: Ok(text.into()),
        },
    )];
    // Act
    let persistence = apply_review_updates(&mut cache, &mut state, updates);
    // Assert
    assert_eq!(persistence[0].status, FocusedReviewStatus::Partial);
    assert!(cache[&id].matches_persistence(&persistence[0]));
    assert_eq!(review_view_text(&cache, &id), Some(text));
}

#[test]
/// Verifies focused review keeps an installed review CLI and otherwise uses
/// the session's own Harness model with normal speed.
fn test_session_review_agent_falls_back_to_session_without_review_cli() {
    // Arrange
    let review_agent = (
        AgentSelection::new(AgentKind::Codex, AgentModel::Gpt61Sol),
        ReasoningLevel::High,
        SpeedMode::Fast,
    );
    let harness = AgentSelection::new(AgentKind::Harness, AgentModel::KimiK3);

    // Act
    let installed = session_review_agent(review_agent, harness, &[AgentKind::Codex], &[]);
    let harness_only = session_review_agent(review_agent, harness, &[], &[]);

    // Assert
    assert_eq!(installed, review_agent);
    assert_eq!(
        harness_only,
        (harness, ReasoningLevel::High, SpeedMode::Normal)
    );
}

#[test]
/// Verifies a Harness review model runs while it is ready, and otherwise
/// review uses the session's own selection.
fn test_session_review_agent_keeps_a_ready_harness_review_model() {
    // Arrange
    let review_agent = (
        AgentSelection::new(AgentKind::Harness, AgentModel::Qwen38Flash),
        ReasoningLevel::High,
        SpeedMode::Normal,
    );
    let session_agent = AgentSelection::new(AgentKind::Codex, AgentModel::Gpt61Sol);

    // Act
    let ready = session_review_agent(
        review_agent,
        session_agent,
        &[AgentKind::Codex],
        &[AgentModel::Qwen38Flash],
    );
    let unready = session_review_agent(
        review_agent,
        session_agent,
        &[AgentKind::Codex],
        &[AgentModel::KimiK3],
    );

    // Assert
    assert_eq!(ready, review_agent);
    assert_eq!(
        unready,
        (session_agent, ReasoningLevel::High, SpeedMode::Normal)
    );
}

/// Builds a review cache holding `entry` for `session-1`.
fn review_cache_with(entry: ReviewCacheEntry) -> HashMap<SessionId, ReviewCacheEntry> {
    HashMap::from([(SessionId::from("session-1"), entry)])
}

#[test]
fn shown_focused_review_reports_the_raw_ready_text_and_its_request() {
    // Arrange
    let request_id = uuid::Uuid::new_v4();
    let review_cache = review_cache_with(ReviewCacheEntry::Ready {
        request_id,
        diff_hash: 42,
        text: "### Suggestions\n- Add a test".to_string(),
    });
    let session = SessionFixtureBuilder::new()
        .id("session-1")
        .status(Status::Watching)
        .build();

    // Act
    let review = shown_focused_review(&review_cache, &session);
    let review_id = shown_focused_review_id(&review_cache, &session);

    // Assert
    assert_eq!(
        review,
        Some(ag_session::SessionFocusedReview::Ready {
            text: "### Suggestions\n- Add a test".to_string(),
        })
    );
    assert_eq!(review_id, Some(request_id));
}

#[test]
fn shown_focused_review_reports_a_failure_as_the_terminal_message() {
    // Arrange
    let request_id = uuid::Uuid::new_v4();
    let review_cache = review_cache_with(ReviewCacheEntry::Failed {
        request_id,
        diff_hash: 42,
        error: " timeout ".to_string(),
    });
    let session = SessionFixtureBuilder::new()
        .id("session-1")
        .status(Status::Question)
        .build();

    // Act
    let review = shown_focused_review(&review_cache, &session);
    let review_id = shown_focused_review_id(&review_cache, &session);

    // Assert
    assert_eq!(
        review,
        Some(ag_session::SessionFocusedReview::Failed {
            message: "Review assist unavailable: timeout".to_string(),
        })
    );
    assert_eq!(review_id, Some(request_id));
}

#[test]
fn shown_focused_review_is_absent_while_loading_suppressed_or_outside_review() {
    // Arrange
    let loading = review_cache_with(ReviewCacheEntry::Loading {
        request_id: uuid::Uuid::new_v4(),
        progress: None,
        diff_hash: 42,
        review_agent: test_review_agent(),
    });
    let suppressed = review_cache_with(ReviewCacheEntry::Suppressed);
    let ready = review_cache_with(ReviewCacheEntry::Ready {
        request_id: uuid::Uuid::new_v4(),
        diff_hash: 42,
        text: "review".to_string(),
    });
    let reviewing = SessionFixtureBuilder::new()
        .id("session-1")
        .status(Status::AgentReview)
        .build();
    let done = SessionFixtureBuilder::new()
        .id("session-1")
        .status(Status::Done)
        .build();

    // Act
    let shown = [
        shown_focused_review(&loading, &reviewing),
        shown_focused_review(&suppressed, &reviewing),
        shown_focused_review(&ready, &done),
    ];
    let shown_ids = [
        shown_focused_review_id(&loading, &reviewing),
        shown_focused_review_id(&suppressed, &reviewing),
        shown_focused_review_id(&ready, &done),
    ];

    // Assert
    assert_eq!(shown, [None, None, None]);
    assert_eq!(shown_ids, [None, None, None]);
}

#[tokio::test]
async fn focused_review_records_its_usage_as_review_work() {
    // Arrange
    let (database, pool) = AppRepositories::in_memory_with_pool()
        .await
        .expect("db should open");
    let project_id = database
        .projects()
        .upsert_project("/tmp/project", None)
        .await
        .expect("project should persist");
    database
        .sessions()
        .insert_session("session-id", "model", "main", "Review", project_id)
        .await
        .expect("session should persist");
    let run_worker = persisting_run_worker(database.runs(), |_| {
        Ok(OneShotSubmission {
            response: AgentResponse::plain(
                r#"{"project_impact":["Review completed."],"suggestions":[]}"#,
            ),
            usage: token_usage("review-model", 2, 1),
        })
    });
    let (app_event_tx, mut app_event_rx) = mpsc::unbounded_channel();
    let services = AppServices::new_with_agent_clis(
        PathBuf::from("/tmp/agentty-tests"),
        Arc::new(RealClock),
        app_event_tx,
        AppServiceDeps {
            agentty_root: PathBuf::from("/tmp/agentty-tests"),
            session_run_factory: Arc::new(
                crate::app::service::test_support::TestSessionRunFactory::default(),
            ),
            runtime_config: ag_worker::RuntimeConfig::with_app_server(
                crate::test_support::mock_app_server(),
            ),
            available_agent_kinds: AgentKind::ALL.to_vec(),
            build_host: crate::test_support::test_build_host(),
            clipboard_image_client_override: None,
            fs_client: Arc::new(crate::infra::fs::RealFsClient),
            git_client: Arc::new(ag_git::MockGitClient::new()),
            run_client_override: Some(run_worker.clone()),
            agent_profile_catalog_client_override: None,
            repositories: database.clone(),
            review_request_client: Arc::new(ag_forge::MockReviewRequestClient::new()),
        },
        AgentCliInfo::from_kinds(AgentKind::ALL),
    );

    // Act
    let request_id = start_review_assist(
        &services,
        test_review_agent(),
        "session-id",
        Path::new("/tmp/review-usage"),
        42,
        "diff --git a/src/lib.rs b/src/lib.rs",
        None,
    )
    .await;
    let completion = tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            match app_event_rx.recv().await.expect("review event") {
                AppEvent::ReviewPrepared {
                    request_id: completed,
                    ..
                } => break Ok(completed),
                AppEvent::ReviewPreparationFailed { error, .. } => break Err(error),
                _ => {}
            }
        }
    })
    .await
    .expect("review should finish");
    run_worker.shutdown().await;

    // Assert
    let usage = session_usage_by_purpose(&pool, "session-id").await;
    assert_eq!(completion, Ok(request_id));
    assert_eq!(
        usage
            .iter()
            .map(|(model, purpose, _, _)| (model.as_str(), purpose.as_str()))
            .collect::<Vec<_>>(),
        [("review-model", "review")]
    );
}
