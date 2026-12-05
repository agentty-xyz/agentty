//! `DeepSeek` model identifiers, context profiles, and configuration for
//! `DeepSeek`'s OpenAI-compatible Chat Completions API.

use crate::model::{HeuristicContextEstimator, ModelProfile};

pub(crate) const DEFAULT_BASE_URL: &str = "https://api.deepseek.com";
pub(crate) const DEEPSEEK_API_KEY_ENV: &str = "DEEPSEEK_API_KEY";
pub(crate) const DEEPSEEK_BASE_URL_ENV: &str = "DEEPSEEK_BASE_URL";

/// `DeepSeek` V4.1 Flash model identifier.
pub const DEEPSEEK_FLASH: &str = "deepseek-flash";

/// `DeepSeek` V4 Pro model identifier.
pub const DEEPSEEK_V4_PRO: &str = "deepseek-v4-pro";

/// Percent by which the unfitted default estimator may under-count
/// `DeepSeek` tokens. No `DeepSeek` model has an estimator fitted to
/// benchmark data yet, so this takes the 50% that keeps unknown tokenizers
/// inside their window; calibration from reported usage then narrows the
/// prediction.
const ESTIMATE_UNDER_COUNT_PERCENT: u64 = 50;
/// Documented maximum output of every cataloged model, 384K tokens.
const MAX_OUTPUT_TOKENS: u64 = 393_216;
/// `DeepSeek` V4.1 Flash and V4 Pro: documented 1M (1,048,576-token)
/// window and 393,216-token maximum output, weighed by the default
/// estimator. JSON Object mode states the output schema in the prompt.
const DEEPSEEK_PROFILE: ModelProfile = ModelProfile::new(1_048_576)
    .with_estimate_margin(MAX_OUTPUT_TOKENS, ESTIMATE_UNDER_COUNT_PERCENT)
    .with_estimator(HeuristicContextEstimator::DEFAULT.with_output_schema_in_prompt());

/// Returns the documented context profile of a cataloged `DeepSeek` model,
/// or `None` for a model this catalog does not list.
pub(crate) fn profile(model: &str) -> Option<ModelProfile> {
    match model {
        DEEPSEEK_FLASH | DEEPSEEK_V4_PRO => Some(DEEPSEEK_PROFILE),
        _ => None,
    }
}

/// Returns the documented output limit of a cataloged `DeepSeek` model, or
/// `None` for a model this catalog does not list.
pub(crate) fn max_output_tokens(model: &str) -> Option<u64> {
    profile(model).map(|_| MAX_OUTPUT_TOKENS)
}

/// Configuration for a `DeepSeek` model served through `DeepSeek`'s
/// OpenAI-compatible Chat Completions API.
#[cfg(feature = "providers-compat")]
pub struct DeepSeekConfig {
    /// API key sent as a bearer token.
    pub api_key: String,
    /// API base URL that `/chat/completions` follows, such as
    /// `https://api.deepseek.com`.
    pub base_url: String,
    /// `DeepSeek` model identifier sent with each request.
    pub model: String,
}

#[cfg(test)]
#[cfg(feature = "providers-compat")]
#[path = "deepseek_test.rs"]
mod tests;
