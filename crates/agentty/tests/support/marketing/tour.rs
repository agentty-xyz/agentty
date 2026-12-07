//! The `sessions` and `tab_tour` feature GIFs.
//!
//! Both record on the canonical feature canvas, [`CANVAS`], against one
//! stage whose database is seeded with realistic projects and sessions, so
//! the UI looks populated.

use std::path::Path;
use std::sync::Arc;

use ag_contracts::{ModelUsage, TurnUsage, UsagePurpose};
use ag_session::{SettingName, test_support as model_fixture};
use agentty::db::{DB_DIR, DB_FILE, Database};
use agentty::domain::session_message::SessionMessageKind;

use super::{Canvas, MarketingResult, ONE_DARK, Settle, Stage, Step};
use crate::clock::PINNED_CLOCK_UNIX_SECONDS;

/// The canonical feature canvas, matching the site's poster dimensions.
pub(super) const CANVAS: Canvas = Canvas {
    font_size: 18,
    framerate: 30,
    height: 800,
    padding: 0,
    theme: ONE_DARK,
    width: 1600,
};

/// Proof terminal columns and rows, about what [`CANVAS`] fits.
pub(super) const TERMINAL_SIZE: (u16, u16) = (144, 34);

/// The `sessions` journey: opens the project's Sessions list, moves the
/// selection, opens a reviewed session, and returns to the list.
///
/// The list shows sessions in every lifecycle group (`Review`,
/// `InProgress`, `Question`, `Done`, `Queued`) to demonstrate the core
/// workflow and layout.
pub(super) const SESSIONS_STEPS: &[Step] = &[
    Step::Sleep(2600),
    Step::Capture("projects", Settle::Startup),
    Step::Key("Enter"),
    Step::Sleep(2200),
    Step::Capture(
        "fleet",
        Settle::Text(&["Fix auth token refresh on session expiry"]),
    ),
    Step::Type("j"),
    Step::Sleep(900),
    Step::Capture("second_row", Settle::Stable),
    Step::Type("k"),
    Step::Sleep(900),
    Step::Capture("first_row", Settle::Stable),
    Step::Key("Enter"),
    Step::Sleep(2800),
    Step::Capture(
        "session",
        Settle::Text(&["single-flight token refresh", "✓ main | ✓ wt/"]),
    ),
    Step::Type("q"),
    Step::Sleep(1800),
    Step::Capture("back_on_list", Settle::Stable),
];

/// The `tab_tour` journey: a cycle through every tab, Projects, Sessions,
/// Settings, and Platform, for a complete overview of the interface.
pub(super) const TAB_TOUR_STEPS: &[Step] = &[
    Step::Sleep(2000),
    Step::Capture("projects", Settle::Startup),
    Step::Key("Tab"),
    Step::Sleep(2000),
    Step::Capture("sessions", Settle::Text(&["Timer"])),
    Step::Key("Tab"),
    Step::Sleep(2000),
    Step::Capture("settings", Settle::Text(&["Default Smart Model"])),
    Step::Key("Tab"),
    Step::Sleep(2000),
    Step::Capture("platform", Settle::Text(&["Address "])),
];

/// Deterministic CLI versions rendered in the Projects dashboard.
const AGENT_CLI_STUBS: [(&str, &str); 3] = [
    ("agy", "agy 1.6.0"),
    ("claude", "claude 2.1.7"),
    ("codex", "codex-cli 0.114.0"),
];

/// One deterministic session row rendered by the tour.
struct TourSessionSeed {
    id: &'static str,
    input_tokens: u64,
    model: &'static str,
    output_tokens: u64,
    size: &'static str,
    status: &'static str,
    title: &'static str,
}

/// Current-model session fleet shown across lifecycle groups.
const TOUR_SESSIONS: [TourSessionSeed; 7] = [
    TourSessionSeed {
        id: "a1b2c3d4-0001",
        input_tokens: 9_000,
        model: "claude-fable-5-2",
        output_tokens: 2_400,
        size: "M",
        status: "Review",
        title: "Fix auth token refresh on session expiry",
    },
    TourSessionSeed {
        id: "a1b2c3d4-0002",
        input_tokens: 12_000,
        model: model_fixture::CODEX_MODEL_ID,
        output_tokens: 3_900,
        size: "L",
        status: "InProgress",
        title: "Add pagination to the users list endpoint",
    },
    TourSessionSeed {
        id: "a1b2c3d4-0003",
        input_tokens: 15_600,
        model: "gemini-4-argon",
        output_tokens: 5_700,
        size: "S",
        status: "Review",
        title: "Refactor request handlers",
    },
    TourSessionSeed {
        id: "a1b2c3d4-0004",
        input_tokens: 0,
        model: "claude-fable-5-2",
        output_tokens: 0,
        size: "M",
        status: "Question",
        title: "Clarify API error handling",
    },
    TourSessionSeed {
        id: "a1b2c3d4-0005",
        input_tokens: 0,
        model: "gpt-5.6-terra",
        output_tokens: 0,
        size: "XS",
        status: "Done",
        title: "Add dark mode",
    },
    TourSessionSeed {
        id: "a1b2c3d4-0006",
        input_tokens: 0,
        model: "claude-fable-5-2",
        output_tokens: 0,
        size: "S",
        status: "Done",
        title: "Update installation steps",
    },
    TourSessionSeed {
        id: "a1b2c3d4-0007",
        input_tokens: 0,
        model: model_fixture::CODEX_MODEL_ID,
        output_tokens: 0,
        size: "L",
        status: "Queued",
        title: "Migrate configuration to TOML",
    },
];

/// Seeds the tour stage: agent CLI stubs and the database.
pub(super) async fn stage() -> MarketingResult<Stage> {
    let stage = Stage::new()?;
    for (executable_name, version_output) in AGENT_CLI_STUBS {
        stage.install_stub(
            executable_name,
            &format!(
                "#!/bin/sh\nif [ \"$1\" = \"update\" ]; then exit 0; fi\nif [ \"$1\" = \
                 \"--version\" ]; then printf '%s\\n' '{version_output}'; exit 0; fi\nexit 1\n"
            ),
        )?;
    }
    stage.warm_agent_stubs()?;
    seed_database(&stage.agentty_root, &stage.workdir).await?;

    Ok(stage)
}

/// Seeds the project, its session fleet, and dashboard activity.
///
/// Every row is stamped from the pinned clock, so the list order, ages, and
/// the running session's timer match on every run.
async fn seed_database(agentty_root: &Path, workdir: &Path) -> MarketingResult {
    let db_path = agentty_root.join(DB_DIR).join(DB_FILE);
    let database = Database::open_with_busy_timeout_and_timestamp_source(
        &db_path,
        ag_store::BACKGROUND_BUSY_TIMEOUT,
        Arc::new(|| PINNED_CLOCK_UNIX_SECONDS - 60),
    )
    .await?;

    // Skip the first-launch discovery prompt so it does not swallow the
    // journey's opening keystrokes.
    database
        .settings()
        .upsert_setting(SettingName::ProjectDiscoveryPromptSeen, "true")
        .await?;

    // Register the project (mirrors what agentty does on startup) and touch
    // it so it sorts to the top.
    let project_id = database
        .projects()
        .upsert_project(&workdir.to_string_lossy(), Some("main".to_string()))
        .await?;
    database
        .projects()
        .touch_project_last_opened(project_id)
        .await?;

    seed_tour_sessions(&database, project_id, agentty_root).await?;

    let activity_project_id = database
        .projects()
        .upsert_project(
            &agentty_root.join("activity-history").to_string_lossy(),
            Some("main".to_string()),
        )
        .await?;
    seed_dashboard_activity(&database, activity_project_id).await?;
    database.pool().close().await;

    Ok(())
}

/// Inserts the visible tour fleet and starts its running-session timer.
async fn seed_tour_sessions(
    database: &Database,
    project_id: i64,
    agentty_root: &Path,
) -> MarketingResult {
    let wt_dir = agentty_root.join("wt");

    for session in &TOUR_SESSIONS {
        database
            .sessions()
            .insert_session(
                session.id,
                session.model,
                "main",
                session.status,
                project_id,
            )
            .await?;
        database
            .sessions()
            .update_session_title(session.id, session.title)
            .await?;
        database
            .sessions()
            .update_session_diff_stats(10, 5, true, session.id, session.size)
            .await?;
        database
            .usage()
            .upsert_session_usage(
                session.id,
                UsagePurpose::Turn,
                &TurnUsage::single(ModelUsage {
                    input_tokens: session.input_tokens,
                    output_tokens: session.output_tokens,
                    ..ModelUsage::new(session.model)
                }),
            )
            .await?;

        // Create the worktree directory so the session shows a valid folder.
        std::fs::create_dir_all(wt_dir.join(&session.id[..8]))?;
    }

    database
        .sessions()
        .update_session_status_with_timing_at(
            "a1b2c3d4-0002",
            "InProgress",
            PINNED_CLOCK_UNIX_SECONDS - 4,
        )
        .await?;
    database
        .sessions()
        .append_session_message(
            "a1b2c3d4-0001",
            SessionMessageKind::UserPrompt,
            "Fix the auth token refresh race that logs users out when sessions expire.",
        )
        .await?;
    database
        .sessions()
        .append_session_message(
            "a1b2c3d4-0001",
            SessionMessageKind::AssistantAnswer,
            "Implemented a single-flight token refresh path and added regression coverage for \
             concurrent expiry.\n\n- Reuses one in-flight refresh across requests\n- Retries the \
             original request after success\n- Clears credentials only when refresh fails\n\nAll \
             authentication tests pass.",
        )
        .await?;
    database
        .sessions()
        .append_session_message(
            "a1b2c3d4-0001",
            SessionMessageKind::WorkflowNotice,
            "\n[Commit] committed with hash `a1b2c3d`\n",
        )
        .await?;

    Ok(())
}

/// Seeds recent and historical session-creation events for the activity map
/// and Work Pace summaries without adding rows to the visible project.
async fn seed_dashboard_activity(database: &Database, activity_project_id: i64) -> MarketingResult {
    let day_seconds = 86_400_i64;
    let active_day_offsets = [0_i64, 1, 2, 3, 5, 8, 9, 12, 16, 21, 27, 34, 41, 55, 69];

    for (index, day_offset) in active_day_offsets.into_iter().enumerate() {
        let events_for_day = index % 4 + 1;
        for event_index in 0..events_for_day {
            let timestamp = PINNED_CLOCK_UNIX_SECONDS
                .saturating_sub(day_offset.saturating_mul(day_seconds))
                .saturating_sub(i64::try_from(event_index).unwrap_or_default() * 1_800);
            let session_id = format!("showcase-activity-{day_offset:02}-{event_index:02}");
            database
                .sessions()
                .insert_session(
                    &session_id,
                    model_fixture::CODEX_MODEL_ID,
                    "main",
                    "Done",
                    activity_project_id,
                )
                .await?;
            database
                .activity()
                .insert_session_creation_activity_at(&session_id, timestamp)
                .await?;
        }
    }

    Ok(())
}
