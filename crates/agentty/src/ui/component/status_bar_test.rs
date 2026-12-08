//! Status bar version, update, project sync, project name, and help-hint
//! rendering unit tests.

use ag_telemetry::otlp::{FailureReason, Signal};
use ratatui::style::Modifier;

use super::{StatusBar, centered_label_area};
use crate::app::{ProjectSyncPhase, ProjectSyncStatus, UpdateStatus};
use crate::domain::export_failure_notice::ExportFailureNotice;
use crate::domain::export_route_notice::ExportRouteNotice;
use crate::domain::theme::ColorTheme;
use crate::ui::{Component, style};

fn project_sync_status(phase: ProjectSyncPhase) -> ProjectSyncStatus {
    ProjectSyncStatus {
        context: crate::app::test_support::ProjectSyncContext {
            default_branch: "main".to_string(),
            operation_id: 1,
            project_id: 1,
            project_name: "agentty".to_string(),
        },
        phase,
    }
}

/// Flattens a test backend buffer into plain text for assertions.
fn buffer_text(terminal: &ratatui::Terminal<ratatui::backend::TestBackend>) -> String {
    terminal
        .backend()
        .buffer()
        .content()
        .iter()
        .map(ratatui::buffer::Cell::symbol)
        .collect()
}

#[test]
fn test_status_bar_new_stores_versions() {
    // Arrange
    let current_version = "v0.1.12".to_string();
    let latest_available_version = Some("v0.1.13".to_string());

    // Act
    let status_bar = StatusBar::new(current_version.clone())
        .latest_available_version(latest_available_version.clone());

    // Assert
    assert_eq!(status_bar.current_version, current_version);
    assert_eq!(
        status_bar.latest_available_version,
        latest_available_version
    );
}

/// Renders `status_bar` into one row of `width` columns and returns its text.
fn render_row(status_bar: &StatusBar, width: u16) -> String {
    let _theme_scope = style::scoped_active_theme(ColorTheme::Current);
    let backend = ratatui::backend::TestBackend::new(width, 1);
    let mut terminal = ratatui::Terminal::new(backend).expect("failed to create terminal");
    terminal
        .draw(|frame| {
            let area = frame.area();
            Component::render(status_bar, frame, area);
        })
        .expect("failed to draw");

    buffer_text(&terminal)
}

/// Returns one connection failure for each signal, as a wrong collector host
/// or port produces.
fn connection_failures() -> Vec<ExportFailureNotice> {
    [Signal::Logs, Signal::Metrics, Signal::Traces]
        .map(|signal| ExportFailureNotice {
            reason: FailureReason::Connection,
            signal,
        })
        .to_vec()
}

#[test]
fn test_status_bar_render_groups_export_failures_into_one_notice_beside_the_help_hint() {
    // Arrange
    let status_bar = StatusBar::new("v0.1.12".to_string())
        .project_name(Some("agentty".to_string()))
        .export_failure_notices(connection_failures());

    // Act
    let text = render_row(&status_bar, 120);

    // Assert
    assert!(
        text.starts_with(
            " Agentty v0.1.12 | Telemetry: logs, metrics, traces are not being exported \
             (connection failed)"
        ),
        "{text}"
    );
    assert_eq!(text.matches("Telemetry:").count(), 1, "{text}");
    assert!(text.ends_with("?: help "), "{text}");
}

#[test]
fn test_status_bar_render_shortens_export_failures_to_keep_the_help_hint_beside_an_update() {
    // Arrange
    let status_bar = StatusBar::new("v0.1.12".to_string())
        .latest_available_version(Some("v0.1.13".to_string()))
        .export_failure_notices(connection_failures());

    // Act
    let text = render_row(&status_bar, 120);

    // Assert
    assert!(
        text.starts_with(
            " Agentty v0.1.12 | v0.1.13 available — rerun your original install command | \
             Telemetry: 3 export failures "
        ),
        "{text}"
    );
    assert!(text.ends_with("?: help "), "{text}");
}

/// Returns the notice of a traces URL whose path does not end in
/// `/v1/traces`.
fn traces_only() -> ExportRouteNotice {
    ExportRouteNotice {
        exported: vec![Signal::Traces],
        unexported: vec![Signal::Logs, Signal::Metrics],
    }
}

#[test]
fn test_status_bar_render_warns_about_unexported_signals_before_export_failures() {
    // Arrange
    let _theme_scope = style::scoped_active_theme(ColorTheme::Current);
    let backend = ratatui::backend::TestBackend::new(200, 1);
    let mut terminal = ratatui::Terminal::new(backend).expect("failed to create terminal");
    let status_bar = StatusBar::new("v0.1.12".to_string())
        .export_route_notice(Some(traces_only()))
        .export_failure_notices(vec![ExportFailureNotice {
            reason: FailureReason::Timeout,
            signal: Signal::Traces,
        }]);

    // Act
    terminal
        .draw(|frame| {
            let area = frame.area();
            Component::render(&status_bar, frame, area);
        })
        .expect("failed to draw");

    // Assert
    let text = buffer_text(&terminal);
    let notice =
        "Telemetry: logs and metrics are not being exported (endpoint must end in /v1/traces)";
    assert!(
        text.starts_with(&format!(
            " Agentty v0.1.12 | {notice} | Telemetry: traces are not being exported (timeout)"
        )),
        "{text}"
    );
    let notice_column = text.find(notice).expect("notice rendered");
    let cell = &terminal.backend().buffer().content()[notice_column];
    assert_eq!(cell.fg, style::palette::warning());
    assert!(cell.modifier.contains(Modifier::BOLD));
}

#[test]
fn test_status_bar_render_drops_the_route_warning_before_a_failure_or_the_help_hint() {
    // Arrange
    let update = " Agentty v0.1.12 | v0.1.13 available — rerun your original install command";
    let status_bar = StatusBar::new("v0.1.12".to_string())
        .latest_available_version(Some("v0.1.13".to_string()))
        .export_route_notice(Some(traces_only()))
        .export_failure_notices(vec![ExportFailureNotice {
            reason: FailureReason::Timeout,
            signal: Signal::Traces,
        }]);
    let failure = "Telemetry: traces are not being exported (timeout)";
    let widths = [
        (
            170,
            format!("{update} | Telemetry: traces only | {failure} "),
        ),
        (140, format!("{update} | {failure} ")),
        (120, format!("{update} | Telemetry: 1 export failure ")),
        (90, format!("{update} ")),
    ];

    // Act / Assert
    for (width, expected) in widths {
        let text = render_row(&status_bar, width);
        assert!(text.starts_with(&expected), "{width}: {text}");
        assert!(text.ends_with("?: help "), "{width}: {text}");
    }
}

#[test]
fn test_status_bar_render_shortens_the_unexported_signal_warning_to_keep_the_help_hint() {
    // Arrange
    let status_bar = StatusBar::new("v0.1.12".to_string())
        .latest_available_version(Some("v0.1.13".to_string()))
        .export_route_notice(Some(traces_only()));

    // Act
    let text = render_row(&status_bar, 120);

    // Assert
    assert!(
        text.starts_with(
            " Agentty v0.1.12 | v0.1.13 available — rerun your original install command | \
             Telemetry: traces only "
        ),
        "{text}"
    );
    assert!(text.ends_with("?: help "), "{text}");
}

#[test]
fn test_status_bar_render_shows_export_failures_as_one_warning() {
    // Arrange
    let _theme_scope = style::scoped_active_theme(ColorTheme::Current);
    let backend = ratatui::backend::TestBackend::new(160, 1);
    let mut terminal = ratatui::Terminal::new(backend).expect("failed to create terminal");
    let status_bar = StatusBar::new("v0.1.12".to_string()).export_failure_notices(vec![
        ExportFailureNotice {
            reason: FailureReason::HttpStatus(404),
            signal: Signal::Logs,
        },
        ExportFailureNotice {
            reason: FailureReason::Timeout,
            signal: Signal::Traces,
        },
    ]);

    // Act
    terminal
        .draw(|frame| {
            let area = frame.area();
            Component::render(&status_bar, frame, area);
        })
        .expect("failed to draw");

    // Assert
    let text = buffer_text(&terminal);
    let notice = "Telemetry: logs (HTTP 404), traces (timeout) are not being exported";
    assert!(
        text.contains(&format!("Agentty v0.1.12 | {notice}")),
        "{text}"
    );
    let notice_column = text.find(notice).expect("notice rendered");
    let cell = &terminal.backend().buffer().content()[notice_column];
    assert_eq!(cell.fg, style::palette::warning());
    assert!(cell.modifier.contains(Modifier::BOLD));
}

#[test]
fn test_status_bar_render_shows_current_version_without_update() {
    // Arrange
    let backend = ratatui::backend::TestBackend::new(80, 1);
    let mut terminal = ratatui::Terminal::new(backend).expect("failed to create terminal");
    let status_bar = StatusBar::new("v0.1.12".to_string());

    // Act
    terminal
        .draw(|frame| {
            let area = frame.area();
            Component::render(&status_bar, frame, area);
        })
        .expect("failed to draw");

    // Assert
    let text = buffer_text(&terminal);
    assert!(text.contains("Agentty v0.1.12"));
    assert!(!text.contains("version available update"));
}

#[test]
fn test_status_bar_render_right_aligns_help_hint_with_accent_key() {
    // Arrange
    let _theme_scope = style::scoped_active_theme(ColorTheme::Current);
    let backend = ratatui::backend::TestBackend::new(40, 1);
    let mut terminal = ratatui::Terminal::new(backend).expect("failed to create terminal");
    let status_bar = StatusBar::new("v0.1.12".to_string());

    // Act
    terminal
        .draw(|frame| {
            let area = frame.area();
            Component::render(&status_bar, frame, area);
        })
        .expect("failed to draw");

    // Assert
    let text = buffer_text(&terminal);
    let buffer = terminal.backend().buffer();
    assert!(text.starts_with(" Agentty v0.1.12"));
    assert!(text.ends_with("?: help "));
    assert_eq!(buffer[(32, 0)].symbol(), "?");
    assert_eq!(buffer[(32, 0)].fg, style::palette::accent());
    assert_eq!(buffer[(39, 0)].bg, style::palette::surface());
}

#[test]
fn test_status_bar_render_shows_running_project_sync() {
    // Arrange
    let backend = ratatui::backend::TestBackend::new(120, 1);
    let mut terminal = ratatui::Terminal::new(backend).expect("failed to create terminal");
    let status_bar = StatusBar::new("v0.1.12".to_string())
        .project_sync_status(Some(project_sync_status(ProjectSyncPhase::Running)));

    // Act
    terminal
        .draw(|frame| {
            let area = frame.area();
            Component::render(&status_bar, frame, area);
        })
        .expect("failed to draw");

    // Assert
    let text = buffer_text(&terminal);
    assert!(text.contains("Agentty v0.1.12 | Syncing agentty/main..."));
}

#[test]
fn test_project_sync_text_formats_each_terminal_and_progress_phase() {
    // Arrange
    let cases = [
        (
            ProjectSyncPhase::ResolvingConflicts {
                conflicted_file_count: 1,
            },
            "Resolving 1 conflict for agentty/main...",
        ),
        (
            ProjectSyncPhase::Complete {
                pulled_commits: Some(3),
                pushed_commits: Some(4),
                resolved_conflict_count: 1,
            },
            "Synced agentty/main: 3 pulled, 4 pushed, 1 conflict resolved",
        ),
        (
            ProjectSyncPhase::Complete {
                pulled_commits: None,
                pushed_commits: None,
                resolved_conflict_count: 0,
            },
            "Synced agentty/main",
        ),
        (
            ProjectSyncPhase::Blocked {
                message: "dirty checkout\n\ncommit or stash".to_string(),
            },
            "Sync blocked for agentty/main: dirty checkout commit or stash",
        ),
        (
            ProjectSyncPhase::Failed {
                message: "network unavailable".to_string(),
            },
            "Sync failed for agentty/main: network unavailable",
        ),
    ];

    // Act
    let actual = cases
        .iter()
        .map(|(phase, _)| {
            StatusBar::new("v0.1.12".to_string())
                .project_sync_status(Some(project_sync_status(phase.clone())))
                .project_sync_text()
                .map(|(text, _)| text)
                .expect("sync text should exist")
        })
        .collect::<Vec<_>>();

    // Assert
    let expected = cases
        .iter()
        .map(|(_, expected)| (*expected).to_string())
        .collect::<Vec<_>>();
    assert_eq!(actual, expected);
}

#[test]
fn test_status_bar_render_shows_update_notice_when_available() {
    // Arrange
    let backend = ratatui::backend::TestBackend::new(80, 1);
    let mut terminal = ratatui::Terminal::new(backend).expect("failed to create terminal");
    let status_bar =
        StatusBar::new("v0.1.12".to_string()).latest_available_version(Some("v0.1.13".to_string()));

    // Act
    terminal
        .draw(|frame| {
            let area = frame.area();
            Component::render(&status_bar, frame, area);
        })
        .expect("failed to draw");

    // Assert
    let text = buffer_text(&terminal);
    assert!(text.contains("Agentty v0.1.12"));
    assert!(text.contains("v0.1.13 available — rerun your original install command"));
    assert!(!text.contains("?: help"));
}

#[test]
fn test_status_bar_render_shows_updating_in_progress() {
    // Arrange
    let backend = ratatui::backend::TestBackend::new(80, 1);
    let mut terminal = ratatui::Terminal::new(backend).expect("failed to create terminal");
    let status_bar = StatusBar::new("v0.1.12".to_string())
        .latest_available_version(Some("v0.1.13".to_string()))
        .update_status(Some(UpdateStatus::InProgress {
            version: "v0.1.13".to_string(),
        }));

    // Act
    terminal
        .draw(|frame| {
            let area = frame.area();
            Component::render(&status_bar, frame, area);
        })
        .expect("failed to draw");

    // Assert
    let text = buffer_text(&terminal);
    assert!(text.contains("Updating to v0.1.13..."));
    assert!(!text.contains("rerun your original install command"));
}

#[test]
fn test_status_bar_render_shows_update_complete() {
    // Arrange
    let backend = ratatui::backend::TestBackend::new(80, 1);
    let mut terminal = ratatui::Terminal::new(backend).expect("failed to create terminal");
    let status_bar =
        StatusBar::new("v0.1.12".to_string()).update_status(Some(UpdateStatus::Complete {
            version: "v0.1.13".to_string(),
        }));

    // Act
    terminal
        .draw(|frame| {
            let area = frame.area();
            Component::render(&status_bar, frame, area);
        })
        .expect("failed to draw");

    // Assert
    let text = buffer_text(&terminal);
    assert!(text.contains("Updated to v0.1.13"));
    assert!(text.contains("restart to use new version"));
}

#[test]
fn status_bar_shows_a_pending_restart_in_place_of_the_update() {
    // Arrange
    let status_bar = StatusBar::new("v0.1.12".to_string())
        .update_status(Some(UpdateStatus::Complete {
            version: "v0.1.13".to_string(),
        }))
        .restart_notice(Some(
            "Restart into v0.1.13 waits for 1 background run — new turns wait; R cancels"
                .to_string(),
        ));

    // Act
    let terminal = rendered_status_bar(&status_bar, 120);

    // Assert
    let text = buffer_text(&terminal);
    assert!(text.contains("Restart into v0.1.13 waits for 1 background run"));
    assert!(!text.contains("restart to use new version"));
}

#[test]
fn test_status_bar_render_asks_npx_runs_to_run_again() {
    // Arrange
    let status_bar = StatusBar::new("v0.1.12".to_string())
        .latest_available_version(Some("v0.1.13".to_string()))
        .update_status(Some(UpdateStatus::NpxRun {
            version: "v0.1.13".to_string(),
        }));

    // Act
    let terminal = rendered_status_bar(&status_bar, 100);

    // Assert
    let text = buffer_text(&terminal);
    assert!(text.contains("v0.1.13 available — run the npx command again to use it"));
    assert!(!text.contains("rerun your original install command"));
}

#[test]
fn test_status_bar_render_asks_for_a_restart_the_app_cannot_run() {
    // Arrange
    let status_bar = StatusBar::new("v0.1.12".to_string())
        .latest_available_version(Some("v0.1.13".to_string()))
        .update_status(Some(UpdateStatus::RestartManually {
            version: "v0.1.13".to_string(),
        }));

    // Act
    let terminal = rendered_status_bar(&status_bar, 100);

    // Assert
    let text = buffer_text(&terminal);
    assert!(text.contains("Updated to v0.1.13 — restart to use new version"));
}

#[test]
fn test_status_bar_render_shows_manual_hint_on_update_failure() {
    // Arrange
    let backend = ratatui::backend::TestBackend::new(80, 1);
    let mut terminal = ratatui::Terminal::new(backend).expect("failed to create terminal");
    let status_bar = StatusBar::new("v0.1.12".to_string())
        .latest_available_version(Some("v0.1.13".to_string()))
        .update_status(Some(UpdateStatus::Failed {
            version: "v0.1.13".to_string(),
        }));

    // Act
    terminal
        .draw(|frame| {
            let area = frame.area();
            Component::render(&status_bar, frame, area);
        })
        .expect("failed to draw");

    // Assert
    let text = buffer_text(&terminal);
    assert!(text.contains("rerun your original install command"));
    assert!(!text.contains("Updating to"));
}

/// Renders `status_bar` into a one-row terminal of `width` columns and
/// returns the terminal for buffer inspection.
fn rendered_status_bar(
    status_bar: &StatusBar,
    width: u16,
) -> ratatui::Terminal<ratatui::backend::TestBackend> {
    let backend = ratatui::backend::TestBackend::new(width, 1);
    let mut terminal = ratatui::Terminal::new(backend).expect("failed to create terminal");
    terminal
        .draw(|frame| Component::render(status_bar, frame, frame.area()))
        .expect("failed to draw");

    terminal
}

#[test]
fn test_status_bar_render_centers_project_name_between_version_and_help_hint() {
    // Arrange
    let _theme_scope = style::scoped_active_theme(ColorTheme::Current);
    let status_bar =
        StatusBar::new("v0.1.12".to_string()).project_name(Some("agentty".to_string()));

    // Act
    let terminal = rendered_status_bar(&status_bar, 60);

    // Assert
    let text = buffer_text(&terminal);
    let buffer = terminal.backend().buffer();
    assert!(text.starts_with(" Agentty v0.1.12 "));
    assert!(text.ends_with("?: help "));
    assert_eq!(text.find("agentty"), Some(26));
    assert_eq!(buffer[(26, 0)].fg, style::palette::accent_soft());
    assert_eq!(buffer[(26, 0)].bg, style::palette::surface());
    assert!(buffer[(26, 0)].modifier.contains(Modifier::BOLD));
}

#[test]
fn test_status_bar_render_shortens_then_omits_project_name_before_help_hint() {
    // Arrange
    let status_bar = StatusBar::new("v0.1.12".to_string())
        .project_name(Some("my-long-project-name".to_string()));

    // Act
    let shortened = buffer_text(&rendered_status_bar(&status_bar, 40));
    let omitted = buffer_text(&rendered_status_bar(&status_bar, 28));

    // Assert
    assert_eq!(shortened, " Agentty v0.1.12 my-long-pro... ?: help ");
    assert_eq!(omitted, " Agentty v0.1.12    ?: help ");
}

#[test]
fn test_status_bar_render_keeps_project_name_when_help_hint_does_not_fit() {
    // Arrange
    let status_bar = StatusBar::new("v0.1.12".to_string()).project_name(Some("ab".to_string()));

    // Act
    let text = buffer_text(&rendered_status_bar(&status_bar, 20));

    // Assert
    assert_eq!(text, " Agentty v0.1.12 ab ");
}

#[test]
fn test_status_bar_render_keeps_joined_emoji_project_name_that_fits() {
    // Arrange
    let status_bar = StatusBar::new("v0.1.12".to_string()).project_name(Some("👩‍💻".to_string()));

    // Act
    let text = buffer_text(&rendered_status_bar(&status_bar, 40));

    // Assert
    assert!(text.contains("👩‍💻"), "status bar was {text:?}");
    assert!(!text.contains(".."), "status bar was {text:?}");
}

#[test]
fn test_centered_label_area_centers_label_across_full_width() {
    // Arrange
    let (area_width, left_width, right_width, label_width) = (60, 16, 8, 7);

    // Act
    let label_area = centered_label_area(area_width, left_width, right_width, label_width);

    // Assert
    assert_eq!(label_area, Some((26, 7)));
}

#[test]
fn test_centered_label_area_moves_label_into_free_gap_near_long_left_text() {
    // Arrange
    let (area_width, left_width, right_width, label_width) = (60, 30, 8, 10);

    // Act
    let label_area = centered_label_area(area_width, left_width, right_width, label_width);

    // Assert
    assert_eq!(label_area, Some((36, 10)));
}

#[test]
fn test_centered_label_area_shortens_label_to_free_gap() {
    // Arrange, Act
    let shortened = centered_label_area(40, 16, 8, 20);
    let minimum = centered_label_area(30, 16, 8, 10);
    let whole_short_label = centered_label_area(29, 16, 8, 2);

    // Assert
    assert_eq!(shortened, Some((17, 14)));
    assert_eq!(minimum, Some((17, 4)));
    assert_eq!(whole_short_label, Some((17, 2)));
}

#[test]
fn test_centered_label_area_omits_label_without_room() {
    // Arrange, Act
    let below_minimum = centered_label_area(29, 16, 8, 10);
    let no_gap = centered_label_area(10, 16, 0, 5);
    let empty_label = centered_label_area(60, 16, 8, 0);

    // Assert
    assert_eq!(below_minimum, None);
    assert_eq!(no_gap, None);
    assert_eq!(empty_label, None);
}
