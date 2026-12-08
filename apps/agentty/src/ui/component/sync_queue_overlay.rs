//! Picker popup listing a Sync project's ready queue, active work, blocked
//! work, and owner queue counts, with multi-select session spawning.

use ratatui::Frame;
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{List, ListItem, ListState, Paragraph, Wrap};

use crate::presentation::sync_queue_picker::{SyncQueuePicker, SyncQueuePickerState, SyncQueueRow};
use crate::ui::style::palette;
use crate::ui::{Component, overlay, style};

/// Percentage of the frame width the popup takes on wide terminals.
const OVERLAY_WIDTH_PERCENT: u16 = 78;
/// Minimum popup width, sized for key hints and badges.
const MIN_OVERLAY_WIDTH: u16 = 64;
/// Fixed header + spacer + footer chrome rows around the queue list.
const CHROME_ROWS: usize = 6;

/// Popup rendering the project's Sync queue and selection controls.
pub(crate) struct SyncQueueOverlay<'a> {
    pub(crate) picker: &'a SyncQueuePicker,
}

impl SyncQueueOverlay<'_> {
    /// Returns the header lines describing the project, repository filter, and
    /// queue group counts.
    fn header_lines(&self) -> Vec<Line<'static>> {
        let picker = self.picker;
        let filter_value = match (picker.filter_to_repository, picker.repository.as_deref()) {
            (true, Some(repo)) => repo.to_string(),
            _ => "All repositories".to_string(),
        };
        let mut lines = vec![Line::from(vec![
            Span::styled("Sync project: ", Style::default().fg(palette::text_muted())),
            Span::styled(
                picker.sync_project_key.clone(),
                Style::default()
                    .fg(palette::text())
                    .add_modifier(Modifier::BOLD),
            ),
            Span::styled("  Filter: ", Style::default().fg(palette::text_muted())),
            Span::styled(filter_value, Style::default().fg(palette::text())),
        ])];
        if let SyncQueuePickerState::Ready { queue, .. } = &picker.state {
            let summary = format!(
                "Ready: {}  In progress: {}  Blocked: {}  Owner queue: {}",
                queue.ready.len(),
                queue.in_progress_count,
                queue.blocked_count,
                queue.owner_queue_count
            );
            lines.push(Line::styled(
                summary,
                Style::default().fg(palette::text_muted()),
            ));
        } else {
            lines.push(Line::styled(
                format!("Project: {}", picker.project_name),
                Style::default().fg(palette::text_muted()),
            ));
        }

        lines
    }

    /// Returns footer overflow notice (if any) and keyboard shortcut hints.
    fn footer_lines(&self) -> Vec<Line<'static>> {
        let mut lines = Vec::new();
        if let SyncQueuePickerState::Ready {
            queue,
            selected_numbers,
            ..
        } = &self.picker.state
        {
            if queue.more_ready > 0 {
                lines.push(Line::styled(
                    format!("{} more ready tasks are not shown.", queue.more_ready),
                    Style::default().fg(palette::text_muted()),
                ));
            }
            let filter_hint = if self.picker.repository.is_some() {
                "f: filter | "
            } else {
                ""
            };
            let selected_count = selected_numbers.len();
            let confirm_hint = if selected_count > 0 {
                format!("Enter: spawn {selected_count}")
            } else {
                "Enter: spawn".to_string()
            };
            lines.push(Line::styled(
                format!("j/k: move | Space: select | {filter_hint}{confirm_hint} | q: close"),
                Style::default().fg(palette::text_muted()),
            ));
        } else {
            lines.push(Line::styled(
                "q: close",
                Style::default().fg(palette::text_muted()),
            ));
        }

        lines
    }

    /// Returns the total content row count for sizing the centered popup.
    fn content_rows(&self) -> usize {
        let body_rows = match &self.picker.state {
            SyncQueuePickerState::Ready { queue, .. } => queue.ready.len().max(1),
            SyncQueuePickerState::Loading
            | SyncQueuePickerState::Claiming { .. }
            | SyncQueuePickerState::Failed(_) => 2,
        };
        let extra = usize::from(matches!(
            &self.picker.state,
            SyncQueuePickerState::Ready { queue, .. } if queue.more_ready > 0
        ));

        body_rows.saturating_add(CHROME_ROWS).saturating_add(extra)
    }

    /// Formats one ready task row with selection mark, milestone, title, and
    /// optional human-input gate badge.
    fn ready_item_line(item: &SyncQueueRow, is_selected: bool) -> Line<'static> {
        let mark = if is_selected { "[x] " } else { "[ ] " };
        let mut spans = vec![
            Span::styled(mark, Style::default().fg(palette::accent())),
            Span::styled(
                format!("#{} ", item.number),
                Style::default()
                    .fg(palette::text())
                    .add_modifier(Modifier::BOLD),
            ),
        ];
        if item.human_input_what.is_some() {
            spans.push(Span::styled(
                "[input] ",
                Style::default().fg(palette::warning()),
            ));
        }
        spans.push(Span::styled(
            item.title.clone(),
            Style::default().fg(palette::text()),
        ));
        spans.push(Span::styled(
            format!("  [M{} {}]", item.milestone_number, item.milestone_title),
            Style::default().fg(palette::text_muted()),
        ));
        if let Some(what) = &item.human_input_what {
            spans.push(Span::styled(
                format!("  [input required: {what}]"),
                Style::default().fg(palette::warning()),
            ));
        }

        Line::from(spans)
    }
}

impl Component for SyncQueueOverlay<'_> {
    fn render(&self, frame: &mut Frame, area: Rect) {
        let popup = overlay::centered_popup_area(
            area,
            OVERLAY_WIDTH_PERCENT,
            0,
            MIN_OVERLAY_WIDTH,
            overlay::overlay_required_height(self.content_rows()),
        );
        let block = overlay::overlay_block("Sync queue", palette::accent());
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
            SyncQueuePickerState::Loading => frame.render_widget(
                Paragraph::new("Loading the Sync project queue...")
                    .style(Style::default().fg(palette::warning())),
                body_area,
            ),
            SyncQueuePickerState::Claiming { total } => frame.render_widget(
                Paragraph::new(format!("Claiming {total} task(s) on Sync..."))
                    .style(Style::default().fg(palette::warning())),
                body_area,
            ),
            SyncQueuePickerState::Failed(message) => frame.render_widget(
                Paragraph::new(message.clone())
                    .style(Style::default().fg(palette::danger()))
                    .wrap(Wrap { trim: true }),
                body_area,
            ),
            SyncQueuePickerState::Ready {
                highlighted,
                queue,
                selected_numbers,
            } => {
                if queue.ready.is_empty() {
                    frame.render_widget(
                        Paragraph::new("No ready tasks match the current filter.")
                            .style(Style::default().fg(palette::text_muted())),
                        body_area,
                    );
                    return;
                }
                let rows = queue
                    .ready
                    .iter()
                    .map(|item| {
                        ListItem::new(Self::ready_item_line(
                            item,
                            selected_numbers.contains(&item.number),
                        ))
                    })
                    .collect::<Vec<_>>();
                let list = List::new(rows).highlight_style(style::selection_style());
                let mut state = ListState::default().with_selected(Some(*highlighted));
                frame.render_stateful_widget(list, body_area, &mut state);
            }
        }
    }
}

#[cfg(test)]
#[path = "sync_queue_overlay_test.rs"]
mod tests;
