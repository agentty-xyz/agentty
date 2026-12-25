//! Session creation, navigation, continuation, and cancellation.

use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Duration;

#[cfg(unix)]
use ag_session::test_support as model_fixture;
use agentty::db::{DB_DIR, DB_FILE};
use agentty::domain::agent::ReasoningLevel;
use agentty::domain::session::{
    ForgeKind, ReviewRequest, ReviewRequestState, ReviewRequestSummary,
};
use agentty::domain::session_message::SessionMessageKind;
use sqlx::Executor;
use testty::assertion;
use testty::frame::CellColor;
use testty::region::Region;
use testty::step::Step;

use super::fixture::{
    CLAUDE_STRUCTURED_RESPONSE_TEXT, E2eResult, hold_checkouts, run_git,
    seed_claude_structured_output_project, seed_review_ready_session, seed_running_stop_session,
    seed_session_title_candidate_project, seed_sessions_tab,
};
use crate::common::{BuilderEnv, FeatureTest, ReleaseGate, SessionSeed, SettingsRow};
use crate::{common, test_support};

/// Seeds one review-ready session with a persisted reasoning level and timer.
async fn seed_session_with_reasoning_level(
    env: &BuilderEnv,
) -> Result<(), Box<dyn std::error::Error>> {
    seed_review_ready_session(env).await?;

    (async {
        let database = common::open_database(env).await?;
        database
            .sessions()
            .update_session_reasoning_level("review-shortcut-0001", ReasoningLevel::Medium)
            .await?;
        database
            .sessions()
            .update_session_status_with_timing_at("review-shortcut-0001", "InProgress", 0)
            .await?;
        database
            .sessions()
            .update_session_status_with_timing_at("review-shortcut-0001", "Review", 125)
            .await
    })
    .await?;

    Ok(())
}

/// Seeds sessions whose matching update times require creation-time ordering.
async fn seed_sessions_with_matching_update_times(
    env: &BuilderEnv,
) -> Result<(), Box<dyn std::error::Error>> {
    common::seed_session(
        env,
        SessionSeed::regular("a-older", model_fixture::CODEX_MODEL_ID, "main", "Review")
            .with_title("Older created session"),
    )
    .await?;
    common::seed_session(
        env,
        SessionSeed::regular("z-newer", model_fixture::CODEX_MODEL_ID, "main", "Review")
            .with_title("Newer created session"),
    )
    .await?;

    (async {
        let database = common::open_database(env).await?;
        let query = sqlx::query!(
            r"
UPDATE session
SET created_at = CASE id WHEN 'a-older' THEN 100 ELSE 200 END,
    updated_at = 300
WHERE id IN ('a-older', 'z-newer')
"
        );
        database.pool().execute(query).await?;

        Result::<(), Box<dyn std::error::Error>>::Ok(())
    })
    .await?;

    for session_id in ["a-older", "z-newer"] {
        std::fs::create_dir_all(test_support::session_folder(
            &env.agentty_root.join("wt"),
            session_id,
        ))?;
    }

    Ok(())
}

/// Seeds one done session whose merged commit hash can drive the continuation
/// draft flow.
async fn seed_done_session_for_continuation(
    env: &BuilderEnv,
) -> Result<(), Box<dyn std::error::Error>> {
    let merged_commit_hash = "704de31d0f4b5a1234567890abcdef1234567890";
    common::seed_session(
        env,
        SessionSeed::regular(
            "done-continue-0001",
            model_fixture::CODEX_MODEL_ID,
            "main",
            "Done",
        )
        .with_title("Continue terminal session"),
    )
    .await?;

    (async {
        let database = common::open_database(env).await?;
        let review_request = ReviewRequest {
            last_refreshed_at: 55,
            summary: ReviewRequestSummary {
                display_id: "#42".to_string(),
                forge_kind: ForgeKind::GitHub,
                source_branch: "wt/done-continue".to_string(),
                state: ReviewRequestState::Merged,
                status_summary: Some("Merged".to_string()),
                target_branch: "main".to_string(),
                title: "Completed review request".to_string(),
                web_url: "https://github.com/agentty-xyz/agentty/pull/42".to_string(),
            },
        };
        database
            .sessions()
            .update_session_merged_commit_hash(
                "done-continue-0001",
                Some(merged_commit_hash.to_string()),
            )
            .await?;
        database
            .reviews()
            .update_session_review_request("done-continue-0001", Some(review_request))
            .await?;

        Ok::<(), Box<dyn std::error::Error>>(())
    })
    .await?;

    Ok(())
}

/// Seeds one canceled session whose transcript can drive the continuation
/// draft flow.
async fn seed_canceled_session_for_continuation(
    env: &BuilderEnv,
) -> Result<(), Box<dyn std::error::Error>> {
    common::seed_session(
        env,
        SessionSeed::regular(
            "canceled-continue-0001",
            model_fixture::CODEX_MODEL_ID,
            "main",
            "Canceled",
        )
        .with_title("Continue canceled session"),
    )
    .await?;

    (async {
        let database = common::open_database(env).await?;
        database
            .sessions()
            .append_session_message(
                "canceled-continue-0001",
                SessionMessageKind::UserPrompt,
                "Resume the remaining work.",
            )
            .await?;

        Ok::<(), Box<dyn std::error::Error>>(())
    })
    .await?;

    Ok(())
}

/// Verify that the Sessions tab hides empty groups and guides session creation.
///
/// Empty-state guidance and populated-group visibility use separate fixtures.
/// The published empty-state demo leaves its database unchanged for VHS replay.
#[tokio::test]
async fn session_list_empty_state() -> E2eResult {
    // Arrange, Act, Assert
    FeatureTest::new("session_empty")
        .with_git()
        .setup(|env| {
            Box::pin(async move {
                common::seed_active_project_setting(env).await?;
                seed_sessions_tab(env).await
            })
        })
        .zola(
            "Empty session state",
            "See empty-session guidance and the available session types.",
            40,
        )
        .run(
            |scenario| {
                scenario
                    .compose(&common::wait_for_agentty_startup())
                    .wait_for_text("No sessions. Press 'a' to start one.", 5000)
                    .viewing_pause_ms(2000)
                    .capture_labeled("sessions_tab", "Sessions tab with no sessions")
                    .press_key("a")
                    .wait_for_text("Select session type", 5000)
                    .viewing_pause_ms(2000)
                    .capture_labeled(
                        "session_types",
                        "Session types available from the empty list",
                    )
            },
            |frame, report| {
                Box::pin(async move {
                    let empty_frame = common::frame_from_capture(&report.captures[0]);
                    let empty_full = Region::full(empty_frame.cols(), empty_frame.rows());
                    assertion::assert_text_in_region(
                        &empty_frame,
                        "No sessions. Press 'a' to start one.",
                        &empty_full,
                    );
                    assertion::assert_not_visible(&empty_frame, "MERGE QUEUE");
                    assertion::assert_not_visible(&empty_frame, "ACTIVE");
                    assertion::assert_not_visible(&empty_frame, "ARCHIVE");
                    assertion::assert_not_visible(frame, "ACTIVE");
                    assertion::assert_not_visible(frame, "ARCHIVE");
                    let full = Region::full(frame.cols(), frame.rows());
                    assertion::assert_text_in_region(frame, "Regular", &full);
                    assertion::assert_text_in_region(frame, "Draft", &full);
                })
            },
        )
        .await?;

    // Arrange, Act, Assert
    FeatureTest::new("session_populated_groups")
        .with_git()
        .run(
            |scenario| {
                scenario
                    .compose(&common::wait_for_agentty_startup())
                    .compose(&common::switch_to_tab("Sessions"))
                    .compose(&common::create_session_with_prompt_and_return_to_list(
                        "Keep only populated groups",
                    ))
                    .capture_labeled("active_group", "Only the populated group is visible")
            },
            |frame, _report| {
                Box::pin(async move {
                    let full = Region::full(frame.cols(), frame.rows());
                    assertion::assert_text_in_region(frame, "ACTIVE —— 1", &full);
                    assertion::assert_not_visible(frame, "MERGE QUEUE");
                    assertion::assert_not_visible(frame, "ARCHIVE");
                    assertion::assert_not_visible(frame, "No sessions");
                })
            },
        )
        .await?;

    Ok(())
}

/// Verify that a later narrow follow-up is titled from stable session context
/// instead of becoming the whole visible session title.
#[tokio::test]
async fn test_session_title_uses_stable_context() -> E2eResult {
    // Arrange
    let database = Arc::new(Mutex::new(None));
    let setup_database = Arc::clone(&database);
    // Act
    FeatureTest::new("session_title_uses_stable_context")
        .with_git()
        .setup(move |env| {
            Box::pin(async move {
                seed_session_title_candidate_project(env).await?;
                // The assertion reads this pool after the shared fixture
                // pool closes, so it keeps its own.
                let db_path = env.agentty_root.join(DB_DIR).join(DB_FILE);
                *setup_database.lock().expect("database slot") =
                    Some(common::open_fixture_database(&db_path).await?);
                Ok(())
            })
        })
        .run(
            |scenario| {
                scenario
                    .compose(&common::wait_for_agentty_startup())
                    .compose(&common::switch_to_tab("Sessions"))
                    .compose(&common::open_new_session_prompt())
                    .write_text("Improve session title generation.")
                    .wait_for_text("Improve session title generation.", 3000)
                    .press_key("Enter")
                    .wait_for_text(
                        "The session title workflow is ready for a focused follow-up.",
                        30000,
                    )
                    .step(common::wait_for_frame_text(
                        &["The session title workflow is ready for a focused follow-up."],
                        &["Working...", "Committing..."],
                    ))
                    .press_key("Enter")
                    .step(common::wait_for_prompt_composer())
                    .write_text("Also reject punctuation-only copies.")
                    .wait_for_text("Also reject punctuation-only copies.", 3000)
                    .press_key("Enter")
                    .wait_for_text("Follow-up complete. No files were changed.", 30000)
                    .wait_for_text("Stabilize session title generation", 30000)
                    .capture_labeled(
                        "stable_context_title",
                        "The session title preserves the durable overall goal",
                    )
            },
            move |frame, _report| {
                Box::pin(async move {
                    // Assert
                    let db = database
                        .lock()
                        .expect("database slot")
                        .clone()
                        .expect("seeded database");
                    let runs: Vec<(String, Option<String>)> = sqlx::query_as(
                        "SELECT status, session_id FROM agent_run WHERE purpose = 'session title'",
                    )
                    .fetch_all(db.pool())
                    .await
                    .expect("worker title records");
                    assert_ne!(runs.len(), 0, "expected worker title records");
                    assert!(
                        runs.iter()
                            .all(|(state, session)| state == "completed" && session.is_some())
                    );
                    let full = Region::full(frame.cols(), frame.rows());
                    assertion::assert_text_in_region(
                        frame,
                        "Stabilize session title generation",
                        &full,
                    );
                    assertion::assert_text_in_region(
                        frame,
                        "Follow-up complete. No files were changed.",
                        &full,
                    );
                })
            },
        )
        .await?;

    Ok(())
}

/// Verify that the Sessions tab separates timer units and shows reasoning.
#[tokio::test]
async fn session_list_model_reasoning_level() -> E2eResult {
    // Arrange, Act, Assert
    FeatureTest::new("session_list_model_reasoning_level")
        .with_git()
        .setup(|env| Box::pin(async move { seed_session_with_reasoning_level(env).await }))
        .run(
            |scenario| {
                scenario
                    .compose(&common::wait_for_agentty_startup())
                    .compose(&common::switch_to_tab("Sessions"))
                    .wait_for_text(format!("{} [medium]", model_fixture::CODEX_MODEL_ID), 5000)
                    .wait_for_text("2m 5s", 5000)
                    .capture_labeled(
                        "model_reasoning",
                        "Session row with readable model and timer details",
                    )
            },
            |frame, _report| {
                Box::pin(async move {
                    let full = Region::full(frame.cols(), frame.rows());
                    assertion::assert_text_in_region(
                        frame,
                        &format!("{} [medium]", model_fixture::CODEX_MODEL_ID),
                        &full,
                    );
                    assertion::assert_text_in_region(frame, "2m 5s", &full);
                })
            },
        )
        .await?;

    Ok(())
}

/// Verify matching update times fall back to newest creation time first.
#[tokio::test]
async fn session_list_matching_update_times_use_creation_order() -> E2eResult {
    // Arrange, Act, Assert
    FeatureTest::new("session_list_creation_order")
        .with_git()
        .setup(|env| Box::pin(async move { seed_sessions_with_matching_update_times(env).await }))
        .run(
            |scenario| {
                scenario
                    .compose(&common::wait_for_agentty_startup())
                    .compose(&common::switch_to_tab("Sessions"))
                    .wait_for_text("Newer created session", 5000)
                    .capture_labeled(
                        "creation_order",
                        "Matching update times ordered by creation time",
                    )
            },
            |frame, _report| {
                Box::pin(async move {
                    let newer_row = frame
                        .find_text("Newer created session")
                        .first()
                        .expect("missing newer session row")
                        .rect
                        .row;
                    let older_row = frame
                        .find_text("Older created session")
                        .first()
                        .expect("missing older session row")
                        .rect
                        .row;

                    assert!(newer_row < older_row);
                })
            },
        )
        .await?;

    Ok(())
}

/// Verify that changing the project reasoning default does not relabel a turn
/// that is already in progress.
#[tokio::test]
async fn existing_session_keeps_persisted_reasoning_label() -> E2eResult {
    // Arrange, Act, Assert
    FeatureTest::new("session_persisted_reasoning_label")
        .with_git()
        .setup(|env| Box::pin(async move { seed_running_stop_session(env).await }))
        .run(
            |scenario| {
                scenario
                    .compose(&common::wait_for_agentty_startup())
                    .compose(&common::switch_to_tab("Sessions"))
                    .wait_for_text("Running session stop", 5000)
                    .compose(&common::switch_to_tab("Settings"))
                    .compose(&common::move_to_settings_row(
                        SettingsRow::DefaultReviewModel,
                    ))
                    .press_key("Enter")
                    .press_key("Enter")
                    .press_key("j")
                    .press_key("Enter")
                    .wait_for_text("[xhigh]", 5000)
                    .press_key("BackTab")
                    .wait_for_text(format!("{} [high]", model_fixture::CODEX_MODEL_ID), 5000)
                    .capture_labeled(
                        "active_reasoning",
                        "Existing session retains persisted reasoning",
                    )
            },
            |frame, _report| {
                Box::pin(async move {
                    let full = Region::full(frame.cols(), frame.rows());
                    assertion::assert_text_in_region(
                        frame,
                        &format!("{} [high]", model_fixture::CODEX_MODEL_ID),
                        &full,
                    );
                })
            },
        )
        .await?;

    Ok(())
}

/// Verify that session chat prefixes the title with size and shows
/// agent/model with reasoning in an inactive composer, then activates it only
/// on entering reply mode and keeps it visible after cancellation.
#[tokio::test]
async fn session_chat_header_and_composer_metadata() -> E2eResult {
    // Arrange, Act, Assert
    FeatureTest::new("session_chat_header_and_composer_metadata")
        .with_git()
        .env("NO_COLOR", "")
        .setup(|env| Box::pin(async move { seed_review_ready_session(env).await }))
        .run(
            |scenario| {
                scenario
                    .compose(&common::wait_for_agentty_startup())
                    .compose(&common::switch_to_tab("Sessions"))
                    .press_key("Enter")
                    .wait_for_text("[M] Review-ready session shortcuts", 5000)
                    .wait_for_text(
                        format!("codex/{} [high]", model_fixture::CODEX_MODEL_ID),
                        5000,
                    )
                    .write_text("zzzz")
                    .capture_labeled(
                        "inactive_composer",
                        "Session settings remain visible while viewing the chat",
                    )
                    .press_key("Enter")
                    .wait_for_text("Type your message", 5000)
                    .write_text("editable-composer-check")
                    .wait_for_text("editable-composer-check", 5000)
                    .capture_labeled("active_composer", "Enter activates the reply composer")
                    .press_key("Escape")
                    .step(common::wait_for_session_view())
                    .capture_labeled("inactive_again", "Settings remain visible after cancelling")
            },
            |frame, report| {
                Box::pin(async move {
                    let inactive_frame = common::frame_from_capture(&report.captures[0]);
                    let active_frame = common::frame_from_capture(&report.captures[1]);
                    let settings = format!(
                        "codex/{} [high] · Concise · Normal",
                        model_fixture::CODEX_MODEL_ID
                    );
                    for captured_frame in [&inactive_frame, &active_frame, frame] {
                        let full = Region::full(captured_frame.cols(), captured_frame.rows());
                        assertion::assert_text_in_region(captured_frame, &settings, &full);
                        assertion::assert_not_visible(captured_frame, "zzzz");
                        assertion::assert_not_visible(captured_frame, "Tokens:");
                        assertion::assert_text_has_fg_color(
                            captured_frame,
                            "[M] Review-ready session shortcuts",
                            &CellColor::new(128, 128, 0),
                        );
                        let title_row = (0..captured_frame.rows())
                            .map(|row| captured_frame.row_text(row))
                            .find(|row| row.contains("[M] Review-ready session shortcuts"))
                            .expect("session title should be visible");
                        assert!(title_row.trim_end().ends_with("(+12 -3)"));
                    }
                    for inactive in [&inactive_frame, frame] {
                        assertion::assert_not_visible(inactive, "Type your message");
                        assertion::assert_not_visible(inactive, "editable-composer-check");
                    }
                    assertion::assert_text_in_region(
                        &active_frame,
                        "editable-composer-check",
                        &Region::full(active_frame.cols(), active_frame.rows()),
                    );
                    let full = Region::full(frame.cols(), frame.rows());
                    assertion::assert_text_in_region(
                        frame,
                        "[M] Review-ready session shortcuts",
                        &full,
                    );
                    for field in [
                        "Agent:",
                        "Model:",
                        "Size:",
                        "Style:",
                        "Speed:",
                        "Reasoning:",
                    ] {
                        assertion::assert_not_visible(frame, field);
                    }
                })
            },
        )
        .await?;

    Ok(())
}

/// Seeds one review-ready session started three days and four hours before
/// the pinned feature clock.
async fn seed_aged_review_ready_session(
    env: &BuilderEnv,
) -> Result<(), Box<dyn std::error::Error>> {
    seed_review_ready_session(env).await?;

    common::open_database(env)
        .await?
        .sessions()
        .update_session_created_at(
            "review-shortcut-0001",
            common::PINNED_CLOCK_UNIX_SECONDS - (3 * 86_400 + 4 * 3_600),
        )
        .await?;

    Ok(())
}

/// Verify that session age and active-work timer stay in the footer while
/// viewing, composing, and focusing the chat transcript.
#[tokio::test]
async fn session_chat_keeps_session_age_across_focus_changes() -> E2eResult {
    // Arrange, Act, Assert
    FeatureTest::new("session_chat_keeps_session_age_across_focus_changes")
        .with_git()
        .with_terminal_size(80, 30)
        .setup(|env| Box::pin(async move { seed_aged_review_ready_session(env).await }))
        .run(
            |scenario| {
                scenario
                    .compose(&common::wait_for_agentty_startup())
                    .compose(&common::switch_to_tab("Sessions"))
                    .press_key("Enter")
                    .wait_for_text("Timer: 0s · Started 3d 4h ago", 5000)
                    .capture_labeled("view", "Session age while viewing")
                    .press_key("Enter")
                    .wait_for_text("Type your message", 5000)
                    .capture_labeled("reply", "Session age while replying")
                    .press_key("Tab")
                    .wait_for_text("j/k: scroll", 5000)
                    .capture_labeled("chat", "Session age with chat focus")
                    .press_key("Tab")
                    .wait_for_text("Enter: send", 5000)
                    .capture_labeled("input", "Session age after returning to input")
            },
            |frame, report| {
                Box::pin(async move {
                    let view_frame = common::frame_from_capture(&report.captures[0]);
                    let reply_frame = common::frame_from_capture(&report.captures[1]);
                    let chat_frame = common::frame_from_capture(&report.captures[2]);
                    assertion::assert_not_visible(&view_frame, "Tab: focus");
                    for (captured_frame, footer_text) in [
                        (&view_frame, "?: help"),
                        (&reply_frame, "Enter: send"),
                        (&chat_frame, "j/k: scroll"),
                        (frame, "Enter: send"),
                    ] {
                        let label_rows: Vec<String> = (0..captured_frame.rows())
                            .map(|row| captured_frame.row_text(row))
                            .filter(|row| row.contains("Started 3d 4h ago"))
                            .collect();
                        assert_eq!(label_rows.len(), 1, "label rows: {label_rows:#?}");
                        assert!(label_rows[0].contains("╰"));
                        assert!(label_rows[0].contains("Timer: 0s · Started 3d 4h ago"));
                        assert!(label_rows[0].trim_end().ends_with("╯"));
                        assert!(
                            (0..captured_frame.rows())
                                .any(|row| captured_frame.row_text(row).contains(footer_text))
                        );
                        if footer_text == "Enter: send" {
                            assert!(
                                (0..captured_frame.rows()).any(|row| captured_frame
                                    .row_text(row)
                                    .contains("Ctrl+V/Alt+V"))
                            );
                        }
                        assert!(!label_rows[0].contains("2026-"));
                    }
                })
            },
        )
        .await?;

    Ok(())
}

/// Verify that a selected session row remains readable under Dark Horizon.
///
/// The source renderer test covers the exact selected-cell background color;
/// this PTY-level test keeps the user-visible selection path covered without
/// depending on terminal background-color capture fidelity. The scenario
/// finishes by wrapping the theme back to `Agentty Default` so the persisted
/// theme is identical before the PTY proof run and the VHS replay.
#[tokio::test]
async fn session_list_selected_row_remains_readable_under_dark_horizon() -> E2eResult {
    // Arrange, Act, Assert
    FeatureTest::new("session_selection_highlight")
        .with_git()
        .setup(|env| Box::pin(async move { seed_review_ready_session(env).await }))
        .run(
            |scenario| {
                scenario
                    .compose(&common::wait_for_agentty_startup())
                    .compose(&common::switch_to_tab("Sessions"))
                    .compose(&common::switch_to_tab("Settings"))
                    .press_key("Enter")
                    .wait_for_text("Select setting value", 3000)
                    .press_key("j")
                    .press_key("Enter")
                    .wait_for_text("Agentty Green", 5000)
                    .press_key("Enter")
                    .wait_for_text("Select setting value", 3000)
                    .press_key("j")
                    .press_key("Enter")
                    .wait_for_text("Dark Horizon", 5000)
                    .compose(&common::switch_to_tab("Platform"))
                    .compose(&common::switch_to_tab("Projects"))
                    .compose(&common::switch_to_tab("Sessions"))
                    .wait_for_text("Review-ready session shortcuts", 5000)
                    .press_key("j")
                    .wait_for_stable_frame(200, 3000)
                    .capture_labeled(
                        "selected_row_highlight",
                        "Selected session row on the dedicated selection surface",
                    )
                    .compose(&common::switch_to_tab("Settings"))
                    .press_key("Enter")
                    .wait_for_text("Select setting value", 3000)
                    .press_key("j")
                    .press_key("Enter")
                    .wait_for_text("Agentty Default", 5000)
            },
            |_frame, report| {
                Box::pin(async move {
                    assert_eq!(
                        report.captures.len(),
                        1,
                        "Expected 1 capture (selected session row under Dark Horizon)"
                    );

                    // Dark Horizon `surface_selection` and `surface` RGB values
                    // from the `ThemePalette` definitions in `ui/style.rs`.
                    let sessions_frame = common::frame_from_capture(&report.captures[0]);
                    let selected_title = sessions_frame
                        .find_text("Review-ready session shortcuts")
                        .into_iter()
                        .next()
                        .expect("expected selected session title to be visible");
                    let selected_row_region =
                        Region::new(0, selected_title.rect.row, sessions_frame.cols(), 1);
                    sessions_frame
                        .find_text_in_region(model_fixture::CODEX_MODEL_ID, &selected_row_region)
                        .into_iter()
                        .next()
                        .expect("expected selected session model to be visible");
                })
            },
        )
        .await?;

    Ok(())
}

/// Verify that `Ctrl+c` in a running session stops only the current turn and
/// returns the session to review-ready controls.
#[tokio::test]
async fn session_stop_turn_returns_to_review() -> E2eResult {
    // Arrange, Act, Assert
    FeatureTest::new("session_stop_turn_returns_to_review")
        .with_git()
        .setup(|env| Box::pin(async move { seed_running_stop_session(env).await }))
        .run(
            |scenario| {
                scenario
                    .compose(&common::wait_for_agentty_startup())
                    .compose(&common::switch_to_tab("Sessions"))
                    .press_key("Enter")
                    .step(common::wait_for_session_view())
                    .wait_for_text("Working...", 5000)
                    .viewing_pause_ms(1200)
                    .capture_labeled(
                        "running_session",
                        "Running session before stopping the turn",
                    )
                    .press_key("?")
                    .wait_for_text("Ctrl+c: Stop", 5000)
                    .capture_labeled(
                        "running_help",
                        "Help overlay lists stop while the turn runs",
                    )
                    .press_key("Escape")
                    .step(common::wait_for_frame_text(
                        &["Working..."],
                        &["Keybindings"],
                    ))
                    .press_key("ctrl+c")
                    .step(common::wait_for_frame_text(
                        &["Running session stop"],
                        &["Working..."],
                    ))
                    .viewing_pause_ms(1200)
                    .capture_labeled(
                        "review_after_stop",
                        "Session view after Ctrl+c stops only the active turn",
                    )
                    .press_key("?")
                    .wait_for_text("Enter: Reply", 5000)
                    .capture_labeled(
                        "review_help",
                        "Help overlay lists review-ready reply controls after stopping",
                    )
            },
            |frame, report| {
                Box::pin(async move {
                    let running_frame = common::frame_from_capture(&report.captures[0]);
                    let running_full = Region::full(running_frame.cols(), running_frame.rows());
                    assertion::assert_text_in_region(&running_frame, "Working...", &running_full);

                    let running_help = common::frame_from_capture(&report.captures[1]);
                    let running_help_full = Region::full(running_help.cols(), running_help.rows());
                    assertion::assert_text_in_region(
                        &running_help,
                        "Ctrl+c: Stop",
                        &running_help_full,
                    );
                    assertion::assert_not_visible(&running_help, "o: Open worktree");

                    let stopped_frame = common::frame_from_capture(&report.captures[2]);
                    assertion::assert_not_visible(&stopped_frame, "Working...");

                    let full = Region::full(frame.cols(), frame.rows());
                    assertion::assert_text_in_region(frame, "Enter: Reply", &full);
                    assertion::assert_not_visible(frame, "Ctrl+c: Stop");
                })
            },
        )
        .await?;

    Ok(())
}

/// Delays the worktree checkout so navigation must work before creation
/// finishes.
///
/// `hold_checkout` accepts [`ReleaseGate::shell_wait`] so the scenario can
/// choose when setup completes.
async fn seed_delayed_session_creation(env: &BuilderEnv, hold_checkout: &str) -> E2eResult {
    seed_sessions_tab(env).await?;
    // The session worktree checks out this file, which the filter holds.
    std::fs::write(env.workdir.join("checkout-hold.txt"), "held\n")?;
    run_git(&env.workdir, &["add", "checkout-hold.txt"])?;
    run_git(&env.workdir, &["commit", "-m", "Add checkout hold"])?;
    hold_checkouts(env, "checkout-hold.txt", hold_checkout)?;

    Ok(())
}

/// Signals agent dispatch after checkout completes, excluding startup probes.
async fn seed_signaled_session_creation(
    env: &BuilderEnv,
    hold_checkout: &str,
    started: &Path,
) -> E2eResult {
    seed_delayed_session_creation(env, hold_checkout).await?;
    seed_claude_structured_output_project(env).await?;
    let stub = env.stub_bin.join("claude");
    let response = env.stub_bin.join("claude-response");
    std::fs::rename(&stub, &response)?;
    let quote = |path: &Path| format!("'{}'", path.to_string_lossy().replace('\'', "'\"'\"'"));
    // Only a queued prompt reaching the agent proves that the app has
    // handled workspace completion, beyond the checkout hook returning.
    std::fs::write(
        &stub,
        format!(
            "#!/bin/sh\nif [ \"$1\" != --version ] && [ \"$1\" != update ]; then\n  touch {} || \
             exit 1\nfi\nexec {} \"$@\"\n",
            quote(started),
            quote(&response),
        ),
    )?;
    std::fs::set_permissions(&stub, std::fs::Permissions::from_mode(0o750))?;

    Ok(())
}

/// Navigation and painting remain available during slow worktree setup.
#[tokio::test]
async fn session_creation_keeps_navigation_responsive() -> E2eResult {
    // Arrange
    let checkout = ReleaseGate::new()?;
    let hold_checkout = checkout.shell_wait();
    let signals = tempfile::tempdir()?;
    let started = signals.path().join("prompt-started");
    let setup_started = started.clone();
    let held_started = started.clone();
    FeatureTest::new("session_creation_responsive")
        .with_git()
        .setup(move |env| {
            Box::pin(async move {
                seed_signaled_session_creation(env, &hold_checkout, &setup_started).await
            })
        })
        .run(
            move |scenario| {
                // Act
                scenario
                    .compose(&common::wait_for_agentty_startup())
                    .press_key("a")
                    .wait_for_text("Regular", 5000)
                    .press_key("Enter")
                    .step(common::wait_for_prompt_composer())
                    // The nerpa greeting surfaces before it settles.
                    .wait_for_stable_frame(300, 5000)
                    .write_text("Typing while workspace prepares")
                    .wait_for_text("Typing while workspace prepares", 5000)
                    .capture_labeled("creating", "Composer accepts input during setup")
                    .press_key("Tab")
                    .wait_for_text("q: sessions", 2000)
                    .press_key("Tab")
                    .wait_for_text("Enter: send", 2000)
                    .press_key("Enter")
                    .wait_for_text("Saved prompt:", 2000)
                    .press_key("q")
                    .press_key("?")
                    .wait_for_text("Keybindings", 2000)
                    .capture_labeled("navigation", "Help opens before worktree setup finishes")
                    .step(Step::eventually(
                        Duration::from_secs(1),
                        Duration::from_millis(10),
                        move |_| {
                            assert!(
                                !held_started.exists(),
                                "queued prompt must wait for checkout release"
                            );

                            Ok(())
                        },
                    ))
                    .compose(&checkout.release())
                    .step(Step::eventually(
                        Duration::from_secs(10),
                        Duration::from_millis(20),
                        move |frame| {
                            if started.is_file() {
                                return Ok(());
                            }

                            assertion::match_text_in_region(
                                frame,
                                "queued prompt reached the agent after workspace completion",
                                &Region::full(frame.cols(), frame.rows()),
                            )
                        },
                    ))
                    .wait_for_stable_frame(100, 3000)
                    .capture_labeled("completed", "Creation completion preserves help")
            },
            |frame, report| {
                Box::pin(async move {
                    // Assert
                    let pending = common::frame_from_capture(&report.captures[0]);
                    let pending_full = Region::full(pending.cols(), pending.rows());
                    assertion::assert_text_in_region(
                        &pending,
                        "Typing while workspace prepares",
                        &pending_full,
                    );
                    assertion::assert_not_visible(&pending, "Creating session");
                    assertion::assert_not_visible(&pending, "Preparing workspace");
                    assertion::assert_not_visible(&pending, "Regular");
                    let navigation = common::frame_from_capture(&report.captures[1]);
                    let navigation_full = Region::full(navigation.cols(), navigation.rows());
                    assertion::assert_text_in_region(&navigation, "Keybindings", &navigation_full);
                    let full = Region::full(frame.cols(), frame.rows());
                    assertion::assert_text_in_region(frame, "Keybindings", &full);
                })
            },
        )
        .await?;

    Ok(())
}

/// Accepts a first prompt before checkout finishes, then dispatches it once.
#[tokio::test]
async fn session_creation_runs_early_prompt_once() -> E2eResult {
    // Arrange
    let checkout = ReleaseGate::new()?;
    let hold_checkout = checkout.shell_wait();
    FeatureTest::new("session_creation_early_prompt")
        .with_git()
        .setup(move |env| {
            Box::pin(async move {
                seed_delayed_session_creation(env, &hold_checkout).await?;
                seed_claude_structured_output_project(env).await
            })
        })
        .run(
            move |scenario| {
                // Act
                scenario
                    .compose(&common::wait_for_agentty_startup())
                    .press_key("a")
                    .wait_for_text("Regular", 5000)
                    .press_key("Enter")
                    .wait_for_text("Enter: send", 2000)
                    .write_text("Run this early prompt exactly once")
                    .press_key("Enter")
                    .wait_for_text("Saved prompt:", 2000)
                    .capture_labeled("queued", "Prompt waits for workspace setup")
                    .press_key("Enter")
                    .press_key("Enter")
                    .compose(&checkout.release())
                    .wait_for_text(CLAUDE_STRUCTURED_RESPONSE_TEXT, 30000)
                    .wait_for_stable_frame(300, 3000)
                    .capture_labeled("started", "Saved prompt runs after workspace setup")
            },
            |frame, report| {
                Box::pin(async move {
                    // Assert
                    let queued = common::frame_from_capture(&report.captures[0]);
                    assertion::assert_not_visible(&queued, CLAUDE_STRUCTURED_RESPONSE_TEXT);
                    assertion::assert_match_count(frame, "Run this early prompt exactly once", 1);
                    let full = Region::full(frame.cols(), frame.rows());
                    assertion::assert_text_in_region(frame, CLAUDE_STRUCTURED_RESPONSE_TEXT, &full);
                    assertion::assert_not_visible(frame, "Saved prompt:");
                })
            },
        )
        .await?;

    Ok(())
}

/// Restart before gate release preserves a first prompt for explicit retry.
#[tokio::test]
async fn session_creation_recovers_unreleased_first_prompt() -> E2eResult {
    // Arrange
    FeatureTest::new("session_creation_restart_before_start")
        .with_git()
        .setup(|env| {
            Box::pin(async move {
                seed_sessions_tab(env).await?;
                seed_claude_structured_output_project(env).await?;
                common::seed_session(
                    env,
                    SessionSeed::regular(
                        "unreleased-first",
                        "claude-haiku-5-5",
                        "main",
                        "InProgress",
                    )
                    .with_title("Recover the pending first prompt"),
                )
                .await?;
                (async {
                    let db = common::open_database(env).await?;
                    let prompt = agentty::domain::turn_prompt::TurnPrompt::from_text(
                        "Recover the pending first prompt".to_string(),
                    );
                    db.sessions()
                        .insert_session_preparation("unreleased-first", "main")
                        .await?;
                    db.sessions()
                        .save_preparation_prompt(
                            "unreleased-first",
                            &serde_json::to_string(&prompt)?,
                        )
                        .await?;
                    db.sessions()
                        .update_session_preparation(
                            "unreleased-first",
                            ag_store::SessionPreparationState::Ready,
                            None,
                        )
                        .await?;
                    db.sessions()
                        .update_session_prompt("unreleased-first", &prompt.text)
                        .await?;
                    // Older handoffs could publish the first prompt before
                    // releasing the gate.
                    db.sessions()
                        .append_session_message(
                            "unreleased-first",
                            SessionMessageKind::UserPrompt,
                            &prompt.text,
                        )
                        .await?;
                    db.operations()
                        .insert_session_operation(
                            "workspace:unreleased-first",
                            "unreleased-first",
                            "start_prompt",
                        )
                        .await?;
                    Ok::<(), Box<dyn std::error::Error>>(())
                })
                .await
            })
        })
        .run(
            |scenario| {
                // Act
                scenario
                    .compose(&common::wait_for_agentty_startup())
                    .press_key("Enter")
                    .wait_for_text("Press s to retry.", 5000)
                    .capture_labeled("recovered", "Unstarted prompt survives restart")
                    .press_key("s")
                    .wait_for_text(CLAUDE_STRUCTURED_RESPONSE_TEXT, 30000)
                    .wait_for_stable_frame(300, 3000)
            },
            |frame, report| {
                Box::pin(async move {
                    // Assert
                    let recovered = common::frame_from_capture(&report.captures[0]);
                    assertion::assert_not_visible(&recovered, CLAUDE_STRUCTURED_RESPONSE_TEXT);
                    let full = Region::full(frame.cols(), frame.rows());
                    assertion::assert_text_in_region(frame, CLAUDE_STRUCTURED_RESPONSE_TEXT, &full);
                    assertion::assert_not_visible(frame, "Saved prompt:");
                })
            },
        )
        .await?;

    Ok(())
}

/// A rejected first-turn handoff keeps its saved prompt retryable with `s`.
#[tokio::test]
async fn session_creation_retries_rejected_handoff() -> E2eResult {
    // Arrange
    let checkout = ReleaseGate::new()?;
    let hold_checkout = checkout.shell_wait();
    FeatureTest::new("session_creation_retry_handoff")
        .with_git()
        .setup(move |env| {
            Box::pin(async move {
                seed_delayed_session_creation(env, &hold_checkout).await?;
                seed_claude_structured_output_project(env).await?;
                common::open_database(env)
                    .await?
                    .pool()
                    .execute(
                        "CREATE TABLE reject_first_handoff (pending INTEGER); INSERT INTO \
                         reject_first_handoff VALUES (1); CREATE TRIGGER reject_start BEFORE \
                         INSERT ON session_operation WHEN EXISTS (SELECT 1 FROM \
                         reject_first_handoff) BEGIN SELECT RAISE(ABORT, 'handoff rejected'); \
                         END; CREATE TRIGGER allow_retry AFTER UPDATE ON session_preparation WHEN \
                         NEW.state = 'failed' BEGIN DELETE FROM reject_first_handoff; END;",
                    )
                    .await?;

                Ok(())
            })
        })
        .run(
            move |scenario| {
                // Act
                scenario
                    .compose(&common::wait_for_agentty_startup())
                    .press_key("a")
                    .wait_for_text("Regular", 5000)
                    .press_key("Enter")
                    .wait_for_text("Enter: send", 2000)
                    .write_text("Retry this saved first prompt")
                    .press_key("Enter")
                    .wait_for_text("Saved prompt:", 2000)
                    .compose(&checkout.release())
                    .wait_for_text("Press s to retry.", 30000)
                    .capture_labeled(
                        "rejected",
                        "Saved prompt remains retryable after handoff failure",
                    )
                    .press_key("s")
                    .wait_for_text(CLAUDE_STRUCTURED_RESPONSE_TEXT, 30000)
                    .wait_for_stable_frame(300, 3000)
                    .capture_labeled("retried", "Retry submits the saved prompt once")
            },
            |frame, report| {
                Box::pin(async move {
                    // Assert
                    let rejected = common::frame_from_capture(&report.captures[0]);
                    let rejected_full = Region::full(rejected.cols(), rejected.rows());
                    assertion::assert_text_in_region(&rejected, "Saved prompt:", &rejected_full);
                    assertion::assert_not_visible(&rejected, CLAUDE_STRUCTURED_RESPONSE_TEXT);
                    assertion::assert_match_count(frame, "Retry this saved first prompt", 1);
                    let full = Region::full(frame.cols(), frame.rows());
                    assertion::assert_text_in_region(frame, CLAUDE_STRUCTURED_RESPONSE_TEXT, &full);
                    assertion::assert_not_visible(frame, "Saved prompt:");
                })
            },
        )
        .await?;

    Ok(())
}

/// Starting a staged draft keeps its prompt shown once while the worktree is
/// prepared, then runs it once.
#[tokio::test]
async fn draft_session_start_shows_staged_prompt_once_during_setup() -> E2eResult {
    // Arrange
    let checkout = ReleaseGate::new()?;
    let hold_checkout = checkout.shell_wait();
    FeatureTest::new("draft_session_start_setup")
        .with_git()
        .setup(move |env| {
            Box::pin(async move {
                seed_delayed_session_creation(env, &hold_checkout).await?;
                seed_claude_structured_output_project(env).await
            })
        })
        .run(
            move |scenario| {
                // Act
                scenario
                    .compose(&common::wait_for_agentty_startup())
                    .press_key("a")
                    .wait_for_text("Regular", 5000)
                    .press_key("Down")
                    .press_key("Enter")
                    .wait_for_text("Enter: stage draft", 5000)
                    .write_text("Start this staged draft once")
                    .press_key("Enter")
                    .step(common::wait_for_session_view())
                    .wait_for_stable_frame(300, 3000)
                    .capture_labeled("staged", "Staged draft before start")
                    .press_key("s")
                    .wait_for_text("Staged drafts start after setup.", 5000)
                    .capture_labeled("preparing", "Draft start waits for workspace setup")
                    .compose(&checkout.release())
                    .wait_for_text(CLAUDE_STRUCTURED_RESPONSE_TEXT, 30000)
                    .wait_for_stable_frame(300, 3000)
            },
            |frame, report| {
                Box::pin(async move {
                    // Assert
                    let prompt = "Start this staged draft once";
                    let staged = common::frame_from_capture(&report.captures[0]);
                    let staged_count = staged.find_text(prompt).len();
                    assert!(staged_count > 0, "staged draft preview shows the prompt");
                    let preparing = common::frame_from_capture(&report.captures[1]);
                    assertion::assert_match_count(&preparing, prompt, staged_count);
                    assertion::assert_not_visible(&preparing, "Saved prompt:");
                    // Title generation reuses the stub response, so only the
                    // transcript below the header proves the turn ran.
                    let transcript =
                        Region::new(0, 3, frame.cols(), frame.rows().saturating_sub(3));
                    assert!(
                        preparing
                            .find_text_in_region(CLAUDE_STRUCTURED_RESPONSE_TEXT, &transcript)
                            .is_empty(),
                        "the staged prompt waits for workspace setup"
                    );
                    assertion::assert_text_in_region(
                        frame,
                        CLAUDE_STRUCTURED_RESPONSE_TEXT,
                        &transcript,
                    );
                    assertion::assert_match_count(frame, prompt, 1);
                    assertion::assert_not_visible(frame, "Staged drafts start after setup.");
                })
            },
        )
        .await?;

    Ok(())
}

/// Verify that pressing `a` on the Sessions tab opens the creation selector,
/// and choosing the regular option opens prompt mode with the submit footer.
#[tokio::test]
async fn session_creation_opens_prompt_mode() -> E2eResult {
    // Arrange
    FeatureTest::new("session_creation")
        .with_git()
        .setup(|env| Box::pin(async move { seed_sessions_tab(env).await }))
        .zola(
            "Session creation",
            "Create a regular or draft session from the Sessions tab.",
            30,
        )
        .run(
            |scenario| {
                // Act
                scenario
                    .compose(&common::wait_for_agentty_startup())
                    .viewing_pause_ms(1500)
                    .press_key("a")
                    .wait_for_text("Regular", 5000)
                    .viewing_pause_ms(1500)
                    .capture_labeled("creation_selector", "Session creation selector")
                    .press_key("Enter")
                    // A stable frame alone can still show the selector if the key
                    // has not been handled yet; only the prompt shows its footer.
                    .step(common::wait_for_prompt_composer())
                    .wait_for_stable_frame(300, 5000)
                    .viewing_pause_ms(1500)
                    .capture_labeled("prompt_mode", "Prompt mode after choosing Regular")
            },
            |frame, report| {
                Box::pin(async move {
                    // Assert
                    let selector_frame = common::frame_from_capture(&report.captures[0]);
                    let selector_full = Region::full(selector_frame.cols(), selector_frame.rows());
                    assertion::assert_text_in_region(&selector_frame, "Regular", &selector_full);
                    assertion::assert_text_in_region(&selector_frame, "Draft", &selector_full);
                    assertion::assert_not_visible(&selector_frame, "Orchestrator");
                    assertion::assert_not_visible(&selector_frame, "Stacked");
                    assertion::assert_not_visible(&selector_frame, "Append to stack");
                    assertion::assert_text_in_region(
                        &selector_frame,
                        "Enter: select",
                        &selector_full,
                    );
                    assertion::assert_text_in_region(&selector_frame, "q: close", &selector_full);

                    let full = Region::full(frame.cols(), frame.rows());
                    assertion::assert_text_in_region(frame, "Tab: focus | Enter: send", &full);
                })
            },
        )
        .await?;

    Ok(())
}

/// Verify that choosing Draft in the creation selector opens draft-session
/// staging with explicit draft guidance before any message is staged.
#[tokio::test]
async fn draft_session_creation_opens_staging_mode() -> E2eResult {
    // Arrange
    FeatureTest::new("draft_session_creation")
        .with_git()
        .setup(|env| Box::pin(async move { seed_sessions_tab(env).await }))
        .zola(
            "Draft session creation",
            "Create a draft session that clearly starts in local staging mode before the bundle \
             runs.",
            31,
        )
        .run(
            |scenario| {
                // Act
                scenario
                    .compose(&common::wait_for_agentty_startup())
                    .viewing_pause_ms(1500)
                    .press_key("a")
                    .wait_for_text("Regular", 5000)
                    .press_key("Down")
                    .press_key("Enter")
                    .wait_for_text("Draft Session", 5000)
                    .viewing_pause_ms(1500)
                    .capture_labeled(
                        "draft_session_prompt_mode",
                        "Draft-session prompt mode immediately after creation",
                    )
            },
            |frame, _report| {
                Box::pin(async move {
                    // Assert
                    let full = Region::full(frame.cols(), frame.rows());
                    assertion::assert_text_in_region(frame, "Draft Session", &full);
                    assertion::assert_text_in_region(frame, "No draft messages staged yet.", &full);
                    assertion::assert_text_in_region(
                        frame,
                        "Tab: focus | Enter: stage draft",
                        &full,
                    );
                    assertion::assert_text_in_region(frame, "Ctrl+V/Alt+V", &full);
                })
            },
        )
        .await?;

    Ok(())
}

/// Verify that pressing `Enter` on a session opens the session view and
/// pressing `q` returns to the session list.
#[tokio::test]
async fn session_open_and_return_to_list() -> E2eResult {
    // Arrange, Act, Assert
    FeatureTest::new("session_open")
        .with_git()
        .zola(
            "Session open and return",
            "Open a session with Enter and return to the list with q.",
            42,
        )
        .run(
            |scenario| {
                scenario
                    .compose(&common::wait_for_agentty_startup())
                    .compose(&common::switch_to_tab("Sessions"))
                    .compose(&common::create_session_and_return_to_list())
                    // The stub agent's turn fails asynchronously, and its error
                    // is shown before the turn ends. The list names the status,
                    // so opening the session after `Review` never shows the
                    // loader of a turn that is still finishing.
                    .wait_for_text("Review", 10000)
                    .viewing_pause_ms(1500)
                    .compose(&common::open_selected_session_view())
                    .wait_for_text("terminated before emitting a turn result", 10000)
                    .wait_for_stable_frame(300, 5000)
                    .viewing_pause_ms(2000)
                    .capture_labeled("session_view", "Session view after Enter")
                    .compose(&common::return_to_session_list())
                    .viewing_pause_ms(2000)
                    .capture_labeled("back_to_list", "Sessions list after q")
            },
            |frame, report| {
                Box::pin(async move {
                    let session_view_frame = common::frame_from_capture(&report.captures[0]);
                    let view_full =
                        Region::full(session_view_frame.cols(), session_view_frame.rows());
                    assertion::assert_text_in_region(&session_view_frame, "› test", &view_full);
                    // The session header sits one blank row below the status
                    // bar.
                    let header_row = Region::new(0, 2, session_view_frame.cols(), 1);
                    assertion::assert_text_in_region(&session_view_frame, "[XS] test", &header_row);
                    assertion::assert_not_visible(&session_view_frame, "Working...");
                    assertion::assert_not_visible(&session_view_frame, "| Settings");

                    let full = Region::full(frame.cols(), frame.rows());
                    assertion::assert_text_in_region(frame, "test", &full);
                    assertion::assert_text_in_region(frame, "Review", &full);
                })
            },
        )
        .await?;

    Ok(())
}

/// Verify that pressing `c` in a terminal session opens a confirmation and,
/// after acceptance, stages the continuation message before focusing an empty
/// draft composer.
#[tokio::test]
async fn terminal_session_continue_opens_seeded_prompt() -> E2eResult {
    // Arrange, Act, Assert
    FeatureTest::new("terminal_session_continue")
        .with_git()
        .setup(|env| Box::pin(async move { seed_done_session_for_continuation(env).await }))
        .zola(
            "Continue terminal session",
            "Confirm continuation from a done session and stage a merged-commit context message \
             before focusing an empty draft composer.",
            45,
        )
        .run(
            |scenario| {
                scenario
                    .compose(&common::wait_for_agentty_startup())
                    .compose(&common::switch_to_tab("Sessions"))
                    .press_key("Enter")
                    .wait_for_text("Press 'c' to continue in a new session.", 5000)
                    .press_key("?")
                    .wait_for_text("c: Continue in new", 3000)
                    .viewing_pause_ms(1500)
                    .capture_labeled(
                        "done_session_actions",
                        "Linked done session offers continuation without review comments",
                    )
                    .press_key("q")
                    .press_key("c")
                    .wait_for_text("Confirm Continue", 3000)
                    .viewing_pause_ms(1500)
                    .capture_labeled(
                        "continue_confirmation",
                        "Continuation confirmation for the selected done session",
                    )
                    .press_key("y")
                    // A stable frame alone can still show the confirmation if
                    // the key has not been handled yet; only the draft
                    // composer shows these.
                    .wait_for_text("Enter: stage draft", 15000)
                    .wait_for_text("Use 704de31d0f4b5a12", 15000)
                    .wait_for_stable_frame(500, 15000)
                    .viewing_pause_ms(1500)
                    .capture_labeled(
                        "terminal_session_continue",
                        "Continuation draft composer with the staged merged-commit context",
                    )
            },
            |frame, report| {
                Box::pin(async move {
                    let done_session_frame = common::frame_from_capture(&report.captures[0]);
                    let done_session_full =
                        Region::full(done_session_frame.cols(), done_session_frame.rows());
                    assertion::assert_text_in_region(
                        &done_session_frame,
                        "c: Continue in new",
                        &done_session_full,
                    );
                    assertion::assert_not_visible(&done_session_frame, "Show review comments");

                    let confirmation_frame = common::frame_from_capture(&report.captures[1]);
                    let confirmation_full =
                        Region::full(confirmation_frame.cols(), confirmation_frame.rows());
                    assertion::assert_text_in_region(
                        &confirmation_frame,
                        "Confirm Continue",
                        &confirmation_full,
                    );
                    assertion::assert_text_in_region(
                        &confirmation_frame,
                        "Create a new draft sess...",
                        &confirmation_full,
                    );

                    let full = Region::full(frame.cols(), frame.rows());
                    assertion::assert_text_in_region(frame, "Enter: stage draft", &full);
                    assertion::assert_text_in_region(frame, "Use 704de31d0f4b5a12", &full);
                    assertion::assert_text_in_region(frame, "704de31d0f4b5a12", &full);
                    assertion::assert_text_in_region(frame, "commit as an initial context", &full);
                    assertion::assert_text_in_region(frame, "Type your message", &full);
                })
            },
        )
        .await?;

    Ok(())
}

/// Verify that pressing `c` in a canceled session opens a confirmation and,
/// after acceptance, stages its saved context in a new draft composer.
#[tokio::test]
async fn canceled_session_continue_opens_seeded_prompt() -> E2eResult {
    // Arrange, Act, Assert
    FeatureTest::new("canceled_session_continue")
        .with_git()
        .setup(|env| Box::pin(async move { seed_canceled_session_for_continuation(env).await }))
        .zola(
            "Continue canceled session",
            "Continue a canceled session in a new draft with its saved transcript staged as \
             context.",
            46,
        )
        .run(
            |scenario| {
                scenario
                    .compose(&common::wait_for_agentty_startup())
                    .compose(&common::switch_to_tab("Sessions"))
                    .press_key("Enter")
                    .wait_for_text("Resume the remaining work.", 5000)
                    .press_key("c")
                    .wait_for_text("Confirm Continue", 3000)
                    .viewing_pause_ms(1500)
                    .capture_labeled(
                        "continue_confirmation",
                        "Continuation confirmation for the canceled session",
                    )
                    .press_key("y")
                    // The session's own text was visible before `y`, so wait
                    // for what only the new draft shows.
                    .wait_for_text("Enter: stage draft", 15000)
                    .wait_for_text("Previous session transcript:", 15000)
                    .wait_for_text("Resume the remaining work.", 15000)
                    .wait_for_stable_frame(500, 15000)
                    .viewing_pause_ms(1500)
                    .capture_labeled(
                        "canceled_session_continue",
                        "New draft composer with canceled-session context staged",
                    )
            },
            |frame, report| {
                Box::pin(async move {
                    let confirmation_frame = common::frame_from_capture(&report.captures[0]);
                    let confirmation_full =
                        Region::full(confirmation_frame.cols(), confirmation_frame.rows());
                    assertion::assert_text_in_region(
                        &confirmation_frame,
                        "Confirm Continue",
                        &confirmation_full,
                    );
                    assertion::assert_text_in_region(
                        &confirmation_frame,
                        "Create a new draft sess...",
                        &confirmation_full,
                    );

                    let full = Region::full(frame.cols(), frame.rows());
                    assertion::assert_text_in_region(frame, "Enter: stage draft", &full);
                    assertion::assert_text_in_region(frame, "Status: Canceled", &full);
                    assertion::assert_text_in_region(frame, "Previous session transcript:", &full);
                    assertion::assert_text_in_region(frame, "Resume the remaining work.", &full);
                    assertion::assert_text_in_region(frame, "Type your message", &full);
                })
            },
        )
        .await?;

    Ok(())
}

/// Verify that `j` and `k` navigate the session list and that `Enter`
/// opens the currently selected session.
///
/// Navigates two seeded review sessions with j/k and opens each selection.
/// Stable sessions keep the PTY proof and VHS replay independent of worker
/// timing.
#[tokio::test]
async fn session_list_jk_navigation() -> E2eResult {
    // Arrange
    FeatureTest::new("session_navigation")
        .with_git()
        .setup(|env| {
            Box::pin(async move {
                for (id, title) in [("nav-alpha", "alpha"), ("nav-beta", "beta")] {
                    common::seed_session(
                        env,
                        SessionSeed::regular(id, model_fixture::CODEX_MODEL_ID, "main", "Review")
                            .with_title(title),
                    )
                    .await?;
                    std::fs::create_dir_all(test_support::session_folder(
                        &env.agentty_root.join("wt"),
                        id,
                    ))?;
                }
                common::seed_active_project_setting(env).await?;
                seed_sessions_tab(env).await
            })
        })
        .zola(
            "Session list navigation",
            "Navigate sessions with j/k keys to select and open different entries.",
            44,
        )
        .run(
            |scenario| {
                // Act
                scenario
                    // Seeded labels make these text waits sufficient for
                    // readiness in both the PTY proof and VHS replay.
                    .wait_for_text("alpha", 30000)
                    .wait_for_text("beta", 5000)
                    .viewing_pause_ms(2000)
                    .capture_labeled("two_sessions", "Two sessions in list")
                    // Navigate down with j, open the selection, and capture.
                    // Only the session view suffixes the title with its diff
                    // size, and only the list renders the tab bar.
                    .press_key("j")
                    .press_key("Enter")
                    .wait_for_text("[XS] beta (+", 5000)
                    .viewing_pause_ms(2000)
                    .capture_labeled("opened_after_j", "Session opened after pressing j")
                    .press_key("q")
                    .wait_for_text("| Settings", 5000)
                    // Navigate back up with k, open the selection, and capture.
                    .press_key("k")
                    .press_key("Enter")
                    .wait_for_text("[XS] alpha (+", 5000)
                    .viewing_pause_ms(2000)
                    .capture_labeled("opened_after_k", "Session opened after pressing k")
            },
            |_frame, report| {
                Box::pin(async move {
                    // Assert
                    assert_eq!(
                        report.captures.len(),
                        3,
                        "Expected 3 captures (list, opened_after_j, opened_after_k)"
                    );

                    // Both sessions visible in the initial list.
                    let initial_frame = common::frame_from_capture(&report.captures[0]);
                    let initial_full = Region::full(initial_frame.cols(), initial_frame.rows());
                    let initial_text = initial_frame.text_in_region(&initial_full);
                    assert!(
                        initial_text.contains("alpha") && initial_text.contains("beta"),
                        "Expected both session prompts visible in list"
                    );
                    assert!(
                        initial_text.contains("[XS]"),
                        "Expected session-size prefix visible in list"
                    );

                    // Extract text from the two opened-session captures.
                    let session_after_down_navigation_frame =
                        common::frame_from_capture(&report.captures[1]);
                    let session_after_up_navigation_frame =
                        common::frame_from_capture(&report.captures[2]);

                    let down_navigation_full = Region::full(
                        session_after_down_navigation_frame.cols(),
                        session_after_down_navigation_frame.rows(),
                    );
                    let up_navigation_full = Region::full(
                        session_after_up_navigation_frame.cols(),
                        session_after_up_navigation_frame.rows(),
                    );

                    assertion::assert_text_in_region(
                        &session_after_down_navigation_frame,
                        "[XS] beta",
                        &down_navigation_full,
                    );
                    assertion::assert_text_in_region(
                        &session_after_up_navigation_frame,
                        "[XS] alpha",
                        &up_navigation_full,
                    );
                })
            },
        )
        .await?;

    Ok(())
}
