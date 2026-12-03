//! Picker popup that chooses the platform Sync project of the active
//! project from the Platform tab.

use ratatui::Frame;
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{List, ListItem, ListState, Paragraph, Wrap};

use crate::presentation::sync_project_picker::{
    SyncProjectOption, SyncProjectPicker, SyncProjectPickerState,
};
use crate::ui::style::palette;
use crate::ui::{Component, overlay, style};

/// Percentage of the frame width the popup takes on wide terminals.
const OVERLAY_WIDTH_PERCENT: u16 = 60;
/// Narrowest popup, sized for the key hint.
const MIN_OVERLAY_WIDTH: u16 = 50;
/// Rows of the popup besides the choices: the project line, the current
/// choice, a blank row, a blank row, and the key hint.
const CHROME_ROWS: usize = 5;

/// Popup that lists the account's Sync projects with `None` first.
pub(crate) struct SyncProjectOverlay<'a> {
    pub(crate) picker: &'a SyncProjectPicker,
}

impl SyncProjectOverlay<'_> {
    /// Returns the rows above the choices: the project the choice belongs
    /// to and the choice it has now.
    fn header_lines(&self) -> Vec<Line<'static>> {
        let picker = self.picker;
        let current = match (&picker.current, picker.is_stale) {
            (Some(key), true) => Line::from(vec![
                Span::styled("Chosen: ", Style::default().fg(palette::text_muted())),
                Span::styled(
                    format!("{key} (unavailable to this account)"),
                    Style::default().fg(palette::warning()),
                ),
            ]),
            (Some(key), false) => Line::from(vec![
                Span::styled("Chosen: ", Style::default().fg(palette::text_muted())),
                Span::styled(key.clone(), Style::default().fg(palette::text())),
            ]),
            (None, _) => Line::from(vec![
                Span::styled("Chosen: ", Style::default().fg(palette::text_muted())),
                Span::styled("None", Style::default().fg(palette::text())),
            ]),
        };

        vec![
            Line::from(vec![
                Span::styled("Project: ", Style::default().fg(palette::text_muted())),
                Span::styled(
                    picker.project_name.clone(),
                    Style::default()
                        .fg(palette::text())
                        .add_modifier(Modifier::BOLD),
                ),
            ]),
            current,
        ]
    }

    /// Returns the text of one choice.
    fn option_text(option: &SyncProjectOption) -> String {
        match (&option.key, &option.repository) {
            (None, _) => "None: its sessions start no task".to_string(),
            (Some(key), Some(repository)) => format!("{} ({key})  {repository}", option.name),
            (Some(key), None) => format!("{} ({key})", option.name),
        }
    }

    /// Returns the rows below the choices: what is left out and the keys.
    fn footer_lines(&self) -> Vec<Line<'static>> {
        let mut lines = Vec::new();
        if let SyncProjectPickerState::Ready { more_projects, .. } = &self.picker.state
            && *more_projects > 0
        {
            lines.push(Line::styled(
                format!("{more_projects} more projects are not listed."),
                Style::default().fg(palette::text_muted()),
            ));
        }
        let keys = match &self.picker.state {
            SyncProjectPickerState::Ready { .. } => "j/k: move | Enter: choose | q: close",
            SyncProjectPickerState::Loading | SyncProjectPickerState::Failed(_) => "q: close",
        };
        lines.push(Line::styled(
            keys,
            Style::default().fg(palette::text_muted()),
        ));

        lines
    }

    /// Returns how many rows the popup needs for its content.
    fn content_rows(&self) -> usize {
        match &self.picker.state {
            SyncProjectPickerState::Ready { options, .. } => options.len(),
            SyncProjectPickerState::Loading | SyncProjectPickerState::Failed(_) => 2,
        }
        .saturating_add(CHROME_ROWS)
        .saturating_add(usize::from(matches!(
            &self.picker.state,
            SyncProjectPickerState::Ready { more_projects, .. } if *more_projects > 0
        )))
    }
}

impl Component for SyncProjectOverlay<'_> {
    fn render(&self, frame: &mut Frame, area: Rect) {
        let popup = overlay::centered_popup_area(
            area,
            OVERLAY_WIDTH_PERCENT,
            0,
            MIN_OVERLAY_WIDTH,
            overlay::overlay_required_height(self.content_rows()),
        );
        let block = overlay::overlay_block("Sync project", palette::accent());
        let inner = block.inner(popup);
        let header = self.header_lines();
        let footer = self.footer_lines();
        let [header_area, _, body_area, footer_area] = Layout::vertical([
            Constraint::Length(u16::try_from(header.len()).unwrap_or(u16::MAX)),
            Constraint::Length(1),
            Constraint::Min(1),
            Constraint::Length(u16::try_from(footer.len()).unwrap_or(u16::MAX)),
        ])
        .areas(inner);
        overlay::clear_popup_area(frame, popup);
        frame.render_widget(block, popup);
        frame.render_widget(Paragraph::new(header), header_area);
        frame.render_widget(Paragraph::new(footer), footer_area);
        match &self.picker.state {
            SyncProjectPickerState::Loading => frame.render_widget(
                Paragraph::new("Loading the account's Sync projects...")
                    .style(Style::default().fg(palette::warning())),
                body_area,
            ),
            SyncProjectPickerState::Failed(message) => frame.render_widget(
                Paragraph::new(message.clone())
                    .style(Style::default().fg(palette::danger()))
                    .wrap(Wrap { trim: true }),
                body_area,
            ),
            SyncProjectPickerState::Ready {
                options, selected, ..
            } => {
                let rows = options
                    .iter()
                    .map(|option| ListItem::new(Self::option_text(option)))
                    .collect::<Vec<_>>();
                let list = List::new(rows).highlight_style(style::selection_style());
                let mut state = ListState::default().with_selected(Some(*selected));
                frame.render_stateful_widget(list, body_area, &mut state);
            }
        }
    }
}

#[cfg(test)]
#[path = "sync_project_overlay_test.rs"]
mod tests;
