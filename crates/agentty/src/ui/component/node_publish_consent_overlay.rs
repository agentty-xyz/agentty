//! Popup that asks the user to allow publishing a session's node branches,
//! showing the remote, its address, and the identity in full over as many
//! lines as they need.

use ag_tui_text::text_util::wrap_lines_breaking_long_words;
use ratatui::Frame;
use ratatui::layout::{Alignment, Rect};
use ratatui::style::Style;
use ratatui::text::{Line, Span};

use crate::presentation::node_publish_consent::NodePublishConsentPrompt;
use crate::ui::style::palette;
use crate::ui::{Component, overlay, style};

const ENLARGE_NOTICE: &str = "Enlarge the terminal to see the whole question before you answer; \
                              until then you can only close it.";
const MIN_OVERLAY_HEIGHT: u16 = 10;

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
        let title = self.prompt.title();
        let popup = overlay::AnswerPopup {
            title: &title,
            enlarge_notice: ENLARGE_NOTICE,
            min_height: MIN_OVERLAY_HEIGHT,
        };

        overlay::render_answer_popup(
            frame,
            area,
            &popup,
            |width| self.body_lines(width),
            |close_only| self.options_line(close_only),
            |fits| self.prompt.mark_shown(fits),
        );
    }
}

#[cfg(test)]
#[path = "node_publish_consent_overlay_test.rs"]
mod tests;
