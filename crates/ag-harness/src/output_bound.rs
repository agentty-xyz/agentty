//! Output-token bound sized for each model request.
//!
//! A request without a host-set bound would otherwise send the model's
//! maximum, or no bound at all, so a runaway response could stream for many
//! minutes. The bound is the smallest of the model's output limit, the
//! context the prompt leaves, and a default cap: 32,000 tokens or 30% of the
//! model's output limit, whichever is larger, raised so a thinking budget
//! leaves room for the answer.

use std::num::NonZeroU32;

/// Default cap on a request's output tokens.
const DEFAULT_OUTPUT_CAP_TOKENS: u64 = 32_000;
/// Share, in percent, of the model's output limit the default cap grows to
/// for a model whose limit is large.
const OUTPUT_CAP_PERCENT: u64 = 30;
/// Tokens a request keeps for its answer beyond a thinking budget, and the
/// least it leaves however full the context is, since the prompt's token
/// count is an estimate.
const MIN_ANSWER_TOKENS: u64 = 1_024;
/// Context left unused for the prompt estimate's error.
const CONTEXT_RESERVE_TOKENS: u64 = 1_024;

/// Returns the output-token bound of a request whose prompt holds about
/// `input_tokens` tokens, for a model generating at most `model_max` tokens
/// in a `context_window`-token context, either unknown as `None`, that may
/// spend `thinking_budget` tokens thinking before it answers.
pub(crate) fn request_output_bound(
    model_max: Option<u64>,
    context_window: Option<u64>,
    input_tokens: u64,
    thinking_budget: Option<u64>,
) -> NonZeroU32 {
    let model_share = model_max.map_or(0, |model_max| {
        model_max.saturating_mul(OUTPUT_CAP_PERCENT) / 100
    });
    let thinking_room =
        thinking_budget.map_or(0, |budget| budget.saturating_add(MIN_ANSWER_TOKENS));
    let cap = DEFAULT_OUTPUT_CAP_TOKENS
        .max(model_share)
        .max(thinking_room);
    let context_room = context_window.map(|window| {
        window
            .saturating_sub(input_tokens)
            .saturating_sub(CONTEXT_RESERVE_TOKENS)
            .max(MIN_ANSWER_TOKENS)
    });
    let bound = [model_max, context_room]
        .into_iter()
        .flatten()
        .fold(cap, u64::min);

    NonZeroU32::new(u32::try_from(bound).unwrap_or(u32::MAX)).unwrap_or(NonZeroU32::MIN)
}

#[cfg(test)]
#[path = "output_bound_test.rs"]
mod tests;
