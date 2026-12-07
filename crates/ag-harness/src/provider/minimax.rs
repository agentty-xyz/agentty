//! `MiniMax` model identifiers, context profiles, and configuration for
//! `MiniMax`'s Anthropic-compatible Messages API.

use crate::model::{HeuristicContextEstimator, ModelProfile};

/// `MiniMax`'s Anthropic-compatible endpoint, ending in the version path the
/// Messages requests follow.
pub(crate) const DEFAULT_BASE_URL: &str = "https://api.minimax.io/anthropic/v1";
pub(crate) const MINIMAX_API_KEY_ENV: &str = "MINIMAX_API_KEY";
pub(crate) const MINIMAX_BASE_URL_ENV: &str = "MINIMAX_BASE_URL";

/// MiniMax-M3.1-Flash model identifier.
pub const MINIMAX_M3_1_FLASH: &str = "MiniMax-M3.1-Flash";

/// Percent by which the unfitted default estimator may under-count `MiniMax`
/// tokens. No `MiniMax` model has an estimator fitted to benchmark data yet,
/// so this takes the 50% that keeps unknown tokenizers inside their window;
/// calibration from reported usage then narrows the prediction.
const ESTIMATE_UNDER_COUNT_PERCENT: u64 = 50;
/// Documented maximum output of MiniMax-M3.1-Flash, 512K tokens, the
/// largest `max_tokens` the API accepts.
const MAX_OUTPUT_TOKENS: u64 = 524_288;
/// MiniMax-M3.1-Flash: documented 1,000,000-token window and 524,288-token
/// maximum output, weighed by the default estimator until a fit exists.
/// The schema is stated in the system prompt, so it counts toward the
/// request.
const MINIMAX_PROFILE: ModelProfile = ModelProfile::new(1_000_000)
    .with_estimate_margin(MAX_OUTPUT_TOKENS, ESTIMATE_UNDER_COUNT_PERCENT)
    .with_estimator(HeuristicContextEstimator::DEFAULT.with_output_schema_in_prompt());

/// Returns the documented context profile of a cataloged `MiniMax` model, or
/// `None` for a model this catalog does not list.
pub(crate) fn profile(model: &str) -> Option<ModelProfile> {
    match model {
        MINIMAX_M3_1_FLASH => Some(MINIMAX_PROFILE),
        _ => None,
    }
}

/// Returns the documented output limit of a cataloged `MiniMax` model, or
/// `None` for a model this catalog does not list.
pub(crate) fn max_output_tokens(model: &str) -> Option<u64> {
    profile(model).map(|_| MAX_OUTPUT_TOKENS)
}

/// Configuration for a `MiniMax` model served through `MiniMax`'s
/// Anthropic-compatible Messages API by [`super::ProviderSpec::minimax`].
#[cfg(feature = "providers-anthropic")]
pub struct MiniMaxConfig {
    /// API key sent as a bearer token.
    pub api_key: String,
    /// API base URL that `/messages` follows, such as
    /// `https://api.minimax.io/anthropic/v1`.
    pub base_url: String,
    /// `MiniMax` model identifier sent with each request, such as
    /// [`MINIMAX_M3_1_FLASH`].
    pub model: String,
}

#[cfg(test)]
#[cfg(feature = "providers-anthropic")]
#[path = "minimax_test.rs"]
mod tests;
