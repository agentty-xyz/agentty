//! Google Gemini model identifiers, context profiles, and configuration for
//! the Gemini API's OpenAI-compatible Chat Completions endpoint.

use crate::model::{HeuristicContextEstimator, ModelProfile};

/// The Gemini API's OpenAI-compatible endpoint, a beta that Google AI Studio
/// keys reach and whose USD list prices the catalog records.
pub(crate) const DEFAULT_BASE_URL: &str = "https://generativelanguage.googleapis.com/v1beta/openai";
pub(crate) const GEMINI_API_KEY_ENV: &str = "GEMINI_API_KEY";
pub(crate) const GEMINI_BASE_URL_ENV: &str = "GEMINI_BASE_URL";

/// Google Gemini 4 Carbon model identifier.
pub const GEMINI_4_CARBON: &str = "gemini-4-carbon";

/// Google Gemini 4 Neon model identifier.
pub const GEMINI_4_NEON: &str = "gemini-4-neon";

/// Percent by which the unfitted default estimator may under-count Gemini
/// tokens. No Gemini model has an estimator fitted to benchmark data yet, so
/// this takes the 50% that keeps unknown tokenizers inside their window;
/// calibration from reported usage then narrows the prediction.
const ESTIMATE_UNDER_COUNT_PERCENT: u64 = 50;
/// Documented default maximum output of every cataloged model, 65,536
/// tokens, thinking included; only long-decode background requests, which
/// the endpoint does not serve, may write more.
const MAX_OUTPUT_TOKENS: u64 = 65_536;
/// Gemini 4 Neon and Gemini 4 Carbon: a documented 1,048,576-token window
/// that input and output share and 65,536 tokens of output, weighed by the
/// default estimator until a fit exists. Structured requests state the
/// output schema in the prompt.
const GEMINI_4_PROFILE: ModelProfile = ModelProfile::new(1_048_576)
    .with_estimate_margin(MAX_OUTPUT_TOKENS, ESTIMATE_UNDER_COUNT_PERCENT)
    .with_estimator(HeuristicContextEstimator::DEFAULT.with_output_schema_in_prompt());

/// The prefix a gateway such as `OpenRouter` names Google's models under, as
/// in `google/gemini-4-neon`.
const GATEWAY_PREFIX: &str = "google/";

/// Returns the native Gemini API id of `model`, which a gateway such as
/// `OpenRouter` names with a `google/` prefix; the catalog lists that model
/// under its native id.
pub(crate) fn native_model(model: &str) -> &str {
    model.strip_prefix(GATEWAY_PREFIX).unwrap_or(model)
}

/// Returns the documented context profile of a cataloged Gemini model, also
/// when named by a gateway as [`native_model`] reads it, or `None` for a
/// model this catalog does not list.
pub(crate) fn profile(model: &str) -> Option<ModelProfile> {
    match native_model(model) {
        GEMINI_4_CARBON | GEMINI_4_NEON => Some(GEMINI_4_PROFILE),
        _ => None,
    }
}

/// Returns the documented output limit of a cataloged Gemini model, or
/// `None` for a model this catalog does not list.
pub(crate) fn max_output_tokens(model: &str) -> Option<u64> {
    profile(model).map(|_| MAX_OUTPUT_TOKENS)
}

/// Configuration for a Gemini model served through the Gemini API's
/// OpenAI-compatible Chat Completions endpoint.
#[cfg(feature = "providers-compat")]
pub struct GeminiConfig {
    /// Google AI Studio API key sent as a bearer token.
    pub api_key: String,
    /// API base URL that `/chat/completions` follows, such as
    /// `https://generativelanguage.googleapis.com/v1beta/openai`.
    pub base_url: String,
    /// Gemini model identifier sent with each request.
    pub model: String,
}

#[cfg(test)]
#[cfg(feature = "providers-compat")]
#[path = "gemini_test.rs"]
mod tests;
