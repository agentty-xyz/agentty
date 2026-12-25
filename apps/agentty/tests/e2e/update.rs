//! Automatic Agentty update E2E tests.

use std::os::unix::fs::{PermissionsExt, symlink};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use agentty::infra::db::{DB_DIR, DB_FILE, Database, DbError, SessionPreparationState};
use assert_cmd::cargo::cargo_bin;
use testty::assertion;
use testty::region::Region;
use testty::step::Step;

use crate::common;
use crate::common::{BuilderEnv, FeatureTest, ReleaseGate};

type E2eResult = Result<(), Box<dyn std::error::Error>>;

/// Answer of every call to the held Claude stub.
const HELD_TURN_ANSWER: &str = "Held turn finished";

/// First prompt of a new session sent while a restart waits.
const HELD_FIRST_PROMPT: &str = "Start while the restart waits";

/// Follow-up queued behind the held turn while a restart waits.
const HELD_FOLLOW_UP: &str = "Run after the held turn";

/// Mirrors the private app-task E2E interval override.
const VERSION_CHECK_INTERVAL_MS_ENV_VAR: &str = "AGENTTY_TEST_VERSION_CHECK_INTERVAL_MS";

/// Mirrors the private shell-installer URL the updater downloads.
const SHELL_INSTALLER_URL: &str =
    "https://github.com/agentty-xyz/agentty/releases/latest/download/agentty-installer.sh";

/// Installs an npm stub whose first Agentty lookup per app process returns the
/// running version and whose second lookup exposes a newer release.
fn install_periodic_agentty_update_stub(env: &BuilderEnv) -> E2eResult {
    let npm_path = env.stub_bin.join("npm");
    let npm_script = format!(
        r#"#!/bin/sh
# Keep the semantic run and VHS replay on independent lookup sequences.
lookup_count="$AGENTTY_ROOT/periodic-version-lookups-$PPID"
if [ "$1" = "view" ] && [ "$2" = "agentty" ]; then
  if [ -f "$lookup_count" ]; then
    printf '"999.0.0"'
  else
    : > "$lookup_count"
    printf '"{}"'
  fi
  exit 0
fi
if [ "$1" = "root" ] && [ "$2" = "--global" ]; then
  printf '%s' "$AGENTTY_ROOT/global-node-modules"
  exit 0
fi
if [ "$1" = "i" ] && [ "$2" = "-g" ] && [ "$3" = "agentty@latest" ]; then
  sleep 4
  # Put the new version at the launch path, as installers do, once.
  replacement="$AGENTTY_E2E_RESTART_BINARY.new"
  if [ -n "$AGENTTY_E2E_RESTART_BINARY" ] && [ -f "$replacement" ]; then
    mv "$replacement" "$AGENTTY_E2E_RESTART_BINARY"
  fi
  exit 0
fi
exit 1
"#,
        env!("CARGO_PKG_VERSION")
    );
    std::fs::write(&npm_path, npm_script)?;
    // The PTY child retains the test process's UID, so owner execution is
    // sufficient.
    std::fs::set_permissions(&npm_path, std::fs::Permissions::from_mode(0o700))?;

    for manager in ["bun", "pnpm"] {
        let path = env.stub_bin.join(manager);
        std::fs::write(&path, "#!/bin/sh\nexit 1\n")?;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o700))?;
    }

    Ok(())
}

/// Starts on the deterministic Sessions tab and installs the periodic npm
/// fixture before the application launches.
async fn setup_periodic_agentty_update(env: &BuilderEnv) -> E2eResult {
    common::seed_active_project_setting(env).await?;
    install_periodic_agentty_update_stub(env)?;
    let binary_directory = env
        .agentty_root
        .join("global-node-modules/agentty/node_modules/.bin_real");
    std::fs::create_dir_all(&binary_directory)?;
    symlink(cargo_bin("agentty"), binary_directory.join("agentty"))?;

    Ok(())
}

/// Verify that a newer version discovered on a periodic tick visibly updates
/// Agentty after the startup lookup reported no upgrade.
#[tokio::test]
async fn test_periodic_auto_update() -> E2eResult {
    // Arrange, Act, Assert
    FeatureTest::new("periodic_auto_update")
        .with_git()
        .setup(|env| Box::pin(async move { setup_periodic_agentty_update(env).await }))
        .env(VERSION_CHECK_INTERVAL_MS_ENV_VAR, "6000")
        .zola(
            "Periodic automatic updates",
            "See Agentty install newly published versions while it remains open.",
            15,
        )
        .run(
            |scenario| {
                scenario
                    .compose(&common::wait_for_agentty_startup())
                    .wait_for_text("Updating to v999.0.0...", 15000)
                    .viewing_pause_ms(1500)
                    .capture_labeled(
                        "updating",
                        "Periodic check installing the newly published version",
                    )
                    .wait_for_text("Updated to v999.0.0", 10000)
                    .wait_for_stable_frame(300, 5000)
                    .viewing_pause_ms(1500)
                    .capture_labeled("updated", "Periodic update complete with restart guidance")
            },
            |frame, report| {
                Box::pin(async move {
                    let full = Region::full(frame.cols(), frame.rows());
                    assertion::assert_text_in_region(frame, "Updated to v999.0.0", &full);
                    assertion::assert_text_in_region(frame, "restart to use new version", &full);

                    let updating_capture = report
                        .captures
                        .iter()
                        .find(|capture| capture.label == "updating")
                        .expect("missing periodic update capture");
                    let updating_frame = common::frame_from_capture(updating_capture);
                    let updating_region =
                        Region::full(updating_frame.cols(), updating_frame.rows());
                    assertion::assert_text_in_region(
                        &updating_frame,
                        "Updating to v999.0.0...",
                        &updating_region,
                    );
                })
            },
        )
        .await?;

    Ok(())
}

/// Installs a Claude stub whose every call waits on `hold`, a
/// [`ReleaseGate::shell_wait`] statement, before it answers.
async fn install_held_claude_stub(env: &BuilderEnv, hold: &str) -> E2eResult {
    let claude_path = env.stub_bin.join("claude");
    let script = format!(
        r#"#!/bin/sh
if [ "$1" = "update" ]; then exit 0; fi
if [ "$1" = "--version" ]; then printf 'claude 0.0.0-test\n'; exit 0; fi
IFS= read -r prompt
{hold}
printf '%s\n' '{{"type":"system","subtype":"init"}}'
printf '%s\n' '{{"type":"assistant","message":{{"role":"assistant","content":[{{"type":"text","text":"{HELD_TURN_ANSWER}"}}]}}}}'
printf '%s\n' '{{"type":"result","subtype":"success","result":"{{\"answer\":\"{HELD_TURN_ANSWER}\",\"questions\":[]}}","usage":{{"input_tokens":5,"output_tokens":9}}}}'
"#
    );
    std::fs::write(&claude_path, script)?;
    std::fs::set_permissions(&claude_path, std::fs::Permissions::from_mode(0o750))?;

    crate::session::fixture::seed_project_settings(
        env,
        &[("DefaultSmartModel", "claude-haiku-5-5")],
    )
    .await
}

/// Breaks the pinned clock's timestamp ties by insertion order: each new
/// session gets a later creation second, so with equal `updated_at` the
/// newest session lists first.
async fn order_sessions_by_creation(env: &BuilderEnv) -> E2eResult {
    let database = common::open_database(env).await?;
    sqlx::query(
        "CREATE TRIGGER e2e_order_sessions_by_creation AFTER INSERT ON session BEGIN UPDATE \
         session SET created_at = created_at + (SELECT COUNT(*) FROM session) WHERE id = NEW.id; \
         END",
    )
    .execute(database.pool())
    .await?;

    Ok(())
}

/// Sets `is_ready` once `database` records `session_count` sessions whose
/// workspaces are all set up.
///
/// A first prompt sent earlier is saved with the setup and opens the chat
/// instead of staying in the composer, and the composer does not show which
/// of the two a prompt would do. A failed read, such as of a busy database,
/// counts as not ready and is tried again.
async fn watch_ready_workspaces(
    database: Database,
    session_count: usize,
    is_ready: Arc<AtomicBool>,
) {
    while !matches!(
        has_ready_workspaces(&database, session_count).await,
        Ok(true)
    ) {
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    is_ready.store(true, Ordering::Release);
}

/// Returns whether `database` records exactly `session_count` sessions whose
/// workspaces are all set up.
///
/// # Errors
/// Returns an error when the sessions cannot be read.
async fn has_ready_workspaces(database: &Database, session_count: usize) -> Result<bool, DbError> {
    let sessions = database.sessions();
    let rows = sessions.load_sessions().await?;
    for row in &rows {
        let preparation = sessions.load_session_preparation(&row.id).await?;
        if preparation.is_some_and(|row| row.state != SessionPreparationState::Ready) {
            return Ok(false);
        }
    }

    Ok(rows.len() == session_count)
}

/// Waits until [`watch_ready_workspaces`] sets `is_ready`.
fn wait_for_ready_workspaces(is_ready: Arc<AtomicBool>) -> Step {
    Step::eventually(
        Duration::from_secs(30),
        Duration::from_millis(50),
        move |frame| {
            if is_ready.load(Ordering::Acquire) {
                return Ok(());
            }

            assertion::match_text_in_region(
                frame,
                "every session's workspace is ready",
                &Region::full(frame.cols(), frame.rows()),
            )
        },
    )
}

/// Verify that `R` while a turn runs offers to restart once it ends, that
/// the status bar then says what the restart waits for, that a new
/// session's first prompt is refused and stays in the composer meanwhile,
/// that leaving that composer with `Esc` keeps the session, that Agentty
/// restarts by itself, as the idle restart does, once the scripted turn
/// ends, and that the refused prompt is the session's draft in the new
/// version.
#[tokio::test]
async fn test_restart_once_the_running_turn_ends() -> E2eResult {
    // Arrange
    let binary = restartable_binary()?;
    let turn = ReleaseGate::new()?;
    let hold = turn.shell_wait();
    let is_ready = Arc::new(AtomicBool::new(false));
    let setup_is_ready = Arc::clone(&is_ready);

    // Act, Assert
    FeatureTest::new("restart_once_the_running_turn_ends")
        .with_git()
        .binary(binary.path.clone())
        .setup(move |env| {
            Box::pin(async move {
                setup_periodic_agentty_update(env).await?;
                install_held_claude_stub(env, &hold).await?;

                order_sessions_by_creation(env).await?;
                // The watcher outlives the shared fixture pool, so it keeps its
                // own.
                let db_path = env.agentty_root.join(DB_DIR).join(DB_FILE);
                let database = common::open_fixture_database(&db_path).await?;
                tokio::spawn(watch_ready_workspaces(database, 2, setup_is_ready));

                Ok(())
            })
        })
        .env(VERSION_CHECK_INTERVAL_MS_ENV_VAR, "1000")
        .env(
            "AGENTTY_E2E_RESTART_BINARY",
            binary.path.display().to_string(),
        )
        .run(
            move |scenario| {
                scenario
                    .compose(&common::wait_for_agentty_startup())
                    .compose(&common::create_session_with_prompt_and_return_to_list(
                        "Keep this turn running",
                    ))
                    .wait_for_text("Updated to v999.0.0", 15000)
                    .write_text("R")
                    .wait_for_text("Restart When Idle", 5000)
                    .capture_labeled("offer", "Restart offers to wait for the running turn")
                    .press_key("y")
                    .wait_for_text("Restart into v999.0.0 waits for", 5000)
                    .capture_labeled("pending", "The status bar shows the pending restart")
                    .press_key("a")
                    .press_key("Enter")
                    .step(common::wait_for_prompt_composer())
                    .write_text(HELD_FIRST_PROMPT)
                    .wait_for_text(HELD_FIRST_PROMPT, 3000)
                    .step(wait_for_ready_workspaces(is_ready))
                    .press_key("Enter")
                    .wait_for_text("Agentty restarts into", 5000)
                    .capture_labeled(
                        "held_prompt",
                        "A first prompt refused while the restart waits stays in the composer",
                    )
                    // Leaving with Esc keeps the new session and its draft.
                    .press_key("Esc")
                    .wait_for_text("Projects | Sessions", 5000)
                    .wait_for_text("No title", 5000)
                    .compose(&turn.release())
                    .wait_for_text("Updating to v999.0.0...", 20000)
                    .capture_labeled("restarted", "Agentty restarted once the turn ended")
                    // With timestamps tied by the pinned clock, the draft,
                    // created last, lists first and is selected on startup.
                    .wait_for_text("No title", 5000)
                    .wait_for_stable_frame(300, 3000)
                    .press_key("Enter")
                    .wait_for_text("Enter: send", 5000)
                    .wait_for_text(HELD_FIRST_PROMPT, 5000)
                    .capture_labeled(
                        "restored",
                        "The refused first prompt carried over as the session's draft",
                    )
            },
            |frame, report| {
                Box::pin(async move {
                    let full = Region::full(frame.cols(), frame.rows());
                    assertion::assert_text_in_region(frame, HELD_FIRST_PROMPT, &full);
                    let restarted = report
                        .captures
                        .iter()
                        .find(|capture| capture.label == "restarted")
                        .expect("missing restarted capture");
                    let restarted = common::frame_from_capture(restarted);
                    assertion::assert_not_visible(&restarted, "waits for");
                    for (label, text) in [
                        ("offer", "Still running: the turn in"),
                        ("pending", "Restart into v999.0.0 waits for the turn in"),
                        ("held_prompt", HELD_FIRST_PROMPT),
                        ("held_prompt", "Tab: focus | Enter: send"),
                        // The restarted process checks for updates again.
                        ("restarted", "Updating to v999.0.0..."),
                    ] {
                        let capture = report
                            .captures
                            .iter()
                            .find(|capture| capture.label == label)
                            .expect("missing restart capture");
                        let captured_frame = common::frame_from_capture(capture);
                        let region = Region::full(captured_frame.cols(), captured_frame.rows());
                        assertion::assert_text_in_region(&captured_frame, text, &region);
                    }
                })
            },
        )
        .await?;

    Ok(())
}

/// Verify that a follow-up sent while a restart waits stays queued with a
/// `[Restart]` notice, and that cancelling the restart with `R` clears the
/// status-bar notice and lets the queued prompt run once the turn ends.
#[tokio::test]
async fn test_cancelling_a_waiting_restart_starts_queued_prompts() -> E2eResult {
    // Arrange
    let binary = restartable_binary()?;
    let turn = ReleaseGate::new()?;
    let hold = turn.shell_wait();

    // Act, Assert
    FeatureTest::new("cancelling_a_waiting_restart_starts_queued_prompts")
        .with_git()
        .binary(binary.path.clone())
        .setup(move |env| {
            Box::pin(async move {
                setup_periodic_agentty_update(env).await?;

                install_held_claude_stub(env, &hold).await
            })
        })
        .env(VERSION_CHECK_INTERVAL_MS_ENV_VAR, "1000")
        .env(
            "AGENTTY_E2E_RESTART_BINARY",
            binary.path.display().to_string(),
        )
        .run(
            move |scenario| {
                scenario
                    .compose(&common::wait_for_agentty_startup())
                    .compose(&common::create_session_with_prompt_and_return_to_list(
                        "Keep this turn running",
                    ))
                    .wait_for_text("Updated to v999.0.0", 15000)
                    .write_text("R")
                    .wait_for_text("Restart When Idle", 5000)
                    .press_key("y")
                    .wait_for_text("Restart into v999.0.0 waits for", 5000)
                    .compose(&common::open_selected_session_view())
                    .press_key("Enter")
                    .step(common::wait_for_prompt_composer())
                    .write_text(HELD_FOLLOW_UP)
                    .wait_for_text(HELD_FOLLOW_UP, 3000)
                    .press_key("Enter")
                    .wait_for_text("≡ queued ›", 5000)
                    .wait_for_text("[Restart]", 5000)
                    .capture_labeled("held", "The follow-up waits in the queue for the restart")
                    .compose(&common::return_to_session_list())
                    .write_text("R")
                    .step(common::wait_for_frame_text(&["Sessions"], &["waits for"]))
                    .capture_labeled("cancelled", "Cancelling the restart clears its notice")
                    .compose(&turn.release())
                    .compose(&common::open_selected_session_view())
                    .step(Step::eventually(
                        Duration::from_secs(20),
                        Duration::from_millis(50),
                        |frame| {
                            let full = Region::full(frame.cols(), frame.rows());
                            assertion::match_text_in_region(frame, HELD_FOLLOW_UP, &full)?;
                            assertion::match_not_visible(frame, "≡ queued")?;
                            if frame.find_text(HELD_TURN_ANSWER).len() >= 2 {
                                return Ok(());
                            }

                            assertion::match_text_in_region(
                                frame,
                                "the queued follow-up answered too",
                                &full,
                            )
                        },
                    ))
                    .capture_labeled("started", "The queued follow-up ran after the turn")
            },
            |frame, report| {
                Box::pin(async move {
                    let full = Region::full(frame.cols(), frame.rows());
                    assertion::assert_text_in_region(frame, HELD_FOLLOW_UP, &full);
                    assertion::assert_not_visible(frame, "≡ queued");
                    assert!(frame.find_text(HELD_TURN_ANSWER).len() >= 2);
                    let cancelled = report
                        .captures
                        .iter()
                        .find(|capture| capture.label == "cancelled")
                        .expect("missing cancelled capture");
                    let cancelled = common::frame_from_capture(cancelled);
                    assertion::assert_not_visible(&cancelled, "waits for");
                })
            },
        )
        .await?;

    Ok(())
}

/// Draft typed into a new session's composer before the restart.
const RESTART_DRAFT_TEXT: &str = "Keep this draft across the restart";

/// Verify that an installed update offers `R` to restart, asks first, and
/// replaces the process: the restarted app runs its startup update check
/// again, which the finished process never repeats.
///
/// The npm stub's install renames a script over the launch path, which
/// reports v999.0.0 and runs the built binary, so the restart is offered
/// only because the new binary reports the new version.
#[tokio::test]
async fn test_restart_into_installed_update() -> E2eResult {
    // Arrange
    let binary = restartable_binary()?;

    // Act, Assert
    FeatureTest::new("restart_into_installed_update")
        .with_git()
        .binary(binary.path.clone())
        .setup(|env| Box::pin(async move { setup_periodic_agentty_update(env).await }))
        .env(VERSION_CHECK_INTERVAL_MS_ENV_VAR, "1000")
        .env(
            "AGENTTY_E2E_RESTART_BINARY",
            binary.path.display().to_string(),
        )
        .run(
            |scenario| {
                scenario
                    .compose(&common::wait_for_agentty_startup())
                    .wait_for_text("Updated to v999.0.0", 15000)
                    .press_key("?")
                    .wait_for_text("Restart into new version", 5000)
                    .capture_labeled("help", "Help lists the restart key")
                    .press_key("q")
                    .step(common::wait_for_frame_text(&["Agentty"], &["Keybindings"]))
                    .write_text("R")
                    .wait_for_text("Confirm Restart", 5000)
                    .capture_labeled("confirm", "Restart asks first")
                    .press_key("y")
                    .wait_for_text("Updating to v999.0.0...", 15000)
                    .capture_labeled("restarted", "Restarted process checks for updates")
            },
            |frame, report| {
                Box::pin(async move {
                    let full = Region::full(frame.cols(), frame.rows());
                    assertion::assert_text_in_region(frame, "Updating to v999.0.0...", &full);
                    // The same project and tab reopen after the restart.
                    assertion::assert_text_in_region(frame, "No sessions. Press 'a'", &full);
                    assertion::assert_text_in_region(frame, "~/test-project", &full);
                    for (label, text) in [
                        ("help", "Restart into new version"),
                        ("confirm", "Restart into v999.0.0?"),
                    ] {
                        let capture = report
                            .captures
                            .iter()
                            .find(|capture| capture.label == label)
                            .expect("missing restart capture");
                        let captured_frame = common::frame_from_capture(capture);
                        let region = Region::full(captured_frame.cols(), captured_frame.rows());
                        assertion::assert_text_in_region(&captured_frame, text, &region);
                    }
                })
            },
        )
        .await?;

    Ok(())
}

/// Verify that an unsent composer draft survives a restart: a draft typed
/// into a new session and left with `q` is back in the composer when the
/// restarted app reopens that session.
#[tokio::test]
async fn test_restart_keeps_composer_draft() -> E2eResult {
    // Arrange
    let binary = restartable_binary()?;

    // Act, Assert
    FeatureTest::new("restart_keeps_composer_draft")
        .with_git()
        .binary(binary.path.clone())
        .setup(|env| Box::pin(async move { setup_periodic_agentty_update(env).await }))
        .env(VERSION_CHECK_INTERVAL_MS_ENV_VAR, "1000")
        .env(
            "AGENTTY_E2E_RESTART_BINARY",
            binary.path.display().to_string(),
        )
        .run(
            |scenario| {
                scenario
                    .compose(&common::wait_for_agentty_startup())
                    .wait_for_text("Updated to v999.0.0", 15000)
                    .compose(&common::open_new_session_prompt())
                    .write_text(RESTART_DRAFT_TEXT)
                    .wait_for_text(RESTART_DRAFT_TEXT, 5000)
                    .press_key("Tab")
                    .wait_for_text("j/k: scroll", 5000)
                    .press_key("q")
                    // Only the list renders the tab bar.
                    .wait_for_text("| Settings", 5000)
                    .wait_for_stable_frame(300, 3000)
                    .write_text("R")
                    .wait_for_text("Confirm Restart", 5000)
                    .press_key("y")
                    .wait_for_text("Updating to v999.0.0...", 15000)
                    .capture_labeled("restarted", "The restarted app lists the session")
                    .press_key("Enter")
                    .wait_for_text("Enter: send", 5000)
                    .wait_for_text(RESTART_DRAFT_TEXT, 5000)
                    .capture_labeled("restored", "Reopening the session restores the draft")
            },
            |frame, report| {
                Box::pin(async move {
                    let full = Region::full(frame.cols(), frame.rows());
                    assertion::assert_text_in_region(frame, RESTART_DRAFT_TEXT, &full);
                    let restarted = report
                        .captures
                        .iter()
                        .find(|capture| capture.label == "restarted")
                        .expect("missing restart capture");
                    let restarted_frame = common::frame_from_capture(restarted);
                    let region = Region::full(restarted_frame.cols(), restarted_frame.rows());
                    assertion::assert_text_in_region(
                        &restarted_frame,
                        "Updating to v999.0.0...",
                        &region,
                    );
                })
            },
        )
        .await?;

    Ok(())
}

/// Launch path of a binary whose installed update reports v999.0.0, with
/// the directory that holds it.
struct RestartableBinary {
    _directory: tempfile::TempDir,
    path: std::path::PathBuf,
}

/// Links the built binary at a launch path and stages the "new version" the
/// npm stub's install renames over it: a script that reports v999.0.0 and
/// otherwise runs the built binary, which the restarted process then runs
/// from its own path.
fn restartable_binary() -> Result<RestartableBinary, Box<dyn std::error::Error>> {
    let binary_directory = tempfile::tempdir()?;
    let binary = binary_directory.path().join("agentty");
    symlink(cargo_bin("agentty"), &binary)?;
    let replacement = binary_directory.path().join("agentty.new");
    std::fs::write(
        &replacement,
        format!(
            "#!/bin/sh\nif [ \"$1\" = --version ]; then echo 'agentty 999.0.0'; exit 0; fi\nexec \
             '{}' \"$@\"\n",
            cargo_bin("agentty").display()
        ),
    )?;
    std::fs::set_permissions(&replacement, std::fs::Permissions::from_mode(0o700))?;

    Ok(RestartableBinary {
        _directory: binary_directory,
        path: binary,
    })
}

/// Installs the receipt and binary link of a shell install below the isolated
/// home, plus a `curl` stub that serves an installer which succeeds only for
/// the receipt's prefix with `PATH` changes disabled.
///
/// The npm stub from [`install_periodic_agentty_update_stub`] still reports
/// versions, but no package manager installed the running binary.
async fn setup_shell_installation_update(env: &BuilderEnv) -> E2eResult {
    common::seed_active_project_setting(env).await?;
    install_periodic_agentty_update_stub(env)?;
    let prefix = env.home_dir.join(".local");
    std::fs::create_dir_all(prefix.join("bin"))?;
    symlink(cargo_bin("agentty"), prefix.join("bin/agentty"))?;
    let receipt_dir = env.config_dir().join("agentty");
    std::fs::create_dir_all(&receipt_dir)?;
    let receipt = serde_json::json!({
        "binaries": ["agentty"],
        "install_layout": "cargo-home",
        "install_prefix": prefix,
        "modify_path": true,
        "provider": { "source": "ag-release", "version": "0.1.0" },
        "source": { "app_name": "agentty", "name": "agentty", "owner": "agentty-xyz" },
        "version": env!("CARGO_PKG_VERSION"),
    });
    std::fs::write(
        receipt_dir.join("agentty-receipt.json"),
        receipt.to_string(),
    )?;

    let installer_path = env.stub_bin.join("agentty-installer.sh");
    let installer = format!(
        "[ \"$AGENTTY_INSTALL_DIR\" = '{}' ] && [ \"$AGENTTY_NO_MODIFY_PATH\" = 1 ]\n",
        prefix.display()
    );
    std::fs::write(&installer_path, installer)?;
    let curl_path = env.stub_bin.join("curl");
    let curl_script = format!(
        r#"#!/bin/sh
for argument in "$@"; do
  if [ "$previous" = --output ]; then output=$argument; fi
  previous=$argument
done
[ "$previous" = {SHELL_INSTALLER_URL} ] || exit 1
cp '{}' "$output"
"#,
        installer_path.display()
    );
    std::fs::write(&curl_path, curl_script)?;
    std::fs::set_permissions(&curl_path, std::fs::Permissions::from_mode(0o700))?;

    Ok(())
}

/// Verify that a shell install updates in the background by rerunning the
/// downloaded installer for the receipt's prefix.
#[tokio::test]
async fn test_shell_installation_auto_update() -> E2eResult {
    // Arrange, Act, Assert
    FeatureTest::new("shell_installation_auto_update")
        .with_git()
        .setup(|env| Box::pin(async move { setup_shell_installation_update(env).await }))
        .env(VERSION_CHECK_INTERVAL_MS_ENV_VAR, "1000")
        .run(
            |scenario| {
                scenario
                    .compose(&common::wait_for_agentty_startup())
                    .wait_for_text("Updated to v999.0.0", 15000)
                    .capture_labeled("updated", "Shell installer update complete")
            },
            |frame, _| {
                Box::pin(async move {
                    let full = Region::full(frame.cols(), frame.rows());
                    assertion::assert_text_in_region(frame, "Updated to v999.0.0", &full);
                    assertion::assert_text_in_region(frame, "restart to use new version", &full);
                })
            },
        )
        .await?;

    Ok(())
}

/// Unknown installation provenance displays manual guidance in the terminal.
#[tokio::test]
async fn test_unknown_installation_manual_update() -> E2eResult {
    // Arrange, Act, Assert
    FeatureTest::new("unknown_installation_manual_update")
        .with_git()
        .setup(|env| {
            Box::pin(async move {
                common::seed_active_project_setting(env).await?;
                install_periodic_agentty_update_stub(env)
            })
        })
        .env(VERSION_CHECK_INTERVAL_MS_ENV_VAR, "1000")
        .run(
            |scenario| {
                scenario
                    .compose(&common::wait_for_agentty_startup())
                    .wait_for_text("rerun your original install command", 15000)
                    .capture_labeled("manual-update", "Original installer required")
            },
            |frame, _| {
                Box::pin(async move {
                    let full = Region::full(frame.cols(), frame.rows());
                    assertion::assert_text_in_region(frame, "v999.0.0 available", &full);
                    assertion::assert_text_in_region(
                        frame,
                        "rerun your original install command",
                        &full,
                    );
                })
            },
        )
        .await?;

    Ok(())
}
