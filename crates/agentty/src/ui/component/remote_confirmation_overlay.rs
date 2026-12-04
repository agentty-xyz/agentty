//! Popup that asks the user to confirm where a project's sessions publish,
//! showing every address in full over as many lines as it needs.

use ag_git::RemoteAddresses;
use ag_tui_text::text_util::wrap_lines_breaking_long_words;
use ratatui::Frame;
use ratatui::layout::{Alignment, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::Paragraph;

use crate::presentation::remote_confirmation::RemotePrompt;
use crate::ui::style::palette;
use crate::ui::{Component, overlay, style};

const AGENT_WARNING: &str = "Agents can change `origin`; confirm only an address you recognize.";
const LOCAL_WARNING: &str =
    "A push to a local path or loopback address runs that repository's hooks on this machine.";
const ENLARGE_NOTICE: &str =
    "Enlarge the terminal to see every address before you confirm; until then you can only cancel.";
const MIN_OVERLAY_HEIGHT: u16 = 12;
const MIN_OVERLAY_WIDTH: u16 = 50;
const OVERLAY_WIDTH_PERCENT: u16 = 72;
const TITLE: &str = "Confirm where this project publishes";

/// Centered popup that shows the addresses a session wants to publish to and
/// the project's confirmed remote, and offers the choices of
/// [`RemotePrompt`].
pub(crate) struct RemoteConfirmationOverlay<'a> {
    confirmation: &'a RemotePrompt,
}

impl<'a> RemoteConfirmationOverlay<'a> {
    /// Creates the popup for `confirmation`.
    pub(crate) fn new(confirmation: &'a RemotePrompt) -> Self {
        Self { confirmation }
    }

    /// The body, wrapped to `width` columns: what each address set is, the
    /// warnings, and a blank line before the options.
    fn body_lines(&self, width: usize) -> Vec<Line<'static>> {
        let confirmation = self.confirmation;
        let mut paragraphs: Vec<(String, Style)> = Vec::new();
        let text = Style::default().fg(palette::text());
        let muted = Style::default().fg(palette::text_muted());
        let warning = Style::default().fg(palette::warning());
        if let Some(notice) = confirmation.notice {
            paragraphs.push((notice.to_string(), warning));
            paragraphs.push((String::new(), text));
        }
        match (&confirmation.shown, &confirmation.project) {
            (Some(shown), project) => {
                paragraphs.push((
                    if confirmation.is_for_project {
                        "This project's branch sync will pull from and push to:"
                    } else {
                        "This session will fetch from and push to:"
                    }
                    .to_string(),
                    text,
                ));
                Self::push_addresses(&mut paragraphs, shown, text);
                if let Some(project) = project {
                    paragraphs.push((String::new(), text));
                    paragraphs.push((
                        "This project's confirmed remote is another:".to_string(),
                        text,
                    ));
                    Self::push_addresses(&mut paragraphs, project, text);
                }
            }
            (None, Some(project)) => {
                paragraphs.push((
                    if confirmation.is_for_project {
                        "This project's repository has no `origin` remote. This project's \
                         confirmed remote:"
                    } else {
                        "This session recorded no remote when it started. This project's confirmed \
                         remote:"
                    }
                    .to_string(),
                    text,
                ));
                Self::push_addresses(&mut paragraphs, project, text);
            }
            (None, None) => {}
        }
        let reaches_this_machine = confirmation
            .shown
            .iter()
            .chain(&confirmation.project)
            .any(RemoteAddresses::reaches_this_machine);
        paragraphs.push((String::new(), text));
        if reaches_this_machine {
            paragraphs.push((LOCAL_WARNING.to_string(), warning));
        }
        paragraphs.push((AGENT_WARNING.to_string(), muted));
        let mut lines = Vec::new();
        for (paragraph, paragraph_style) in paragraphs {
            if paragraph.is_empty() {
                lines.push(Line::from(""));
                continue;
            }
            lines.extend(
                wrap_lines_breaking_long_words(&paragraph, width)
                    .into_iter()
                    .map(|line| Line::from(Span::styled(line.to_string(), paragraph_style))),
            );
        }

        lines
    }

    /// Adds the fetch address and each push address of `addresses`.
    fn push_addresses(
        paragraphs: &mut Vec<(String, Style)>,
        addresses: &RemoteAddresses,
        text: Style,
    ) {
        paragraphs.push((
            format!(
                "fetch: {}",
                RemoteAddresses::display_address(&addresses.fetch_url)
            ),
            text,
        ));
        for push_url in &addresses.push_urls {
            paragraphs.push((
                format!("push: {}", RemoteAddresses::display_address(push_url)),
                text,
            ));
        }
    }

    /// The row of options, the focused one highlighted; only cancel when
    /// `cancel_only`.
    fn options_line(&self, cancel_only: bool) -> Line<'static> {
        let mut spans = Vec::new();
        let shown = self
            .confirmation
            .options()
            .into_iter()
            .enumerate()
            .filter(|(_, option)| !cancel_only || option.choice.is_none());
        for (index, option) in shown {
            if !spans.is_empty() {
                spans.push(Span::raw("   "));
            }
            let option_style = if index == self.confirmation.focus() {
                style::selection_style()
            } else {
                Style::default()
                    .fg(palette::text())
                    .add_modifier(Modifier::empty())
            };
            spans.push(Span::styled(
                format!(" {} {} ", option.key, option.label),
                option_style,
            ));
        }

        Line::from(spans).alignment(Alignment::Center)
    }
}

impl Component for RemoteConfirmationOverlay<'_> {
    fn render(&self, frame: &mut Frame, area: Rect) {
        let width = (area.width * OVERLAY_WIDTH_PERCENT / 100)
            .max(MIN_OVERLAY_WIDTH)
            .min(area.width);
        let body_width = overlay::overlay_content_width(width);
        let mut lines = self.body_lines(body_width);
        lines.push(Line::from(""));
        lines.push(self.options_line(false));
        // The user confirms only what is on screen: when the addresses do not
        // fit, the prompt asks for a larger terminal and offers only cancel.
        let fits = area.width >= MIN_OVERLAY_WIDTH
            && overlay::overlay_required_height(lines.len()) <= area.height;
        self.confirmation.mark_shown(fits);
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
        let paragraph =
            Paragraph::new(lines).block(overlay::overlay_block(TITLE, palette::warning()));

        overlay::clear_popup_area(frame, popup_area);
        frame.render_widget(paragraph, popup_area);
    }
}

#[cfg(test)]
#[path = "remote_confirmation_overlay_test.rs"]
mod tests;
