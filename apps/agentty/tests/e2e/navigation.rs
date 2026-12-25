//! Navigation E2E tests: tab cycling, reverse tab cycling, and help overlay.

use ag_session::test_support as model_fixture;
use agentty::infra::db::{DB_DIR, DB_FILE, SessionPreparationState, acquire_instance_lock};
use testty::assertion;
use testty::region::Region;

use crate::common;
use crate::common::FeatureTest;

type E2eResult = Result<(), Box<dyn std::error::Error>>;

/// A contending CLI must exit before startup recovery mutates live work.
#[tokio::test]
async fn second_instance_preserves_live_operations() -> E2eResult {
    // Arrange
    let root = tempfile::tempdir()?;
    let _owner = acquire_instance_lock(root.path()).await?;
    let database = common::open_fixture_database(&root.path().join(DB_DIR).join(DB_FILE)).await?;
    let project_id = database
        .projects()
        .upsert_project("live-project", None)
        .await?;
    database
        .sessions()
        .insert_session(
            "live",
            model_fixture::CODEX_MODEL_ID,
            "main",
            "InProgress",
            project_id,
        )
        .await?;
    database
        .sessions()
        .insert_session_preparation("live", "main")
        .await?;
    database
        .operations()
        .insert_session_operation("live-turn", "live", "rebase")
        .await?;
    database
        .operations()
        .mark_session_operation_running("live-turn")
        .await?;

    // Act
    let output = tokio::time::timeout(
        std::time::Duration::from_secs(10),
        tokio::process::Command::new(assert_cmd::cargo::cargo_bin!("agentty"))
            .arg("--no-update")
            .env("AGENTTY_ROOT", root.path())
            .current_dir(root.path())
            .kill_on_drop(true)
            .output(),
    )
    .await??;

    // Assert
    assert!(!output.status.success());
    assert!(
        String::from_utf8_lossy(&output.stderr)
            .contains("Another Agentty instance is already using")
    );
    assert_eq!(
        database
            .sessions()
            .load_session("live")
            .await?
            .expect("live session")
            .status,
        "InProgress"
    );
    assert_eq!(
        database
            .sessions()
            .load_session_preparation("live")
            .await?
            .expect("live preparation")
            .state,
        SessionPreparationState::Preparing
    );
    let operations = database
        .operations()
        .load_unfinished_session_operations()
        .await?;
    assert_eq!(operations.len(), 1);
    assert_eq!(operations[0].status, "running");
    assert!(!operations[0].cancel_requested);

    Ok(())
}

/// Verify that agentty startup renders the Sessions tab when an active
/// project already exists.
///
/// Launches agentty in a clean environment and asserts that the expected
/// tabs and labels appear in the correct regions with appropriate styling.
#[tokio::test]
async fn startup_shows_sessions_tab_for_active_project() -> E2eResult {
    // Arrange, Act, Assert
    FeatureTest::new("startup")
        .with_git()
        .setup(|env| Box::pin(async move { common::seed_active_project_setting(env).await }))
        .zola(
            "Startup",
            "Launch agentty and land on the session list in seconds.",
            10,
        )
        .run(
            |scenario| {
                scenario
                    .compose(&common::wait_for_settled_agentty_startup())
                    .viewing_pause_ms(3000)
                    .capture_labeled("startup", "Initial render with Sessions tab")
            },
            |frame, _report| {
                Box::pin(async move {
                    let full = Region::full(frame.cols(), frame.rows());
                    assertion::assert_text_in_region(frame, "Agentty", &full);
                    assertion::assert_text_in_region(frame, "test-project", &full);
                    assertion::assert_text_in_region(frame, "No sessions", &full);
                })
            },
        )
        .await?;

    Ok(())
}

/// Verify that Tab key switches between tabs.
///
/// Starts on Projects tab, presses Tab, and verifies the next tab
/// becomes selected while Projects becomes unselected.
#[tokio::test]
async fn tab_key_switches_tabs() -> E2eResult {
    // Arrange, Act, Assert
    FeatureTest::new("tab_switch")
        .with_git()
        .setup(|env| Box::pin(common::seed_projects_startup_tab(env)))
        .zola(
            "Tab switching",
            "Jump between workspace tabs with a single keypress.",
            60,
        )
        .run(
            |scenario| {
                scenario
                    .compose(&common::wait_for_settled_agentty_startup())
                    .viewing_pause_ms(2000)
                    .capture_labeled("before", "Projects tab selected")
                    .compose(&common::switch_to_tab("Sessions"))
                    .viewing_pause_ms(2500)
                    .capture_labeled("after", "Sessions tab selected")
                    // Restore the persisted startup tab before VHS replays the journey.
                    .compose(&common::switch_to_tab("Settings"))
                    .compose(&common::switch_to_tab("Platform"))
                    .compose(&common::switch_to_tab("Projects"))
            },
            |frame, report| {
                Box::pin(async move {
                    assert_eq!(report.captures.len(), 2);
                    let projects_frame = common::frame_from_capture(&report.captures[0]);
                    let projects_full = Region::full(projects_frame.cols(), projects_frame.rows());
                    assertion::assert_text_in_region(&projects_frame, "Activity", &projects_full);
                    let sessions_frame = common::frame_from_capture(&report.captures[1]);
                    let sessions_full = Region::full(sessions_frame.cols(), sessions_frame.rows());
                    assertion::assert_text_in_region(
                        &sessions_frame,
                        "No sessions",
                        &sessions_full,
                    );
                    let full = Region::full(frame.cols(), frame.rows());
                    assertion::assert_text_in_region(frame, "Activity", &full);
                })
            },
        )
        .await?;

    Ok(())
}

/// Verify that pressing Tab cycles through all primary tabs in order.
///
/// Starts on Projects and asserts each successive tab becomes selected:
/// Sessions, Settings, and Platform.
#[tokio::test]
async fn tab_cycles_through_all_tabs() -> E2eResult {
    // Arrange, Act, Assert
    FeatureTest::new("tab_full_cycle")
        .with_git()
        .zola(
            "Full tab cycle",
            "Cycle through every workspace tab in order.",
            70,
        )
        .run(
            |scenario| {
                scenario
                    .compose(&common::wait_for_agentty_startup())
                    .viewing_pause_ms(2000)
                    .compose(&common::switch_to_tab("Sessions"))
                    .viewing_pause_ms(2000)
                    .capture_labeled("sessions", "Sessions tab selected")
                    .compose(&common::switch_to_tab("Settings"))
                    .viewing_pause_ms(2500)
                    .capture_labeled("settings", "Settings tab selected")
                    .compose(&common::switch_to_tab("Platform"))
                    .wait_for_text("Account Signed out", 5000)
                    .viewing_pause_ms(2500)
                    .capture_labeled("platform", "Platform tab selected")
            },
            |frame, report| {
                Box::pin(async move {
                    let full = Region::full(frame.cols(), frame.rows());
                    assertion::assert_text_in_region(frame, "Account Signed out", &full);

                    assert_eq!(
                        report.captures.len(),
                        3,
                        "Expected 3 captures (sessions, settings, platform)"
                    );

                    let sessions_frame = common::frame_from_capture(&report.captures[0]);
                    let sessions_full = Region::full(sessions_frame.cols(), sessions_frame.rows());
                    assertion::assert_text_in_region(
                        &sessions_frame,
                        "No sessions",
                        &sessions_full,
                    );

                    let settings_frame = common::frame_from_capture(&report.captures[1]);
                    let settings_full = Region::full(settings_frame.cols(), settings_frame.rows());
                    assertion::assert_text_in_region(
                        &settings_frame,
                        "Default Smart Model",
                        &settings_full,
                    );
                    let platform_frame = common::frame_from_capture(&report.captures[2]);
                    let platform_full = Region::full(platform_frame.cols(), platform_frame.rows());
                    assertion::assert_text_in_region(
                        &platform_frame,
                        "Account Signed out",
                        &platform_full,
                    );
                    for tab_frame in [&sessions_frame, &settings_frame, &platform_frame] {
                        let top_bar = Region::new(0, 0, tab_frame.cols(), 1);
                        assertion::assert_text_in_region(tab_frame, "?: help", &top_bar);
                    }
                })
            },
        )
        .await?;

    Ok(())
}

/// Verify that pressing `q` opens a quit confirmation dialog.
///
/// The dialog should display the title "Confirm Quit" and the message
/// "Quit agentty?" with selectable options.
#[tokio::test]
async fn quit_shows_confirmation_dialog() -> E2eResult {
    // Arrange, Act, Assert
    FeatureTest::new("quit_confirmation")
        .with_git()
        .setup(|env| Box::pin(common::seed_projects_startup_tab(env)))
        .zola(
            "Quit confirmation",
            "Confirm before quitting to prevent accidental exits.",
            130,
        )
        .run(
            |scenario| {
                scenario
                    .compose(&common::wait_for_settled_agentty_startup())
                    .viewing_pause_ms(2000)
                    .capture_labeled("before", "App running before quit")
                    .compose(&common::open_quit_dialog())
                    .viewing_pause_ms(2500)
                    .capture_labeled("dialog", "Quit confirmation dialog")
            },
            |frame, _report| {
                Box::pin(async move {
                    let full = Region::full(frame.cols(), frame.rows());
                    assertion::assert_text_in_region(frame, "Confirm Quit", &full);
                    assertion::assert_text_in_region(frame, "Quit agentty?", &full);
                })
            },
        )
        .await?;

    Ok(())
}

/// Verify that the top bar shows only the `?: help` hint instead of a
/// per-screen keybinding footer.
#[tokio::test]
async fn startup_shows_help_hint_in_top_bar() -> E2eResult {
    // Arrange, Act, Assert
    FeatureTest::new("help_hint")
        .with_git()
        .setup(|env| Box::pin(common::seed_projects_startup_tab(env)))
        .zola(
            "Help hint",
            "A `?: help` hint in the top bar opens every available shortcut.",
            110,
        )
        .run(
            |scenario| {
                scenario
                    .compose(&common::wait_for_settled_agentty_startup())
                    .viewing_pause_ms(3000)
                    .capture_labeled("startup", "Top bar with the help hint")
            },
            |frame, _report| {
                Box::pin(async move {
                    let top_bar = Region::new(0, 0, frame.cols(), 1);
                    assertion::assert_text_in_region(frame, "?: help", &top_bar);
                    assertion::assert_not_visible(frame, "q: quit");
                })
            },
        )
        .await?;

    Ok(())
}

/// Verify that `BackTab` (Shift+Tab) cycles tabs in reverse order.
///
/// Starts on Projects (first tab), then presses `BackTab` to cycle back
/// through Platform, Settings, Sessions, and Projects.
#[tokio::test]
async fn backtab_cycles_tabs_reverse() -> E2eResult {
    // Arrange, Act, Assert
    FeatureTest::new("backtab_reverse")
        .with_git()
        .zola(
            "Reverse tab navigation",
            "Navigate tabs in reverse with Shift+Tab.",
            80,
        )
        .run(
            |scenario| {
                scenario
                    .compose(&common::wait_for_agentty_startup())
                    .compose(&common::switch_to_tab_reverse("Platform"))
                    .wait_for_text("Account Signed out", 5000)
                    .viewing_pause_ms(2000)
                    .capture_labeled("back_to_platform", "Platform tab after first BackTab")
                    .compose(&common::switch_to_tab_reverse("Settings"))
                    .viewing_pause_ms(2000)
                    .capture_labeled("back_to_settings", "Settings tab after second BackTab")
                    .compose(&common::switch_to_tab_reverse("Sessions"))
                    .viewing_pause_ms(1500)
                    .capture_labeled("back_to_sessions", "Sessions tab after third BackTab")
                    .compose(&common::switch_to_tab_reverse("Projects"))
                    .viewing_pause_ms(2000)
                    .capture_labeled("back_to_projects", "Projects tab after fourth BackTab")
            },
            |frame, report| {
                Box::pin(async move {
                    let full = Region::full(frame.cols(), frame.rows());
                    assertion::assert_text_in_region(frame, "test-project", &full);

                    let platform_frame = common::frame_from_capture(&report.captures[0]);
                    let platform_full = Region::full(platform_frame.cols(), platform_frame.rows());
                    assertion::assert_text_in_region(
                        &platform_frame,
                        "Account Signed out",
                        &platform_full,
                    );

                    let settings_frame = common::frame_from_capture(&report.captures[1]);
                    let settings_full = Region::full(settings_frame.cols(), settings_frame.rows());
                    assertion::assert_text_in_region(
                        &settings_frame,
                        "Default Smart Model",
                        &settings_full,
                    );

                    let sessions_frame = common::frame_from_capture(&report.captures[2]);
                    let sessions_full = Region::full(sessions_frame.cols(), sessions_frame.rows());
                    assertion::assert_text_in_region(
                        &sessions_frame,
                        "No sessions",
                        &sessions_full,
                    );

                    let projects_frame = common::frame_from_capture(&report.captures[3]);
                    let projects_full = Region::full(projects_frame.cols(), projects_frame.rows());
                    assertion::assert_text_in_region(
                        &projects_frame,
                        "test-project",
                        &projects_full,
                    );
                })
            },
        )
        .await?;

    Ok(())
}

/// Verify that `?` opens the help overlay with keybinding content, and
/// `Esc` closes it and restores the previous view.
#[tokio::test]
async fn help_overlay_toggle() -> E2eResult {
    // Arrange, Act, Assert
    FeatureTest::new("help_overlay")
        .with_git()
        .setup(|env| Box::pin(common::seed_projects_startup_tab(env)))
        .zola(
            "Help overlay",
            "Press ? to see available keybindings for the current view.",
            100,
        )
        .run(
            |scenario| {
                scenario
                    .compose(&common::wait_for_settled_agentty_startup())
                    .viewing_pause_ms(2000)
                    .capture_labeled("before", "Normal view before help")
                    .compose(&common::open_help_overlay())
                    .viewing_pause_ms(2500)
                    .capture_labeled("help_open", "Help overlay visible")
                    .press_key("Escape")
                    // The overlay covers this text, so it shows only once closed.
                    .wait_for_text("Active Projects", 5000)
                    .wait_for_stable_frame(300, 3000)
                    .viewing_pause_ms(2000)
                    .capture_labeled("help_closed", "Help overlay dismissed")
            },
            |frame, report| {
                Box::pin(async move {
                    let help_frame = common::frame_from_capture(&report.captures[1]);
                    let full = Region::full(help_frame.cols(), help_frame.rows());
                    assertion::assert_text_in_region(&help_frame, "Keybindings", &full);
                    // The scenario waits for this text to know the overlay
                    // closed.
                    assertion::assert_not_visible(&help_frame, "Active Projects");

                    let restored_full = Region::full(frame.cols(), frame.rows());
                    assertion::assert_text_in_region(frame, "test-project", &restored_full);

                    let closed_text = frame.text_in_region(&restored_full);
                    assert!(
                        !closed_text.contains("Keybindings"),
                        "Help overlay should be dismissed after Esc"
                    );
                })
            },
        )
        .await?;

    Ok(())
}

/// Mouse-wheel reports move menu selection like the arrow keys they replace,
/// so `tmux` panes with mouse reporting keep wheel navigation.
#[tokio::test]
async fn mouse_wheel_moves_menu_selection() -> E2eResult {
    // Arrange
    let wheel_down = "\x1b[<65;10;10M";
    let wheel_up = "\x1b[<64;10;10M";

    FeatureTest::new("mouse_wheel_menu_selection")
        .with_git()
        .run(
            |scenario| {
                // Act
                scenario
                    .compose(&common::wait_for_agentty_startup())
                    .compose(&common::switch_to_tab("Sessions"))
                    .press_key("a")
                    .wait_for_text("Select session type", 5000)
                    .write_text(format!("{wheel_down}{wheel_up}{wheel_down}"))
                    .press_key("Enter")
                    .wait_for_text("Enter: stage draft", 5000)
            },
            |frame, _report| {
                Box::pin(async move {
                    // Assert
                    let full = Region::full(frame.cols(), frame.rows());
                    assertion::assert_text_in_region(frame, "Enter: stage draft", &full);
                })
            },
        )
        .await?;

    Ok(())
}
