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

pub(crate) use ag_harness::provider::is_direct_url;
pub use ag_harness::provider::{InvalidBaseUrl, InvalidModelChoice, checked_base_url};
use ag_harness::provider::{ModelChoice as Choice, ModelConfiguration};

use crate::BoxError;
use crate::agent::ReviewAgent;

/// A model of a provider that takes an API key, as `provider/model`.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ModelChoice(Choice);

impl ModelChoice {
    /// Returns whether the provider needs an API key: every provider but
    /// `openai-compatible`, whose local server usually takes requests
    /// without one.
    pub fn requires_api_key(&self) -> bool {
        self.0.requires_api_key()
    }

    /// Returns whether the provider has an endpoint of its own, so a base
    /// URL is optional. `qwen` has none.
    pub fn has_default_base_url(&self) -> bool {
        self.0.has_default_base_url()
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
        let provider = self.0.provider();
        let mut configuration = ModelConfiguration::new(provider, self.0.model());
        if let Some(base_url) = base_url {
            configuration = configuration.base_url(base_url);
        }
        let key_variable = provider.api_key_environment();
        // The lookup answers only the key: every other setting of the
        // provider keeps its default, whatever this process's environment
        // holds.
        let client = configuration.client_from_environment(|name| match api_key {
            Some(api_key) if name == key_variable => Ok(api_key.to_owned()),
            _ => Err(VarError::NotPresent),
        })?;

        ReviewAgent::new(self.0.catalog_spec(), client, None)
    }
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
#[path = "model_test.rs"]
mod tests;
