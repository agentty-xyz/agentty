//! Trajectory page of a harness session: a collapsible tree of its settled
//! turns on the left and an inspector of the selected node on the right.
//!
//! Narrow terminals show one pane at a time: the tree, or the inspector
//! while it has focus.

use std::cell::RefCell;
use std::rc::Rc;

use ag_contracts::TranscriptTurnStatus;
use ag_tui_text::text_util::{
    borrowed_paint_line, format_duration_compact, format_token_count, split_line_at_width,
    truncate_with_ellipsis, wrap_lines_breaking_long_words,
};
use ratatui::Frame;
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Paragraph};

use crate::domain::trajectory::{
    Trajectory, TrajectoryExpansion, TrajectoryNode, TrajectoryRole, TrajectoryRow, status_label,
};
use crate::presentation::help_action::HelpAction;
use crate::presentation::trajectory::{TrajectoryFocus, TrajectoryPanel};
use crate::ui::help_format;
use crate::ui::style::{self, palette};

/// Narrowest content area that shows the tree and inspector side by side.
pub(crate) const SPLIT_MIN_WIDTH: u16 = 100;

/// Share of a split page's width the tree takes.
const TREE_WIDTH_PERCENT: u16 = 40;

/// Columns a role badge takes, wide enough for the longest label.
const BADGE_WIDTH: usize = 9;

/// Columns of the label column of inspector facts.
const FACT_LABEL_WIDTH: usize = 18;

/// Sections whose text keeps its whitespace and breaks only at the pane's
/// edge, because it is code, JSON, or command output rather than prose.
const PREFORMATTED_SECTIONS: [&str; 4] = ["Arguments", "Output", "Raw output", "Result"];

/// Hints while the tree has focus.
const TREE_ACTIONS: [HelpAction; 6] = [
    HelpAction::new("move", "j/k", "Move"),
    HelpAction::new("fold", "h/l", "Collapse or expand"),
    HelpAction::new("toggle", "Enter", "Toggle or inspect"),
    HelpAction::new("inspect", "Tab", "Focus inspector"),
    HelpAction::new("search", "/", "Search"),
    HelpAction::new("back", "Esc", "Back"),
];

/// Hints while the inspector has focus.
const INSPECTOR_ACTIONS: [HelpAction; 4] = [
    HelpAction::new("scroll", "j/k", "Scroll"),
    HelpAction::new("page", "PgDn/PgUp", "Page"),
    HelpAction::new("tree", "Tab", "Focus tree"),
    HelpAction::new("back", "Esc", "Back"),
];

/// Hints while the filter is edited.
const FILTER_ACTIONS: [HelpAction; 2] = [
    HelpAction::new("apply", "Enter", "Keep filter"),
    HelpAction::new("clear", "Esc", "Clear filter"),
];

/// Areas the trajectory page draws into.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct TrajectoryLayout {
    /// Key hints along the bottom.
    pub(crate) footer: Rect,
    /// Title, totals, and the filter along the top.
    pub(crate) header: Rect,
    /// Inspector pane, or `None` when a narrow page shows the tree.
    pub(crate) inspector: Option<Rect>,
    /// Tree pane, or `None` when a narrow page shows the inspector.
    pub(crate) tree: Option<Rect>,
}

impl TrajectoryLayout {
    /// Splits `area` for `focus`: side by side when wide enough, otherwise
    /// the focused pane alone.
    pub(crate) fn new(area: Rect, focus: TrajectoryFocus) -> Self {
        let [header, body, footer] = Layout::vertical([
            Constraint::Length(1),
            Constraint::Min(0),
            Constraint::Length(1),
        ])
        .areas(area);
        let (tree, inspector) = if area.width >= SPLIT_MIN_WIDTH {
            let [tree, inspector] = Layout::horizontal([
                Constraint::Percentage(TREE_WIDTH_PERCENT),
                Constraint::Min(0),
            ])
            .areas(body);

            (Some(tree), Some(inspector))
        } else if focus == TrajectoryFocus::Inspector {
            (None, Some(body))
        } else {
            (Some(body), None)
        };

        Self {
            footer,
            header,
            inspector,
            tree,
        }
    }

    /// Returns how many tree rows show inside the tree pane's border.
    pub(crate) fn tree_height(self) -> usize {
        self.tree
            .map_or(0, |tree| usize::from(tree.height.saturating_sub(2)))
    }
}

/// Cache of the wrapped inspector lines of the last drawn node.
///
/// Keyed by the page's read identity ([`TrajectoryPanel::load_id`]), the
/// selected node, the inspector's content width, and the active theme: the
/// turns never change under one read, so a new selection, a reload, a
/// resize, or a theme switch rebuilds it, and only one node is kept. The key
/// handler measures scroll limits and [`render`] paints from the same
/// snapshot, so a scroll key builds the lines at most once.
#[derive(Default)]
pub(crate) struct TrajectoryInspectorCache {
    cached: RefCell<Option<CachedInspectorLines>>,
}

impl TrajectoryInspectorCache {
    /// Returns the inspector lines of `panel`'s selected node wrapped to
    /// `width`, reusing the last ones when the key matches.
    fn lines(&self, panel: &TrajectoryPanel, width: usize) -> Rc<[Line<'static>]> {
        let key = InspectorKey {
            load_id: panel.load_id,
            node: panel.selected_node(),
            theme_cache_version: style::active_theme_cache_version(),
            width,
        };
        let mut cached = self.cached.borrow_mut();
        if let Some(entry) = cached.as_ref().filter(|entry| entry.key == key) {
            return Rc::clone(&entry.lines);
        }
        let lines: Rc<[Line<'static>]> = inspector_lines(panel, width).into();
        *cached = Some(CachedInspectorLines {
            key,
            lines: Rc::clone(&lines),
        });

        lines
    }
}

/// Identity of one cached set of inspector lines.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct InspectorKey {
    load_id: u64,
    node: Option<TrajectoryNode>,
    theme_cache_version: u64,
    width: usize,
}

/// One cached set of inspector lines and its key.
struct CachedInspectorLines {
    key: InspectorKey,
    lines: Rc<[Line<'static>]>,
}

/// Paints the trajectory page of `panel` for the session titled
/// `session_title` into `area`, wrapping the inspector through `cache`.
pub(crate) fn render(
    frame: &mut Frame,
    area: Rect,
    panel: &TrajectoryPanel,
    session_title: &str,
    cache: &TrajectoryInspectorCache,
) {
    let layout = TrajectoryLayout::new(area, panel.focus);
    frame.render_widget(
        Paragraph::new(header_line(panel, session_title)),
        layout.header,
    );
    if let Some(tree) = layout.tree {
        render_tree(frame, tree, panel);
    }
    if let Some(inspector) = layout.inspector {
        render_inspector(frame, inspector, panel, cache);
    }
    frame.render_widget(Paragraph::new(footer_line(panel)), layout.footer);
}

/// Returns how far the inspector of `panel` can scroll while it has focus
/// in `area`, laid out as [`render`] draws it through `cache`.
pub(crate) fn inspector_max_scroll(
    panel: &TrajectoryPanel,
    area: Rect,
    cache: &TrajectoryInspectorCache,
) -> u16 {
    // A focused inspector always shows, beside the tree or alone.
    let inspector = TrajectoryLayout::new(area, TrajectoryFocus::Inspector)
        .inspector
        .unwrap_or_default();
    let lines = cache.lines(panel, inner_width(inspector));
    let height = usize::from(inspector.height.saturating_sub(2));

    u16::try_from(lines.len().saturating_sub(height)).unwrap_or(u16::MAX)
}

/// Returns the header: title, session, totals, and the filter.
fn header_line(panel: &TrajectoryPanel, session_title: &str) -> Line<'static> {
    let mut spans = vec![
        Span::styled(
            "Trajectory",
            Style::default()
                .fg(palette::accent())
                .add_modifier(Modifier::BOLD),
        ),
        Span::styled(
            format!("  {session_title}"),
            Style::default().fg(palette::text()),
        ),
    ];
    if let (false, Ok(trajectory)) = (panel.is_loading, &panel.trajectory) {
        let (calls, tokens) = trajectory.totals();
        spans.push(Span::styled(
            format!(
                "  ·  {} · {} · {} tok",
                count_label(trajectory.turn_count(), "turn"),
                count_label(calls, "call"),
                tokens.label(format_token_count)
            ),
            Style::default().fg(palette::text_muted()),
        ));
    }
    if panel.is_filter_editing || !panel.filter.is_empty() {
        let cursor = if panel.is_filter_editing { "▏" } else { "" };
        spans.push(Span::styled(
            format!("   / {}{cursor}", panel.filter),
            Style::default()
                .fg(palette::warning())
                .add_modifier(Modifier::BOLD),
        ));
        spans.push(Span::styled(
            format!("  {} matching rows", panel.rows.len()),
            Style::default().fg(palette::text_subtle()),
        ));
    }

    Line::from(spans)
}

/// Returns the key hints of the focused pane or the filter.
fn footer_line(panel: &TrajectoryPanel) -> Line<'static> {
    let actions: &[HelpAction] = if panel.is_filter_editing {
        &FILTER_ACTIONS
    } else if panel.focus == TrajectoryFocus::Inspector {
        &INSPECTOR_ACTIONS
    } else {
        &TREE_ACTIONS
    };

    help_format::footer_line(actions)
}

/// Paints the tree pane.
fn render_tree(frame: &mut Frame, area: Rect, panel: &TrajectoryPanel) {
    let block = pane_block("Turns", panel.focus == TrajectoryFocus::Tree);
    let width = inner_width(area);
    let height = usize::from(area.height.saturating_sub(2));
    let lines = match &panel.trajectory {
        _ if panel.is_loading => message_lines("Reading the trajectory…", width),
        Err(error) => message_lines(&format!("Could not read the trajectory: {error}"), width),
        Ok(trajectory) if trajectory.is_empty() => {
            message_lines("No ag-harness turns recorded for this session yet.", width)
        }
        Ok(_) if panel.rows.is_empty() => message_lines("No node matches the filter.", width),
        Ok(trajectory) => panel
            .rows
            .iter()
            .enumerate()
            .skip(panel.visible_tree_offset(height))
            .take(height)
            .map(|(position, row)| {
                let line = tree_row_line(trajectory, *row, width);
                if position == panel.selected {
                    line.patch_style(style::row_selection_style())
                } else {
                    line
                }
            })
            .collect(),
    };
    frame.render_widget(Paragraph::new(lines).block(block), area);
}

/// Returns the line of one tree row, padded to `width` so a selection
/// highlight spans the pane.
fn tree_row_line(trajectory: &Trajectory, row: TrajectoryRow, width: usize) -> Line<'static> {
    let indent = "  ".repeat(usize::from(row.depth));
    let marker = match row.expansion {
        TrajectoryExpansion::Collapsed => "+ ",
        TrajectoryExpansion::Expanded => "- ",
        TrajectoryExpansion::Leaf => "  ",
    };
    let prefix = format!("{indent}{marker}");
    let mut spans = vec![Span::styled(
        prefix.clone(),
        Style::default().fg(palette::text_subtle()),
    )];
    let mut used = prefix.chars().count();
    if let TrajectoryNode::Turn(turn) = row.node {
        let label = trajectory.preview(row.node);
        used += label.chars().count();
        spans.push(Span::styled(
            label,
            Style::default()
                .fg(palette::text())
                .add_modifier(Modifier::BOLD),
        ));
        for span in turn_stat_spans(trajectory, turn) {
            used += span.content.chars().count();
            spans.push(span);
        }
    } else {
        // Every node but a turn has a role.
        let role = trajectory.role(row.node).unwrap_or(TrajectoryRole::Context);
        let badge = format!("{:<BADGE_WIDTH$} ", role.label());
        used += badge.chars().count();
        spans.push(Span::styled(badge, badge_style(role)));
        let preview =
            truncate_with_ellipsis(&trajectory.preview(row.node), width.saturating_sub(used));
        used += preview.chars().count();
        spans.push(Span::styled(preview, Style::default().fg(palette::text())));
    }
    spans.push(Span::raw(" ".repeat(width.saturating_sub(used))));

    Line::from(spans)
}

/// Returns the muted totals shown after a turn's label, with how it ended
/// when it did not complete.
fn turn_stat_spans(trajectory: &Trajectory, turn: usize) -> Vec<Span<'static>> {
    let stats = trajectory.turn_stats(turn);
    let duration = i64::try_from(stats.duration.as_secs()).unwrap_or(i64::MAX);
    let mut facts = vec![format_duration_compact(duration)];
    if let Some(tokens) = stats.tokens {
        facts.push(format!("{} tok", tokens.label(format_token_count)));
    }
    facts.push(count_label(stats.calls, "call"));
    let mut spans = vec![Span::styled(
        format!("  {}", facts.join(" · ")),
        Style::default().fg(palette::text_muted()),
    )];
    let status_color = match stats.status {
        TranscriptTurnStatus::Completed => None,
        TranscriptTurnStatus::Failed => Some(palette::danger()),
        TranscriptTurnStatus::Interrupted => Some(palette::warning()),
    };
    if let Some(color) = status_color {
        spans.push(Span::styled(
            format!(" · {}", status_label(stats.status)),
            Style::default().fg(color).add_modifier(Modifier::BOLD),
        ));
    }

    spans
}

/// Paints the inspector pane.
///
/// Only the visible lines are borrowed from the cached snapshot, so a frame
/// copies no content it does not paint.
fn render_inspector(
    frame: &mut Frame,
    area: Rect,
    panel: &TrajectoryPanel,
    cache: &TrajectoryInspectorCache,
) {
    let block = pane_block("Inspector", panel.focus == TrajectoryFocus::Inspector);
    let lines = cache.lines(panel, inner_width(area));
    let visible: Vec<Line<'_>> = lines
        .iter()
        .skip(usize::from(panel.inspector_scroll))
        .take(usize::from(area.height.saturating_sub(2)))
        .map(borrowed_paint_line)
        .collect();
    frame.render_widget(Paragraph::new(visible).block(block), area);
}

/// Returns the inspector content of the selected node wrapped to `width`.
fn inspector_lines(panel: &TrajectoryPanel, width: usize) -> Vec<Line<'static>> {
    let (Ok(trajectory), Some(node)) = (&panel.trajectory, panel.selected_node()) else {
        return message_lines("Select a node to inspect it.", width);
    };
    let detail = trajectory.detail(node);
    let mut title = Vec::new();
    if let Some(role) = trajectory.role(node) {
        title.push(Span::styled(
            format!("{} ", role.label()),
            badge_style(role),
        ));
    }
    title.push(Span::styled(
        detail.title,
        Style::default()
            .fg(palette::text())
            .add_modifier(Modifier::BOLD),
    ));
    let mut lines = vec![Line::from(title), Line::default()];
    for (label, value) in detail.facts {
        lines.push(Line::from(vec![
            Span::styled(
                format!("{label:<FACT_LABEL_WIDTH$}"),
                Style::default().fg(palette::text_muted()),
            ),
            Span::styled(value, Style::default().fg(palette::text())),
        ]));
    }
    for (heading, body) in detail.sections {
        lines.push(Line::default());
        lines.push(Line::from(Span::styled(
            format!("── {heading} ──"),
            Style::default()
                .fg(palette::accent_soft())
                .add_modifier(Modifier::BOLD),
        )));
        lines.extend(body_lines(
            &body,
            width,
            PREFORMATTED_SECTIONS.contains(&heading),
        ));
    }

    lines
}

/// Wraps one section body to `width`: preformatted text keeps its
/// whitespace and breaks at the edge, prose wraps at words.
fn body_lines(body: &str, width: usize, is_preformatted: bool) -> Vec<Line<'static>> {
    if body.is_empty() {
        return vec![Line::from(Span::styled(
            "(empty)",
            Style::default().fg(palette::text_subtle()),
        ))];
    }
    let body = body.replace('\t', "    ");
    let text_style = Style::default().fg(palette::text());
    if is_preformatted {
        return body
            .split('\n')
            .flat_map(|line| split_line_at_width(Line::from(line.to_string()), width))
            .map(|line| line.style(text_style))
            .collect();
    }

    wrap_lines_breaking_long_words(&body, width)
        .into_iter()
        .map(|line| {
            let text: String = line
                .spans
                .iter()
                .map(|span| span.content.as_ref())
                .collect();

            Line::styled(text, text_style)
        })
        .collect()
}

/// Returns a bordered pane titled `title`, accented while focused.
fn pane_block(title: &str, is_focused: bool) -> Block<'static> {
    let border = if is_focused {
        Style::default().fg(palette::accent())
    } else {
        style::border_style()
    };

    Block::default()
        .borders(Borders::ALL)
        .border_style(border)
        .title(format!(" {title} "))
}

/// Returns the badge style of `role`: bold, in the role's color.
fn badge_style(role: TrajectoryRole) -> Style {
    Style::default()
        .fg(role_color(role))
        .add_modifier(Modifier::BOLD)
}

/// Returns the color of `role`'s badge.
fn role_color(role: TrajectoryRole) -> Color {
    match role {
        TrajectoryRole::Answer => palette::success(),
        TrajectoryRole::Assistant => palette::accent(),
        TrajectoryRole::Context => palette::text_muted(),
        TrajectoryRole::Result => palette::success_soft(),
        TrajectoryRole::ResultMissing => palette::danger(),
        TrajectoryRole::Thinking => palette::question(),
        TrajectoryRole::ToolCall => palette::warning(),
        TrajectoryRole::User => palette::info(),
    }
}

/// Returns a muted message wrapped to `width`.
fn message_lines(text: &str, width: usize) -> Vec<Line<'static>> {
    let style = Style::default().fg(palette::text_muted());

    body_lines(text, width, false)
        .into_iter()
        .map(|line| line.style(style))
        .collect()
}

/// Returns `"1 turn"` or `"N turns"` for `noun`.
fn count_label(count: usize, noun: &str) -> String {
    if count == 1 {
        format!("1 {noun}")
    } else {
        format!("{count} {noun}s")
    }
}

/// Returns the width inside a bordered pane.
fn inner_width(area: Rect) -> usize {
    usize::from(area.width.saturating_sub(2))
}

#[cfg(test)]
#[path = "trajectory_test.rs"]
mod tests;
