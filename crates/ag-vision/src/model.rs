//! The model a review runs on, chosen as `provider/model` text, and the
//! [`ReviewAgent`] built from it with the key and base URL the program
//! passes.
//!
//! The provider is one of the `ag-harness` presets that take an API key; a
//! provider that signs a person in, such as `ChatGPT`, is refused. The crate
//! still reads no environment: the program passes the key and the base URL,
//! and the client is built through an injected lookup that answers only the
//! provider's key.

use std::env::VarError;
use std::fmt::{self, Display, Formatter};
use std::str::FromStr;

use ag_harness::catalog::{Capabilities, ModelId, ModelSpec};
use ag_harness::provider::{ModelConfiguration, ModelProvider};

use crate::BoxError;
use crate::agent::ReviewAgent;

/// A model of a provider that takes an API key, as `provider/model`.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ModelChoice {
    model: String,
    provider: ModelProvider,
}

impl ModelChoice {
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

    /// Returns the agent that calls the model at `base_url`, or at the
    /// provider's own endpoint when there is none, with `api_key`.
    ///
    /// # Errors
    ///
    /// Returns an error, which never holds the key, when the provider needs
    /// a key and `api_key` is none, has no endpoint of its own and
    /// `base_url` is none, or the client or catalog cannot be built.
    pub fn agent(
        &self,
        api_key: Option<&str>,
        base_url: Option<&str>,
    ) -> Result<ReviewAgent, BoxError> {
        let mut configuration = ModelConfiguration::new(self.provider, self.model.clone());
        if let Some(base_url) = base_url {
            configuration = configuration.base_url(base_url);
        }
        let key_variable = self.provider.api_key_environment();
        // The lookup answers only the key: every other setting of the
        // provider keeps its default, whatever this process's environment
        // holds.
        let client = configuration.client_from_environment(|name| match api_key {
            Some(api_key) if name == key_variable => Ok(api_key.to_owned()),
            _ => Err(VarError::NotPresent),
        })?;

        ReviewAgent::new(self.catalog_spec(), client, None)
    }

    /// Returns the catalog's specification of the model, with its list
    /// prices, or, for a model the catalog does not list, one that declares
    /// only tool calls and no prices.
    fn catalog_spec(&self) -> ModelSpec {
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
#[path = "model_test.rs"]
mod tests;
