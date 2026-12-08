//! Overlay popup geometry and compositing helpers.

use ag_tui_text::text_util::wrap_lines_breaking_long_words;
use ratatui::Frame;
use ratatui::layout::{Alignment, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, BorderType, Borders, Clear, Padding, Paragraph};

use crate::ui::style::palette;

const OVERLAY_HORIZONTAL_PADDING: u16 = 2;
const OVERLAY_VERTICAL_PADDING: u16 = 1;
const ANSWER_POPUP_MIN_WIDTH: u16 = 50;
const ANSWER_POPUP_WIDTH_PERCENT: u16 = 72;

/// Percentage and minimum-size constraints for a centered overlay popup.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct OverlayDimensions {
    height_percent: u16,
    min_height: u16,
    min_width: u16,
    width_percent: u16,
}

impl OverlayDimensions {
    /// Creates reusable dimensions for one popup family.
    pub const fn new(
        width_percent: u16,
        height_percent: u16,
        min_width: u16,
        min_height: u16,
    ) -> Self {
        Self {
            height_percent,
            min_height,
            min_width,
            width_percent,
        }
    }

    /// Computes a centered popup rectangle within `area`.
    pub fn centered_popup_area(self, area: Rect) -> Rect {
        centered_popup_area(
            area,
            self.width_percent,
            self.height_percent,
            self.min_width,
            self.min_height,
        )
    }
}

/// Composes sync popup body with optional project and branch context.
pub(crate) fn sync_popup_message(
    default_branch: Option<&str>,
    detail_message: &str,
    project_name: Option<&str>,
) -> String {
    match (project_name, default_branch) {
        (Some(project_name), Some(default_branch)) => format!(
            "Project `{project_name}` on main branch `{default_branch}`.\n\n{detail_message}"
        ),
        (Some(project_name), None) => format!("Project `{project_name}`.\n\n{detail_message}"),
        (None, Some(default_branch)) => {
            format!("Main branch `{default_branch}`.\n\n{detail_message}")
        }
        (None, None) => detail_message.to_string(),
    }
}

/// Clears popup-local cells and immediately reapplies the overlay surface
/// style so modal content never falls back to terminal-default colors.
pub(crate) fn clear_popup_area(frame: &mut Frame, area: Rect) {
    let popup_style = Style::default()
        .fg(palette::text())
        .bg(palette::surface_overlay());

    frame.render_widget(Clear, area);
    frame.render_widget(Block::default().style(popup_style), area);
}

/// Returns a centered popup rectangle constrained by bounds and minimum size.
pub(crate) fn centered_popup_area(
    area: Rect,
    width_percent: u16,
    height_percent: u16,
    min_width: u16,
    min_height: u16,
) -> Rect {
    let popup_width = (area.width * width_percent / 100)
        .max(min_width)
        .min(area.width);
    let popup_height = (area.height * height_percent / 100)
        .max(min_height)
        .min(area.height);

    Rect::new(
        area.x + (area.width.saturating_sub(popup_width)) / 2,
        area.y + (area.height.saturating_sub(popup_height)) / 2,
        popup_width,
        popup_height,
    )
}

/// Returns the inner text width for overlay content based on shared frame
/// chrome.
pub(crate) fn overlay_content_width(popup_width: u16) -> usize {
    let horizontal_chrome = 2 + (OVERLAY_HORIZONTAL_PADDING * 2);

    usize::from(popup_width.saturating_sub(horizontal_chrome).max(1))
}

/// Returns the total popup height required to render a given number of body
/// lines inside the shared overlay frame.
pub(crate) fn overlay_required_height(inner_line_count: usize) -> u16 {
    let vertical_chrome = 2 + (OVERLAY_VERTICAL_PADDING * 2);

    u16::try_from(inner_line_count.saturating_add(usize::from(vertical_chrome))).unwrap_or(u16::MAX)
}

/// Builds a shared rounded overlay frame block with centered styled title and
/// default body padding.
pub(crate) fn overlay_block(title: &str, border_color: Color) -> Block<'static> {
    let title_text = format!(" {title} ");

    Block::default()
        .borders(Borders::ALL)
        .border_type(BorderType::Rounded)
        .border_style(Style::default().fg(border_color))
        .padding(Padding::new(
            OVERLAY_HORIZONTAL_PADDING,
            OVERLAY_HORIZONTAL_PADDING,
            OVERLAY_VERTICAL_PADDING,
            OVERLAY_VERTICAL_PADDING,
        ))
        .title(Span::styled(title_text, overlay_title_style(border_color)))
        .title_alignment(Alignment::Center)
}

/// What [`render_answer_popup`] lays out around the body a question supplies.
pub(crate) struct AnswerPopup<'a> {
    /// Frame title.
    pub(crate) title: &'a str,
    /// Text shown in place of the question when it does not fit.
    pub(crate) enlarge_notice: &'a str,
    /// Smallest popup height.
    pub(crate) min_height: u16,
}

/// Renders a question the user answers only while all of it is on screen.
///
/// `body_lines` wraps the question to the given width; `options_line` builds
/// the row of options, given `true` for the only way out. `mark_shown`
/// receives whether the whole question fits. When it does not, the popup asks
/// for a larger terminal and offers only the way out.
pub(crate) fn render_answer_popup(
    frame: &mut Frame,
    area: Rect,
    popup: &AnswerPopup<'_>,
    body_lines: impl FnOnce(usize) -> Vec<Line<'static>>,
    options_line: impl Fn(bool) -> Line<'static>,
    mark_shown: impl FnOnce(bool),
) {
    let width = (area.width * ANSWER_POPUP_WIDTH_PERCENT / 100)
        .max(ANSWER_POPUP_MIN_WIDTH)
        .min(area.width);
    let body_width = overlay_content_width(width);
    let mut lines = body_lines(body_width);
    lines.push(Line::from(""));
    lines.push(options_line(false));
    let fits =
        area.width >= ANSWER_POPUP_MIN_WIDTH && overlay_required_height(lines.len()) <= area.height;
    mark_shown(fits);
    if !fits {
        lines = wrap_lines_breaking_long_words(popup.enlarge_notice, body_width)
            .into_iter()
            .map(|line| Line::from(Span::styled(line.to_string(), Style::default())))
            .collect();
        lines.push(Line::from(""));
        lines.push(options_line(true));
    }
    let height = overlay_required_height(lines.len())
        .max(popup.min_height)
        .min(area.height);
    let popup_area = centered_popup_area(area, ANSWER_POPUP_WIDTH_PERCENT, 0, width, height);
    let paragraph = Paragraph::new(lines).block(overlay_block(popup.title, palette::warning()));

    clear_popup_area(frame, popup_area);
    frame.render_widget(paragraph, popup_area);
}

/// Returns the shared title text style for overlay frame headers.
fn overlay_title_style(border_color: Color) -> Style {
    Style::default()
        .fg(border_color)
        .add_modifier(Modifier::BOLD)
}

#[cfg(test)]
#[path = "overlay_test.rs"]
mod tests;
