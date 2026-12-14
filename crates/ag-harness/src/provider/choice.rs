//! The model a host configures as `provider/model` text, shared by the hosts
//! that read it from a setting.
//!
//! The provider is one of the presets that take an API key; a provider that
//! signs a person in, such as `ChatGPT`, is refused, since a server or a
//! pipeline has no person to hold its credentials.

use std::fmt::{self, Display, Formatter};
use std::str::FromStr;

use crate::catalog::{Capabilities, ModelId, ModelSpec};
use crate::provider::ModelProvider;

/// A model of a provider that takes an API key, as `provider/model`.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ModelChoice {
    model: String,
    provider: ModelProvider,
}

impl ModelChoice {
    /// Returns the provider.
    pub fn provider(&self) -> ModelProvider {
        self.provider
    }

    /// Returns the model's name as the provider knows it.
    pub fn model(&self) -> &str {
        &self.model
    }

    /// Returns whether the provider needs an API key: every provider but
    /// `openai-compatible`, whose local server usually takes requests
    /// without one.
    pub fn requires_api_key(&self) -> bool {
        self.provider.requires_api_key()
    }

    /// Returns whether the provider has an endpoint of its own, so a base
    /// URL is optional. `qwen` has none.
    pub fn has_default_base_url(&self) -> bool {
        self.provider.default_base_url().is_some()
    }

    /// Returns whether the catalog lists the model, so that its declared
    /// capabilities and prices are the catalog's own.
    pub fn is_cataloged(&self) -> bool {
        self.provider.model_spec(&self.model).is_some()
    }

    /// Returns the specification of the model for the catalog: the
    /// catalog's own, with its list prices, or, for a model the catalog
    /// does not list, one that declares only tool calls and no prices.
    pub fn catalog_spec(&self) -> ModelSpec {
        self.provider.model_spec(&self.model).unwrap_or_else(|| {
            ModelSpec::new(ModelId::cataloged(self.provider, &self.model))
                .with_provider(self.provider)
                .with_capabilities(Capabilities::NONE.with_tool_calls(true))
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

/// A model choice that is not a provider and a model.
#[derive(Debug, Eq, PartialEq, thiserror::Error)]
pub enum InvalidModelChoice {
    /// It is not `provider/model`, or its model is empty or holds
    /// whitespace.
    #[error("expected provider/model, such as `openai/example-model`")]
    Malformed,
    /// Its provider is unknown or signs a person in.
    #[error(
        "the provider must be anthropic, deepseek, gemini, kimi, minimax, muse, openai, \
         openai-compatible, qwen, tencent, or zai"
    )]
    UnknownProvider,
}

#[cfg(test)]
#[path = "choice_test.rs"]
mod tests;
