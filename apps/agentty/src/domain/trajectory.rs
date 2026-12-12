//! Display-neutral projection of a harness session's trajectory: its
//! settled turns as a collapsible tree of what entered and left the model's
//! context, one node per prompt, reasoning, message, tool call, tool
//! result, and final answer.
//!
//! [`Trajectory`] flattens the tree into [`TrajectoryRow`]s for the expanded
//! nodes or the nodes a search matches, and describes each node as a role, a
//! one-line preview, and the full [`TrajectoryDetail`] an inspector shows.

use std::collections::HashSet;
use std::time::Duration;

use ag_contracts::{
    TranscriptItem, TranscriptToolCall, TranscriptTurn, TranscriptTurnStatus, TranscriptUsage,
};
use serde_json::Value;

use crate::domain::session_usage::{LOWER_BOUND_MARK, NOT_RECORDED_TEXT, UNREPORTED_TEXT};

/// Argument fields that name what a tool call acted on, most specific
/// first.
const TARGET_FIELDS: [&str; 6] = ["path", "command", "pattern", "query", "url", "file"];

/// Shortest line of underscores that ends a prompt's instruction envelope;
/// Agentty's protocol templates draw a much longer one.
const ENVELOPE_RULE_MIN_LENGTH: usize = 20;

/// What one trajectory node is, labeled like a context role.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum TrajectoryRole {
    /// The turn's validated final output.
    Answer,
    /// Assistant text written beside tool calls.
    Assistant,
    /// Host instructions given for one turn.
    Context,
    /// A tool result the model received.
    Result,
    /// A tool call the turn stopped before answering.
    ResultMissing,
    /// Provider reasoning.
    Thinking,
    /// A tool call the model made.
    ToolCall,
    /// The turn's input.
    User,
}

impl TrajectoryRole {
    /// Returns the uppercase badge label of the role.
    pub fn label(self) -> &'static str {
        match self {
            Self::Answer => "ANSWER",
            Self::Assistant => "ASSISTANT",
            Self::Context => "CONTEXT",
            Self::Result => "RESULT",
            Self::ResultMissing => "NO RESULT",
            Self::Thinking => "THINKING",
            Self::ToolCall => "TOOL CALL",
            Self::User => "USER",
        }
    }
}

/// One node of the trajectory tree, addressed by positions in the loaded
/// turns.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum TrajectoryNode {
    /// The instruction envelope Agentty wrapped around the user's prompt
    /// in input block `input`.
    Envelope {
        /// Position of the block in the turn's input.
        input: usize,
        /// Position of the turn.
        turn: usize,
    },
    /// The user's prompt in input block `input`, without its envelope.
    Input {
        /// Position of the block in the turn's input.
        input: usize,
        /// Position of the turn.
        turn: usize,
    },
    /// The turn's host instructions.
    Instructions(usize),
    /// Item `item` the model produced in the turn.
    Item {
        /// Position of the item in the turn.
        item: usize,
        /// Position of the turn.
        turn: usize,
    },
    /// The result of tool-call item `item`.
    ToolResult {
        /// Position of the tool-call item in the turn.
        item: usize,
        /// Position of the turn.
        turn: usize,
    },
    /// The turn itself, which holds every other node of it.
    Turn(usize),
}

impl TrajectoryNode {
    /// Returns the node that holds this one, or `None` for a turn.
    pub fn parent(self) -> Option<Self> {
        match self {
            Self::Turn(_) => None,
            Self::Envelope { turn, .. }
            | Self::Input { turn, .. }
            | Self::Instructions(turn)
            | Self::Item { turn, .. } => Some(Self::Turn(turn)),
            Self::ToolResult { item, turn } => Some(Self::Item { item, turn }),
        }
    }
}

/// Whether a row holds children, and whether they show.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum TrajectoryExpansion {
    /// The node holds children that are hidden.
    Collapsed,
    /// The node holds children that show below it.
    Expanded,
    /// The node holds no children.
    Leaf,
}

/// One visible row of the flattened trajectory tree.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct TrajectoryRow {
    /// Nesting level: turns at zero.
    pub depth: u8,
    /// Whether the node holds children, and whether they show.
    pub expansion: TrajectoryExpansion,
    /// The node the row shows.
    pub node: TrajectoryNode,
}

/// Totals of one turn shown beside its row.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct TurnStats {
    /// Tool calls the model made.
    pub calls: usize,
    /// Time from admission to settlement, to the second.
    pub duration: Duration,
    /// How the turn ended.
    pub status: TranscriptTurnStatus,
    /// Input and output tokens, or `None` when the turn recorded no usage.
    pub tokens: Option<TokenTotal>,
}

/// Input and output tokens of one or more turns.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum TokenTotal {
    /// Tokens the requests reported, a lower bound when some request
    /// reported none.
    Known {
        /// Tokens reported.
        count: u64,
        /// Whether some request reported no input or output count.
        is_lower_bound: bool,
    },
    /// No request reported its input or output count.
    Unreported,
}

impl TokenTotal {
    /// Returns the input and output tokens of turn usage `usage`.
    fn of(usage: TranscriptUsage) -> Self {
        if usage.is_unreported() {
            return Self::Unreported;
        }

        Self::Known {
            count: usage.input.saturating_add(usage.output),
            is_lower_bound: usage.unreported_requests > 0,
        }
    }

    /// Adds `other`: the sum stays unknown only while both are unknown, and
    /// is a lower bound once either side is one or unknown.
    #[must_use]
    fn add(self, other: Self) -> Self {
        match (self, other) {
            (Self::Unreported, Self::Unreported) => Self::Unreported,
            (Self::Known { count, .. }, Self::Unreported)
            | (Self::Unreported, Self::Known { count, .. }) => Self::Known {
                count,
                is_lower_bound: true,
            },
            (
                Self::Known {
                    count,
                    is_lower_bound,
                },
                Self::Known {
                    count: other_count,
                    is_lower_bound: other_is_lower_bound,
                },
            ) => Self::Known {
                count: count.saturating_add(other_count),
                is_lower_bound: is_lower_bound || other_is_lower_bound,
            },
        }
    }

    /// Returns how a view writes this total, with `format_count` spelling a
    /// known count: `?` when unknown and `≥` before a lower bound, as the
    /// usage panel writes them.
    pub fn label(self, format_count: fn(u64) -> String) -> String {
        match self {
            Self::Known {
                count,
                is_lower_bound: false,
            } => format_count(count),
            Self::Known {
                count,
                is_lower_bound: true,
            } => format!("{LOWER_BOUND_MARK}{}", format_count(count)),
            Self::Unreported => UNREPORTED_TEXT.to_string(),
        }
    }
}

/// Everything an inspector shows for one node.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct TrajectoryDetail {
    /// Labeled one-line facts, such as status or token counts.
    pub facts: Vec<(&'static str, String)>,
    /// Titled bodies of full content, such as arguments and output.
    pub sections: Vec<(&'static str, String)>,
    /// Heading of the node.
    pub title: String,
}

/// The settled turns of one harness session, read-only.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct Trajectory {
    turns: Vec<TranscriptTurn>,
}

impl Trajectory {
    /// Wraps `turns`, oldest first.
    pub fn new(turns: Vec<TranscriptTurn>) -> Self {
        Self { turns }
    }

    /// Returns whether the session settled no turn.
    pub fn is_empty(&self) -> bool {
        self.turns.is_empty()
    }

    /// Returns how many turns settled.
    pub fn turn_count(&self) -> usize {
        self.turns.len()
    }

    /// Returns the nodes expanded when the trajectory opens: the newest
    /// turn, so it reads as an overview with the latest work open, and every
    /// tool call, so its result shows once its turn expands.
    pub fn default_expanded(&self) -> HashSet<TrajectoryNode> {
        let mut expanded: HashSet<TrajectoryNode> = self
            .turns
            .iter()
            .enumerate()
            .flat_map(|(turn, record)| {
                record
                    .items
                    .iter()
                    .enumerate()
                    .filter(|(_, item)| matches!(item, TranscriptItem::ToolCall(_)))
                    .map(move |(item, _)| TrajectoryNode::Item { item, turn })
            })
            .collect();
        if let Some(last) = self.turns.len().checked_sub(1) {
            expanded.insert(TrajectoryNode::Turn(last));
        }

        expanded
    }

    /// Returns every node that holds children.
    pub fn expandable_nodes(&self) -> HashSet<TrajectoryNode> {
        let mut nodes = self.default_expanded();
        nodes.extend((0..self.turns.len()).map(TrajectoryNode::Turn));

        nodes
    }

    /// Flattens the tree into visible rows.
    ///
    /// With an empty `filter`, a node's children show when `expanded` holds
    /// it. Otherwise every node whose text holds `filter`, ignoring case,
    /// shows with the nodes that hold it, and a turn whose own label matches
    /// shows whole.
    pub fn rows(&self, expanded: &HashSet<TrajectoryNode>, filter: &str) -> Vec<TrajectoryRow> {
        let query = filter.trim().to_lowercase();
        let mut rows = Vec::new();
        for turn in 0..self.turns.len() {
            if query.is_empty() {
                self.push_turn_rows(turn, expanded, &mut rows);
            } else {
                self.push_matching_turn_rows(turn, &query, &mut rows);
            }
        }

        rows
    }

    /// Returns the role of `node`, or `None` for a turn.
    pub fn role(&self, node: TrajectoryNode) -> Option<TrajectoryRole> {
        let role = match node {
            TrajectoryNode::Turn(_) => return None,
            TrajectoryNode::Input { .. } => TrajectoryRole::User,
            TrajectoryNode::Envelope { .. } | TrajectoryNode::Instructions(_) => {
                TrajectoryRole::Context
            }
            TrajectoryNode::Item { item, turn } => match &self.turns[turn].items[item] {
                TranscriptItem::Message(_) => TrajectoryRole::Assistant,
                TranscriptItem::Output(_) => TrajectoryRole::Answer,
                TranscriptItem::Reasoning(_) => TrajectoryRole::Thinking,
                TranscriptItem::ToolCall(_) => TrajectoryRole::ToolCall,
            },
            TrajectoryNode::ToolResult { item, turn } => {
                if self.tool_call(turn, item).is_some_and(|call| call.answered) {
                    TrajectoryRole::Result
                } else {
                    TrajectoryRole::ResultMissing
                }
            }
        };

        Some(role)
    }

    /// Returns the one-line text a row shows for `node`.
    pub fn preview(&self, node: TrajectoryNode) -> String {
        match node {
            TrajectoryNode::Turn(turn) => format!("Turn {}", self.turns[turn].index + 1),
            TrajectoryNode::Envelope { input, turn } => {
                first_line(split_envelope(&self.turns[turn].input[input]).0)
            }
            TrajectoryNode::Input { input, turn } => first_line(last_paragraph(
                split_envelope(&self.turns[turn].input[input]).1,
            )),
            TrajectoryNode::Instructions(turn) => {
                first_line(self.turns[turn].instructions.as_deref().unwrap_or_default())
            }
            TrajectoryNode::Item { item, turn } => match &self.turns[turn].items[item] {
                TranscriptItem::Message(text) | TranscriptItem::Reasoning(text) => first_line(text),
                TranscriptItem::Output(output) => {
                    first_line(&answer_text(output).unwrap_or_else(|| output.clone()))
                }
                TranscriptItem::ToolCall(call) => match tool_target(&call.arguments) {
                    Some(target) => format!("{} {}", call.name, first_line(&target)),
                    None => call.name.clone(),
                },
            },
            TrajectoryNode::ToolResult { item, turn } => match self.tool_call(turn, item) {
                Some(call) if call.answered => format!(
                    "{} · {}",
                    line_count_label(&call.output),
                    first_line(&call.output)
                ),
                _ => "The turn stopped before the call was answered.".to_string(),
            },
        }
    }

    /// Returns the totals of the turn at position `turn`.
    pub fn turn_stats(&self, turn: usize) -> TurnStats {
        let record = &self.turns[turn];

        TurnStats {
            calls: tool_call_count(record),
            duration: record
                .finished_at
                .duration_since(record.started_at)
                .unwrap_or_default(),
            status: record.status,
            tokens: record.usage.map(TokenTotal::of),
        }
    }

    /// Returns the tool calls and tokens of every turn. A turn that recorded
    /// no usage counts as unreported, so the total is unknown when no turn
    /// recorded any and a lower bound when some did not.
    pub fn totals(&self) -> (usize, TokenTotal) {
        let calls = self.turns.iter().map(tool_call_count).sum();
        let tokens = self
            .turns
            .iter()
            .map(|record| record.usage.map_or(TokenTotal::Unreported, TokenTotal::of))
            .reduce(TokenTotal::add)
            .unwrap_or(TokenTotal::Known {
                count: 0,
                is_lower_bound: false,
            });

        (calls, tokens)
    }

    /// Returns everything an inspector shows for `node`.
    pub fn detail(&self, node: TrajectoryNode) -> TrajectoryDetail {
        match node {
            TrajectoryNode::Turn(turn) => self.turn_detail(turn),
            TrajectoryNode::Envelope { input, turn } => {
                let envelope = split_envelope(&self.turns[turn].input[input]).0;

                TrajectoryDetail {
                    facts: vec![("Characters", envelope.chars().count().to_string())],
                    sections: vec![("Instructions", envelope.to_string())],
                    title: format!("Prompt envelope · turn {}", self.turns[turn].index + 1),
                }
            }
            TrajectoryNode::Input { input, turn } => {
                let prompt = split_envelope(&self.turns[turn].input[input]).1;

                TrajectoryDetail {
                    facts: vec![("Characters", prompt.chars().count().to_string())],
                    sections: vec![("Prompt", prompt.to_string())],
                    title: format!("User prompt · turn {}", self.turns[turn].index + 1),
                }
            }
            TrajectoryNode::Instructions(turn) => TrajectoryDetail {
                facts: Vec::new(),
                sections: vec![(
                    "Instructions",
                    self.turns[turn].instructions.clone().unwrap_or_default(),
                )],
                title: format!("Turn instructions · turn {}", self.turns[turn].index + 1),
            },
            TrajectoryNode::Item { item, turn } => self.item_detail(turn, item),
            TrajectoryNode::ToolResult { item, turn } => {
                let call = self.tool_call(turn, item);
                let output = call.map_or("", |call| call.output.as_str());

                TrajectoryDetail {
                    facts: vec![
                        (
                            "Status",
                            answer_status(call.is_some_and(|call| call.answered)).to_string(),
                        ),
                        ("Lines", output.lines().count().to_string()),
                    ],
                    sections: vec![("Output", pretty_json(output))],
                    title: format!(
                        "Tool result · {}",
                        call.map_or("", |call| call.name.as_str())
                    ),
                }
            }
        }
    }

    /// Adds the turn's row and, when `expanded` holds them, its children.
    fn push_turn_rows(
        &self,
        turn: usize,
        expanded: &HashSet<TrajectoryNode>,
        rows: &mut Vec<TrajectoryRow>,
    ) {
        let turn_node = TrajectoryNode::Turn(turn);
        let is_expanded = expanded.contains(&turn_node);
        rows.push(Self::branch_row(0, turn_node, is_expanded));
        if !is_expanded {
            return;
        }
        for node in self.children(turn) {
            if let TrajectoryNode::Item { item, .. } = node
                && self.tool_call(turn, item).is_some()
            {
                let call_expanded = expanded.contains(&node);
                rows.push(Self::branch_row(1, node, call_expanded));
                if call_expanded {
                    rows.push(Self::leaf_row(2, TrajectoryNode::ToolResult { item, turn }));
                }
            } else {
                rows.push(Self::leaf_row(1, node));
            }
        }
    }

    /// Adds the turn's rows that match `query`, with the nodes that hold
    /// them.
    fn push_matching_turn_rows(&self, turn: usize, query: &str, rows: &mut Vec<TrajectoryRow>) {
        let turn_node = TrajectoryNode::Turn(turn);
        let whole_turn = self.matches(turn_node, query);
        let mut children = Vec::new();
        for node in self.children(turn) {
            let node_matches = whole_turn || self.matches(node, query);
            if let TrajectoryNode::Item { item, .. } = node
                && self.tool_call(turn, item).is_some()
            {
                let result = TrajectoryNode::ToolResult { item, turn };
                if node_matches || self.matches(result, query) {
                    children.push(Self::branch_row(1, node, true));
                    children.push(Self::leaf_row(2, result));
                }
            } else if node_matches {
                children.push(Self::leaf_row(1, node));
            }
        }
        if whole_turn || !children.is_empty() {
            rows.push(Self::branch_row(0, turn_node, !children.is_empty()));
            rows.extend(children);
        }
    }

    /// Returns the turn's child nodes in order: its input, its
    /// instructions, then what the model produced.
    fn children(&self, turn: usize) -> Vec<TrajectoryNode> {
        let record = &self.turns[turn];
        let inputs = record.input.iter().enumerate().flat_map(|(input, text)| {
            let envelope = (!split_envelope(text).0.is_empty())
                .then_some(TrajectoryNode::Envelope { input, turn });

            envelope
                .into_iter()
                .chain([TrajectoryNode::Input { input, turn }])
        });
        let instructions = record
            .instructions
            .as_ref()
            .map(|_| TrajectoryNode::Instructions(turn));
        let items = (0..record.items.len()).map(|item| TrajectoryNode::Item { item, turn });

        inputs.chain(instructions).chain(items).collect()
    }

    /// Returns whether the text of `node` holds the lowercase `query`.
    fn matches(&self, node: TrajectoryNode, query: &str) -> bool {
        let role = self.role(node).map_or("", TrajectoryRole::label);
        let detail = self.detail(node);

        role.to_lowercase().contains(query)
            || detail.title.to_lowercase().contains(query)
            || detail
                .sections
                .iter()
                .any(|(_, body)| body.to_lowercase().contains(query))
    }

    /// Returns a row for `node` that holds children.
    fn branch_row(depth: u8, node: TrajectoryNode, is_expanded: bool) -> TrajectoryRow {
        TrajectoryRow {
            depth,
            expansion: if is_expanded {
                TrajectoryExpansion::Expanded
            } else {
                TrajectoryExpansion::Collapsed
            },
            node,
        }
    }

    /// Returns a row for `node` without children.
    fn leaf_row(depth: u8, node: TrajectoryNode) -> TrajectoryRow {
        TrajectoryRow {
            depth,
            expansion: TrajectoryExpansion::Leaf,
            node,
        }
    }

    /// Returns tool-call item `item` of turn `turn`, or `None` for another
    /// kind of item.
    fn tool_call(&self, turn: usize, item: usize) -> Option<&TranscriptToolCall> {
        match &self.turns[turn].items[item] {
            TranscriptItem::ToolCall(call) => Some(call),
            _ => None,
        }
    }

    /// Returns the inspector detail of the turn at position `turn`.
    fn turn_detail(&self, turn: usize) -> TrajectoryDetail {
        let record = &self.turns[turn];
        let stats = self.turn_stats(turn);
        let mut facts = vec![
            ("Status", status_label(stats.status).to_string()),
            ("Duration", format!("{}s", stats.duration.as_secs())),
            ("Tool calls", stats.calls.to_string()),
            ("Items", record.items.len().to_string()),
        ];
        if let Some(usage) = record.usage {
            facts.extend(usage_facts(usage));
        }
        if let Some(failure) = &record.failure {
            facts.push(("Failure", failure.clone()));
        }

        TrajectoryDetail {
            facts,
            sections: Vec::new(),
            title: format!("Turn {}", record.index + 1),
        }
    }

    /// Returns the inspector detail of item `item` of turn `turn`.
    fn item_detail(&self, turn: usize, item: usize) -> TrajectoryDetail {
        let turn_label = self.turns[turn].index + 1;
        match &self.turns[turn].items[item] {
            TranscriptItem::Message(text) => TrajectoryDetail {
                facts: vec![("Characters", text.chars().count().to_string())],
                sections: vec![("Message", text.clone())],
                title: format!("Assistant message · turn {turn_label}"),
            },
            TranscriptItem::Reasoning(text) => TrajectoryDetail {
                facts: vec![("Characters", text.chars().count().to_string())],
                sections: vec![("Reasoning", text.clone())],
                title: format!("Thinking · turn {turn_label}"),
            },
            TranscriptItem::Output(output) => {
                let sections = match answer_text(output) {
                    Some(answer) => vec![("Answer", answer), ("Raw output", output.clone())],
                    None => vec![("Output", output.clone())],
                };

                TrajectoryDetail {
                    facts: Vec::new(),
                    sections,
                    title: format!("Final answer · turn {turn_label}"),
                }
            }
            TranscriptItem::ToolCall(call) => {
                let mut facts = vec![("Tool", call.name.clone())];
                if let Some(target) = tool_target(&call.arguments) {
                    facts.push(("Target", target));
                }
                facts.push(("Status", answer_status(call.answered).to_string()));

                TrajectoryDetail {
                    facts,
                    sections: vec![
                        ("Arguments", pretty_json(&call.arguments)),
                        ("Result", pretty_json(&call.output)),
                    ],
                    title: format!("Tool call · {}", call.name),
                }
            }
        }
    }
}

/// Returns how many tool calls `record` made.
fn tool_call_count(record: &TranscriptTurn) -> usize {
    record
        .items
        .iter()
        .filter(|item| matches!(item, TranscriptItem::ToolCall(_)))
        .count()
}

/// Returns the token facts of turn usage `usage`, spelled as the usage
/// panel spells the same record: every count `?` when no request reported
/// tokens; input and output `≥` lower bounds, and cached and reasoning
/// counts `—`, when some request did not; otherwise the counts, with `—`
/// for an unreported reasoning count.
fn usage_facts(usage: TranscriptUsage) -> [(&'static str, String); 4] {
    let [input, cached, output, reasoning] = if usage.is_unreported() {
        std::array::from_fn(|_| UNREPORTED_TEXT.to_string())
    } else if usage.unreported_requests > 0 {
        [
            format!("{LOWER_BOUND_MARK}{}", usage.input),
            NOT_RECORDED_TEXT.to_string(),
            format!("{LOWER_BOUND_MARK}{}", usage.output),
            NOT_RECORDED_TEXT.to_string(),
        ]
    } else {
        [
            usage.input.to_string(),
            usage.cache_read.to_string(),
            usage.output.to_string(),
            usage.reasoning.map_or_else(
                || NOT_RECORDED_TEXT.to_string(),
                |tokens| tokens.to_string(),
            ),
        ]
    };

    [
        ("Input tokens", input),
        ("Cached tokens", cached),
        ("Output tokens", output),
        ("Reasoning tokens", reasoning),
    ]
}

/// Splits an input block into the instruction envelope Agentty's protocol
/// wraps around a prompt and the prompt itself: the envelope ends with a
/// line of underscores, and the prompt follows the last such line. A block
/// without one is all prompt.
fn split_envelope(text: &str) -> (&str, &str) {
    let mut offset = 0;
    let mut prompt_start = None;
    for line in text.split_inclusive('\n') {
        offset += line.len();
        let trimmed = line.trim();
        if trimmed.len() >= ENVELOPE_RULE_MIN_LENGTH && trimmed.chars().all(|ch| ch == '_') {
            prompt_start = Some((offset - line.len(), offset));
        }
    }

    match prompt_start {
        Some((rule_start, prompt_start)) => {
            (text[..rule_start].trim(), text[prompt_start..].trim())
        }
        None => ("", text.trim()),
    }
}

/// Returns the last paragraph of `text`. Agentty's prompt templates put the
/// user's own words last, after any style or resume preamble, so a preview
/// of a prompt reads them rather than the preamble.
fn last_paragraph(text: &str) -> &str {
    text.trim_end().rsplit("\n\n").next().unwrap_or_default()
}

/// Returns the first line of `text` that holds anything, trimmed.
fn first_line(text: &str) -> String {
    text.lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .unwrap_or_default()
        .to_string()
}

/// Returns `"1 line"` or `"N lines"` for `text`.
fn line_count_label(text: &str) -> String {
    match text.lines().count() {
        1 => "1 line".to_string(),
        count => format!("{count} lines"),
    }
}

/// Returns the `answer` text of a final output that is a JSON object
/// holding one, as Agentty's session protocol writes it.
fn answer_text(output: &str) -> Option<String> {
    let value: Value = serde_json::from_str(output).ok()?;

    value.get("answer")?.as_str().map(str::to_string)
}

/// Returns what a call's JSON arguments name as acted on, such as a path or
/// a command.
fn tool_target(arguments: &str) -> Option<String> {
    let value: Value = serde_json::from_str(arguments).ok()?;

    TARGET_FIELDS
        .iter()
        .find_map(|field| value.get(field)?.as_str().map(str::to_string))
}

/// Returns `text` pretty-printed when it is a JSON object or array, else as
/// written.
fn pretty_json(text: &str) -> String {
    serde_json::from_str::<Value>(text)
        .ok()
        .filter(|value| value.is_object() || value.is_array())
        .and_then(|value| serde_json::to_string_pretty(&value).ok())
        .unwrap_or_else(|| text.to_string())
}

/// Returns whether a call was answered, as the inspector states it.
fn answer_status(answered: bool) -> &'static str {
    if answered {
        "answered"
    } else {
        "no result: the turn stopped first"
    }
}

/// Returns the label of how a turn ended.
pub fn status_label(status: TranscriptTurnStatus) -> &'static str {
    match status {
        TranscriptTurnStatus::Completed => "completed",
        TranscriptTurnStatus::Failed => "failed",
        TranscriptTurnStatus::Interrupted => "interrupted",
    }
}

#[cfg(test)]
#[path = "trajectory_test.rs"]
mod tests;
