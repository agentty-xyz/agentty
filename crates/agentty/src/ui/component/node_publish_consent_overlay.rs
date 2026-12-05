//! Popup that asks the user to allow publishing a session's node branches,
//! showing the remote, its address, and the identity in full over as many
//! lines as they need.

use ag_tui_text::text_util::wrap_lines_breaking_long_words;
use ratatui::Frame;
use ratatui::layout::{Alignment, Rect};
use ratatui::style::Style;
use ratatui::text::{Line, Span};
use ratatui::widgets::Paragraph;

use crate::presentation::node_publish_consent::NodePublishConsentPrompt;
use crate::ui::style::palette;
use crate::ui::{Component, overlay, style};

const ENLARGE_NOTICE: &str = "Enlarge the terminal to see the whole question before you answer; \
                              until then you can only close it.";
const MIN_OVERLAY_HEIGHT: u16 = 10;
const MIN_OVERLAY_WIDTH: u16 = 50;
const OVERLAY_WIDTH_PERCENT: u16 = 72;

/// Centered popup of [`NodePublishConsentPrompt`]: its question, what
/// allowing does, and the two options with the declining one focused first.
pub(crate) struct NodePublishConsentOverlay<'a> {
    prompt: &'a NodePublishConsentPrompt,
}

impl<'a> NodePublishConsentOverlay<'a> {
    /// Creates the popup for `prompt`.
    pub(crate) fn new(prompt: &'a NodePublishConsentPrompt) -> Self {
        Self { prompt }
    }

    /// The paragraphs wrapped to `width` columns, with a blank line between
    /// them.
    fn body_lines(&self, width: usize) -> Vec<Line<'static>> {
        let text = Style::default().fg(palette::text());
        let mut lines = Vec::new();
        for (index, paragraph) in self.prompt.paragraphs().into_iter().enumerate() {
            if index > 0 {
                lines.push(Line::from(""));
            }
            lines.extend(
                wrap_lines_breaking_long_words(&paragraph, width)
                    .into_iter()
                    .map(|line| Line::from(Span::styled(line.to_string(), text))),
            );
        }

        lines
    }

    /// The row of options, the focused one highlighted; only the way out
    /// when `close_only`.
    fn options_line(&self, close_only: bool) -> Line<'static> {
        let focused = style::selection_style();
        let plain = Style::default().fg(palette::text());
        if close_only {
            return Line::from(Span::styled(" Esc Close ", focused)).alignment(Alignment::Center);
        }
        let (allow, decline) = if self.prompt.focus_allow() {
            (focused, plain)
        } else {
            (plain, focused)
        };

        Line::from(vec![
            Span::styled(" y Yes ", allow),
            Span::raw("   "),
            Span::styled(" n No ", decline),
            Span::raw("   "),
            Span::styled(" Esc Later ", plain),
        ])
        .alignment(Alignment::Center)
    }
}

impl Component for NodePublishConsentOverlay<'_> {
    fn render(&self, frame: &mut Frame, area: Rect) {
        let width = (area.width * OVERLAY_WIDTH_PERCENT / 100)
            .max(MIN_OVERLAY_WIDTH)
            .min(area.width);
        let body_width = overlay::overlay_content_width(width);
        let mut lines = self.body_lines(body_width);
        lines.push(Line::from(""));
        lines.push(self.options_line(false));
        // The user answers only what is on screen: when the question does
        // not fit, the prompt asks for a larger terminal and can only close.
        let fits = area.width >= MIN_OVERLAY_WIDTH
            && overlay::overlay_required_height(lines.len()) <= area.height;
        self.prompt.mark_shown(fits);
        if !fits {
            lines = wrap_lines_breaking_long_words(ENLARGE_NOTICE, body_width)
                .into_iter()
                .map(|line| Line::from(Span::styled(line.to_string(), Style::default())))
                .collect();
            lines.push(Line::from(""));
            lines.push(self.options_line(true));
        }
        let height = overlay::overlay_required_height(lines.len())
            .max(MIN_OVERLAY_HEIGHT)
            .min(area.height);
        let popup_area =
            overlay::centered_popup_area(area, OVERLAY_WIDTH_PERCENT, 0, width, height);
        let title = self.prompt.title();
        let paragraph =
            Paragraph::new(lines).block(overlay::overlay_block(&title, palette::warning()));

        overlay::clear_popup_area(frame, popup_area);
        frame.render_widget(paragraph, popup_area);
    }
}

#[cfg(test)]
#[path = "node_publish_consent_overlay_test.rs"]
mod tests;
