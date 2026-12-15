//! Bounded, read-only preparation of large diff utility prompts.

use std::collections::VecDeque;
use std::fmt::Display;

use ag_contracts::{
    AgentRequestKind, OneShotError, OneShotRequest, PermissionMode, ReasoningLevel,
    is_input_size_error,
};
use ag_protocol::diff_fence;
use ag_telemetry::{Outcome, Span};
use ag_worker::RunClient;
use askama::Template;

/// Conservative byte budget, also bounding characters and byte-tokenizer input.
/// Leaves room for provider instructions and output instead of approaching the
/// Codex per-input character ceiling. Smaller provider limits trigger
/// reduction.
pub(super) const PROMPT_BUDGET: usize = 60_000;
// Size input fragments independently of the desired summary output size.
// Check the rendered prompt too, since pathological fences can exceed this
// margin.
const SUMMARY_CHUNK_BYTES: usize = PROMPT_BUDGET - 2_048;
pub(super) const MAX_PROVIDER_CALLS: usize = 64;
pub(super) const MIN_CHUNK_BYTES: usize = 512;
const SUMMARY_LIMIT: usize = 2_000;

/// Askama view model for the prompt that summarizes one input fragment.
#[derive(Template)]
#[template(path = "diff_fragment_summary_prompt.txt", escape = "none")]
struct DiffFragmentSummaryPromptTemplate<'a> {
    chunk: &'a str,
    fence: &'a str,
    purpose_instructions: &'a str,
    summary_limit: usize,
}

/// Askama view model for the correction that precedes a repeated summary
/// request after an invalid summary.
#[derive(Template)]
#[template(path = "diff_summary_correction_prompt.txt", escape = "none")]
struct DiffSummaryCorrectionPromptTemplate<'a> {
    limit: usize,
    problem: &'a str,
    target: usize,
}

/// Information that must survive bounded input reduction.
#[derive(Clone, Copy)]
enum SummaryPurpose {
    Diff,
    SessionCheckpoint,
}

impl SummaryPurpose {
    fn instructions(self) -> &'static str {
        match self {
            Self::Diff => include_str!("template/diff_summary_prompt.md"),
            Self::SessionCheckpoint => include_str!("template/session_checkpoint_prompt.md"),
        }
    }
}

/// Preserves host prompt-rendering diagnostics at the utility-run boundary.
pub(super) fn render_result(result: Result<String, impl Display>) -> Result<String, OneShotError> {
    result.map_err(|error| OneShotError::new(error.to_string()))
}

/// Reduces all input chunks, then reduces their summaries again when necessary.
/// Strict output bounds guarantee each reduction round makes progress.
pub(super) async fn summarize(
    client: &dyn RunClient,
    request: &OneShotRequest,
    input: &str,
    target: usize,
    call_budget: &ag_contracts::ProviderCallBudget,
) -> Result<String, OneShotError> {
    summarize_for(
        client,
        request,
        input,
        target,
        call_budget,
        SummaryPurpose::Diff,
    )
    .await
}

/// Produces a compact checkpoint that retains decisions and verification
/// provenance.
pub(super) async fn summarize_context(
    client: &dyn RunClient,
    request: &OneShotRequest,
    input: &str,
    target: usize,
    call_budget: &ag_contracts::ProviderCallBudget,
) -> Result<String, OneShotError> {
    summarize_for(
        client,
        request,
        input,
        target,
        call_budget,
        SummaryPurpose::SessionCheckpoint,
    )
    .await
}

/// Reduces fragments using the same purpose on every recursive pass.
async fn summarize_for(
    client: &dyn RunClient,
    request: &OneShotRequest,
    input: &str,
    target: usize,
    call_budget: &ag_contracts::ProviderCallBudget,
    purpose: SummaryPurpose,
) -> Result<String, OneShotError> {
    let mut input = input.to_string();
    while input.len() > target {
        let summaries =
            summarize_round(client, request, &input, target, call_budget, purpose).await?;
        let reduced = format!(
            "[Summarized input; original detail omitted]\n{}",
            summaries.join("\n")
        );
        if reduced.len() >= input.len() {
            return Err(OneShotError::new(
                "Input exceeds the maximum length: summaries made no progress",
            ));
        }
        input = reduced;
    }

    Ok(input)
}

/// Retains small fragments verbatim and summarizes larger ones, repairing
/// invalid output before splitting rejected fragments within the shared budget.
async fn summarize_round(
    client: &dyn RunClient,
    request: &OneShotRequest,
    input: &str,
    target: usize,
    call_budget: &ag_contracts::ProviderCallBudget,
    purpose: SummaryPurpose,
) -> Result<Vec<String>, OneShotError> {
    let summary_limit = SUMMARY_LIMIT.min(target / 4);
    let mut chunks = chunks(input, SUMMARY_CHUNK_BYTES);
    let mut summaries = Vec::new();
    while let Some(chunk) = chunks.pop_front() {
        if chunk.len() <= summary_limit.min(MIN_CHUNK_BYTES) {
            summaries.push(chunk);
            continue;
        }
        let mut request = request.clone();
        request.permission_mode = PermissionMode::ReadOnly;
        request.request_kind = AgentRequestKind::UtilityPrompt;
        request.reasoning_level = ReasoningLevel::Low;
        let fence = diff_fence(&chunk);
        let template = DiffFragmentSummaryPromptTemplate {
            chunk: &chunk,
            fence: &fence,
            purpose_instructions: purpose.instructions(),
            summary_limit,
        };
        // This template writes borrowed strings into a `String`, whose
        // formatter cannot fail. A review pass's instruction is not for it.
        request.prompt = template.render().unwrap_or_default();
        request.instruction = None;
        let submission = if request.prompt.len() > PROMPT_BUDGET {
            Err(OneShotError::new(
                "Input exceeds the maximum length of the summary prompt budget",
            ))
        } else {
            summary_with_repair(client, &request, summary_limit, call_budget).await
        };
        match submission {
            Ok(summary) => summaries.push(summary),
            Err(error)
                if is_input_size_error(&error.to_string()) && chunk.len() > MIN_CHUNK_BYTES =>
            {
                call_budget.ensure_available()?;
                let smaller = self::chunks(&chunk, chunk.len() / 2);
                for chunk in smaller.into_iter().rev() {
                    chunks.push_front(chunk);
                }
            }
            Err(error) => return Err(error),
        }
    }

    Ok(summaries)
}

/// Gives an invalid summary one corrective retry without replaying its
/// potentially oversized response. Both attempts use the original source and
/// the same provider-call budget; persistent invalid output can be split by
/// the caller just like a provider input-size rejection.
async fn summary_with_repair(
    client: &dyn RunClient,
    request: &OneShotRequest,
    limit: usize,
    call_budget: &ag_contracts::ProviderCallBudget,
) -> Result<String, OneShotError> {
    let mut correction = String::new();
    let mut problem = String::new();
    for _ in 0..2 {
        let mut request = request.clone();
        request.prompt = format!("{correction}{}", request.prompt);
        if request.prompt.len() > PROMPT_BUDGET {
            return Err(OneShotError::new(
                "Input exceeds the maximum length of the summary repair prompt budget",
            ));
        }
        call_budget.ensure_available()?;
        let phase = Span::child("utility.summary");
        phase.attribute(
            "agentty.input.bytes",
            i64::try_from(request.prompt.len()).unwrap_or(i64::MAX),
        );
        phase.attribute(
            "agentty.provider.budget.remaining",
            i64::try_from(call_budget.remaining()).unwrap_or(i64::MAX),
        );
        let submission = phase
            .run(client.submit(request), |_| Outcome::Failed)
            .await?;
        let summary = submission.response.answer.trim();
        if !summary.is_empty() && summary.len() <= limit {
            return Ok(summary.to_string());
        }
        problem = if summary.is_empty() {
            "summary was empty".to_string()
        } else {
            format!(
                "summary was {} UTF-8 bytes, exceeding {limit}",
                summary.len()
            )
        };
        let template = DiffSummaryCorrectionPromptTemplate {
            limit,
            problem: &problem,
            target: limit / 2,
        };
        // This template writes borrowed strings into a `String`, whose
        // formatter cannot fail.
        correction = format!("{}\n\n", template.render().unwrap_or_default());
    }

    Err(OneShotError::new(format!(
        "Input exceeds the maximum length reduction budget: {problem} after repair; changes are \
         preserved"
    )))
}

/// Splits without dropping bytes, preferring complete lines and carrying the
/// current file header into continuation chunks for path attribution.
pub(super) fn chunks(input: &str, limit: usize) -> VecDeque<String> {
    let mut remaining = input;
    let mut result = VecDeque::new();
    let mut file_header = "";
    while !remaining.is_empty() {
        let capacity = limit - file_header.len();
        let mut end = remaining.len().min(capacity);
        while !remaining.is_char_boundary(end) {
            end -= 1;
        }
        if end < remaining.len()
            && let Some(newline) = remaining[..end].rfind('\n')
        {
            end = newline + 1;
        }
        let part = &remaining[..end];
        result.push_back(format!("{file_header}{part}"));
        // A pathological path/header must not consume the whole next chunk.
        if let Some(header) = part
            .split_inclusive('\n')
            .rev()
            .find(|line| line.starts_with("diff --git "))
        {
            file_header = if header.len() < limit / 4 { header } else { "" };
        }
        remaining = &remaining[end..];
    }

    result
}

#[cfg(test)]
#[path = "diff_prompt_test.rs"]
mod tests;
