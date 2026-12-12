//! Translation of harness transcript records into the shared transcript
//! contract hosts display.

use ag_contracts::{
    TranscriptItem, TranscriptToolCall, TranscriptTurn, TranscriptTurnStatus, TranscriptUsage,
};
use ag_harness::event::{Item, ToolCallStatus};
use ag_harness::transcript::{TranscriptInput, TurnStatus};
use ag_harness::{ErrorKind, RunOutput, TurnRecord};
use serde_json::Value;

/// Text that stands in for an input block that is not text, such as an
/// image, whose bytes a transcript view cannot show.
const NON_TEXT_INPUT: &str = "[image input]";

/// Translates one settled harness turn.
pub(super) fn turn(record: TurnRecord) -> TranscriptTurn {
    let mut turn = TranscriptTurn::new(
        record.turn.get(),
        status(record.status),
        record.started_at,
        record.finished_at,
    );
    if let Some(failure) = record.error {
        turn.attempts = failure.attempts;
        turn.failure = Some(failure_name(failure.kind));
        turn.retry_wait = failure.retry_wait;
    }
    turn.input = record.input.into_iter().map(input_text).collect();
    turn.instructions = record.instructions;
    turn.items = record.items.into_iter().filter_map(item).collect();
    turn.usage = record.usage.map(|usage| {
        let mut transcript_usage = TranscriptUsage::new(usage.input, usage.output);
        transcript_usage.cache_read = usage.cache_read;
        transcript_usage.reasoning =
            (usage.reasoning_unreported_requests == 0).then_some(usage.reasoning);
        transcript_usage.unreported_requests = usage.unreported_requests;

        transcript_usage
    });

    turn
}

/// Returns the name of a turn's failure `kind`, with the limit a
/// `budget_exhausted` failure reached after a colon, such as
/// `budget_exhausted:cost`.
fn failure_name(kind: ErrorKind) -> String {
    match kind {
        ErrorKind::BudgetExhausted(limit) => format!("{kind}:{limit}"),
        kind => kind.to_string(),
    }
}

/// Returns an input block's text, or [`NON_TEXT_INPUT`] for any other
/// block.
fn input_text(input: TranscriptInput) -> String {
    if let TranscriptInput::Text { text } = input {
        text
    } else {
        NON_TEXT_INPUT.to_string()
    }
}

/// Translates how the turn ended; a status this host does not know reads
/// as interrupted.
fn status(status: TurnStatus) -> TranscriptTurnStatus {
    match status {
        TurnStatus::Completed => TranscriptTurnStatus::Completed,
        TurnStatus::Failed => TranscriptTurnStatus::Failed,
        _ => TranscriptTurnStatus::Interrupted,
    }
}

/// Translates one item the model produced, or `None` for a kind this host
/// cannot show.
fn item(item: Item) -> Option<TranscriptItem> {
    match item {
        Item::Message { text } => Some(TranscriptItem::Message(text)),
        Item::Output { output } => Some(TranscriptItem::Output(output_text(&output))),
        Item::ToolCall(call) => Some(TranscriptItem::ToolCall(TranscriptToolCall {
            answered: call.status != ToolCallStatus::Unanswered,
            arguments: call.arguments,
            name: call.name,
            output: call.output,
        })),
        other => reasoning(&other),
    }
}

/// Translates reasoning by the text field it carries on the wire, so a
/// later kind of text the model produced reads as reasoning too, rather
/// than vanishing, and a kind without text is left out.
fn reasoning(item: &Item) -> Option<TranscriptItem> {
    let value = serde_json::to_value(item).ok()?;

    Some(TranscriptItem::Reasoning(
        value.get("text")?.as_str()?.to_string(),
    ))
}

/// Returns a final output as text: text output as written, JSON output
/// pretty-printed.
fn output_text(output: &RunOutput) -> String {
    match output.parse::<Value>().unwrap_or_default() {
        Value::String(text) => text,
        value => serde_json::to_string_pretty(&value).unwrap_or_default(),
    }
}

#[cfg(test)]
#[path = "transcript_test.rs"]
mod tests;
