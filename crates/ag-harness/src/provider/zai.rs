//! Z.ai GLM model identifiers, context profiles, and configuration for
//! Z.ai's OpenAI-compatible Chat Completions API.

use crate::model::{HeuristicContextEstimator, ModelProfile};

/// Z.ai's international API endpoint, whose USD list prices the catalog
/// records; the mainland platform, `https://open.bigmodel.cn/api/paas/v4`,
/// has its own accounts and prices.
pub(crate) const DEFAULT_BASE_URL: &str = "https://api.z.ai/api/paas/v4";
pub(crate) const ZAI_API_KEY_ENV: &str = "ZAI_API_KEY";
pub(crate) const ZAI_BASE_URL_ENV: &str = "ZAI_BASE_URL";

/// Z.ai GLM-5.3 model identifier.
pub const GLM_5_3: &str = "glm-5.3";

/// Z.ai GLM-5.3-Flash model identifier.
pub const GLM_5_3_FLASH: &str = "glm-5.3-flash";

/// Percent by which the unfitted default estimator may under-count GLM
/// tokens. No GLM model has an estimator fitted to benchmark data yet, so
/// this takes the 50% that keeps unknown tokenizers inside their window;
/// calibration from reported usage then narrows the prediction.
const ESTIMATE_UNDER_COUNT_PERCENT: u64 = 50;
/// Documented maximum output of every cataloged model, 128K tokens, the
/// largest `max_tokens` the API accepts.
const MAX_OUTPUT_TOKENS: u64 = 131_072;
/// GLM-5.3 and GLM-5.3-Flash: documented 1M window, taken as 1,000,000
/// tokens since Z.ai states no exact count, and 128K maximum output,
/// weighed by the default estimator until a fit exists. JSON Object mode
/// states the output schema in the prompt.
const GLM_PROFILE: ModelProfile = ModelProfile::new(1_000_000)
    .with_estimate_margin(MAX_OUTPUT_TOKENS, ESTIMATE_UNDER_COUNT_PERCENT)
    .with_estimator(HeuristicContextEstimator::DEFAULT.with_output_schema_in_prompt());

/// Returns the documented context profile of a cataloged GLM model, or
/// `None` for a model this catalog does not list.
pub(crate) fn profile(model: &str) -> Option<ModelProfile> {
    match model {
        GLM_5_3 | GLM_5_3_FLASH => Some(GLM_PROFILE),
        _ => None,
    }
}

/// Returns the documented output limit of a cataloged GLM model, or `None`
/// for a model this catalog does not list.
pub(crate) fn max_output_tokens(model: &str) -> Option<u64> {
    profile(model).map(|_| MAX_OUTPUT_TOKENS)
}

/// Configuration for a GLM model served through Z.ai's OpenAI-compatible
/// Chat Completions API.
#[cfg(feature = "providers-compat")]
pub struct ZaiConfig {
    /// API key sent as a bearer token.
    pub api_key: String,
    /// API base URL that `/chat/completions` follows, such as
    /// `https://api.z.ai/api/paas/v4`.
    pub base_url: String,
    /// GLM model identifier sent with each request.
    pub model: String,
}

#[cfg(test)]
#[cfg(feature = "providers-compat")]
#[path = "zai_test.rs"]
mod tests;
