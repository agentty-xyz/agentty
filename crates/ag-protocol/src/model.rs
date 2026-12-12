//! Structured response protocol data model and display helpers.

use std::fmt;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use super::orchestrator::{GraphDirective, GraphDirectiveItem, deserialize_graph_directives};
use super::question::QuestionItem;
use super::schema::{without_descriptions, without_own_description};

/// Protocol-owned request family preserved across prompt submission and repair
/// retries.
///
/// Session turns use [`AgentResponse`]. Isolated utilities, reviews, and
/// metadata reconciliation have narrow wire schemas and normalize into
/// `AgentResponse` only after request-specific validation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[non_exhaustive]
pub enum ProtocolRequestProfile {
    /// Isolated focused review with a direct structured review response.
    FocusedReview,
    /// Initial graph proposal or clarification, before host resolution.
    GraphProposal,
    /// Direct review-request title and description reconciliation.
    ReviewMetadata,
    /// Interactive session turn.
    SessionTurn,
    /// Isolated utility prompt.
    UtilityPrompt,
}

/// Kind of a [`ProtocolRequestProfile::SessionTurn`] request, which selects
/// the optional fields its answer schema offers beside `answer` and
/// `questions`.
///
/// The host chooses it from how the turn is set up, never from what its
/// prompt says, so every turn of one kind in a session is given the same
/// schema and the provider's prompt cache keeps it. Switching kind within
/// one conversation changes the schema, which costs the cached prefix and,
/// on Antigravity, a runtime restart. Responses are parsed
/// the same way for every kind: a field the schema leaves out reads as
/// empty. Other profiles ignore it.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum SessionTurnKind {
    /// An ordinary chat turn, offered `answer` and `questions` only.
    #[default]
    Chat,
    /// A graph task node's turn, whose prompt invites session `notes`.
    GraphNode,
    /// A read-only orchestrator turn, whose prompt holds the
    /// `orchestrator-status` block, offered `graph_directives`.
    Orchestrator,
    /// A turn that can be given forge review-thread IDs, offered
    /// `review_comment_outcomes`.
    ReviewComments,
}

impl SessionTurnKind {
    /// Returns the optional `AgentResponse` field this kind offers, if any.
    pub(crate) fn optional_field(self) -> Option<&'static str> {
        match self {
            Self::Chat => None,
            Self::GraphNode => Some("notes"),
            Self::Orchestrator => Some("graph_directives"),
            Self::ReviewComments => Some("review_comment_outcomes"),
        }
    }
}

/// Minimal wire response for isolated text generation tasks.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct UtilityResponse {
    /// Requested result, without commentary or session control fields.
    pub answer: String,
}

/// Direct wire response for review-request metadata reconciliation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ReviewMetadata {
    /// Proposed description; user-owned content must be preserved.
    pub description: String,
    /// Whether a replaced primary objective makes the current title misleading.
    pub is_title_change_significant: bool,
    /// Proposed single-line title.
    pub title: String,
}

/// Agent-reported disposition for one forge review thread.
///
/// The schema carries no descriptions, so turns without thread IDs pay only
/// for its shape; the prompt that supplies the IDs explains each value.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
#[schemars(transform = without_descriptions)]
pub enum ReviewCommentResolution {
    /// The agent completed the requested action and the thread can be
    /// resolved after its reply is posted.
    Fixed,
    /// The agent determined that no code or documentation change was needed;
    /// its explanatory reply is posted while the thread remains open.
    NoChangeNeeded,
}

/// Structured outcome for one forge review thread targeted by the turn.
///
/// The schema carries no field descriptions, so turns without thread IDs pay
/// only for its shape; the prompt that supplies the IDs explains each field.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[schemars(transform = without_descriptions)]
pub struct ReviewCommentOutcome {
    /// Concise forge reply explaining what changed or why no change was needed.
    pub reply: String,
    /// Whether the thread was fixed or did not require a change.
    pub resolution: ReviewCommentResolution,
    /// Opaque forge thread identifier copied exactly from the turn prompt.
    pub thread_id: String,
}

/// Wire-format protocol payload used for schema-driven provider output.
///
/// Providers that support output schemas (for example, Codex app-server) are
/// asked to emit this object as the entire assistant response payload.
///
/// The schema describes each field in one sentence and the object itself
/// not at all: every transport already tells the model to answer with this
/// object alone, and every request carries the schema.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[schemars(transform = without_own_description)]
pub struct AgentResponse {
    /// Markdown answer text emitted for this turn.
    #[serde(default)]
    #[schemars(
        description = "Markdown reply for the user: delivered work or its status. Put requests \
                       for input in `questions` instead."
    )]
    pub answer: String,
    /// Actions an orchestrator turn asks the host to take on its session's
    /// execution graphs.
    ///
    /// Only a turn whose request carried an orchestrator brief may have
    /// them honoured; the run worker clears them from every session turn
    /// whose request carried none. Hosts read them only from such a turn's
    /// live result, never from a stored response, where an invalid entry
    /// keeps only its summary.
    /// Entries are read one at a time, so a malformed one becomes one
    /// [`GraphDirectiveItem::Invalid`] item rather than a failed response.
    /// The schema leaves the bound of [`GraphDirective::MAX_PER_RESPONSE`]
    /// to its description, since not every transport is known to accept
    /// `maxItems`; the host refuses the entries past it.
    /// Omitted from serialized responses when empty, so responses without
    /// directives keep their stored shape.
    #[serde(
        default,
        deserialize_with = "deserialize_graph_directives",
        skip_serializing_if = "Vec::is_empty"
    )]
    #[schemars(
        description = "Up to 8 graph actions; empty unless the prompt holds an \
                       `orchestrator-status` block.",
        with = "Vec<GraphDirective>"
    )]
    pub graph_directives: Vec<GraphDirectiveItem>,
    /// Notes this turn adds to its session's shared document.
    ///
    /// Only graph task nodes, whose prompt invites notes, have them
    /// appended; every other turn leaves this empty and hosts ignore it.
    /// Omitted from serialized responses when empty, so responses without
    /// notes keep their stored shape.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    #[schemars(
        description = "Short notes for the session's shared document; empty unless the prompt \
                       invites them."
    )]
    pub notes: Vec<String>,
    /// Ordered clarification questions emitted for this turn.
    ///
    /// The canonical JSON Schema description for this field is produced by
    /// [`questions_field_description`] and injected at schema generation time
    /// by `inject_dynamic_schema_guidance`, so the helper is the single
    /// source of truth.
    #[serde(default)]
    pub questions: Vec<QuestionItem>,
    /// Per-thread outcomes for an agent-driven forge comment-resolution turn.
    ///
    /// Ordinary session and utility turns leave this empty. Resolution
    /// workflows accept only identifiers explicitly allowlisted in the turn
    /// prompt before applying any forge-side effect.
    #[serde(default)]
    #[schemars(
        description = "At most one outcome per forge thread ID the prompt supplies; empty when it \
                       supplies none or the turn asks `questions`."
    )]
    pub review_comment_outcomes: Vec<ReviewCommentOutcome>,
}

impl AgentResponse {
    /// Creates a plain response from raw text as one `answer` string.
    pub fn plain(text: impl Into<String>) -> Self {
        Self {
            answer: text.into(),
            graph_directives: Vec::new(),
            notes: Vec::new(),
            questions: Vec::new(),
            review_comment_outcomes: Vec::new(),
        }
    }

    /// Returns display text by joining non-empty answer and question text with
    /// blank lines.
    pub fn to_display_text(&self) -> String {
        let mut display_messages = Vec::new();
        push_display_message(&mut display_messages, &self.answer);
        push_question_display_messages(&mut display_messages, &self.questions);

        display_messages.join("\n\n")
    }

    /// Returns transcript text for session output by joining non-empty
    /// `answer` content with blank lines.
    pub fn to_answer_display_text(&self) -> String {
        let mut display_messages = Vec::new();
        push_display_message(&mut display_messages, &self.answer);

        display_messages.join("\n\n")
    }

    /// Returns the answer as one single-item vector when it is non-empty.
    pub fn answers(&self) -> Vec<String> {
        let answer = self.to_answer_display_text();
        if answer.is_empty() {
            return Vec::new();
        }

        vec![answer]
    }

    /// Returns up to [`MAX_QUESTIONS`] clarification questions in response
    /// order.
    pub fn question_items(&self) -> Vec<QuestionItem> {
        self.questions.iter().take(MAX_QUESTIONS).cloned().collect()
    }
}

/// Structured response parsing failure details.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AgentResponseParseError {
    /// Response was empty or whitespace-only.
    Empty,
    /// Response was JSON, but it did not satisfy the structured protocol
    /// contract.
    InvalidFormat {
        /// Explanation of the protocol contract violation.
        reason: String,
    },
}

impl fmt::Display for AgentResponseParseError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Empty => write!(formatter, "response is empty"),
            Self::InvalidFormat { reason } => {
                write!(formatter, "response is not valid protocol JSON: {reason}")
            }
        }
    }
}

impl std::error::Error for AgentResponseParseError {}

/// Hard cap on the number of clarification questions extracted from one agent
/// response. Prevents runaway output from flooding the question UI even when
/// the agent ignores the prompt-level limit.
///
/// This constant is also injected into the protocol instruction prompt
/// templates so the prompt-level guidance and the server-side cap stay in
/// sync automatically.
pub(crate) const MAX_QUESTIONS: usize = 5;
/// Returns the canonical JSON Schema description for the `questions` field.
///
/// This is the single source of truth for the runtime-injected schema
/// description and the matching test expectation. The static `schemars`
/// metadata on `AgentResponse::questions` is overwritten by
/// `inject_dynamic_schema_guidance` before any consumer observes the schema,
/// so all schema-facing call sites must route through this helper to stay in
/// sync.
pub(crate) fn questions_field_description() -> String {
    render_field_description_template(
        QUESTIONS_FIELD_DESCRIPTION_TEMPLATE,
        "{{ max_questions }}",
        MAX_QUESTIONS,
    )
}

const QUESTIONS_FIELD_DESCRIPTION_TEMPLATE: &str =
    include_str!("template/questions_field_description.md");

/// Appends one non-empty display message.
fn push_display_message(display_messages: &mut Vec<String>, text: &str) {
    if text.trim().is_empty() {
        return;
    }

    display_messages.push(text.to_string());
}

/// Appends non-empty clarification question text in order.
fn push_question_display_messages(display_messages: &mut Vec<String>, questions: &[QuestionItem]) {
    for question in questions {
        push_display_message(display_messages, &question.text);
    }
}

/// Substitutes one `{{ name }}` placeholder with a runtime cap value.
///
/// The placeholder is matched after collapsing whitespace runs inside every
/// `{{ ... }}` span, because `mdformat` reflows these templates at a fixed
/// column width and will break a line in the middle of a placeholder. Matching
/// the literal text alone silently left the raw `{{ ... }}` in the description
/// shown to models, so normalization keeps the templates safe to reformat.
fn render_field_description_template(template: &str, placeholder: &str, value: usize) -> String {
    let mut rendered = String::with_capacity(template.len());
    let mut remaining = template.trim_end();

    while let Some(open_index) = remaining.find("{{") {
        let after_open = &remaining[open_index..];
        let Some(close_end) = after_open.find("}}").map(|index| index + "}}".len()) else {
            break;
        };

        rendered.push_str(&remaining[..open_index]);
        rendered.push_str(&collapse_whitespace(&after_open[..close_end]));
        remaining = &after_open[close_end..];
    }
    rendered.push_str(remaining);

    rendered.replace(placeholder, &value.to_string())
}

/// Collapses every whitespace run in `text` to one space.
fn collapse_whitespace(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

#[cfg(test)]
#[path = "model_test.rs"]
mod tests;
