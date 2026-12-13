//! The planner's model as configured: `provider/model`, and the provider
//! specification it selects. The provider is one of the presets `ag-harness`
//! builds from `ag-router`'s; nothing else in Sync fixes a provider.

use std::fmt::{self, Display, Formatter};
use std::str::FromStr;

use ag_harness::catalog::{Capabilities, ModelId, ModelSpec};
use ag_harness::provider::{
    AnthropicConfig, DeepSeekConfig, GeminiConfig, KimiConfig, MiniMaxConfig, ModelProvider,
    MuseConfig, OpenAiCompatibleConfig, OpenAiConfig, ProviderSpec, QwenConfig, TencentConfig,
    ZaiConfig,
};

use crate::BoxError;

/// The model the planner runs on. Every provider `ag-router` offers that
/// authenticates with an API key can be chosen: `ChatGPT` signs in with a
/// person's plan through a credential file, which a server has no person
/// to hold.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ModelChoice {
    model: String,
    provider: ModelProvider,
}

impl ModelChoice {
    /// Returns the specification of the model for the harness's catalog: the
    /// catalog's own, with its list prices, or, for a model the catalog does
    /// not list, one that declares only tool calls and no prices.
    pub(crate) fn catalog_spec(&self) -> ModelSpec {
        self.provider.model_spec(&self.model).unwrap_or_else(|| {
            ModelSpec::new(ModelId::cataloged(self.provider, &self.model))
                .with_provider(self.provider)
                .with_capabilities(Capabilities::NONE.with_tool_calls(true))
        })
    }

    /// Returns whether the harness's catalog lists the model, so that its
    /// declared capabilities and prices are the catalog's own.
    pub(crate) fn is_cataloged(&self) -> bool {
        self.provider.model_spec(&self.model).is_some()
    }

    /// Returns whether the provider needs an API key: every provider but
    /// `openai-compatible`, whose local server usually accepts requests
    /// without one.
    pub fn requires_api_key(&self) -> bool {
        self.provider.requires_api_key()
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
        let base_url = base_url
            .or(self.provider.default_base_url())
            .ok_or_else(|| {
                format!(
                    "{} has no endpoint of its own: give the planner a base URL",
                    self.provider
                )
            })?
            .to_owned();
        let model = self.model.clone();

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

        Ok(match self.provider {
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
            _ => return Err(format!("{} has no preset", self.provider).into()),
        })
    }
}

impl Display for ModelChoice {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> fmt::Result {
        write!(formatter, "{}/{}", self.provider, self.model)
    }
}

impl FromStr for ModelChoice {
    type Err = InvalidModelChoice;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        let (provider, model) = text.split_once('/').ok_or(InvalidModelChoice::Malformed)?;
        if model.is_empty() || model.chars().any(char::is_whitespace) {
            return Err(InvalidModelChoice::Malformed);
        }
        let provider = ModelProvider::from_str(provider)
            .ok()
            .filter(|provider| !provider.requires_sign_in())
            .ok_or(InvalidModelChoice::UnknownProvider)?;

        Ok(Self {
            model: model.to_owned(),
            provider,
        })
    }
}

/// A planner model that is not a provider and a model.
#[derive(Debug, Eq, PartialEq)]
pub enum InvalidModelChoice {
    /// It is not `provider/model`, or its model is empty or holds
    /// whitespace.
    Malformed,
    /// Its provider has no preset Sync builds a client from.
    UnknownProvider,
}

impl Display for InvalidModelChoice {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> fmt::Result {
        formatter.write_str(match self {
            Self::Malformed => "expected provider/model, such as `openai/example-model`",
            Self::UnknownProvider => {
                "the provider must be anthropic, deepseek, gemini, kimi, minimax, muse, openai, \
                 openai-compatible, qwen, tencent, or zai"
            }
        })
    }
}

impl std::error::Error for InvalidModelChoice {}

#[cfg(test)]
#[path = "choice_test.rs"]
mod tests;
