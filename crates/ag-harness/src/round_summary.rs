//! Model-written summaries of a turn's earlier tool rounds, sent in place of
//! those rounds once a request outgrows the context budget.

use std::ops::Range;
use std::sync::LazyLock;

use askama::Template;
use serde_json::{Value, json};

use crate::compaction;
use crate::lifecycle::ContextSummaryTrigger;
use crate::model::{ModelMessage, ModelRequest, ReasoningEffort};
use crate::schema_contract::OutputSchema;
use crate::template_text::without_final_newline;

/// What a round summary records, shared by both summary requests.
const SUMMARY_GUIDANCE: &str =
    without_final_newline(include_str!("template/round_summary_guidance.txt"));

/// Askama view model for the system instructions of a summary request that
/// carries its rounds as a rendered source of its own.
#[derive(Template)]
#[template(path = "round_summary_instructions.txt", escape = "none")]
struct RoundSummaryInstructionsTemplate<'a> {
    guidance: &'a str,
}

/// Askama view model for the instruction that continues a turn's last request
/// to ask for a summary of its earlier rounds.
#[derive(Template)]
#[template(path = "round_summary_continued_instruction.txt", escape = "none")]
struct ContinuedSummaryInstructionTemplate<'a> {
    carries_summary: bool,
    first: &'a str,
    guidance: &'a str,
    last: &'a str,
    max_summary_bytes: usize,
    prefix: &'a str,
    schema: &'a Value,
}

/// System instructions for one in-turn summary request that carries its
/// rounds as a rendered source of its own.
pub(crate) static ROUND_SUMMARY_INSTRUCTIONS: LazyLock<String> = LazyLock::new(|| {
    RoundSummaryInstructionsTemplate {
        guidance: SUMMARY_GUIDANCE,
    }
    .to_string()
});

/// Leading bytes of the instruction that continues a turn's last request
/// to ask for a summary of its earlier rounds.
pub(crate) const CONTINUED_SUMMARY_PREFIX: &str =
    without_final_newline(include_str!("template/continued_summary_prefix.txt"));

/// Longest text, in bytes, one rendered message keeps at each successively
/// tighter level tried until the summary request fits the context budget;
/// the last level keeps only each text's omission marker.
pub(crate) const SOURCE_TEXT_LEVELS: [usize; 4] = [compaction::MAX_SOURCE_TEXT_BYTES, 2048, 512, 0];

/// The tool calls that open and close the rounds a continued summary
/// covers, with whether an earlier summary already stands in for rounds
/// before them.
pub(crate) struct CoveredCalls<'a> {
    pub(crate) carries_summary: bool,
    pub(crate) first: &'a str,
    pub(crate) last: &'a str,
}

/// One request to summarize the current turn's earlier tool rounds, chosen
/// by context fitting and answered by the engine.
#[derive(Clone, Debug)]
pub(crate) struct RoundSummaryJob {
    max_summary_bytes: usize,
    range: Range<usize>,
    request: ModelRequest,
    source_bytes: usize,
    trigger: ContextSummaryTrigger,
}

impl RoundSummaryJob {
    /// Describes a job whose summary replaces the canonical messages in
    /// `range` and is requested, without tools and at low reasoning effort,
    /// with `source`, rendered by [`render_source`]. Summarizing restates
    /// what the rounds hold rather than reasoning about them; a reasoning
    /// model at the turn's effort can outlast the request timeout on a large
    /// source.
    pub(crate) fn new(
        range: Range<usize>,
        trigger: ContextSummaryTrigger,
        source: String,
        max_summary_bytes: usize,
        schema: OutputSchema,
    ) -> Self {
        let source_bytes = source.len();
        let request = ModelRequest::with_history(
            vec![ModelMessage::System(ROUND_SUMMARY_INSTRUCTIONS.to_string())],
            source,
            schema,
        )
        .with_model_reasoning_effort(ReasoningEffort::Low);

        Self {
            max_summary_bytes,
            range,
            request,
            source_bytes,
            trigger,
        }
    }

    /// Describes a job whose summary replaces the canonical messages in
    /// `range`, which weigh `source_bytes`, and is requested by continuing
    /// `sent`, the turn's last request, with one instruction naming the
    /// `covered` calls and `schema`. The request keeps `sent`'s tools,
    /// reasoning effort, and cache key, so a provider that states the output
    /// schema in its prompt serves it from the turn's cached prefix.
    pub(crate) fn continuing(
        range: Range<usize>,
        trigger: ContextSummaryTrigger,
        sent: &ModelRequest,
        covered: &CoveredCalls<'_>,
        source_bytes: usize,
        max_summary_bytes: usize,
        schema: OutputSchema,
    ) -> Self {
        let instruction = continued_instruction(covered, max_summary_bytes, &schema);
        let request = sent.continued_with(ModelMessage::User(instruction), schema);

        Self {
            max_summary_bytes,
            range,
            request,
            source_bytes,
            trigger,
        }
    }

    /// Longest serialized summary accepted.
    pub(crate) fn max_summary_bytes(&self) -> usize {
        self.max_summary_bytes
    }

    /// Canonical message indices the summary replaces.
    pub(crate) fn range(&self) -> Range<usize> {
        self.range.clone()
    }

    /// The summary request.
    pub(crate) fn request(&self) -> &ModelRequest {
        &self.request
    }

    /// Bytes of the summarized source, which an accepted summary must
    /// undercut.
    pub(crate) fn source_bytes(&self) -> usize {
        self.source_bytes
    }

    /// Why the summary was requested.
    pub(crate) fn trigger(&self) -> ContextSummaryTrigger {
        self.trigger
    }
}

/// Renders the summary source: a preamble naming the size limit, then one
/// JSON line for the task, one for the earlier summary, when one exists, and
/// one per round, oldest first, with every text cut to `max_text_bytes`.
pub(crate) fn render_source(
    task: &ModelMessage,
    previous: Option<&Value>,
    rounds: &[&[ModelMessage]],
    max_text_bytes: usize,
    max_summary_bytes: usize,
) -> String {
    let mut source = format!(
        "Tool rounds to summarize, one JSON value per line. The summary must serialize to at most \
         {max_summary_bytes} bytes of JSON."
    );
    let task = compaction::render_messages(std::slice::from_ref(task), max_text_bytes);
    source.push('\n');
    source.push_str(&json!({ "task": task[0]["text"] }).to_string());
    if let Some(previous) = previous {
        source.push('\n');
        source.push_str(&json!({ "earlier_summary": previous }).to_string());
    }
    for (number, round) in rounds.iter().enumerate() {
        source.push('\n');
        source.push_str(
            &json!({
                "round": number + 1,
                "messages": compaction::render_messages(round, max_text_bytes),
            })
            .to_string(),
        );
    }

    source
}

/// Renders the instruction that continues the turn's last request to ask
/// for a summary of the `covered` calls' rounds, at most
/// `max_summary_bytes`, as one JSON object satisfying `schema`. The
/// conversation above is the source, so the instruction only names which
/// rounds to summarize and what to record.
fn continued_instruction(
    covered: &CoveredCalls<'_>,
    max_summary_bytes: usize,
    schema: &OutputSchema,
) -> String {
    ContinuedSummaryInstructionTemplate {
        carries_summary: covered.carries_summary,
        first: covered.first,
        guidance: SUMMARY_GUIDANCE,
        last: covered.last,
        max_summary_bytes,
        prefix: CONTINUED_SUMMARY_PREFIX,
        schema: schema.value(),
    }
    .to_string()
}

#[cfg(test)]
#[path = "round_summary_test.rs"]
mod tests;
