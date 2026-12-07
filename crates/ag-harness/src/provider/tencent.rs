//! Tencent Hy model identifiers, context profiles, and configuration for
//! Tencent Cloud `TokenHub`'s OpenAI-compatible Chat Completions API.

use crate::model::{HeuristicContextEstimator, ModelProfile};

/// `TokenHub`'s international (Singapore) endpoint, whose USD list prices the
/// catalog records; the Guangzhou site, `https://tokenhub.tencentcloudmaas.com/v1`,
/// has its own API keys.
pub(crate) const DEFAULT_BASE_URL: &str = "https://tokenhub-intl.tencentcloudmaas.com/v1";
pub(crate) const TOKENHUB_API_KEY_ENV: &str = "TOKENHUB_API_KEY";
pub(crate) const TOKENHUB_BASE_URL_ENV: &str = "TOKENHUB_BASE_URL";

/// Tencent Hy4 flash model identifier.
pub const HY4_FLASH: &str = "hy4-flash";

/// Percent by which the unfitted default estimator may under-count Hy
/// tokens. No Hy model has an estimator fitted to benchmark data yet, so
/// this takes the 50% that keeps unknown tokenizers inside their window;
/// calibration from reported usage then narrows the prediction.
const ESTIMATE_UNDER_COUNT_PERCENT: u64 = 50;
/// Documented maximum output of Hy4 flash, 64K tokens.
const MAX_OUTPUT_TOKENS: u64 = 65_536;
/// Hy4 flash: documented 1M window, 960K maximum input, and 64K maximum
/// output, read in binary units since 960K and 64K then add up to exactly
/// the 1M window, weighed by the default estimator until a fit exists.
/// Structured requests state the output schema in the prompt.
const HY4_FLASH_PROFILE: ModelProfile = ModelProfile::new(1_048_576)
    .with_estimate_margin(MAX_OUTPUT_TOKENS, ESTIMATE_UNDER_COUNT_PERCENT)
    .with_estimator(HeuristicContextEstimator::DEFAULT.with_output_schema_in_prompt());

/// Returns the documented context profile of a cataloged Hy model, or
/// `None` for a model this catalog does not list.
pub(crate) fn profile(model: &str) -> Option<ModelProfile> {
    match model {
        HY4_FLASH => Some(HY4_FLASH_PROFILE),
        _ => None,
    }
}

/// Returns the documented output limit of a cataloged Hy model, or `None`
/// for a model this catalog does not list.
pub(crate) fn max_output_tokens(model: &str) -> Option<u64> {
    profile(model).map(|_| MAX_OUTPUT_TOKENS)
}

/// Configuration for a Hy model served through Tencent Cloud `TokenHub`'s
/// OpenAI-compatible Chat Completions API.
#[cfg(feature = "providers-compat")]
pub struct TencentConfig {
    /// `TokenHub` API key sent as a bearer token.
    pub api_key: String,
    /// API base URL that `/chat/completions` follows, such as
    /// `https://tokenhub-intl.tencentcloudmaas.com/v1`.
    pub base_url: String,
    /// Hy model identifier sent with each request.
    pub model: String,
}

#[cfg(test)]
#[cfg(feature = "providers-compat")]
#[path = "tencent_test.rs"]
mod tests;
