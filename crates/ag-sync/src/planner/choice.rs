//! The planner's model as configured: `provider/model`, and the provider
//! specification it selects. The provider is one of the presets `ag-harness`
//! builds from `ag-router`'s; nothing else in Sync fixes a provider.

use std::fmt::{self, Display, Formatter};
use std::str::FromStr;

use ag_harness::catalog::ModelSpec;
use ag_harness::provider::{
    AnthropicConfig, DeepSeekConfig, GeminiConfig, KimiConfig, MiniMaxConfig,
    ModelChoice as Choice, ModelProvider, MuseConfig, OpenAiCompatibleConfig, OpenAiConfig,
    ProviderSpec, QwenConfig, TencentConfig, ZaiConfig,
};
pub use ag_harness::provider::{
    InvalidBaseUrl, InvalidModelChoice, checked_base_url, is_loopback_host,
};

use crate::BoxError;

/// The model the planner runs on. Every provider `ag-router` offers that
/// authenticates with an API key can be chosen: `ChatGPT` signs in with a
/// person's plan through a credential file, which a server has no person
/// to hold.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ModelChoice(Choice);

impl ModelChoice {
    /// Returns the specification of the model for the harness's catalog: the
    /// catalog's own, with its list prices, or, for a model the catalog does
    /// not list, one that declares only tool calls and no prices.
    pub(crate) fn catalog_spec(&self) -> ModelSpec {
        self.0.catalog_spec()
    }

    /// Returns whether the harness's catalog lists the model, so that its
    /// declared capabilities and prices are the catalog's own.
    pub(crate) fn is_cataloged(&self) -> bool {
        self.0.is_cataloged()
    }

    /// Returns whether the provider needs an API key: every provider but
    /// `openai-compatible`, whose local server usually accepts requests
    /// without one.
    pub fn requires_api_key(&self) -> bool {
        self.0.requires_api_key()
    }

    /// Returns the provider's preset for the model, calling
    /// `base_url`, or the provider's own endpoint when there is none, with
    /// `api_key`; an empty key of `openai-compatible` sends no
    /// `Authorization` header.
    ///
    /// # Errors
    ///
    /// Returns an error, which never holds the key, when the provider has
    /// no endpoint of its own and `base_url` is none.
    pub(crate) fn provider_spec(
        &self,
        base_url: Option<&str>,
        api_key: String,
    ) -> Result<ProviderSpec, BoxError> {
        preset(self.0.provider(), self.0.model(), base_url, api_key)
    }
}

/// Returns `provider`'s preset for `model`; see
/// [`ModelChoice::provider_spec`].
fn preset(
    provider: ModelProvider,
    model: &str,
    base_url: Option<&str>,
    api_key: String,
) -> Result<ProviderSpec, BoxError> {
    let base_url = base_url
        .or(provider.default_base_url())
        .ok_or_else(|| {
            format!("{provider} has no endpoint of its own: give the planner a base URL")
        })?
        .to_owned();
    let model = model.to_owned();

    // Each config names the same three fields, in this order.
    macro_rules! config {
        ($config:ident) => {
            $config {
                api_key,
                base_url,
                model,
            }
        };
    }

    Ok(match provider {
        ModelProvider::Anthropic => ProviderSpec::anthropic(config!(AnthropicConfig)),
        ModelProvider::DeepSeek => ProviderSpec::deepseek(config!(DeepSeekConfig)),
        ModelProvider::Gemini => ProviderSpec::gemini(config!(GeminiConfig)),
        ModelProvider::Kimi => ProviderSpec::kimi(config!(KimiConfig)),
        ModelProvider::MiniMax => ProviderSpec::minimax(config!(MiniMaxConfig)),
        ModelProvider::Muse => ProviderSpec::muse(config!(MuseConfig)),
        ModelProvider::OpenAi => ProviderSpec::openai(config!(OpenAiConfig)),
        ModelProvider::OpenAiCompatible => {
            ProviderSpec::openai_compatible(OpenAiCompatibleConfig {
                api_key: Some(api_key).filter(|key| !key.is_empty()),
                base_url,
                model,
            })
        }
        ModelProvider::Qwen => ProviderSpec::qwen(config!(QwenConfig)),
        ModelProvider::Tencent => ProviderSpec::tencent(config!(TencentConfig)),
        ModelProvider::Zai => ProviderSpec::zai(config!(ZaiConfig)),
        // Unreachable for a parsed choice, which never names a provider
        // that signs in.
        _ => return Err(format!("{provider} has no preset").into()),
    })
}

impl Display for ModelChoice {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> fmt::Result {
        self.0.fmt(formatter)
    }
}

impl FromStr for ModelChoice {
    type Err = InvalidModelChoice;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        text.parse().map(Self)
    }
}

#[cfg(test)]
#[path = "choice_test.rs"]
mod tests;
