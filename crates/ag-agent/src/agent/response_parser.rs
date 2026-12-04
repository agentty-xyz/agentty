//! Final response and stream-line parsing for Claude, Codex, and Antigravity
//! CLI output.

use ag_contracts::ModelUsage;
use ag_protocol::{FocusedReview, ReviewMetadata, UtilityResponse};
use serde::Deserialize;

use crate::agent::app_server::AntigravityTokenUsage;
use crate::agent::claude_usage::{AgentTotals, ClaudeUsageMeter};
use crate::agent::usage::Billing;

/// Parsed agent response including content text and usage statistics.
pub(crate) struct ParsedResponse {
    /// How the agent's provider bills the run, as its login reveals;
    /// metered unless the agent reported a plan login.
    pub billing: Billing,
    /// Final response text from the agent.
    pub content: String,
    /// Final response texts of later results the same run reported, in
    /// order, such as Claude replying to a steering prompt after its turn
    /// ended or reporting after a background task notified it.
    pub follow_up_contents: Vec<String>,
    /// Whether each returned content, `content` first and then
    /// `follow_up_contents`, ends a turn Claude Code started for a
    /// notification instead of a message Agentty sent. Empty for other
    /// agents and for runs with one complete payload.
    pub notification_turns: Vec<bool>,
    /// Claude Code's per-model `modelUsage` totals of the run, which
    /// [`crate::agent::claude_usage::turn_usage`] turns into the turn's own
    /// usage; `None` for other agents and runs that reported none.
    pub totals: Option<AgentTotals>,
    /// Usage of every returned content, under an empty model name that
    /// [`crate::agent::usage::priced_turn_usage`] replaces. A run that
    /// reported no usage counts as one unreported request.
    pub usage: ModelUsage,
}

/// Claude CLI JSON response shape.
#[derive(Deserialize)]
struct ClaudeResponse {
    result: Option<String>,
    structured_output: Option<serde_json::Value>,
}

/// Single NDJSON event emitted by Codex CLI (`--json`).
#[derive(Deserialize)]
struct CodexEvent {
    #[serde(rename = "type")]
    event_type: Option<String>,
    item: Option<CodexItem>,
    usage: Option<CodexUsage>,
}

/// Token usage from a Codex `turn.completed` event.
#[derive(Deserialize)]
struct CodexUsage {
    input_tokens: Option<i64>,
    output_tokens: Option<i64>,
}

/// Nested item payload from a Codex stream event.
#[derive(Deserialize)]
struct CodexItem {
    delta: Option<String>,
    #[serde(rename = "type")]
    item_type: Option<String>,
    text: Option<String>,
}

/// Parses Claude output and falls back to raw output when parsing fails.
pub(super) fn parse_claude_response_with_fallback(stdout: &str, stderr: &str) -> ParsedResponse {
    parse_claude_response(stdout).unwrap_or_else(|| ParsedResponse {
        billing: Billing::Metered,
        content: fallback_response(stdout, stderr),
        follow_up_contents: Vec::new(),
        notification_turns: Vec::new(),
        totals: None,
        usage: ModelUsage::unreported("", 1),
    })
}

/// Parses Codex output and falls back to raw output when parsing fails.
pub(super) fn parse_codex_response_with_fallback(stdout: &str, stderr: &str) -> ParsedResponse {
    parse_codex_response(stdout).unwrap_or_else(|| ParsedResponse {
        billing: Billing::Metered,
        content: fallback_response(stdout, stderr),
        follow_up_contents: Vec::new(),
        notification_turns: Vec::new(),
        totals: None,
        usage: ModelUsage::unreported("", 1),
    })
}

/// Parses Antigravity `stream-json` output and falls back to raw output when
/// the CLI emits an unstructured diagnostic.
pub(super) fn parse_antigravity_response_with_fallback(
    stdout: &str,
    stderr: &str,
) -> ParsedResponse {
    parse_antigravity_response(stdout).unwrap_or_else(|| ParsedResponse {
        billing: Billing::Metered,
        content: fallback_response(stdout, stderr),
        follow_up_contents: Vec::new(),
        notification_turns: Vec::new(),
        totals: None,
        usage: ModelUsage::unreported("", 1),
    })
}

/// Classifies one parsed Antigravity stream-line payload.
///
/// Response content is classified separately so the CLI channel can suppress
/// duplicate partial answers while still surfacing reasoning and tool
/// progress.
pub(super) fn parse_antigravity_stream_payload(
    stream_event: &serde_json::Value,
) -> Option<(String, bool)> {
    let event_label = antigravity_event_label(stream_event);
    if event_label.is_some_and(|label| {
        let label = label.to_ascii_lowercase();

        label.contains("thought") || label.contains("reason")
    }) {
        return antigravity_event_text(stream_event).map(|text| (text, false));
    }

    if let Some(progress_message) = compact_progress_message_from_json(stream_event) {
        return Some((progress_message, false));
    }

    antigravity_event_text(stream_event).map(|text| (text, true))
}

/// Parses a complete Antigravity JSON or NDJSON response.
fn parse_antigravity_response(stdout: &str) -> Option<ParsedResponse> {
    let trimmed_stdout = stdout.trim();
    if trimmed_stdout.is_empty() {
        return None;
    }

    let mut final_content: Option<String> = None;
    let mut streamed_content = String::new();
    let mut latest_stats: Option<AntigravityTokenUsage> = None;

    if let Ok(payload) = serde_json::from_str::<serde_json::Value>(trimmed_stdout) {
        record_antigravity_payload(
            &payload,
            &mut final_content,
            &mut streamed_content,
            &mut latest_stats,
        );
    } else {
        for line in stdout
            .lines()
            .map(str::trim)
            .filter(|line| !line.is_empty())
        {
            let Ok(payload) = serde_json::from_str::<serde_json::Value>(line) else {
                continue;
            };
            record_antigravity_payload(
                &payload,
                &mut final_content,
                &mut streamed_content,
                &mut latest_stats,
            );
        }
    }

    let content = final_content.or_else(|| {
        if streamed_content.trim().is_empty() {
            None
        } else {
            Some(streamed_content)
        }
    })?;
    let usage = latest_stats.map_or_else(
        || ModelUsage::unreported("", 1),
        AntigravityTokenUsage::model_usage,
    );

    Some(ParsedResponse {
        billing: Billing::Metered,
        content,
        follow_up_contents: Vec::new(),
        notification_turns: Vec::new(),
        totals: None,
        usage,
    })
}

/// Records final content, streamed deltas, and usage from one Antigravity
/// payload or payload array.
fn record_antigravity_payload(
    payload: &serde_json::Value,
    final_content: &mut Option<String>,
    streamed_content: &mut String,
    latest_stats: &mut Option<AntigravityTokenUsage>,
) {
    if let Some(events) = payload.as_array() {
        for event in events {
            record_antigravity_payload(event, final_content, streamed_content, latest_stats);
        }

        return;
    }

    if let Some(stats) = extract_antigravity_usage_stats(payload) {
        latest_stats.replace(stats);
    }

    if antigravity_protocol_payload(payload) {
        final_content.replace(payload.to_string());

        return;
    }

    if let Some(result) = payload.get("result") {
        if let Some(content) = result.get("response").and_then(antigravity_value_text) {
            final_content.replace(content);
        }

        return;
    }

    if let Some(content) = payload.get("response").and_then(antigravity_value_text) {
        final_content.replace(content);

        return;
    }

    if antigravity_event_label(payload).is_some_and(|label| {
        let label = label.to_ascii_lowercase();

        label.contains("result") || label.contains("complete") || label.contains("final")
    }) {
        if let Some(content) = payload.get("value").and_then(antigravity_value_text) {
            final_content.replace(content);
        }

        return;
    }

    if let Some(content) = antigravity_event_text(payload) {
        streamed_content.push_str(&content);
    }
}

/// Returns whether a JSON value is the protocol response itself.
fn antigravity_protocol_payload(payload: &serde_json::Value) -> bool {
    let is_agent_response = payload.get("answer").is_some() && payload.get("questions").is_some();

    is_agent_response
        || FocusedReview::deserialize(payload).is_ok()
        || UtilityResponse::deserialize(payload).is_ok()
        || ReviewMetadata::deserialize(payload).is_ok()
}

/// Extracts string or structured content from an Antigravity event value.
fn antigravity_value_text(value: &serde_json::Value) -> Option<String> {
    if let Some(text) = value.as_str().filter(|text| !text.trim().is_empty()) {
        return Some(text.to_string());
    }

    if value.is_object() || value.is_array() {
        return Some(value.to_string());
    }

    None
}

/// Extracts response text from the fields used by Antigravity stream events.
fn antigravity_event_text(payload: &serde_json::Value) -> Option<String> {
    payload
        .get("text")
        .or_else(|| payload.get("delta"))
        .or_else(|| payload.get("content"))
        .or_else(|| payload.get("value"))
        .and_then(antigravity_value_text)
}

/// Returns the discriminator used by an Antigravity stream event.
fn antigravity_event_label(payload: &serde_json::Value) -> Option<&str> {
    payload
        .get("event")
        .or_else(|| payload.get("type"))
        .or_else(|| payload.get("state"))
        .and_then(serde_json::Value::as_str)
}

/// Extracts the latest Antigravity token counters from top-level or nested
/// usage data.
fn extract_antigravity_usage_stats(payload: &serde_json::Value) -> Option<AntigravityTokenUsage> {
    payload
        .get("usage")
        .or_else(|| payload.get("result").and_then(|result| result.get("usage")))
        .and_then(AntigravityTokenUsage::parse)
}

/// Parses one full Claude run payload from stream-json stdout.
///
/// Prefers each turn's schema-validated `structured_output` or non-empty
/// `result` field. A steerable run answers a steering prompt that arrived
/// after its turn ended in a follow-up turn, so results after the first are
/// kept in order as `follow_up_contents` and usage is summed across results.
/// Claude Code also runs a turn of its own when a background task notifies
/// it, and marks that turn's result with a `task-notification` origin and no
/// `user_message_uuid`, as the turn answers no message Agentty sent. Such a
/// result may restate the reply or carry the task's outcome, so its content
/// is kept and flagged in `notification_turns` for the CLI channel.
/// When Claude emits neither field (observed in some stream-json runs), this
/// falls back to the latest assistant stream message content so callers still
/// receive the assistant reply instead of raw NDJSON.
fn parse_claude_response(stdout: &str) -> Option<ParsedResponse> {
    let trimmed_stdout = stdout.trim();
    if trimmed_stdout.is_empty() {
        return None;
    }

    if let Some(parsed_response) = parse_claude_complete_payload(trimmed_stdout) {
        return (!parsed_response.content.trim().is_empty()).then_some(parsed_response);
    }

    let mut turn_contents = Vec::new();
    // In `stream-json` input mode each `result` reports usage for its own
    // turn only, so a run that answers several turns is the sum of its
    // results.
    let mut usage = ClaudeUsageMeter::default();
    let mut latest_stream_message_content: Option<String> = None;
    let mut notification_turns = Vec::new();

    for line in stdout
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
    {
        let Ok(stream_event) = serde_json::from_str::<serde_json::Value>(line) else {
            continue;
        };
        usage.observe_payload(&stream_event);

        if let Some(parsed_response) = parse_claude_complete_payload(line) {
            if !parsed_response.content.trim().is_empty() {
                turn_contents.push(parsed_response.content);
                notification_turns.push(is_claude_notification_turn_result(&stream_event));
            }

            continue;
        }

        if let Some(content) = extract_claude_stream_assistant_content(&stream_event) {
            latest_stream_message_content = Some(content);
        }
    }

    let billing = usage.billing();
    let totals = usage.totals();
    let usage = usage.usage();
    let mut turn_contents = turn_contents.into_iter();
    if let Some(content) = turn_contents.next() {
        return Some(ParsedResponse {
            billing,
            content,
            follow_up_contents: turn_contents.collect(),
            notification_turns,
            totals,
            usage,
        });
    }

    let content = latest_stream_message_content?;
    if content.trim().is_empty() {
        return None;
    }

    Some(ParsedResponse {
        billing,
        content,
        follow_up_contents: Vec::new(),
        notification_turns: Vec::new(),
        totals,
        usage,
    })
}

/// Returns whether one Claude result ends a turn Claude Code started for a
/// delivery without a user prompt, such as a finished background task, and
/// that picked up no message Agentty sent.
fn is_claude_notification_turn_result(result: &serde_json::Value) -> bool {
    result.get("user_message_uuid").is_none()
        && result
            .get("origin")
            .and_then(|origin| origin.get("kind"))
            .and_then(serde_json::Value::as_str)
            == Some("task-notification")
}

/// Parses one complete Claude payload, either a flat result object or a JSON
/// event array.
fn parse_claude_complete_payload(payload: &str) -> Option<ParsedResponse> {
    parse_claude_response_payload(payload).or_else(|| parse_claude_response_array_payload(payload))
}

/// Classifies one parsed Claude stream-line payload into display text and
/// content/progress type.
pub(super) fn parse_claude_stream_payload(
    stream_event: &serde_json::Value,
) -> Option<(String, bool)> {
    if let Some(content) = extract_claude_stream_assistant_content(stream_event) {
        return Some((content, true));
    }

    let progress_message = compact_progress_message_from_json(stream_event)?;

    Some((progress_message, false))
}

/// Parses Codex NDJSON output into the final assistant message and usage.
///
/// Synthetic completion-status `agent_message` events are ignored so trailing
/// status lines do not replace the assistant-authored reply. When both
/// `agent_message` and `reasoning`/`thought` items are present, this parser
/// always prefers `agent_message` content for the final response so internal
/// reasoning payloads (including raw JSON snippets) do not overwrite
/// user-visible assistant text.
fn parse_codex_response(stdout: &str) -> Option<ParsedResponse> {
    let mut last_agent_message: Option<String> = None;
    let mut last_reasoning_message: Option<String> = None;
    let mut total_input_tokens: u64 = 0;
    let mut total_output_tokens: u64 = 0;
    let mut reported = false;

    for line in stdout.lines() {
        let trimmed_line = line.trim();
        if trimmed_line.is_empty() {
            continue;
        }

        let Ok(event) = serde_json::from_str::<CodexEvent>(trimmed_line) else {
            continue;
        };

        reported |=
            record_codex_turn_usage(&event, &mut total_input_tokens, &mut total_output_tokens);

        if event.event_type.as_deref() != Some("item.completed") {
            continue;
        }

        let Some(item) = event.item else {
            continue;
        };

        record_codex_completed_item(item, &mut last_agent_message, &mut last_reasoning_message);
    }

    let usage = if reported {
        ModelUsage {
            input_tokens: total_input_tokens,
            output_tokens: total_output_tokens,
            requests: 1,
            ..ModelUsage::new("")
        }
    } else {
        ModelUsage::unreported("", 1)
    };

    last_agent_message
        .or(last_reasoning_message)
        .map(|content| ParsedResponse {
            billing: Billing::Metered,
            content,
            follow_up_contents: Vec::new(),
            notification_turns: Vec::new(),
            totals: None,
            usage,
        })
}

/// Adds token usage from one Codex turn completion event and returns whether
/// the event reported usage.
fn record_codex_turn_usage(
    event: &CodexEvent,
    total_input_tokens: &mut u64,
    total_output_tokens: &mut u64,
) -> bool {
    if event.event_type.as_deref() != Some("turn.completed") {
        return false;
    }

    let Some(usage) = event.usage.as_ref() else {
        return false;
    };

    *total_input_tokens += usage.input_tokens.unwrap_or(0).cast_unsigned();
    *total_output_tokens += usage.output_tokens.unwrap_or(0).cast_unsigned();

    true
}

/// Records visible content from one completed Codex item event.
fn record_codex_completed_item(
    item: CodexItem,
    last_agent_message: &mut Option<String>,
    last_reasoning_message: &mut Option<String>,
) {
    let Some(text) = item.text.or(item.delta) else {
        return;
    };
    if is_codex_completion_status_message(&text) {
        return;
    }

    let item_type = item.item_type.as_deref().unwrap_or_default();
    if item_type == "agent_message" || item_type == "agentmessage" {
        last_agent_message.replace(text);

        return;
    }

    if item_type == "reasoning" || item_type == "thought" {
        last_reasoning_message.replace(text);
    }
}

/// Classifies one parsed Codex stream-line payload into display text and
/// content/progress type.
pub(super) fn parse_codex_stream_payload(
    stream_event: &serde_json::Value,
) -> Option<(String, bool)> {
    let event = CodexEvent::deserialize(stream_event).ok()?;
    let event_type = event.event_type.as_deref();
    if event_type == Some("item.started") {
        let item = event.item.as_ref()?;
        let item_type = item.item_type.as_deref()?;
        let progress_message = compact_codex_progress_message(item_type)?;

        return Some((progress_message, false));
    }

    if event_type == Some("item.updated") {
        let item = event.item.as_ref()?;
        let item_type = item.item_type.as_deref()?;
        if item_type == "agent_message"
            || item_type == "agentmessage"
            || item_type == "reasoning"
            || item_type == "thought"
        {
            let delta = item.delta.as_ref().or(item.text.as_ref())?.clone();
            let is_response_content = item_type == "agent_message" || item_type == "agentmessage";

            return Some((delta, is_response_content));
        }
    }

    if event_type != Some("item.completed") {
        return None;
    }

    let item = event.item?;
    let item_type = item.item_type.as_deref()?;
    if !(item_type == "agent_message"
        || item_type == "agentmessage"
        || item_type == "reasoning"
        || item_type == "thought")
    {
        return None;
    }

    let text = item.text?;
    if is_codex_completion_status_message(&text) {
        return None;
    }

    let is_response_content = item_type == "agent_message" || item_type == "agentmessage";

    Some((text, is_response_content))
}

fn parse_claude_response_payload(stdout: &str) -> Option<ParsedResponse> {
    let payload = serde_json::from_str::<serde_json::Value>(stdout).ok()?;
    let response = ClaudeResponse::deserialize(&payload).ok()?;
    let content = response
        .structured_output
        .map(|structured_output| structured_output.to_string())
        .or(response.result)?;
    let mut usage = ClaudeUsageMeter::default();
    usage.observe(&payload);

    Some(ParsedResponse {
        billing: usage.billing(),
        content,
        follow_up_contents: Vec::new(),
        notification_turns: Vec::new(),
        totals: usage.totals(),
        usage: usage.usage(),
    })
}

/// Parses one Claude JSON-array payload and extracts the best assistant
/// result text and usage stats.
///
/// Newer CLI variants can emit one JSON array containing init/assistant/result
/// events rather than one flat object. This parser keeps the latest
/// schema-validated `structured_output` value, then the latest non-empty
/// `result` string, and otherwise falls back to assistant message text.
fn parse_claude_response_array_payload(stdout: &str) -> Option<ParsedResponse> {
    let events = serde_json::from_str::<serde_json::Value>(stdout).ok()?;
    let events = events.as_array()?;
    let mut latest_structured_output_content: Option<String> = None;
    let mut latest_result_content: Option<String> = None;
    let mut latest_assistant_content: Option<String> = None;
    let mut usage = ClaudeUsageMeter::default();

    for event in events {
        usage.observe(event);

        if let Some(result_content) = event.get("result").and_then(serde_json::Value::as_str)
            && !result_content.trim().is_empty()
        {
            latest_result_content = Some(result_content.to_string());
        }

        if let Some(structured_output) = event.get("structured_output")
            && !structured_output.is_null()
        {
            latest_structured_output_content = Some(structured_output.to_string());
        }

        if let Some(assistant_content) = extract_claude_stream_assistant_content(event) {
            latest_assistant_content = Some(assistant_content);
        }
    }

    let content = latest_structured_output_content
        .or(latest_result_content)
        .or(latest_assistant_content)?;

    Some(ParsedResponse {
        billing: usage.billing(),
        content,
        follow_up_contents: Vec::new(),
        notification_turns: Vec::new(),
        totals: usage.totals(),
        usage: usage.usage(),
    })
}

/// Extracts assistant text chunks from one Claude `stream-json` line.
///
/// Supports both legacy `{"type":"assistant","message":...}` events and newer
/// `{"type":"message",...}` assistant events. Text blocks are joined into one
/// displayable chunk.
fn extract_claude_stream_assistant_content(stream_event: &serde_json::Value) -> Option<String> {
    let message = extract_claude_stream_assistant_message(stream_event)?;
    if message.get("role").and_then(serde_json::Value::as_str) != Some("assistant") {
        return None;
    }

    if let Some(content) = message.get("content").and_then(serde_json::Value::as_str) {
        let trimmed_content = content.trim();
        if !trimmed_content.is_empty() {
            return Some(trimmed_content.to_string());
        }
    }

    let content_blocks = message
        .get("content")
        .and_then(serde_json::Value::as_array)?;
    let text = content_blocks
        .iter()
        .filter_map(extract_claude_stream_content_block_text)
        .collect::<Vec<_>>()
        .join("");
    if text.is_empty() {
        return None;
    }

    Some(text)
}

/// Resolves the assistant message payload from one Claude stream event.
///
/// Claude has emitted both nested assistant events (`type=assistant`) and
/// direct message events (`type=message`) across releases.
fn extract_claude_stream_assistant_message(
    stream_event: &serde_json::Value,
) -> Option<&serde_json::Value> {
    let event_type = stream_event
        .get("type")
        .and_then(serde_json::Value::as_str)?;
    match event_type {
        "assistant" => stream_event.get("message"),
        "message" => Some(stream_event),
        _ => None,
    }
}

/// Returns text from one Claude assistant content block when present.
///
/// Supports both direct text blocks and nested `delta.text` payloads used by
/// partial streaming updates.
fn extract_claude_stream_content_block_text(content_block: &serde_json::Value) -> Option<&str> {
    let block_type = content_block
        .get("type")
        .and_then(serde_json::Value::as_str)?;
    if block_type != "text" && block_type != "text_delta" {
        return None;
    }

    if let Some(text) = content_block
        .get("text")
        .and_then(serde_json::Value::as_str)
    {
        return Some(text);
    }

    content_block
        .get("delta")
        .and_then(|delta| delta.get("text"))
        .and_then(serde_json::Value::as_str)
}

fn compact_progress_message_from_json(stream_event: &serde_json::Value) -> Option<String> {
    let assistant_content_type = stream_event
        .get("message")
        .and_then(|message| message.get("content"))
        .and_then(serde_json::Value::as_array)
        .and_then(|content| {
            content.iter().find_map(|content_block| {
                content_block
                    .get("type")
                    .and_then(serde_json::Value::as_str)
            })
        });
    if let Some(progress_message) =
        assistant_content_type.and_then(compact_progress_message_from_stream_label)
    {
        return Some(progress_message);
    }

    let item_type = stream_event
        .get("item")
        .and_then(|item| item.get("type"))
        .and_then(serde_json::Value::as_str);
    if let Some(progress_message) = item_type.and_then(compact_progress_message_from_stream_label) {
        return Some(progress_message);
    }

    let tool_name = stream_event
        .get("tool_name")
        .and_then(serde_json::Value::as_str);
    if let Some(progress_message) = tool_name.and_then(compact_progress_message_from_stream_label) {
        return Some(progress_message);
    }

    let name = stream_event.get("name").and_then(serde_json::Value::as_str);
    if let Some(progress_message) = name.and_then(compact_progress_message_from_stream_label) {
        return Some(progress_message);
    }

    let tool_name = stream_event
        .get("tool")
        .and_then(|tool| tool.get("name"))
        .and_then(serde_json::Value::as_str);
    if let Some(progress_message) = tool_name.and_then(compact_progress_message_from_stream_label) {
        return Some(progress_message);
    }

    let event = stream_event
        .get("event")
        .and_then(serde_json::Value::as_str);
    if let Some(progress_message) = event.and_then(compact_progress_message_from_stream_label) {
        return Some(progress_message);
    }

    let subtype = stream_event
        .get("subtype")
        .and_then(serde_json::Value::as_str);
    if let Some(progress_message) = subtype.and_then(compact_progress_message_from_stream_label) {
        return Some(progress_message);
    }

    let event_type = stream_event.get("type").and_then(serde_json::Value::as_str);
    if let Some(progress_message) = event_type.and_then(compact_progress_message_from_stream_label)
    {
        return Some(progress_message);
    }

    None
}

/// Maps one provider stream label to a compact user-facing progress message.
///
/// This intentionally recognizes broad families of labels because provider
/// stream payloads evolve over time and may rename internal phases while still
/// describing the same user-visible activity.
fn compact_progress_message_from_stream_label(label: &str) -> Option<String> {
    let normalized_label = label.to_ascii_lowercase().replace('-', "_");
    if normalized_label.contains("search") {
        return Some("Searching the web".to_string());
    }

    if normalized_label.contains("compact") || normalized_label.contains("compress") {
        return Some("Compacting context".to_string());
    }

    if normalized_label.contains("reasoning")
        || normalized_label.contains("thinking")
        || normalized_label.contains("thought")
    {
        return Some("Thinking".to_string());
    }

    if normalized_label.contains("command")
        || normalized_label.contains("bash")
        || normalized_label.contains("terminal")
        || normalized_label.contains("shell")
        || normalized_label.contains("tool_use")
        || normalized_label.contains("tool_call")
        || normalized_label.contains("toolcall")
        || normalized_label.contains("execute")
    {
        return Some("Running a command".to_string());
    }

    None
}

/// Maps a Codex item type to a compact progress message for the UI.
///
/// Returns `None` for `agent_message` since it carries response content, not
/// progress.
pub(crate) fn compact_codex_progress_message(item_type: &str) -> Option<String> {
    match item_type {
        "agent_message" => None,
        "command_execution" => Some("Running a command".to_string()),
        "context_compaction" => Some("Compacting context".to_string()),
        "reasoning" | "thought" => Some("Thinking".to_string()),
        "web_search" => Some("Searching the web".to_string()),
        other => Some(format!("Working: {}", other.replace('_', " "))),
    }
}

/// Returns whether a Codex `agent_message` is a synthetic completion status.
///
/// These short status lines are emitted for internal tool/reasoning steps and
/// should not be rendered as chat content.
pub(crate) fn is_codex_completion_status_message(message: &str) -> bool {
    let normalized_message = message.trim().trim_end_matches('.').to_ascii_lowercase();

    matches!(
        normalized_message.as_str(),
        "command completed"
            | "command execution completed"
            | "thinking completed"
            | "reasoning completed"
            | "search completed"
            | "web search completed"
    )
}

fn fallback_response(stdout: &str, stderr: &str) -> String {
    let trimmed_stdout = stdout.trim();
    if trimmed_stdout.is_empty() {
        return stderr.trim().to_string();
    }

    trimmed_stdout.to_string()
}

#[cfg(test)]
#[path = "response_parser_test.rs"]
mod tests;
