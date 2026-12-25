//! Settings page E2E tests: content rendering, navigation, and editing.

use agentty::app::Tab;
use agentty::domain::agent::ReasoningLevel;
use agentty::domain::theme::ColorTheme;
use testty::assertion;
use testty::frame::TerminalFrame;
use testty::proof::report::ProofReport;
use testty::region::Region;
use testty::scenario::Scenario;

use crate::common::{BuilderEnv, FeatureTest, SettingsRow};
use crate::test_support::{persist_active_tab_for_test, persist_project_reasoning_levels_for_test};
use crate::{common, selection};

/// Seeds deterministic Claude selector values for settings feature tests.
///
/// Persists the three model selectors to `claude-opus-4-6` so the test can
/// verify Agentty upgrades retired stored model ids to `claude-opus-5-5`
/// before row navigation changes the visible selector values.
async fn seed_settings_navigation_models(
    env: &BuilderEnv,
) -> Result<(), Box<dyn std::error::Error>> {
    seed_settings_models(env, "claude-opus-4-6", false).await?;

    seed_settings_tab(env).await
}

/// Seeds every role to `claude-fable-5-2`, which has no Fast support, and
/// starts on the Settings tab.
async fn seed_settings_models_without_fast_support(
    env: &BuilderEnv,
) -> Result<(), Box<dyn std::error::Error>> {
    seed_settings_models(env, "claude-fable-5-2", false).await?;

    seed_settings_tab(env).await
}

/// Starts both the semantic proof and its recording on the Settings tab.
async fn seed_settings_tab(env: &BuilderEnv) -> Result<(), Box<dyn std::error::Error>> {
    common::seed_active_project_setting(env).await?;
    let database = common::open_database(env).await?;

    persist_active_tab_for_test(&database, Tab::Settings).await?;

    Ok(())
}

/// Seeds deterministic selector values and starts the feature demo on Settings.
async fn seed_settings_dropdown_models(env: &BuilderEnv) -> Result<(), Box<dyn std::error::Error>> {
    seed_settings_models(env, "claude-opus-4-6", true).await
}

/// Seeds every role to one Claude `model` with optional dropdown-demo state.
async fn seed_settings_models(
    env: &BuilderEnv,
    model: &str,
    configure_dropdown_demo: bool,
) -> Result<(), Box<dyn std::error::Error>> {
    let canonical_workdir = env.workdir.canonicalize()?;

    (async {
        let database = common::open_database(env).await?;
        let project_id = database
            .projects()
            .upsert_project(&canonical_workdir.to_string_lossy(), None)
            .await?;
        if configure_dropdown_demo {
            persist_active_tab_for_test(&database, Tab::Settings).await?;
            persist_project_reasoning_levels_for_test(
                &database,
                project_id,
                ReasoningLevel::Low,
                ReasoningLevel::High,
                ReasoningLevel::XHigh,
            )
            .await?;
        }

        for (setting_name, value) in [
            ("DefaultSmartAgent", "claude"),
            ("DefaultFastAgent", "claude"),
            ("DefaultReviewAgent", "claude"),
            ("DefaultSmartModel", model),
            ("DefaultFastModel", model),
            ("DefaultReviewModel", model),
        ] {
            sqlx::query!(
                r"
INSERT INTO project_setting (project_id, name, value)
VALUES (?, ?, ?)
ON CONFLICT(project_id, name) DO UPDATE
SET value = excluded.value
",
                project_id,
                setting_name,
                value
            )
            .execute(database.pool())
            .await?;
        }

        Ok::<(), Box<dyn std::error::Error>>(())
    })
    .await?;

    Ok(())
}

/// Seeds distinct persisted role reasoning levels for model-selector coverage.
async fn seed_settings_model_reasoning_levels(
    env: &BuilderEnv,
) -> Result<(), Box<dyn std::error::Error>> {
    let canonical_workdir = env.workdir.canonicalize()?;

    (async {
        let database = common::open_database(env).await?;
        let project_id = database
            .projects()
            .upsert_project(&canonical_workdir.to_string_lossy(), None)
            .await?;

        persist_project_reasoning_levels_for_test(
            &database,
            project_id,
            ReasoningLevel::High,
            ReasoningLevel::Low,
            ReasoningLevel::XHigh,
        )
        .await?;

        Ok::<(), Box<dyn std::error::Error>>(())
    })
    .await?;

    Ok(())
}

/// Verify that the Settings tab renders all setting rows with labels.
///
/// Navigates to the Settings tab and asserts that the settings table
/// appears with expected role model rows and `Launch Configurations`. It also
/// verifies the Agentty coauthor trailer starts disabled for new projects.
#[tokio::test]
async fn settings_tab_shows_content() {
    // Arrange, Act, Assert
    FeatureTest::new("settings_content")
        .with_git()
        .setup(|env| Box::pin(async move { seed_settings_tab(env).await }))
        .with_stub_only_path()
        .zola(
            "Settings tab",
            "View and configure agent settings like reasoning level and models.",
            150,
        )
        .run(
            |scenario| {
                scenario
                    .compose(&common::wait_for_agentty_startup())
                    .viewing_pause_ms(1500)
                    .wait_for_text("Default Smart Model", 5000)
                    .viewing_pause_ms(3000)
                    .capture_labeled("settings_tab", "Settings tab with all rows")
            },
            |frame, _report| {
                Box::pin(async move {
                    let full = Region::full(frame.cols(), frame.rows());
                    assertion::assert_text_in_region(frame, "Settings", &full);
                    assertion::assert_text_in_region(frame, "Global settings", &full);
                    assertion::assert_text_in_region(frame, "Default Smart Model", &full);
                    assertion::assert_text_in_region(frame, "Default Fast Model", &full);
                    assertion::assert_text_in_region(frame, "Default Review Model", &full);
                    assertion::assert_text_in_region(frame, "antigravity/gemini-4-neon", &full);
                    assertion::assert_text_in_region(frame, "[high]", &full);
                    assertion::assert_text_in_region(frame, "Disabled", &full);
                    assertion::assert_text_in_region(frame, "Launch Configurations", &full);
                    assertion::assert_text_in_region(frame, "Theme", &full);
                    assertion::assert_text_in_region(frame, "Agentty Default", &full);
                })
            },
        )
        .await
        .expect("feature test failed");
}

/// Highlighting follows the selected row across settings sections without a
/// glyph.
#[tokio::test]
async fn settings_selection_highlight() {
    // Arrange, Act, Assert
    FeatureTest::new("settings_selection_highlight")
        .env("NO_COLOR", "")
        .with_terminal_size(100, 24)
        .run(
            |scenario| {
                scenario
                    .compose(&common::wait_for_agentty_startup())
                    .compose(&common::switch_to_tab("Sessions"))
                    .compose(&common::switch_to_tab("Settings"))
                    .capture_labeled("initial", "Highlight on Theme")
                    .press_key("j")
                    .wait_for_stable_frame(200, 3000)
                    .capture_labeled("global", "Highlight on Max Subagents")
                    .press_key("j")
                    .press_key("j")
                    .press_key("j")
                    .wait_for_stable_frame(200, 3000)
                    .capture_labeled("project", "Highlight on Default Smart Model")
                    .press_key("j")
                    .wait_for_stable_frame(200, 3000)
                    .capture_labeled("next_project", "Highlight on Default Fast Model")
                    .press_key("k")
                    .wait_for_stable_frame(200, 3000)
                    .capture_labeled("back_project", "Highlight on Default Smart Model")
            },
            |_frame, report| {
                Box::pin(async move {
                    let selected_labels = [
                        "Theme",
                        "Max Subagents",
                        "Default Smart Model",
                        "Default Fast Model",
                        "Default Smart Model",
                    ];
                    assert_eq!(report.captures.len(), selected_labels.len());
                    for (capture, selected_label) in report.captures.iter().zip(selected_labels) {
                        let frame = common::frame_from_capture(capture);
                        let (foreground, background) =
                            selection::selection_colors(ColorTheme::Current);
                        selection::assert_selected_label(
                            &frame,
                            selected_label,
                            Some((foreground, background)),
                        );
                    }
                })
            },
        )
        .await
        .expect("feature test failed");
}

/// Verify that `j` and `k` navigate through settings rows.
///
/// Opens the Settings tab and presses `j` multiple times to move the
/// selection down, then `k` to move back up. The test confirms the selected
/// row by seeding deterministic retired Opus model values, observing startup
/// migration to `claude-opus-5-5`, and then checking which role reasoning
/// value advances after each dropdown selection.
#[tokio::test]
async fn settings_jk_navigation() {
    // Arrange, Act, Assert
    FeatureTest::new("settings_navigation")
        .with_git()
        .with_terminal_size(100, 24)
        .setup(|env| Box::pin(async move { seed_settings_navigation_models(env).await }))
        .zola(
            "Settings navigation",
            "Navigate settings rows with j/k keys.",
            152,
        )
        .run(
            |scenario| {
                scenario
                    .compose(&common::wait_for_agentty_startup())
                    .wait_for_text("Default Smart Model", 5000)
                    .viewing_pause_ms(2000)
                    .capture_labeled("initial", "Settings tab at first row")
                    .press_key("j")
                    .viewing_pause_ms(1500)
                    .press_key("j")
                    .viewing_pause_ms(1500)
                    .press_key("j")
                    .viewing_pause_ms(1500)
                    .press_key("j")
                    .viewing_pause_ms(1500)
                    .press_key("j")
                    .viewing_pause_ms(1500)
                    .press_key("j")
                    .viewing_pause_ms(1500)
                    .press_key("Enter")
                    .wait_for_text("Select model", 3000)
                    .press_key("Enter")
                    .wait_for_text("Select reasoning level", 3000)
                    .press_key("j")
                    .viewing_pause_ms(1500)
                    .press_key("Enter")
                    .wait_for_text("Select response speed", 3000)
                    .viewing_pause_ms(1500)
                    .press_key("Enter")
                    .wait_for_stable_frame(200, 3000)
                    .viewing_pause_ms(1500)
                    .capture_labeled("moved_down", "Selection moved down three rows")
                    .press_key("k")
                    .viewing_pause_ms(1500)
                    .press_key("Enter")
                    .wait_for_text("Select model", 3000)
                    .press_key("Enter")
                    .wait_for_text("Select reasoning level", 3000)
                    .press_key("j")
                    .viewing_pause_ms(1500)
                    .press_key("Enter")
                    .wait_for_text("Select response speed", 3000)
                    .viewing_pause_ms(1500)
                    .press_key("Enter")
                    .wait_for_stable_frame(200, 3000)
                    .viewing_pause_ms(1500)
                    .capture_labeled("moved_up", "Selection moved back up one row")
            },
            |frame, report| {
                Box::pin(async move {
                    let full = Region::full(frame.cols(), frame.rows());
                    assertion::assert_text_in_region(frame, "Settings", &full);

                    assert_eq!(
                        report.captures.len(),
                        3,
                        "Expected 3 captures (initial, moved_down, moved_up)"
                    );

                    let initial_frame = common::frame_from_capture(&report.captures[0]);
                    assertion::assert_match_count(&initial_frame, "claude-opus-4-6", 0);
                    assertion::assert_match_count(&initial_frame, "claude/claude-opus-5-5", 3);

                    let moved_down_frame = common::frame_from_capture(&report.captures[1]);
                    assertion::assert_match_count(&moved_down_frame, "claude-opus-4-6", 0);
                    assertion::assert_match_count(&moved_down_frame, "claude/claude-opus-5-5", 3);
                    assertion::assert_match_count(&moved_down_frame, "[high, Normal]", 2);
                    assertion::assert_match_count(&moved_down_frame, "[xhigh, Normal]", 1);

                    let moved_up_frame = common::frame_from_capture(&report.captures[2]);
                    assertion::assert_match_count(&moved_up_frame, "claude-opus-4-6", 0);
                    assertion::assert_match_count(&moved_up_frame, "claude/claude-opus-5-5", 3);
                    assertion::assert_match_count(&moved_up_frame, "[high, Normal]", 1);
                    assertion::assert_match_count(&moved_up_frame, "[xhigh, Normal]", 2);
                })
            },
        )
        .await
        .expect("feature test failed");
}

/// Verify that selector settings are edited through dropdowns.
///
/// Opens the Settings tab, moves to the Smart role selector, opens the
/// model dropdown, advances through the reasoning and speed dropdowns, and
/// selects Fast without saving so semantic and VHS runs begin from identical
/// state. Both monochrome and colored passes verify that highlighting moves
/// from `Normal` to `Fast`.
#[tokio::test]
async fn settings_dropdown_selects_value() {
    // Arrange, Act, Assert
    for colors_enabled in [false, true] {
        let feature_name = if colors_enabled {
            "settings_edit_highlight"
        } else {
            "settings_edit"
        };
        let feature = FeatureTest::new(feature_name)
            .with_git()
            .setup(|env| Box::pin(async move { seed_settings_dropdown_models(env).await }));
        let feature = if colors_enabled {
            feature.env("NO_COLOR", "")
        } else {
            feature.zola(
                "Settings editing",
                "Choose model, reasoning, and response-speed defaults.",
                154,
            )
        };
        feature
            .run(settings_dropdown_scenario, move |frame, report| {
                Box::pin(async move {
                    assert_settings_dropdown(frame, report, colors_enabled);
                })
            })
            .await
            .expect("feature test failed");
    }
}

/// Runs the same journey for the published and colored dropdown proofs.
fn settings_dropdown_scenario(scenario: Scenario) -> Scenario {
    scenario
        .compose(&common::wait_for_agentty_startup())
        .wait_for_text("claude/claude-opus-5-5", 5000)
        .viewing_pause_ms(2000)
        .compose(&common::move_to_settings_row(
            SettingsRow::DefaultSmartModel,
        ))
        .wait_for_stable_frame(200, 3000)
        .capture_labeled(
            "before_edit",
            "Smart model, reasoning, and speed before selection",
        )
        .press_key("Enter")
        .wait_for_text("Select model", 3000)
        .wait_for_stable_frame(200, 3000)
        .viewing_pause_ms(1500)
        .capture_labeled("model_dropdown", "Choose the Smart model")
        .press_key("Enter")
        .wait_for_text("Select reasoning level", 3000)
        .wait_for_stable_frame(200, 3000)
        .viewing_pause_ms(1500)
        .capture_labeled("reasoning_dropdown", "Choose Smart model reasoning")
        .press_key("Enter")
        .wait_for_text("Select response speed", 3000)
        .wait_for_stable_frame(200, 3000)
        .viewing_pause_ms(1500)
        .capture_labeled("speed_dropdown", "Choose Smart model response speed")
        .press_key("j")
        .wait_for_text("Fast", 3000)
        .wait_for_stable_frame(200, 3000)
        .viewing_pause_ms(2500)
        .capture_labeled("speed_selected", "Fast response speed selected")
}

fn assert_settings_dropdown(frame: &TerminalFrame, report: &ProofReport, colors_enabled: bool) {
    let full = Region::full(frame.cols(), frame.rows());
    assertion::assert_text_in_region(frame, "Default Smart Model", &full);

    assert_eq!(
        report.captures.len(),
        5,
        "Expected captures before, at all selector stages, and after selection"
    );

    let before_frame = common::frame_from_capture(&report.captures[0]);
    let before_full = Region::full(before_frame.cols(), before_frame.rows());
    assertion::assert_text_in_region(&before_frame, "[low, Normal]", &before_full);

    let model_frame = common::frame_from_capture(&report.captures[1]);
    let model_full = Region::full(model_frame.cols(), model_frame.rows());
    assertion::assert_text_in_region(&model_frame, "Select model", &model_full);
    assertion::assert_text_in_region(&model_frame, "codex/", &model_full);

    let reasoning_frame = common::frame_from_capture(&report.captures[2]);
    let reasoning_full = Region::full(reasoning_frame.cols(), reasoning_frame.rows());
    assertion::assert_text_in_region(&reasoning_frame, "Select reasoning level", &reasoning_full);
    assertion::assert_text_in_region(&reasoning_frame, "low", &reasoning_full);
    assertion::assert_text_in_region(&reasoning_frame, "xhigh", &reasoning_full);
    assertion::assert_text_in_region(&reasoning_frame, "max", &reasoning_full);

    let speed_frame = common::frame_from_capture(&report.captures[3]);
    let speed_full = Region::full(speed_frame.cols(), speed_frame.rows());
    assertion::assert_text_in_region(&speed_frame, "Select response speed", &speed_full);
    assertion::assert_text_in_region(&speed_frame, "Normal", &speed_full);
    assertion::assert_text_in_region(&speed_frame, "Fast", &speed_full);
    assert_response_speed_selection(&speed_frame, "Normal", colors_enabled);

    let selected_frame = common::frame_from_capture(&report.captures[4]);
    let selected_full = Region::full(selected_frame.cols(), selected_frame.rows());
    assertion::assert_text_in_region(&selected_frame, "Select response speed", &selected_full);
    assertion::assert_text_in_region(&selected_frame, "Fast", &selected_full);
    assert_response_speed_selection(&selected_frame, "Fast", colors_enabled);
}

/// Checks the adjacent dropdown options, excluding the model values behind it.
fn assert_response_speed_selection(
    frame: &TerminalFrame,
    selected_label: &str,
    colors_enabled: bool,
) {
    let normal_matches = frame.find_text("Normal");
    let fast_matches = frame.find_text("Fast");
    let options = fast_matches
        .iter()
        .filter_map(|fast| {
            normal_matches
                .iter()
                .find(|normal| {
                    normal.rect.col == fast.rect.col && normal.rect.row + 1 == fast.rect.row
                })
                .map(|normal| (normal, fast))
        })
        .collect::<Vec<_>>();
    assert_eq!(options.len(), 1, "response-speed options must be visible");
    let (normal, fast) = options[0];
    let (foreground, background) = selection::selection_colors(ColorTheme::Current);
    for (label, option) in [("Normal", normal), ("Fast", fast)] {
        if label == selected_label {
            if colors_enabled {
                assert_eq!(option.foreground, Some(foreground), "selected {label}");
                assert_eq!(option.background, Some(background), "selected {label}");
            } else {
                assert_eq!(option.foreground, None, "monochrome {label}");
                assert_eq!(option.background, None, "monochrome {label}");
                assert!(option.style.inverse(), "selected {label} must be inverted");
            }
            assert!(option.style.bold(), "selected {label} must be bold");
        } else if colors_enabled {
            assert_ne!(option.background, Some(background), "unselected {label}");
        } else {
            assert!(
                !option.style.inverse(),
                "unselected {label} must not be inverted"
            );
        }
    }
}

/// Verify that the global `Max Subagents` row offers the supported limits,
/// saves the selected one, and says it applies after restart.
#[tokio::test]
async fn settings_max_subagents_selects_limit() {
    // Arrange, Act, Assert
    FeatureTest::new("settings_max_subagents")
        .with_git()
        .setup(|env| Box::pin(async move { seed_settings_tab(env).await }))
        .run(
            |scenario| {
                scenario
                    .compose(&common::wait_for_agentty_startup())
                    .wait_for_text("Max Subagents", 5000)
                    .capture_labeled("default_limit", "Max Subagents at its default")
                    .compose(&common::move_to_settings_row(SettingsRow::MaxSubagents))
                    .press_key("Enter")
                    .wait_for_text("Select setting value", 3000)
                    .wait_for_stable_frame(200, 3000)
                    .capture_labeled("limit_dropdown", "Choose the subagent limit")
                    .press_key("j")
                    .press_key("Enter")
                    .wait_for_text("4 (applies after restart)", 3000)
                    .wait_for_stable_frame(200, 3000)
                    .capture_labeled("limit_selected", "Four subagents selected")
            },
            |frame, report| {
                Box::pin(async move {
                    assert_eq!(
                        report.captures.len(),
                        3,
                        "Expected default, dropdown, and selected captures"
                    );

                    let default_frame = common::frame_from_capture(&report.captures[0]);
                    assertion::assert_match_count(&default_frame, "2 (applies after restart)", 1);

                    let dropdown_frame = common::frame_from_capture(&report.captures[1]);
                    let dropdown_full = Region::full(dropdown_frame.cols(), dropdown_frame.rows());
                    for limit in ["1", "2", "4", "8"] {
                        assertion::assert_text_in_region(&dropdown_frame, limit, &dropdown_full);
                    }

                    assertion::assert_match_count(frame, "4 (applies after restart)", 1);
                    assertion::assert_match_count(frame, "Select setting value", 0);
                })
            },
        )
        .await
        .expect("feature test failed");
}

/// Verify that the global `Graph Writers` and `Free Disk Floor` rows offer
/// their values, start at `Auto` and 20 GiB, and save a new choice each.
#[tokio::test]
async fn settings_graph_resource_limits_select_values() {
    // Arrange, Act, Assert
    FeatureTest::new("settings_graph_resource_limits")
        .with_git()
        .setup(|env| Box::pin(async move { seed_settings_tab(env).await }))
        .run(
            |scenario| {
                scenario
                    .compose(&common::wait_for_agentty_startup())
                    .wait_for_text("Graph Writers", 5000)
                    .capture_labeled("defaults", "Graph limits at their defaults")
                    .compose(&common::move_to_settings_row(SettingsRow::GraphWriters))
                    .press_key("Enter")
                    .wait_for_text("Select setting value", 3000)
                    .wait_for_stable_frame(200, 3000)
                    .capture_labeled("writer_dropdown", "Choose the writer limit")
                    .press_key("j")
                    .press_key("Enter")
                    .step(common::wait_for_frame_text(
                        &["Graph Writers"],
                        &["Select setting value"],
                    ))
                    .capture_labeled("writers_selected", "One graph writer saved")
                    // `Free Disk Floor` is the row below `Graph Writers`.
                    .press_key("j")
                    .press_key("Enter")
                    .wait_for_text("Select setting value", 3000)
                    .wait_for_stable_frame(200, 3000)
                    .capture_labeled("floor_dropdown", "Choose the free disk floor")
                    .press_key("j")
                    .press_key("Enter")
                    .wait_for_text("50 GiB", 3000)
                    .wait_for_stable_frame(200, 3000)
                    .capture_labeled("selected", "One writer and a 50 GiB floor saved")
            },
            |frame, report| {
                Box::pin(async move {
                    assert_eq!(
                        report.captures.len(),
                        5,
                        "Expected defaults, both dropdowns, and both selections"
                    );
                    // The value shown after `label` on its settings row.
                    let row = |frame: &TerminalFrame, label: &str| {
                        let span = frame.find_text(label).into_iter().next().expect(label);
                        let text = frame.row_text(span.rect.row);
                        let after = text.split_once(label).map_or("", |(_, after)| after);

                        after
                            .split('│')
                            .map(str::trim)
                            .find(|cell| !cell.is_empty())
                            .unwrap_or_default()
                            .to_string()
                    };

                    let defaults = common::frame_from_capture(&report.captures[0]);
                    assert_eq!(row(&defaults, "Graph Writers"), "Auto");
                    assert_eq!(row(&defaults, "Free Disk Floor"), "20 GiB");

                    let writers = common::frame_from_capture(&report.captures[1]);
                    let writers_full = Region::full(writers.cols(), writers.rows());
                    for limit in ["Auto", "1", "2", "4", "8"] {
                        assertion::assert_text_in_region(&writers, limit, &writers_full);
                    }

                    let writers_selected = common::frame_from_capture(&report.captures[2]);
                    assert_eq!(row(&writers_selected, "Graph Writers"), "1");
                    assertion::assert_match_count(&writers_selected, "Select setting value", 0);

                    let floors = common::frame_from_capture(&report.captures[3]);
                    let floors_full = Region::full(floors.cols(), floors.rows());
                    for floor in ["0 GiB", "10 GiB", "20 GiB", "50 GiB", "100 GiB"] {
                        assertion::assert_text_in_region(&floors, floor, &floors_full);
                    }

                    assert_eq!(row(frame, "Graph Writers"), "1");
                    assert_eq!(row(frame, "Free Disk Floor"), "50 GiB");
                    assertion::assert_match_count(frame, "Select setting value", 0);
                })
            },
        )
        .await
        .expect("feature test failed");
}

/// Verify that a role model without Fast support skips the speed selector.
///
/// Every role starts on `claude-fable-5-2`. Choosing that model and a
/// reasoning level for the Smart role saves immediately, keeps the chosen
/// model instead of switching to a Fast-capable one, and shows no speed.
#[tokio::test]
async fn settings_model_without_fast_support_skips_speed() {
    // Arrange, Act, Assert
    FeatureTest::new("settings_model_without_fast")
        .with_git()
        .setup(|env| Box::pin(async move { seed_settings_models_without_fast_support(env).await }))
        .run(
            |scenario| {
                scenario
                    .compose(&common::wait_for_agentty_startup())
                    .wait_for_text("claude/claude-fable-5-2", 5000)
                    .compose(&common::move_to_settings_row(
                        SettingsRow::DefaultSmartModel,
                    ))
                    .press_key("Enter")
                    .wait_for_text("Select model", 3000)
                    .press_key("Enter")
                    .wait_for_text("Select reasoning level", 3000)
                    .press_key("Enter")
                    .step(common::wait_for_frame_text(
                        &["Default Smart Model"],
                        &["Select reasoning level"],
                    ))
                    .wait_for_stable_frame(200, 3000)
                    .capture_labeled("saved", "Smart model saved without a speed step")
            },
            |frame, report| {
                Box::pin(async move {
                    assert_eq!(report.captures.len(), 1, "Expected the saved capture");
                    assertion::assert_match_count(frame, "Select reasoning level", 0);
                    assertion::assert_match_count(frame, "Select response speed", 0);
                    assertion::assert_match_count(frame, "claude/claude-fable-5-2 [", 3);
                    assertion::assert_match_count(frame, "claude/claude-opus-5-5", 0);
                    assertion::assert_match_count(frame, "Normal", 0);
                })
            },
        )
        .await
        .expect("feature test failed");
}

/// Verify that each role persists and shows its own default reasoning level.
///
/// Opens the smart-model selector, confirms models appear once without a
/// model-reasoning cross product, then advances to the reasoning selector.
#[tokio::test]
async fn settings_model_selector_separates_model_and_reasoning() {
    // Arrange, Act, Assert
    FeatureTest::new("settings_model_reasoning")
        .setup(|env| Box::pin(async move { seed_settings_model_reasoning_levels(env).await }))
        .run(
            |scenario| {
                scenario
                    .compose(&common::wait_for_agentty_startup())
                    .compose(&common::switch_to_tab("Sessions"))
                    .compose(&common::switch_to_tab("Settings"))
                    .compose(&common::move_to_settings_row(
                        SettingsRow::DefaultSmartModel,
                    ))
                    .wait_for_stable_frame(200, 3000)
                    .capture_labeled(
                        "model_rows",
                        "Model setting rows with persisted reasoning levels",
                    )
                    .press_key("Enter")
                    .wait_for_text("Select model", 3000)
                    .wait_for_stable_frame(200, 3000)
                    .capture_labeled(
                        "model_selector",
                        "Choose a model without repeated reasoning combinations",
                    )
                    .press_key("Enter")
                    .wait_for_text("Select reasoning level", 3000)
                    .wait_for_stable_frame(200, 3000)
                    .capture_labeled("reasoning_selector", "Choose the default reasoning level")
            },
            |frame, report| {
                Box::pin(async move {
                    let full = Region::full(frame.cols(), frame.rows());
                    assertion::assert_text_in_region(frame, "Select reasoning level", &full);
                    for reasoning_level in ["low", "medium", "high", "xhigh", "max"] {
                        assertion::assert_text_in_region(frame, reasoning_level, &full);
                    }
                    assert_eq!(
                        report.captures.len(),
                        3,
                        "Expected model rows, model selector, and reasoning selector captures"
                    );

                    let rows_frame = common::frame_from_capture(&report.captures[0]);
                    assertion::assert_match_count(&rows_frame, "[high]", 1);
                    assertion::assert_match_count(&rows_frame, "[low]", 1);
                    assertion::assert_match_count(&rows_frame, "[xhigh]", 1);

                    let model_frame = common::frame_from_capture(&report.captures[1]);
                    let model_full = Region::full(model_frame.cols(), model_frame.rows());
                    assertion::assert_text_in_region(&model_frame, "Select model", &model_full);
                    assertion::assert_match_count(
                        &model_frame,
                        "antigravity/gemini-4-argon [max]",
                        0,
                    );
                })
            },
        )
        .await
        .expect("feature test failed");
}

/// Verify that host-cache sharing starts disabled and that enabling it in
/// the settings dropdown shows its risk.
#[tokio::test]
async fn settings_share_host_caches_toggle() {
    // Arrange, Act, Assert
    FeatureTest::new("settings_share_host_caches")
        .with_terminal_size(120, 30)
        .run(
            |scenario| {
                scenario
                    .compose(&common::wait_for_agentty_startup())
                    .compose(&common::switch_to_tab("Sessions"))
                    .compose(&common::switch_to_tab("Settings"))
                    .wait_for_text("Share Host Caches", 5000)
                    .compose(&common::move_to_settings_row(SettingsRow::ShareHostCaches))
                    .wait_for_stable_frame(200, 3000)
                    .capture_labeled("disabled", "Host-cache sharing starts disabled")
                    .press_key("Enter")
                    .wait_for_text("Select setting value", 3000)
                    .press_key("j")
                    .press_key("Enter")
                    .wait_for_text(
                        "Enabled (sessions can tamper with caches all your builds use)",
                        3000,
                    )
                    .wait_for_stable_frame(200, 3000)
                    .capture_labeled("enabled", "Host-cache sharing enabled with its risk")
            },
            |frame, report| {
                Box::pin(async move {
                    assert_eq!(report.captures.len(), 2, "Expected disabled and enabled");
                    let disabled = common::frame_from_capture(&report.captures[0]);
                    let disabled_full = Region::full(disabled.cols(), disabled.rows());
                    assertion::assert_text_in_region(
                        &disabled,
                        "Disabled (per-session caches)",
                        &disabled_full,
                    );
                    let full = Region::full(frame.cols(), frame.rows());
                    assertion::assert_text_in_region(
                        frame,
                        "Enabled (sessions can tamper with caches all your builds use)",
                        &full,
                    );
                    assertion::assert_not_visible(frame, "Select setting value");
                })
            },
        )
        .await
        .expect("feature test failed");
}

/// Verify that `Launch Configurations` are edited as discrete list entries.
///
/// Opens the command-list editor, adds one command, edits it, adds another
/// command, reorders the entries, deletes the selected command, and confirms
/// the settings row summarizes the remaining command.
#[tokio::test]
async fn settings_launch_configurations_list_editor() {
    // Arrange, Act, Assert
    FeatureTest::new("settings_launch_configurations")
        .run(
            |scenario| {
                scenario
                    .compose(&common::wait_for_agentty_startup())
                    .compose(&common::switch_to_tab("Sessions"))
                    .compose(&common::switch_to_tab("Settings"))
                    .viewing_pause_ms(1500)
                    .compose(&common::move_to_settings_row(
                        SettingsRow::LaunchConfigurations,
                    ))
                    .press_key("Enter")
                    .wait_for_text("(no commands configured)", 3000)
                    .wait_for_stable_frame(200, 3000)
                    .capture_labeled(
                        "empty_editor",
                        "Launch Configurations list editor with no commands",
                    )
                    .press_key("a")
                    .wait_for_text("Add command", 3000)
                    .write_text("nvim .")
                    .wait_for_text("nvim .|", 3000)
                    .capture_labeled("add_input", "Adding a launch configuration")
                    .press_key("Enter")
                    .press_key("Enter")
                    .wait_for_text("Edit command", 3000)
                    .press_key("Backspace")
                    .press_key("Backspace")
                    .press_key("Backspace")
                    .press_key("Backspace")
                    .press_key("Backspace")
                    .press_key("Backspace")
                    .write_text("lazygit")
                    .wait_for_text("lazygit|", 3000)
                    .capture_labeled("edit_input", "Editing a launch configuration")
                    .press_key("Enter")
                    .press_key("a")
                    .wait_for_text("Add command", 3000)
                    .write_text("npm run dev")
                    .press_key("Enter")
                    .step(common::wait_for_frame_text(
                        &["npm run dev"],
                        &["Add command"],
                    ))
                    .capture_labeled("two_commands", "Two configured launch configurations")
                    .write_text("K")
                    .wait_for_stable_frame(200, 3000)
                    .capture_labeled("reordered", "Selected command moved up")
                    .press_key("d")
                    .step(common::wait_for_frame_text(&["lazygit"], &["npm run dev"]))
                    .capture_labeled("deleted", "Selected command deleted")
                    .press_key("Escape")
                    .step(common::wait_for_frame_text(&["lazygit"], &["J/K: reorder"]))
                    .capture_labeled("summary", "Launch Configurations row summary after editing")
            },
            |frame, report| {
                Box::pin(async move {
                    let full = Region::full(frame.cols(), frame.rows());
                    assertion::assert_text_in_region(frame, "Launch Configurations", &full);
                    assertion::assert_text_in_region(frame, "lazygit", &full);

                    assert_eq!(
                        report.captures.len(),
                        7,
                        "Expected 7 captures for the launch-configuration list editor workflow"
                    );

                    let empty_frame = common::frame_from_capture(&report.captures[0]);
                    let empty_full = Region::full(empty_frame.cols(), empty_frame.rows());
                    assertion::assert_text_in_region(
                        &empty_frame,
                        "(no commands configured)",
                        &empty_full,
                    );

                    let add_frame = common::frame_from_capture(&report.captures[1]);
                    let add_full = Region::full(add_frame.cols(), add_frame.rows());
                    assertion::assert_text_in_region(&add_frame, "Add command", &add_full);
                    assertion::assert_text_in_region(&add_frame, "nvim .|", &add_full);

                    let edit_frame = common::frame_from_capture(&report.captures[2]);
                    let edit_full = Region::full(edit_frame.cols(), edit_frame.rows());
                    assertion::assert_text_in_region(&edit_frame, "Edit command", &edit_full);
                    assertion::assert_text_in_region(&edit_frame, "lazygit|", &edit_full);

                    let two_command_frame = common::frame_from_capture(&report.captures[3]);
                    let two_command_full =
                        Region::full(two_command_frame.cols(), two_command_frame.rows());
                    assertion::assert_text_in_region(
                        &two_command_frame,
                        "npm run dev",
                        &two_command_full,
                    );

                    let deleted_frame = common::frame_from_capture(&report.captures[5]);
                    assertion::assert_match_count(&deleted_frame, "npm run dev", 0);
                })
            },
        )
        .await
        .expect("feature test failed");
}

/// Verify shared input word deletion, undo, and redo in a single-line editor.
#[tokio::test]
async fn test_input_undo_redo() {
    // Arrange, Act, Assert
    FeatureTest::new("input_undo_redo")
        .run(
            |scenario| {
                scenario
                    .compose(&common::wait_for_agentty_startup())
                    .compose(&common::switch_to_tab("Sessions"))
                    .compose(&common::switch_to_tab("Settings"))
                    .compose(&common::move_to_settings_row(
                        SettingsRow::LaunchConfigurations,
                    ))
                    .press_key("Enter")
                    .wait_for_text("(no commands configured)", 3000)
                    .press_key("a")
                    .write_text("hello brave world")
                    .wait_for_text("hello brave world|", 3000)
                    .capture_labeled("typed", "Text before shared editing shortcuts")
                    .press_key("ctrl+w")
                    .wait_for_text("hello brave|", 3000)
                    .capture_labeled("word_deleted", "Previous word deleted with Ctrl+w")
                    .press_key("ctrl+z")
                    .wait_for_text("hello brave world|", 3000)
                    .capture_labeled("undone", "Deleted word restored with Ctrl+z")
                    .press_key("ctrl+y")
                    .wait_for_text("hello brave|", 3000)
                    .capture_labeled("redone", "Word deletion restored with Ctrl+y")
            },
            |frame, report| {
                Box::pin(async move {
                    let full = Region::full(frame.cols(), frame.rows());
                    assertion::assert_text_in_region(frame, "hello brave|", &full);
                    assert_eq!(
                        report.captures.len(),
                        4,
                        "Expected four input edit captures"
                    );

                    let typed_frame = common::frame_from_capture(&report.captures[0]);
                    let typed_full = Region::full(typed_frame.cols(), typed_frame.rows());
                    assertion::assert_text_in_region(
                        &typed_frame,
                        "hello brave world|",
                        &typed_full,
                    );

                    let deleted_frame = common::frame_from_capture(&report.captures[1]);
                    let deleted_full = Region::full(deleted_frame.cols(), deleted_frame.rows());
                    assertion::assert_text_in_region(&deleted_frame, "hello brave|", &deleted_full);

                    let undone_frame = common::frame_from_capture(&report.captures[2]);
                    let undone_full = Region::full(undone_frame.cols(), undone_frame.rows());
                    assertion::assert_text_in_region(
                        &undone_frame,
                        "hello brave world|",
                        &undone_full,
                    );
                })
            },
        )
        .await
        .expect("feature test failed");
}

/// Verify that the `Theme` settings row dropdown selects `Agentty Default`,
/// `Agentty Green`, and `Dark Horizon`, then wraps back to `Agentty Default`.
#[tokio::test]
async fn settings_theme_switch() {
    // Arrange, Act, Assert
    FeatureTest::new("settings_theme_switch")
        .with_git()
        .setup(|env| Box::pin(async move { seed_settings_tab(env).await }))
        .zola(
            "Settings theme switch",
            "Select Agentty Default, Agentty Green, and Dark Horizon themes from settings.",
            155,
        )
        .run(
            |scenario| {
                scenario
                    .compose(&common::wait_for_agentty_startup())
                    .wait_for_text("Default Smart Model", 5000)
                    .viewing_pause_ms(2000)
                    .capture_labeled("before_theme_switch", "Theme setting before switching")
                    .press_key("Enter")
                    .wait_for_text("Select setting value", 3000)
                    .press_key("j")
                    .press_key("Enter")
                    .wait_for_stable_frame(200, 3000)
                    .viewing_pause_ms(2500)
                    .capture_labeled(
                        "after_theme_switch_agentty_green",
                        "Agentty Green theme selected",
                    )
                    .press_key("Enter")
                    .wait_for_text("Select setting value", 3000)
                    .press_key("j")
                    .press_key("Enter")
                    .wait_for_stable_frame(200, 3000)
                    .viewing_pause_ms(2500)
                    .capture_labeled(
                        "after_theme_switch_dark_horizon",
                        "Dark Horizon theme selected",
                    )
                    .press_key("Enter")
                    .wait_for_text("Select setting value", 3000)
                    .press_key("j")
                    .press_key("Enter")
                    .wait_for_stable_frame(200, 3000)
                    .viewing_pause_ms(2500)
                    .capture_labeled("wrapped_default", "Theme wraps to Agentty Default")
            },
            |frame, report| {
                Box::pin(async move {
                    let full = Region::full(frame.cols(), frame.rows());
                    assertion::assert_text_in_region(frame, "Theme", &full);
                    assertion::assert_text_in_region(frame, "Agentty Default", &full);

                    assert_eq!(
                        report.captures.len(),
                        4,
                        "Expected 4 captures (initial Agentty Default, Agentty Green, Dark \
                         Horizon, wrapped Agentty Default)"
                    );

                    let before_frame = common::frame_from_capture(&report.captures[0]);
                    let before_full = Region::full(before_frame.cols(), before_frame.rows());
                    assertion::assert_text_in_region(
                        &before_frame,
                        "Agentty Default",
                        &before_full,
                    );

                    let agentty_green_frame = common::frame_from_capture(&report.captures[1]);
                    let agentty_green_full =
                        Region::full(agentty_green_frame.cols(), agentty_green_frame.rows());
                    assertion::assert_text_in_region(
                        &agentty_green_frame,
                        "Agentty Green",
                        &agentty_green_full,
                    );

                    let dark_horizon_frame = common::frame_from_capture(&report.captures[2]);
                    let dark_horizon_full =
                        Region::full(dark_horizon_frame.cols(), dark_horizon_frame.rows());
                    assertion::assert_text_in_region(
                        &dark_horizon_frame,
                        "Dark Horizon",
                        &dark_horizon_full,
                    );

                    let wrapped_frame = common::frame_from_capture(&report.captures[3]);
                    let wrapped_full = Region::full(wrapped_frame.cols(), wrapped_frame.rows());
                    assertion::assert_text_in_region(
                        &wrapped_frame,
                        "Agentty Default",
                        &wrapped_full,
                    );
                })
            },
        )
        .await
        .expect("feature test failed");
}

/// Verify that the help overlay on the Settings tab shows settings-specific
/// keybinding hints.
#[tokio::test]
async fn settings_help_shows_edit_hint() {
    // Arrange, Act, Assert
    FeatureTest::new("settings_help")
        .with_git()
        .setup(|env| Box::pin(async move { seed_settings_tab(env).await }))
        .zola(
            "Settings help",
            "Press ? on the Settings tab to see settings-specific keybindings.",
            156,
        )
        .run(
            |scenario| {
                scenario
                    .compose(&common::wait_for_agentty_startup())
                    .wait_for_text("Default Smart Model", 5000)
                    .viewing_pause_ms(2000)
                    .compose(&common::open_help_overlay())
                    .viewing_pause_ms(3000)
                    .capture_labeled("settings_help", "Help overlay on Settings tab")
            },
            |frame, _report| {
                Box::pin(async move {
                    let full = Region::full(frame.cols(), frame.rows());
                    assertion::assert_text_in_region(frame, "Keybindings", &full);
                    // The 80-column overlay truncates the
                    // "Open selector or command editor" label.
                    assertion::assert_text_in_region(frame, "Enter: Open", &full);
                    assertion::assert_text_in_region(frame, "j/k: Navigate", &full);
                })
            },
        )
        .await
        .expect("feature test failed");
}
