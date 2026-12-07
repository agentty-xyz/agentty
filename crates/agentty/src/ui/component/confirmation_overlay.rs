//! Centered binary-choice popup for confirmations and explicit choices.

use ag_tui_text::text_util::{truncate_with_ellipsis, wrap_lines};
use ratatui::Frame;
use ratatui::layout::{Alignment, Rect};
use ratatui::style::Style;
use ratatui::text::{Line, Span};
use ratatui::widgets::Paragraph;

use crate::ui::style::palette;
use crate::ui::{Component, overlay, style};

const MIN_OVERLAY_HEIGHT: u16 = 7;
const MIN_OVERLAY_WIDTH: u16 = 30;
const OPTION_LAYOUT_CHROME: usize = 13;
const OVERLAY_HEIGHT_PERCENT: u16 = 20;
const OVERLAY_WIDTH_PERCENT: u16 = 40;

/// Centered binary-choice popup used for confirmations and explicit choices.
///
/// The message body is truncated to a single visible line so confirmation
/// choices remain visible even when session titles are very long, unless
/// the popup wraps it; see [`Self::wrap_message`].
pub struct ConfirmationOverlay<'a> {
    first_option_label: &'a str,
    message: &'a str,
    second_option_label: &'a str,
    selected_first: bool,
    title: &'a str,
    wraps_message: bool,
}

impl<'a> ConfirmationOverlay<'a> {
    /// Creates a confirmation popup with title and body message.
    pub fn new(title: &'a str, message: &'a str) -> Self {
        Self {
            first_option_label: "Yes",
            message,
            second_option_label: "No",
            selected_first: false,
            title,
            wraps_message: false,
        }
    }

    /// Wraps the message over as many lines as it needs, growing the popup,
    /// instead of truncating it to one line. A message taller than the
    /// screen allows ends with a `...` line, keeping the choices visible.
    #[must_use]
    pub fn wrap_message(mut self, wraps_message: bool) -> Self {
        self.wraps_message = wraps_message;

        self
    }

    /// Sets the two visible option labels.
    #[must_use]
    pub fn option_labels(mut self, first: &'a str, second: &'a str) -> Self {
        self.first_option_label = first;
        self.second_option_label = second;

        self
    }

    /// Sets whether the first option is currently selected.
    #[must_use]
    pub fn selected_first(mut self, selected_first: bool) -> Self {
        self.selected_first = selected_first;

        self
    }
}

impl Component for ConfirmationOverlay<'_> {
    fn render(&self, frame: &mut Frame, area: Rect) {
        let option_width = self.first_option_label.chars().count()
            + self.second_option_label.chars().count()
            + OPTION_LAYOUT_CHROME;
        let min_overlay_width = u16::try_from(option_width)
            .unwrap_or(u16::MAX)
            .max(MIN_OVERLAY_WIDTH);
        let popup_width = overlay::centered_popup_area(
            area,
            OVERLAY_WIDTH_PERCENT,
            OVERLAY_HEIGHT_PERCENT,
            min_overlay_width,
            MIN_OVERLAY_HEIGHT,
        )
        .width;
        let message_width = overlay::overlay_content_width(popup_width);
        let message_lines = if self.wraps_message {
            // Rows left for the message once the frame, the blank line and
            // the choices fit, so the choices never fall off a short screen.
            let max_message_lines = usize::from(area.height)
                .saturating_sub(usize::from(overlay::overlay_required_height(2)))
                .max(1);
            let mut wrapped = wrap_lines(self.message, message_width)
                .into_iter()
                .map(|line| line.to_string())
                .collect::<Vec<_>>();
            if wrapped.len() > max_message_lines {
                wrapped.truncate(max_message_lines - 1);
                wrapped.push("...".to_string());
            }

            wrapped
                .into_iter()
                .map(|line| Line::styled(line, Style::default().fg(palette::text())))
                .collect()
        } else {
            vec![Line::from(Span::styled(
                truncate_with_ellipsis(self.message, message_width),
                Style::default().fg(palette::text()),
            ))]
        };
        // The message, a blank line, and the options.
        let min_overlay_height =
            overlay::overlay_required_height(message_lines.len() + 2).max(MIN_OVERLAY_HEIGHT);
        let popup_area = overlay::centered_popup_area(
            area,
            OVERLAY_WIDTH_PERCENT,
            OVERLAY_HEIGHT_PERCENT,
            min_overlay_width,
            min_overlay_height,
        );

        let selected_option_style = style::selection_style();
        let unselected_option_style = Style::default().fg(palette::text());
        let first_option_style = if self.selected_first {
            selected_option_style
        } else {
            unselected_option_style
        };
        let second_option_style = if self.selected_first {
            unselected_option_style
        } else {
            selected_option_style
        };

        let mut lines = message_lines;
        lines.push(Line::from(""));
        lines.push(Line::from(vec![
            Span::styled(format!(" {} ", self.first_option_label), first_option_style),
            Span::styled("   ", Style::default()),
            Span::styled(
                format!(" {} ", self.second_option_label),
                second_option_style,
            ),
        ]));
        let paragraph = Paragraph::new(lines)
            .alignment(Alignment::Center)
            .block(overlay::overlay_block(self.title, palette::warning()));

        overlay::clear_popup_area(frame, popup_area);
        frame.render_widget(paragraph, popup_area);
    }
}

#[cfg(test)]
#[path = "confirmation_overlay_test.rs"]
mod tests;
