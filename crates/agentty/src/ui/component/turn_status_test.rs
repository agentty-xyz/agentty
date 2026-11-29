//! Turn status-line tests covering its segments, the status word rotation,
//! the telemetry slot, and the order segments give way as the pane narrows.

use ratatui::text::{Line, Span};

use super::{TurnStatusInput, telemetry_max_width, turn_status_line};
use crate::domain::turn_timeline::CurrentAction;
use crate::ui::component::turn_timeline::spinner_glyph;
use crate::ui::style;

/// Returns a running-command action that started at Unix second 100.
fn running() -> CurrentAction {
    CurrentAction {
        label: "Running a command".into(),
        since: 100_000,
        text: "Running cargo test -p agentty --lib domain::composer".into(),
    }
}

/// Returns a reasoning title that started at Unix second 112.
fn reasoning() -> CurrentAction {
    CurrentAction {
        label: "Weighing the options".into(),
        since: 112_000,
        text: "Weighing the options".into(),
    }
}

/// Returns an action with a long label, such as a reasoning title, that
/// started at Unix second 100.
fn long_action() -> CurrentAction {
    let label = "Reading cargo test -p agentty --lib domain::composer";

    CurrentAction {
        label: label.into(),
        since: 100_000,
        text: label.into(),
    }
}

/// Returns the input for `current` at Unix second 112 on step 12 of a turn
/// that ran 10m 55s, which reads the status word `Herding agents`.
fn input(current: Option<&CurrentAction>) -> TurnStatusInput<'_> {
    TurnStatusInput {
        current,
        now_millis: 112_400,
        spinner_frame: 2,
        step_count: 12,
        turn_seconds: 655,
    }
}

/// Returns a telemetry line reading `text`.
fn telemetry(text: &str) -> Line<'static> {
    Line::from(Span::raw(text.to_string()))
}

#[test]
fn wide_lines_show_every_segment_and_the_telemetry_slot_without_key_hints() {
    // Arrange
    let current = running();

    // Act
    let with_slot = turn_status_line(input(Some(&current)), Some(telemetry("↑118k ctx 45%")), 170);
    let without_slot = turn_status_line(input(Some(&current)), None, 170);

    // Assert
    // The detail names the call's kind; its timeline row names the command.
    let expected = format!(
        "{} Herding agents  ·  Running a command 12s  ·  step 12  ·  turn 10m 55s",
        spinner_glyph(2)
    );
    let text = with_slot.to_string();
    assert!(text.starts_with(&expected));
    assert!(text.ends_with("  ↑118k ctx 45%"));
    assert!(!text.contains("cargo test"));
    assert!(!text.contains("Ctrl+c"));
    assert_eq!(with_slot.width(), 170);
    assert_eq!(without_slot.to_string(), expected);
    assert_eq!(with_slot.spans[1].content, "Herding agents");
    assert_eq!(with_slot.spans[1].style.fg, Some(style::palette::warning()));
    assert_eq!(
        with_slot.spans[2].style.fg,
        Some(style::palette::text_muted())
    );
    assert_eq!(
        with_slot.spans[3].style.fg,
        Some(style::palette::text_muted())
    );
}

#[test]
fn status_words_follow_turn_time_whatever_the_turn_does_now() {
    // Arrange
    let call = running();
    let thought = reasoning();
    let render = |current: Option<&CurrentAction>, turn_seconds| {
        let line = turn_status_line(
            TurnStatusInput {
                turn_seconds,
                ..input(current)
            },
            None,
            120,
        );

        line.spans[1].content.to_string()
    };

    // Act
    let words = [-5, 0, 29, 30, 329, 330].map(|seconds| render(Some(&call), seconds));
    let steady = [Some(&call), Some(&thought), None].map(|current| render(current, 45));

    // Assert
    assert_eq!(
        words,
        [
            "Working",
            "Working",
            "Working",
            "Belly-sliding",
            "Herding agents",
            "Working",
        ]
    );
    assert_eq!(steady, ["Belly-sliding"; 3]);
}

#[test]
fn narrowing_drops_the_slot_turn_step_and_timer_then_truncates_and_drops_the_detail() {
    // Arrange
    let current = long_action();
    let render = |width| {
        turn_status_line(input(Some(&current)), Some(telemetry("↑118k")), width).to_string()
    };

    // Act
    let rendered = [113, 112, 105, 88, 76, 72, 33, 32].map(|width| (width, render(width)));
    let narrowest = render(10);

    // Assert
    let [at_113, at_112, at_105, at_88, at_76, at_72, at_33, at_32] = &rendered;
    assert!(at_113.1.contains("↑118k"));
    assert!(!at_112.1.contains("↑118k"));
    assert!(at_112.1.contains("turn 10m 55s"));
    assert!(!at_105.1.contains("turn"));
    assert!(at_105.1.contains("step 12"));
    assert!(!at_88.1.contains("step"));
    assert!(at_88.1.contains("domain::composer 12s"));
    assert!(!at_76.1.contains(" 12s"));
    assert!(at_76.1.ends_with("domain::composer"));
    assert!(at_72.1.ends_with("domain::comp..."));
    assert!(at_33.1.ends_with("Herding agents  ·  Reading c..."));
    assert_eq!(at_32.1, format!("{} Herding agents", spinner_glyph(2)));
    assert_eq!(narrowest, at_32.1);
    for (width, text) in &rendered {
        assert!(
            Line::raw(text.as_str()).width() <= usize::from(*width),
            "{width}: {text}"
        );
    }
}

#[test]
fn turns_without_an_action_show_only_the_word_and_hide_a_zero_step_count() {
    // Arrange
    let thought = reasoning();

    // Act
    let idle = turn_status_line(
        TurnStatusInput {
            step_count: 0,
            turn_seconds: 3,
            ..input(None)
        },
        Some(Line::raw("")),
        120,
    );
    let thinking = turn_status_line(input(Some(&thought)), None, 120);

    // Assert
    assert_eq!(
        idle.to_string(),
        format!("{} Working  ·  turn 3s", spinner_glyph(2))
    );
    assert!(
        thinking
            .to_string()
            .contains("Herding agents  ·  Weighing the options 0s")
    );
}

#[test]
fn telemetry_slots_never_exceed_their_maximum_width() {
    // Arrange
    let current = running();

    // Act
    let oversized = turn_status_line(input(Some(&current)), Some(telemetry(&"x".repeat(41))), 170);

    // Assert
    assert_eq!(telemetry_max_width(60), 0);
    assert_eq!(telemetry_max_width(100), 20);
    assert_eq!(telemetry_max_width(170), 40);
    assert!(!oversized.to_string().contains("xxx"));
}
