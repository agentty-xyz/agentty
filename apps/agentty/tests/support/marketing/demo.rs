//! The marketing demo served at `docs/site/static/demo/demo.gif`.
//!
//! The stage is self-contained: it seeds fake projects and sessions, installs
//! a scripted `claude` stub that emits a canned reply over the stream-json
//! protocol, and a Codex stub whose turn never ends. The journey types
//! `agentty`, lands on a Sessions list with a mixed-agent fleet, starts two
//! sessions backed by different agents, returns to the list, and reopens the
//! Claude session once it has answered.

use std::path::Path;
use std::sync::Arc;

use agentty::db::{DB_DIR, DB_FILE, Database};
use sqlx::sqlite::SqliteConnectOptions;
use sqlx::{ConnectOptions, Connection, Executor};

use super::{Canvas, DRACULA, MarketingResult, Settle, Stage, Step};
use crate::clock::PINNED_CLOCK_UNIX_SECONDS;

/// The demo's hero canvas: taller than the feature canvas, padded, and in
/// the `Dracula` theme.
pub(super) const CANVAS: Canvas = Canvas {
    font_size: 20,
    framerate: 30,
    height: 900,
    padding: 28,
    theme: DRACULA,
    width: 1600,
};

/// Proof terminal columns and rows, about what [`CANVAS`] fits.
pub(super) const TERMINAL_SIZE: (u16, u16) = (124, 32);

/// The demo journey after `agentty` starts.
///
/// Each session starts from the `New Session` type picker (confirming
/// `Regular`). The first walks the `/model` picker to Codex and selects
/// `gpt-6.1-sol`; its stub keeps the turn running. The second keeps the
/// current Claude default, `claude-fable-5-2`, so two agents work in
/// parallel.
///
/// The pinned wall clock gives both live sessions identical timestamps, so
/// their list order falls back to random session ids. The journey therefore
/// never navigates by row offset: it reopens the Claude session from the
/// list selection, which follows the session it last left.
pub(super) const STEPS: &[Step] = &[
    // The Projects tab lands first; linger on its populated dashboard, move
    // down to agentty, and select it. Enter opens that project's fleet.
    Step::Sleep(2600),
    Step::Capture("projects", Settle::Startup),
    Step::Type("j"),
    Step::Sleep(1300),
    Step::Key("Enter"),
    Step::Sleep(2200),
    Step::Capture("fleet", Settle::Text(&["Refactor request handlers"])),
    // Session 1: New Session picker -> Regular, then choose Codex
    // gpt-6.1-sol, which Codex lists after gpt-6-astra.
    Step::Type("a"),
    Step::Sleep(900),
    Step::Key("Enter"),
    Step::Sleep(500),
    Step::Type("/model"),
    Step::Sleep(500),
    Step::Key("Enter"),
    Step::Sleep(700),
    Step::Key("Down"),
    Step::Sleep(200),
    Step::Key("Down"),
    Step::Sleep(400),
    Step::Key("Enter"),
    Step::Sleep(700),
    Step::Key("Down"),
    Step::Sleep(400),
    Step::Key("Enter"),
    Step::Sleep(700),
    Step::Capture("codex_model", Settle::Text(&["gpt-6.1-sol", GIT_STATUS])),
    Step::Type("Add pagination to the users list endpoint"),
    Step::Sleep(900),
    Step::Key("Enter"),
    Step::Sleep(2500),
    Step::Capture("codex_session", Settle::Text(&["Working", GIT_STATUS])),
    Step::Type("q"),
    Step::Sleep(1500),
    Step::Capture("codex_on_list", Settle::Text(&["InProgress"])),
    // Session 2: New Session picker -> Regular, then open /model, choose
    // Claude, and keep its default claude-fable-5-2 model.
    Step::Type("a"),
    Step::Sleep(900),
    Step::Key("Enter"),
    Step::Sleep(500),
    Step::Type("/model"),
    Step::Sleep(500),
    Step::Key("Enter"),
    Step::Sleep(700),
    Step::Key("Down"),
    Step::Sleep(400),
    Step::Key("Enter"),
    Step::Sleep(700),
    Step::Key("Enter"),
    Step::Sleep(700),
    Step::Capture(
        "claude_model",
        Settle::Text(&["claude/claude-fable-5-2", GIT_STATUS]),
    ),
    Step::Type("Explain how agentty's session commits work"),
    Step::Sleep(900),
    Step::Key("Enter"),
    Step::Sleep(2500),
    Step::Capture(
        "claude_answer",
        Settle::Text(&["No changes to commit", GIT_STATUS]),
    ),
    // Back on the list, the selection stays on the Claude session wherever
    // its row sorts; linger while it moves to Review, then reopen it. The
    // two live rows sort by their random ids, so the proof captures no list
    // that shows both.
    Step::Type("q"),
    Step::Sleep(3500),
    Step::Key("Enter"),
    Step::Sleep(3000),
    Step::Capture(
        "claude_reopened",
        Settle::Text(&["No changes to commit", GIT_STATUS]),
    ),
];

/// Footer a session view shows once its Git status check has finished.
const GIT_STATUS: &str = "✓ main | ✓ wt/";

/// Seeds the demo stage: agent stubs, a second `agentty` project cloned
/// from the working directory, and the database.
pub(super) async fn stage() -> MarketingResult<Stage> {
    let stage = Stage::new()?;
    install_scripted_claude_stub(&stage)?;
    install_scripted_codex_stub(&stage)?;
    stage.install_stub(
        "agy",
        "#!/bin/sh\nif [ \"$1\" = \"--version\" ]; then echo 'agy 1.6.0'; fi\nexit 0\n",
    )?;
    let agentty_project = stage.home.join("agentty");
    stage.git(
        &stage.home,
        &[
            "clone",
            "-q",
            &stage.workdir.display().to_string(),
            &agentty_project.display().to_string(),
        ],
    )?;
    // Without a remote, no sync prompt flashes through the status bar at a
    // moment that depends on host speed.
    stage.git(&agentty_project, &["remote", "remove", "origin"])?;
    stage.warm_agent_stubs()?;
    seed_database(&stage, &agentty_project).await?;

    Ok(stage)
}

/// Installs a `claude` stub that ignores its CLI args, pauses briefly, then
/// emits Claude's `stream-json` protocol output with a canned reply.
fn install_scripted_claude_stub(stage: &Stage) -> MarketingResult {
    // Reply text is hard-coded to match the Claude session's session-commits
    // prompt. The journey uses Codex for its other session, so this canned
    // output never renders anywhere else.
    let reply = r"Each session works on its own worktree branch, and Agentty keeps that branch clean with a single evolving commit per session.

```mermaid
flowchart LR
    A[Base branch] --> B[Session commit S]
    B --> C[S amended each turn]
    C --> D[Synced onto base]
    D --> E[Squash-merged into base]
```";
    let response = serde_json::json!({
        "answer": reply,
        "questions": [],
        "summary": {
            "turn": "Traced the documented workflow and implementation for worktree creation, commit amendment, sync, publishing, and merge.",
            "session": "Explained Agentty’s session commit model; no workspace files were changed."
        }
    });
    let assistant_event = serde_json::json!({
        "type": "assistant",
        "message": {
            "role": "assistant",
            "content": [{"type": "text", "text": reply}]
        }
    });
    let result_event = serde_json::json!({
        "type": "result",
        "subtype": "success",
        "result": response.to_string(),
        "usage": {"input_tokens": 5, "output_tokens": 42}
    });
    let script = format!(
        r#"#!/bin/sh
if [ "$1" = "update" ]; then
    exit 0
fi
if [ "$1" = "--version" ]; then
    printf '%s\n' 'claude 2.1.7'
    exit 0
fi
# Read the stream-json prompt message; stdin stays open during the turn.
IFS= read -r prompt
# "Thinking" pause: long enough for the viewer to see InProgress in the
# session and on the list, but short enough (~6s total with the two
# trailing sleeps) that the session reaches Review before the recording
# reopens it.
sleep 4
printf '%s\n' '{{"type":"system","subtype":"init"}}'
sleep 1
printf '%s\n' '{assistant_event}'
sleep 1
printf '%s\n' '{result_event}'
"#
    );

    stage.install_stub("claude", &script)
}

/// Installs a scripted Codex app-server stub that completes bootstrap and
/// leaves the demo's Codex turn running.
fn install_scripted_codex_stub(stage: &Stage) -> MarketingResult {
    let script = r#"#!/bin/sh
if [ "$1" = "update" ]; then
    exit 0
fi
if [ "$1" = "--version" ]; then
    printf '%s\n' 'codex-cli 0.114.0'
    exit 0
fi

extract_id() {
    printf '%s\n' "$1" | sed -n 's/.*"id":"\([^"]*\)".*/\1/p'
}

while IFS= read -r request; do
    case "$request" in
        *'"method":"initialize"'*)
            request_id=$(extract_id "$request")
            printf '{"id":"%s","result":{}}\n' "$request_id"
            ;;
        *'"method":"thread/start"'*)
            request_id=$(extract_id "$request")
            printf '{"id":"%s","result":{"thread":{"id":"demo-thread"}}}\n' "$request_id"
            ;;
        *'"method":"turn/start"'*)
            request_id=$(extract_id "$request")
            printf '{"id":"%s","result":{"turn":{"id":"demo-turn"}}}\n' "$request_id"
            printf '%s\n' '{"method":"turn/started","params":{"turn":{"id":"demo-turn"}}}'
            sleep 60
            ;;
    esac
done
"#;

    stage.install_stub("codex", script)
}

/// Seeds the projects, pre-existing sessions in mixed statuses backed by
/// different agent models, dashboard activity, and a `claude-fable-5-2`
/// default model on the selected `agentty` project.
///
/// Every row is stamped from the pinned clock, so the list order and the
/// ages it shows match on every run. The pre-seeded sessions never run;
/// the list only reads their models to pick each row's agent badge.
async fn seed_database(stage: &Stage, agentty_project: &Path) -> MarketingResult {
    let db_path = stage.agentty_root.join(DB_DIR).join(DB_FILE);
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
        .upsert_setting(ag_session::SettingName::ProjectDiscoveryPromptSeen, "true")
        .await?;

    let selected_project_id = database
        .projects()
        .upsert_project(
            &agentty_project.display().to_string(),
            Some("main".to_string()),
        )
        .await?;
    database
        .projects()
        .touch_project_last_opened(selected_project_id)
        .await?;

    // Pre-register the working directory so Agentty's startup upsert reuses
    // it as the initially active first row.
    database
        .projects()
        .upsert_project(
            &stage.workdir.display().to_string(),
            Some("main".to_string()),
        )
        .await?;

    // Model defaults are stored in `project_setting`, not the global
    // `setting` table. The repo helper is crate-private, so drive a second
    // connection directly against the same SQLite file.
    database.pool().close().await;
    drop(database);
    let mut connection = SqliteConnectOptions::new()
        .filename(&db_path)
        .connect()
        .await?;
    for name in [
        "DefaultSmartModel",
        "DefaultFastModel",
        "DefaultReviewModel",
    ] {
        let query = sqlx::query!(
            r"
INSERT INTO project_setting (project_id, name, value)
VALUES (?, ?, ?)
ON CONFLICT(project_id, name) DO UPDATE SET value = excluded.value
",
            selected_project_id,
            name,
            "claude-fable-5-2"
        );
        connection.execute(query).await?;
    }

    seed_pre_existing_sessions(
        &mut connection,
        selected_project_id,
        &stage.agentty_root,
        PINNED_CLOCK_UNIX_SECONDS,
    )
    .await?;
    seed_dashboard_activity(&mut connection, PINNED_CLOCK_UNIX_SECONDS).await?;

    connection.close().await?;

    Ok(())
}

/// One pre-existing session row: id, title, model, status, base branch,
/// added lines, deleted lines, prompt, and age in seconds.
type SeedSessionRow<'a> = (
    &'a str,
    &'a str,
    &'a str,
    &'a str,
    &'a str,
    i64,
    i64,
    &'a str,
    i64,
);

/// Inserts pre-existing fleet rows into `session` so the list renders with
/// a mix of agents and statuses the moment the demo lands on the Sessions
/// tab.
///
/// Timestamps are anchored a few minutes before `now_seconds` so the list
/// sort order stays stable and the "last updated" labels read plausibly.
///
/// Non-terminal statuses (`Review`, `Question`, etc.) are filtered by
/// `should_skip_missing_folder_session` unless their worktree folder exists
/// on disk, so this also creates empty placeholder directories under
/// `<AGENTTY_ROOT>/wt/<first-8-of-id>/` for every non-`Done`/`Canceled` row.
async fn seed_pre_existing_sessions(
    connection: &mut sqlx::SqliteConnection,
    project_id: i64,
    agentty_root: &Path,
    now_seconds: i64,
) -> MarketingResult {
    let rows: &[SeedSessionRow<'_>] = &[
        (
            "aaaa1111-aaaa-1111-aaaa-111111111111",
            "Refactor request handlers",
            "gemini-4-argon",
            "Review",
            "main",
            89,
            45,
            "Refactor the request handler pipeline to share middleware.",
            600,
        ),
        (
            "bbbb2222-bbbb-2222-bbbb-222222222222",
            "Add dark mode",
            "gpt-5.6-terra",
            "Done",
            "main",
            127,
            33,
            "Add a dark theme with a toggle in settings.",
            3_600,
        ),
        (
            "cccc3333-cccc-3333-cccc-333333333333",
            "Fix auth token refresh",
            "claude-fable-5-2",
            "Done",
            "main",
            42,
            18,
            "Fix the token refresh race that logs users out.",
            7_200,
        ),
    ];

    let wt_base = agentty_root.join("wt");
    for (id, title, model, status, base_branch, added, deleted, prompt, age) in rows {
        let created = now_seconds - age;
        if !matches!(*status, "Done" | "Canceled") {
            std::fs::create_dir_all(wt_base.join(&id[..8]))?;
        }
        let query = sqlx::query!(
            r"
INSERT INTO session (
    id, base_branch, status, project_id, model, title, prompt,
    added_lines, deleted_lines, input_tokens, output_tokens, created_at, updated_at
)
VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)
",
            id,
            base_branch,
            status,
            project_id,
            model,
            title,
            prompt,
            added,
            deleted,
            8_400 + age,
            2_100 + age / 2,
            created,
            created
        );
        connection.execute(query).await?;
    }

    Ok(())
}

/// Seeds recent and historical session-creation events so the opening
/// activity heatmap and work-pace streaks are visibly populated.
async fn seed_dashboard_activity(
    connection: &mut sqlx::SqliteConnection,
    now_seconds: i64,
) -> MarketingResult {
    let day_seconds = 86_400_i64;
    let active_day_offsets = [0_i64, 1, 2, 3, 5, 8, 9, 12, 16, 21, 27, 34, 41, 55, 69];

    for (index, day_offset) in active_day_offsets.into_iter().enumerate() {
        let events_for_day = index % 4 + 1;
        for event_index in 0..events_for_day {
            let timestamp = now_seconds
                .saturating_sub(day_offset.saturating_mul(day_seconds))
                .saturating_sub(i64::try_from(event_index).unwrap_or_default() * 1_800);
            let session_id = format!("demo-activity-{day_offset:02}-{event_index:02}");
            let query = sqlx::query!(
                r"
INSERT INTO session (
    id, agent, model, base_branch, status, title, prompt, created_at, updated_at
)
VALUES (?, 'codex', 'gpt-5.6-sol', 'main', 'Done', 'Dashboard activity seed', '', ?, ?)
ON CONFLICT(id) DO NOTHING
",
                &session_id,
                timestamp,
                timestamp
            );
            connection.execute(query).await?;

            let query = sqlx::query!(
                r"
INSERT INTO session_activity (session_id, created_at)
VALUES (?, ?)
ON CONFLICT(session_id) DO NOTHING
",
                session_id,
                timestamp
            );
            connection.execute(query).await?;
        }
    }

    Ok(())
}
