//! Structured response parsing and streaming normalization helpers.

use serde_json::Value;

use super::graph_proposal::{GraphProposalOutcome, GraphProposalResponse};
use super::model::{
    AgentResponse, AgentResponseParseError, MAX_QUESTIONS, ProtocolRequestProfile, ReviewMetadata,
    UtilityResponse,
};
use super::review::FocusedReview;

/// Top-level keys the protocol recognizes in a structured response payload.
///
/// `notes` and `graph_directives` are deliberately absent: a real turn
/// always carries `answer` or `questions`, so an object holding only notes
/// or directives, such as one quoted in prose, is not taken for the
/// response.
const PROTOCOL_KEYS: &[&str] = &["answer", "questions", "review_comment_outcomes"];

/// Parses one raw assistant message strictly as protocol payload.
///
/// The final assistant payload must match [`AgentResponse`] and contain at
/// least one recognized protocol key (`answer`, `questions`,
/// or `review_comment_outcomes`).
///
/// When a provider prepends stray prose before the final schema object, this
/// still recovers the trailing protocol payload as long as nothing except
/// whitespace follows the JSON object. As a further resilience fallback,
/// markdown code fences wrapping the JSON object are stripped before parsing
/// when neither direct parsing nor trailing-object recovery succeeds. An
/// additional fallback extracts JSON from an embedded code fence preceded by
/// prose text (e.g., commentary followed by a fenced JSON block).
/// Top-level fields may rely on the wire type's defaults.
///
/// # Errors
/// Returns [`AgentResponseParseError`] when no valid protocol payload is found.
pub fn parse_agent_response_strict(raw: &str) -> Result<AgentResponse, AgentResponseParseError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(AgentResponseParseError::Empty);
    }

    let direct_parse_error = match parse_structured_json_response_with_reason(trimmed) {
        Ok(response) => return Ok(response),
        Err(error) => error.to_string(),
    };

    if let Some(inner) = strip_markdown_code_fence(trimmed) {
        return parse_structured_json_response_with_reason(inner).or_else(|fence_parse_error| {
            recover_embedded_structured_json_response(inner).ok_or_else(|| {
                AgentResponseParseError::InvalidFormat {
                    reason: format!("markdown code fence extraction failed ({fence_parse_error})"),
                }
            })
        });
    }

    if let Some(inner) = find_embedded_code_fence_content(trimmed)
        && let Some(response) = parse_structured_json_response_with_recovery(inner)
    {
        return Ok(response);
    }

    if let Some(response) = recover_embedded_structured_json_response(trimmed) {
        return Ok(response);
    }

    Err(AgentResponseParseError::InvalidFormat {
        reason: format!(
            "direct parse failed ({direct_parse_error}); no markdown wrapper/embedded protocol \
             object found"
        ),
    })
}

/// Parses one response against the schema selected for its request profile.
///
/// Proposals, reviews, and metadata arrive as direct task objects so native
/// provider schemas can enforce their fields. The validated object is
/// normalized into `AgentResponse::answer` for existing application
/// consumers.
///
/// # Errors
/// Returns [`AgentResponseParseError`] when the response is empty or does not
/// match the profile's structured response schema.
pub fn parse_protocol_response_strict(
    raw: &str,
    profile: ProtocolRequestProfile,
) -> Result<AgentResponse, AgentResponseParseError> {
    if matches!(profile, ProtocolRequestProfile::SessionTurn) {
        return parse_agent_response_strict(raw);
    }

    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(AgentResponseParseError::Empty);
    }

    if matches!(profile, ProtocolRequestProfile::UtilityPrompt) {
        let response = parse_utility_response(trimmed).map_err(|error| {
            AgentResponseParseError::InvalidFormat {
                reason: format!("utility parse failed ({error})"),
            }
        })?;
        return Ok(AgentResponse::plain(response.answer));
    }
    if matches!(profile, ProtocolRequestProfile::GraphProposal) {
        return parse_graph_proposal_response(trimmed).map_err(|reason| {
            AgentResponseParseError::InvalidFormat {
                reason: format!("graph proposal parse failed ({reason})"),
            }
        });
    }
    if matches!(profile, ProtocolRequestProfile::ReviewMetadata) {
        let response = serde_json::from_str::<ReviewMetadata>(trimmed).map_err(|error| {
            AgentResponseParseError::InvalidFormat {
                reason: format!("review metadata parse failed ({error})"),
            }
        })?;
        return Ok(AgentResponse::plain(
            serde_json::json!(response).to_string(),
        ));
    }

    let review = serde_json::from_str::<FocusedReview>(trimmed).map_err(|error| {
        AgentResponseParseError::InvalidFormat {
            reason: format!("focused review parse failed ({error})"),
        }
    })?;
    let answer = serde_json::json!(review).to_string();

    Ok(AgentResponse::plain(answer))
}

/// Checks wire completeness only. Graph resolution, limits, and execution
/// authority belong to the host. Both outcomes remain typed JSON in `answer`
/// so proposal questions cannot enter the ordinary session question loop.
fn parse_graph_proposal_response(raw: &str) -> Result<AgentResponse, String> {
    let response: GraphProposalResponse =
        serde_json::from_str(raw).map_err(|error| error.to_string())?;
    match &response.outcome {
        GraphProposalOutcome::Clarification { questions } => {
            if questions.is_empty() || questions.len() > MAX_QUESTIONS {
                return Err(format!(
                    "expected 1 to {MAX_QUESTIONS} clarification questions"
                ));
            }
            if questions
                .iter()
                .any(|question| question.text.trim().is_empty())
            {
                return Err("clarification question text must not be blank".to_string());
            }
        }
        GraphProposalOutcome::Proposal { proposal } => {
            if proposal.nodes.is_empty() {
                return Err("a complete proposal must contain at least one node".to_string());
            }
        }
    }

    Ok(AgentResponse::plain(
        serde_json::json!(response).to_string(),
    ))
}

/// Retains utility wrapper recovery while enforcing the narrow wire fields.
///
/// Some models serialize a whole wire object into `answer`, producing
/// `{"answer":"{\"answer\":\"...\"}"}`. Such self-wrapped answers are
/// unwrapped so callers receive only the requested result text.
fn parse_utility_response(raw: &str) -> Result<UtilityResponse, serde_json::Error> {
    let candidate = strip_markdown_code_fence(raw)
        .or_else(|| find_embedded_code_fence_content(raw))
        .unwrap_or(raw);
    let value = serde_json::from_str::<Value>(candidate)
        .or_else(|error| find_last_embedded_json_value(candidate).ok_or(error))?;
    let mut response = serde_json::from_value::<UtilityResponse>(value)?;
    while let Some(nested_response) = parse_self_wrapped_utility_answer(&response.answer) {
        response = nested_response;
    }

    Ok(response)
}

/// Parses one utility `answer` as a nested wire object, if it is one.
///
/// Only JSON objects qualify, so JSON-looking answers such as one-element
/// arrays keep their original text instead of being read as the one-field
/// wire struct.
fn parse_self_wrapped_utility_answer(answer: &str) -> Option<UtilityResponse> {
    serde_json::from_str::<Value>(answer.trim())
        .ok()
        .filter(Value::is_object)
        .and_then(|value| serde_json::from_value(value).ok())
}

/// Builds one multi-line debug report for a protocol parsing failure.
///
/// The report summarizes response sizing, markdown wrapping, JSON parse
/// diagnostics, and any visible top-level keys so schema mismatch errors
/// include enough context to diagnose malformed provider output quickly.
///
/// Every line is *derived* metadata: sizes, parser locations, and key names.
/// No provider payload text is reproduced. Turn errors are rendered into the
/// session transcript, so quoting the payload here would print raw provider
/// output into the chat.
pub fn format_protocol_parse_debug_details(raw: &str) -> String {
    let trimmed = raw.trim();
    let mut detail_lines = vec![
        format!("response_len: {} chars", raw.chars().count()),
        format!("response_lines: {}", raw.lines().count()),
        format!("trimmed_len: {} chars", trimmed.chars().count()),
        format!(
            "wrapped_in_markdown_fence: {}",
            strip_markdown_code_fence(trimmed).is_some()
        ),
    ];

    if trimmed.is_empty() {
        return detail_lines.join("\n");
    }

    push_character_boundary_debug_lines(&mut detail_lines, trimmed);
    push_json_debug_lines(&mut detail_lines, "direct_json", trimmed);

    if let Some(inner) = strip_markdown_code_fence(trimmed) {
        detail_lines.push(format!(
            "code_fence_inner_len: {} chars",
            inner.chars().count()
        ));
        push_json_debug_lines(&mut detail_lines, "code_fence_json", inner);
    }

    if let Some(embedded_value) = find_last_embedded_json_value(trimmed) {
        detail_lines.push("embedded_json_candidate: found".to_string());
        push_json_value_debug_lines(&mut detail_lines, "embedded_json", &embedded_value);
    } else {
        detail_lines.push("embedded_json_candidate: none".to_string());
    }

    detail_lines.join("\n")
}

/// Parses one schema-driven JSON response and returns the structured error
/// detail when the payload cannot be parsed or validated.
fn parse_structured_json_response_with_reason(
    raw: &str,
) -> Result<AgentResponse, AgentResponseParseError> {
    let value: Value = serde_json::from_str(raw.trim()).map_err(|error| {
        AgentResponseParseError::InvalidFormat {
            reason: format!("invalid JSON ({error})"),
        }
    })?;

    if !value_has_recognized_protocol_key(&value) {
        return Err(AgentResponseParseError::InvalidFormat {
            reason: format!(
                "json object is missing all protocol keys ({})",
                PROTOCOL_KEYS.join(", ")
            ),
        });
    }

    serde_json::from_value(value).map_err(|error| AgentResponseParseError::InvalidFormat {
        reason: format!("schema validation failed ({error})"),
    })
}

/// Returns whether a parsed JSON value is an object containing at least one
/// recognized protocol key.
fn value_has_recognized_protocol_key(value: &Value) -> bool {
    value
        .as_object()
        .is_some_and(|object| PROTOCOL_KEYS.iter().any(|key| object.contains_key(*key)))
}

/// Strips a leading markdown code fence and trailing closing fence from a
/// trimmed response payload, returning the inner content if the pattern
/// matches.
fn strip_markdown_code_fence(trimmed: &str) -> Option<&str> {
    let rest = trimmed.strip_prefix("```")?;
    let body_start = rest.find('\n').map(|index| index + 1)?;
    let body = &rest[body_start..];
    let inner = body.strip_suffix("```")?.trim();

    if inner.is_empty() {
        return None;
    }

    Some(inner)
}

/// Parses one full protocol payload and then falls back to recovering a
/// trailing schema object from wrapped provider output.
fn parse_structured_json_response_with_recovery(raw: &str) -> Option<AgentResponse> {
    parse_structured_json_response(raw).or_else(|| recover_embedded_structured_json_response(raw))
}

/// Attempts to parse one schema-driven structured JSON response.
///
/// The raw text must parse as a JSON object containing at least one
/// recognized protocol key from [`PROTOCOL_KEYS`]. Returns `None` when parsing
/// fails or no recognized keys are present.
fn parse_structured_json_response(raw: &str) -> Option<AgentResponse> {
    parse_structured_json_response_with_reason(raw).ok()
}

/// Recovers one trailing protocol payload from provider output that starts
/// with extra prose before the final JSON object.
///
/// This intentionally keeps trailing text strict: once a candidate JSON object
/// parses successfully, only whitespace may remain after it. The candidate
/// must also contain at least one recognized protocol key.
fn recover_embedded_structured_json_response(raw: &str) -> Option<AgentResponse> {
    let value = find_last_embedded_json_value(raw)?;
    if !value_has_recognized_protocol_key(&value) {
        return None;
    }

    serde_json::from_value(value).ok()
}

/// Extracts the inner content from the last markdown code fence embedded in a
/// response that also contains surrounding prose text.
///
/// Handles the pattern where a provider prepends commentary before a fenced
/// JSON payload (e.g., `"Some explanation\n` ` ```json\n{...}\n``` ` `"`).
///
/// The returned body is never empty: the text before the closing fence is
/// trimmed, so any newline found after the opening fence is followed by at
/// least one non-whitespace character.
fn find_embedded_code_fence_content(raw: &str) -> Option<&str> {
    let closing_fence_start = raw.rfind("```")?;
    let before_closing = raw[..closing_fence_start].trim_end();

    let opening_fence_start = before_closing.rfind("```")?;
    let after_opening_backticks = &before_closing[opening_fence_start + 3..];

    let body_start = after_opening_backticks.find('\n').map(|index| index + 1)?;

    Some(after_opening_backticks[body_start..].trim())
}

/// Finds the last JSON object embedded in a response when it consumes the full
/// trailing suffix except for whitespace.
fn find_last_embedded_json_value(raw: &str) -> Option<Value> {
    for (start_index, _) in raw.match_indices('{').rev() {
        let candidate = &raw[start_index..];
        let mut deserializer = serde_json::Deserializer::from_str(candidate).into_iter::<Value>();
        let Some(Ok(value)) = deserializer.next() else {
            continue;
        };
        let trailing_text = &candidate[deserializer.byte_offset()..];
        if !trailing_text.trim().is_empty() {
            continue;
        }

        return Some(value);
    }

    None
}

/// Appends stable character-boundary diagnostics for one trimmed response.
fn push_character_boundary_debug_lines(detail_lines: &mut Vec<String>, trimmed: &str) {
    if let Some(first_character) = trimmed.chars().next() {
        detail_lines.push(format!("first_non_whitespace_char: {first_character:?}"));
    }

    if let Some(last_character) = trimmed.chars().last() {
        detail_lines.push(format!("last_non_whitespace_char: {last_character:?}"));
    }
}

/// Appends either JSON parse failure details or top-level JSON shape details.
fn push_json_debug_lines(detail_lines: &mut Vec<String>, label: &str, raw: &str) {
    match serde_json::from_str::<Value>(raw) {
        Ok(value) => push_json_value_debug_lines(detail_lines, label, &value),
        Err(error) => {
            detail_lines.push(format!("{label}_error: {error}"));
            detail_lines.push(format!(
                "{label}_error_category: {}",
                describe_json_error_category(&error)
            ));
            detail_lines.push(format!(
                "{label}_error_location: line {}, column {}",
                error.line(),
                error.column()
            ));
        }
    }
}

/// Appends the top-level JSON type and protocol-key visibility for one value.
fn push_json_value_debug_lines(detail_lines: &mut Vec<String>, label: &str, value: &Value) {
    detail_lines.push(format!("{label}_type: {}", describe_json_type(value)));

    if let Some(object) = value.as_object() {
        let mut keys = object.keys().cloned().collect::<Vec<_>>();
        keys.sort_unstable();

        let recognized_keys = PROTOCOL_KEYS
            .iter()
            .filter(|key| object.contains_key(**key))
            .map(|key| (*key).to_string())
            .collect::<Vec<_>>();
        let missing_keys = PROTOCOL_KEYS
            .iter()
            .filter(|key| !object.contains_key(**key))
            .map(|key| (*key).to_string())
            .collect::<Vec<_>>();

        detail_lines.push(format!("{label}_keys: {}", format_debug_list(&keys)));
        detail_lines.push(format!(
            "{label}_recognized_protocol_keys: {}",
            format_debug_list(&recognized_keys)
        ));
        detail_lines.push(format!(
            "{label}_missing_protocol_keys: {}",
            format_debug_list(&missing_keys)
        ));
    }
}

/// Returns one stable label for a top-level JSON value type.
fn describe_json_type(value: &Value) -> &'static str {
    match value {
        Value::Null => "null",
        Value::Bool(_) => "boolean",
        Value::Number(_) => "number",
        Value::String(_) => "string",
        Value::Array(_) => "array",
        Value::Object(_) => "object",
    }
}

/// Formats one debug list as a comma-separated string or `(none)`.
fn format_debug_list(items: &[String]) -> String {
    if items.is_empty() {
        return "(none)".to_string();
    }

    items.join(", ")
}

/// Returns one stable label for the serde JSON error category.
fn describe_json_error_category(error: &serde_json::Error) -> &'static str {
    match error.classify() {
        serde_json::error::Category::Io => "io",
        serde_json::error::Category::Syntax => "syntax",
        serde_json::error::Category::Data => "data",
        serde_json::error::Category::Eof => "eof",
    }
}

#[cfg(test)]
#[path = "parse_test.rs"]
mod tests;
