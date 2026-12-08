//! Rendering only; action availability belongs to the inspector snapshot.

use std::fmt::Write as _;

use ag_session::{
    EnvId, ForgeKind, GraphNode, GraphNodePlacement, GraphNodeStatus, NodePullRequestLine,
};
use ag_tui_text::text_util::{
    borrowed_paint_line, split_line_at_width, truncate_with_ellipsis,
    wrap_lines_breaking_long_words,
};
use ratatui::Frame;
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::Style;
use ratatui::widgets::{Block, Borders, Paragraph, Wrap};
use unicode_width::UnicodeWidthStr;

use crate::domain::graph_resource::{MeasuredSize, ReclaimOffer};
use crate::domain::node_commit::NodeCommitProgress;
use crate::presentation::execution_graph::{
    FOCUSED_REVIEW_NOTE, GraphEditKind, GraphEditor, GraphView, OWNED_WORKTREE_CANCEL_DROPS,
    PROPOSAL_REPLY_HINT, QUESTION_REPLY_HINT, UNAVAILABLE_STATUS_LABEL, blocked_reason_labels,
};
use crate::presentation::graph_chat::{
    CHILD_INDENT, ChildrenProgress, gate_label, proposal_preview,
};
use crate::ui::Component;
use crate::ui::component::chat_input::ChatInput;
use crate::ui::markdown::MarkdownRenderCache;
use crate::ui::style::palette;

/// Indents the pull request line under the node that owns it, past the
/// selection marker and the node's own name.
const PULL_REQUEST_INDENT: &str = "    ";

/// Rows the header pane has at least: its borders and one line.
const HEADER_MIN_HEIGHT: u16 = 3;

/// Why a running fresh utility node offers no single-node cancel.
const UTILITY_CANCEL_NOTE: &str = "utility node: stops only with its graph (x)";

pub(crate) fn render(
    frame: &mut Frame,
    area: Rect,
    view: &GraphView,
    markdown: &MarkdownRenderCache,
) {
    let editor_label = view
        .editor
        .as_ref()
        .map(|editor| (editor, editor_label(view, editor)));
    let header_width = usize::from(area.width.saturating_sub(2));
    let header_rows = segment_rows(&header_segments(view), header_width);
    let header: Vec<_> = header_rows
        .iter()
        .flat_map(|row| wrap_lines_breaking_long_words(row, header_width))
        .collect();
    let panes = Layout::vertical([
        // The borders and one row per line the header breaks into, leaving
        // the panes below it at least half of a short terminal.
        Constraint::Length(
            u16::try_from(header.len())
                .unwrap_or(u16::MAX)
                .saturating_add(2)
                .min((area.height / 2).max(HEADER_MIN_HEIGHT)),
        ),
        Constraint::Min(0),
        Constraint::Length(match &view.editor {
            // The label, the input, and the whole listing in its pane.
            Some(editor) if editor.kind == GraphEditKind::ReclaimSpace => {
                let listing = view
                    .reclaim_offer
                    .as_ref()
                    .map_or(0, |offer| offer.listing().lines().count());

                u16::try_from(listing + 9).unwrap_or(u16::MAX)
            }
            Some(_) => {
                let label_rows = editor_label
                    .as_ref()
                    .map_or(0, |(_, label)| label_height(label, area.width));
                // The label keeps three rows; a longer one grows the pane.
                let extra_rows = label_rows.saturating_sub(EDITOR_LABEL_ROWS);

                extra_rows.saturating_add(if view.notice.is_empty() { 9 } else { 13 })
            }
            None => 7,
        }),
    ])
    .split(area);
    frame.render_widget(
        Paragraph::new(header).block(block("Execution graphs")),
        panes[0],
    );
    let columns = Layout::horizontal([Constraint::Percentage(30), Constraint::Percentage(70)])
        .split(panes[1]);
    let order = view.node_order();
    let nodes = node_list(
        view,
        &order,
        usize::from(columns[0].width.saturating_sub(2)),
    );
    let selected_row = order
        .iter()
        .position(|placement| placement.index == view.selected_node)
        .unwrap_or_default();
    let node_scroll =
        u16::try_from(selected_row + pull_request_rows_before(view, &order, selected_row))
            .unwrap_or(u16::MAX)
            .saturating_sub(columns[0].height.saturating_sub(3));
    if view.selected_proposal().is_none() {
        frame.render_widget(
            Paragraph::new(nodes)
                .scroll((node_scroll, 0))
                .block(block("Nodes (j/k)")),
            columns[0],
        );
    }
    render_details(
        frame,
        if view.selected_proposal().is_some() {
            panes[1]
        } else {
            columns[1]
        },
        view,
        markdown,
    );
    if let Some((editor, label)) = &editor_label {
        render_editor(frame, panes[2], view, editor, label);
    } else {
        let rows = segment_rows(
            &actions(view),
            usize::from(panes[2].width.saturating_sub(2)),
        );
        frame.render_widget(
            Paragraph::new(format!("{}\n{}", rows.join("\n"), view.notice))
                .wrap(Wrap { trim: false })
                .block(block("Controls")),
            panes[2],
        );
    }
}

/// The header's segments: the selected proposal, or the selected graph's
/// position among the inspector's graphs and its name and identity, then its
/// revision, status, worktree use, the orchestrator's call pool, how many of
/// its items a chat reply can reach now, and how many outputs need a resume
/// first. The header joins them with ` | ` and breaks only between them, so
/// none is ever cut off.
fn header_segments(view: &GraphView) -> Vec<String> {
    if let Some(state) = view.selected_proposal() {
        return vec![format!(
            "Proposal {} v{}",
            state.input.id, state.version.number
        )];
    }
    let Some(graph) = view.graph() else {
        return vec!["Execution graphs: none saved for this session".into()];
    };
    let name = view
        .name()
        .filter(|name| *name != graph.id)
        .map_or_else(String::new, |name| format!("{name} · "));
    let mut segments = vec![
        format!(
            "Graph {}/{}: {name}{}",
            view.selected_graph + 1,
            view.graphs.len(),
            graph.id
        ),
        format!("revision {}", graph.revision),
        view.progress.as_ref().map_or_else(
            || UNAVAILABLE_STATUS_LABEL.into(),
            |progress| format!("{:?}", progress.status),
        ),
        view.worktree_use(),
        view.orchestrator_header(),
    ];
    segments.retain(|segment| !segment.is_empty());
    segments.extend(
        [
            (view.waiting_count(), "waiting for you"),
            (
                view.outputs_needing_resume(),
                "awaiting approval after a resume",
            ),
        ]
        .into_iter()
        .filter(|(count, _)| *count > 0)
        .map(|(count, text)| format!("{count} {text}")),
    );

    segments
}

/// Node rows in the inspector's order, marking the selected one: children
/// indented under their parent, and a parent's status followed by how far
/// its children are. When a parent's row is wider than `width`, its
/// children's progress is dropped first, since the details pane repeats it.
fn node_list(view: &GraphView, order: &[GraphNodePlacement], width: usize) -> String {
    let (Some(graph), Some(progress)) = (view.graph(), view.progress.as_ref()) else {
        return String::new();
    };

    order.iter().fold(String::new(), |mut text, placement| {
        let node = &progress.nodes[placement.index];
        let row = format!(
            "{} {}{}: {:?}{}",
            if placement.index == view.selected_node {
                ">"
            } else {
                " "
            },
            if placement.is_child { CHILD_INDENT } else { "" },
            node.node_id,
            node.status,
            view.commit_of(&node.node_id)
                .map_or_default(|commit| format!(", {}", commit.label()))
        );
        let children = ChildrenProgress::of(
            &graph.nodes,
            Some(progress),
            &graph.nodes[placement.index].id,
        )
        .map(|children| format!(" ({})", children.label()))
        .filter(|children| row.width() + children.width() <= width)
        .unwrap_or_default();
        let _ = writeln!(text, "{row}{children}");
        if let Some(note) = view.row_note_of(&graph.nodes[placement.index].id) {
            let _ = writeln!(
                text,
                "{PULL_REQUEST_INDENT}{}",
                truncate_with_ellipsis(note, width.saturating_sub(PULL_REQUEST_INDENT.len()))
            );
        }

        text
    })
}

/// Rows above the node at `position` in `order` that no node owns: the
/// pull request lines of the nodes before it, which the node list scrolls
/// past.
fn pull_request_rows_before(
    view: &GraphView,
    order: &[GraphNodePlacement],
    position: usize,
) -> usize {
    let Some(graph) = view.graph() else {
        return 0;
    };

    order[..position]
        .iter()
        .filter(|placement| view.row_note_of(&graph.nodes[placement.index].id).is_some())
        .count()
}

fn render_details(frame: &mut Frame, area: Rect, view: &GraphView, markdown: &MarkdownRenderCache) {
    let block = block(if view.selected_proposal().is_some() {
        "Graph proposal (J/K scroll)"
    } else {
        "Node and exact output (J/K scroll)"
    });
    let inner = block.inner(area);
    let width = usize::from(inner.width);
    let metadata = details(view);
    // Proposal previews are Markdown; node metadata stays plain text.
    let proposal = view
        .selected_proposal()
        .map(|_| markdown.render(&metadata, width));
    let metadata = proposal.as_deref().map_or_else(
        || wrap_lines_breaking_long_words(&metadata, width),
        |lines| {
            lines
                .iter()
                .flat_map(|line| split_line_at_width(borrowed_paint_line(line), width))
                .collect()
        },
    );
    let output = view
        .outputs
        .get(view.selected_output)
        .filter(|_| {
            view.graph()
                .is_some_and(|graph| graph.nodes.get(view.selected_node).is_some())
        })
        .map_or_default(|output| markdown.render(output.display(), width));
    // Split oversized Markdown tokens before slicing the viewport. Borrow
    // cached spans for lines that fit, leaving the cached output shared.
    let lines = metadata
        .into_iter()
        .chain(
            output
                .iter()
                .flat_map(|line| split_line_at_width(borrowed_paint_line(line), width)),
        )
        .skip(usize::from(view.scroll))
        .take(usize::from(inner.height))
        .collect::<Vec<_>>();
    frame.render_widget(Paragraph::new(lines).block(block), area);
}

/// Rows the label of an editor has at least.
const EDITOR_LABEL_ROWS: u16 = 3;

/// Rows `label` takes wrapped to `width` columns.
fn label_height(label: &str, width: u16) -> u16 {
    u16::try_from(wrap_lines_breaking_long_words(label, usize::from(width)).len())
        .unwrap_or(u16::MAX)
}

/// What the editor asks of the user, in the words of its kind.
fn editor_label(view: &GraphView, editor: &GraphEditor) -> String {
    match editor.kind {
        GraphEditKind::Reply => "Reply to selected task (Enter sends; Esc cancels)".into(),
        GraphEditKind::Cancel => format!(
            "Type cancel, then Enter to cancel this graph{}{}",
            if view.graph().is_some_and(|graph| {
                graph.nodes.iter().any(|node| {
                    node.parent_id.is_none() && matches!(node.env_id, EnvId::TaskWorktree(_))
                })
            }) {
                ". The worktrees of its running standalone nodes go with the changes they have not \
                 committed, unless they hold commits"
            } else {
                ""
            },
            following_sentence(&view.graph_stay_open_clause())
        ),
        GraphEditKind::CancelNode => format!(
            "Type cancel, then Enter to stop running node {}; the rest of the graph keeps \
             running{}",
            view.node().map_or_default(|node| node.node_id.as_str()),
            if view.action_target().owns_worktree() {
                format!(
                    ". {OWNED_WORKTREE_CANCEL_DROPS}{}",
                    following_sentence(&view.node_stay_open_clause())
                )
            } else {
                String::new()
            }
        ),
        GraphEditKind::DiscardWorktree => format!(
            "Type discard, then Enter to delete the worktree of node {}, its branch {}, and the \
             work in them that nothing else keeps: its commits and uncommitted changes{}",
            view.node().map_or_default(|node| node.node_id.as_str()),
            view.kept_worktree
                .as_ref()
                .map_or_default(|kept| kept.id.branch()),
            following_sentence(&view.node_stay_open_clause())
        ),
        GraphEditKind::ReclaimSpace => {
            let summary = view
                .reclaim_offer
                .as_ref()
                .map_or_default(ReclaimOffer::summary);
            if view.notice.is_empty() {
                summary
            } else {
                format!("{}\n{summary}", view.notice)
            }
        }
        GraphEditKind::ExtendBudget => format!(
            "Type how many provider calls to add to budget {}, then Enter (recorded; Esc cancels)",
            view.exhausted_budget().unwrap_or_default()
        ),
        GraphEditKind::ExtendPool => "Type how many provider calls to add to the session's pool, \
                                      then Enter (Esc cancels)"
            .into(),
        GraphEditKind::Withdraw => view
            .withdrawal_preview()
            .map_or_default(|preview| preview.prompt()),
    }
}

/// `clause` as a sentence that follows a label that ends without a period,
/// or nothing when it is empty.
fn following_sentence(clause: &str) -> String {
    if clause.is_empty() {
        String::new()
    } else {
        format!(". {clause}")
    }
}

fn render_editor(
    frame: &mut Frame,
    area: Rect,
    view: &GraphView,
    editor: &GraphEditor,
    label: &str,
) {
    if editor.kind == GraphEditKind::ReclaimSpace {
        render_reclaim_confirmation(frame, area, view, editor, label);

        return;
    }
    let editor_areas = Layout::vertical([
        Constraint::Length(label_height(label, area.width).max(EDITOR_LABEL_ROWS)),
        Constraint::Min(3),
        Constraint::Length(if view.notice.is_empty() { 1 } else { 5 }),
    ])
    .split(area);
    frame.render_widget(
        Paragraph::new(label).wrap(Wrap { trim: false }),
        editor_areas[0],
    );
    ChatInput::new("Graph input", editor.input.text(), editor.input.cursor)
        .footer(if editor.needs_reconciliation {
            "Ctrl+r reconcile draft | Esc discard"
        } else {
            "Enter send | Alt+Enter newline | Esc cancel"
        })
        .render(frame, editor_areas[1]);
    if !view.notice.is_empty() {
        frame.render_widget(
            Paragraph::new(view.notice.as_str())
                .wrap(Wrap { trim: false })
                .scroll((view.notice_scroll, 0))
                .block(block("Notice (PgUp/PgDn scroll)")),
            editor_areas[2],
        );
    }
}

/// Draws the confirmation of freeing worktree space: `label` with what it
/// deletes, the input, and the whole listing in a pane sized to it, never
/// scrolled. It records whether the listing fit, since only a listing that
/// was on screen may be confirmed.
fn render_reclaim_confirmation(
    frame: &mut Frame,
    area: Rect,
    view: &GraphView,
    editor: &GraphEditor,
    label: &str,
) {
    let listing = view
        .reclaim_offer
        .as_ref()
        .map_or_default(ReclaimOffer::listing);
    let listing_rows = u16::try_from(listing.lines().count()).unwrap_or(u16::MAX);
    let areas = Layout::vertical([
        Constraint::Length(4),
        Constraint::Length(3),
        Constraint::Length(listing_rows.saturating_add(2)),
    ])
    .split(area);
    frame.render_widget(Paragraph::new(label).wrap(Wrap { trim: false }), areas[0]);
    ChatInput::new("Graph input", editor.input.text(), editor.input.cursor)
        .footer("Enter send | Esc keep them")
        .render(frame, areas[1]);
    let pane = block("Deleted on confirmation");
    let fits = pane.inner(areas[2]).height >= listing_rows
        && listing
            .lines()
            .all(|line| line.width() <= usize::from(pane.inner(areas[2]).width));
    view.reclaim_shown.set(fits);
    frame.render_widget(Paragraph::new(listing).block(pane), areas[2]);
}

fn block(title: &str) -> Block<'_> {
    Block::default()
        .title(title)
        .borders(Borders::ALL)
        .border_style(Style::default().fg(palette::border()))
}

/// Lays `segments` out in rows of at most `width` columns, separated by
/// ` | ` and broken only between segments, so a key never parts from its
/// label nor a count from its name; a segment wider than `width` takes a row
/// of its own.
fn segment_rows<S: AsRef<str>>(segments: &[S], width: usize) -> Vec<String> {
    let mut rows: Vec<String> = Vec::new();
    for segment in segments.iter().map(AsRef::as_ref) {
        match rows.last_mut() {
            Some(row) if row.width() + " | ".len() + segment.width() <= width => {
                row.push_str(" | ");
                row.push_str(segment);
            }
            _ => rows.push(segment.to_string()),
        }
    }

    rows
}

fn actions(view: &GraphView) -> Vec<&'static str> {
    let mut actions = vec![
        "q back",
        "[/] graph",
        "j/k node",
        "r refresh",
        "o output",
        "N notes",
    ];
    if view.proposal.is_some() {
        actions.push("p proposal");
    }
    if view.selected_proposal().is_some() {
        let mut actions = vec![
            "q back",
            "[/] execution graphs",
            "r refresh",
            "J/K scroll",
            "N notes",
        ];
        if view
            .selected_proposal()
            .is_some_and(|state| !state.version.is_cancelled && state.version.approval.is_none())
        {
            actions.push(PROPOSAL_REPLY_HINT);
        }
        push_orchestrator_hint(view, &mut actions);
        return actions;
    }
    if view.can_accept() {
        actions.push("a accept displayed version");
    }
    if view.can_continue() {
        actions.push("e reply/revise");
    }
    if view
        .node()
        .is_some_and(|node| node.status == GraphNodeStatus::AwaitingAnswers)
    {
        actions.push(QUESTION_REPLY_HINT);
    }
    if view.can_retry() {
        // An uncommitted node keeps its finished work, which `t` commits.
        actions.push(
            if view
                .node()
                .is_some_and(|node| node.status == GraphNodeStatus::Uncommitted)
            {
                "t retry commit"
            } else {
                "t retry node"
            },
        );
    }
    if view.can_withdraw() {
        actions.push("d withdraw node");
    }
    if view.can_discard_worktree() {
        actions.push("d discard worktree");
    }
    if view.can_cancel_node() {
        actions.push("c cancel node");
    }
    if view.is_running_utility() {
        actions.push(UTILITY_CANCEL_NOTE);
    }
    if view.can_resume() {
        actions.push("s resume graph");
    }
    if view.can_extend_budget() {
        actions.push("b add provider calls");
    } else if view.can_extend_pool() {
        actions.push("b raise chat call pool");
    }
    if view.can_cancel() {
        actions.push("x cancel graph");
    }
    if view.can_offer_reclaim() {
        actions.push("f free disk space");
    }
    if view.can_open_pull_request() {
        actions.push(
            match view.selected_pull_request().and_then(|line| line.forge) {
                Some(ForgeKind::GitLab) => "v open merge request",
                _ => "v open pull request",
            },
        );
    }
    if view.publish_hold.is_some() {
        actions.push("P publish node branches");
    }
    push_orchestrator_hint(view, &mut actions);

    actions
}

/// Adds the hint of `O`, which switches the session's orchestrator, when
/// the session orchestrates its graphs.
fn push_orchestrator_hint(view: &GraphView, actions: &mut Vec<&'static str>) {
    match view.is_orchestrating {
        Some(true) => actions.push("O switch orchestrator off"),
        Some(false) => actions.push("O switch orchestrator on"),
        None => {}
    }
}

/// The details lines of a node's pull request: what it is, its address,
/// and the branch it merges into with its place among the graph's stacks.
fn pull_request_details(line: &NodePullRequestLine) -> String {
    let label = match line.forge {
        Some(ForgeKind::GitLab) => "Merge request",
        _ => "Pull request",
    };
    let mut text = format!("{label}: {}\n", line.text);
    if let Some(url) = &line.url {
        let _ = writeln!(text, "Address: {url}");
    }
    match line.stack.wording() {
        Some(place) => {
            let _ = writeln!(text, "Base: {} ({place})", line.base);
        }
        None => {
            let _ = writeln!(text, "Base: {}", line.base);
        }
    }

    text
}

/// The `Children:` line of node `node_id` with its progress, or nothing for a
/// node without children.
fn children_details(view: &GraphView, nodes: &[GraphNode], node_id: &str) -> String {
    let Some(progress) = ChildrenProgress::of(nodes, view.progress.as_ref(), node_id) else {
        return String::new();
    };
    let children = nodes
        .iter()
        .filter(|child| child.parent_id.as_deref() == Some(node_id))
        .map(|child| child.id.as_str())
        .collect::<Vec<_>>();

    format!("Children: {} ({})\n", children.join(", "), progress.label())
}

fn details(view: &GraphView) -> String {
    if let Some(proposal) = view.selected_proposal() {
        return proposal_preview(proposal);
    }
    let Some(graph) = view.graph() else {
        return "No saved execution graphs. Press q to return.".into();
    };
    let Some(node) = graph.nodes.get(view.selected_node) else {
        return String::new();
    };
    let mut text = format!(
        "{}\nAgent: {} ({}, {})\nObjective: {}\n",
        node.id,
        node.definition.name,
        node.agent.kind(),
        node.agent.model().as_str(),
        node.objective
    );
    if let Some(parent) = &node.parent_id {
        let _ = writeln!(text, "Parent: {parent} (shares its workspace)");
    }
    if let EnvId::TaskWorktree(worktree) = &node.env_id {
        let _ = writeln!(
            text,
            "Worktree: {} ({})",
            worktree.branch(),
            view.task_worktrees
                .size_of(worktree)
                .map_or_else(|| "not measured yet".to_string(), MeasuredSize::label)
        );
    }
    if let Some(line) = view.pull_request_of(&node.id) {
        text.push_str(&pull_request_details(line));
    }
    text.push_str(&children_details(view, &graph.nodes, &node.id));
    if view.is_focused_review() {
        text.push_str(FOCUSED_REVIEW_NOTE);
        text.push('\n');
    }
    for dependency in &node.dependencies {
        let _ = writeln!(
            text,
            "Requires {}: {}",
            dependency.node_id,
            gate_label(&dependency.gate)
        );
    }
    if let Some(progress) = view.node() {
        let _ = writeln!(
            text,
            "Status: {:?} | Attempts: {}",
            progress.status,
            progress.executions.len()
        );
        // A withdrawn node is settled, so its withdrawal is no blocker.
        let prefix = if progress.status == GraphNodeStatus::Withdrawn {
            ""
        } else {
            "Blocked: "
        };
        for reason in blocked_reason_labels(progress) {
            let _ = writeln!(text, "{prefix}{reason}");
        }
        for line in view
            .commit_of(&progress.node_id)
            .map_or_default(NodeCommitProgress::detail_lines)
        {
            let _ = writeln!(text, "{line}");
        }
        if progress.status == GraphNodeStatus::Uncommitted {
            let _ = writeln!(
                text,
                "Work done, not committed: `t` commits it again without running the turn"
            );
        }
        if let Some(error) = &progress.last_error {
            let _ = writeln!(text, "Error: {error}");
        }
        for question in &progress.questions {
            let _ = writeln!(
                text,
                "Question: {} {}",
                question.text,
                question.options.join(" / ")
            );
        }
    }
    if let Some(output) = view.outputs.get(view.selected_output) {
        let result = &output.result;
        let reference = &result.reference;
        let _ = writeln!(
            text,
            "\nOutput {}/{}: {} v{} ({:?})",
            view.selected_output + 1,
            view.outputs.len(),
            reference.output_name,
            reference.version,
            result.state
        );
    }

    text
}

#[cfg(test)]
#[path = "execution_graph_test.rs"]
mod tests;
