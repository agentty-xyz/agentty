//! Configuration, context profiles, and local server lookup for any server
//! implementing the OpenAI-compatible Chat Completions API.

use std::env;

use ag_router::{LocalServer, RunningModel, checked_base_url};

use super::catalog::ModelConfigurationError;
use crate::model::{HeuristicContextEstimator, ModelMetadataError, ModelProfile};

pub(crate) const DEFAULT_BASE_URL: &str = "http://127.0.0.1:11434/v1";
pub(crate) const OPENAI_COMPATIBLE_API_KEY_ENV: &str = "OPENAI_COMPATIBLE_API_KEY";
pub(crate) const OPENAI_COMPATIBLE_BASE_URL_ENV: &str = "OPENAI_COMPATIBLE_BASE_URL";
/// Environment variable declaring the served model's context window in
/// tokens.
pub const OPENAI_COMPATIBLE_CONTEXT_WINDOW_ENV: &str = "OPENAI_COMPATIBLE_CONTEXT_WINDOW";
/// Environment variable declaring the tokens reserved for one response.
pub const OPENAI_COMPATIBLE_MAX_OUTPUT_TOKENS_ENV: &str = "OPENAI_COMPATIBLE_MAX_OUTPUT_TOKENS";
/// Environment variable deciding whether the cost the endpoint reports with
/// its usage is read, as US dollars: `1` or `true` (the default) reads it,
/// and `0` or `false` ignores it, for an endpoint that reports credits or
/// another currency.
pub const OPENAI_COMPATIBLE_REPORTED_COST_ENV: &str = "OPENAI_COMPATIBLE_REPORTED_COST";

/// Context window assumed when none is declared and the server reports
/// none: 32,768 tokens. Such a server must run the model with at least this
/// window; Ollama, for one, loads models with a 4,096-token default and
/// silently truncates longer input.
pub const DEFAULT_CONTEXT_WINDOW_TOKENS: u64 = 32_768;
/// Response reservation assumed when none is declared.
pub const DEFAULT_MAX_OUTPUT_TOKENS: u64 = 8_192;
/// Largest context window taken from a server's report: 2,097,152 tokens,
/// above every window served today, so a malformed report cannot size
/// requests without bound. A declared window is not limited.
pub const MAX_REPORTED_CONTEXT_WINDOW_TOKENS: u64 = 2_097_152;
/// Percent by which the unfitted default estimator may under-count the
/// tokens of an unknown tokenizer. The fitted hosted models under-count by at
/// most 18% under their own estimators, and the default estimator ran up to
/// 46% under on dense content, so 50% keeps unknown models inside the window.
const ESTIMATE_UNDER_COUNT_PERCENT: u64 = 50;

/// Configuration for any server implementing the `OpenAI` Chat Completions
/// API, such as Ollama, llama.cpp, LM Studio, or vLLM.
#[cfg(feature = "providers-compat")]
pub struct OpenAiCompatibleConfig {
    /// Optional API key sent as a bearer token; local servers usually need
    /// none.
    pub api_key: Option<String>,
    /// API base URL ending in the OpenAI-compatible version path, such as
    /// Ollama's `http://127.0.0.1:11434/v1`.
    pub base_url: String,
    /// Model identifier the server serves, such as `qwen3:latest`.
    pub model: String,
}

/// Returns the declared profile of an OpenAI-compatible model from
/// [`OPENAI_COMPATIBLE_CONTEXT_WINDOW_ENV`] and
/// [`OPENAI_COMPATIBLE_MAX_OUTPUT_TOKENS_ENV`], defaulting to
/// [`DEFAULT_CONTEXT_WINDOW_TOKENS`] and [`DEFAULT_MAX_OUTPUT_TOKENS`].
///
/// Unknown models have no fitted estimator, so requests are weighed by
/// [`HeuristicContextEstimator::DEFAULT`], counting the output schema the
/// provider states in the prompt, under a 50% estimate margin.
pub(crate) fn profile_from_environment(
    environment: impl FnMut(&str) -> Result<String, env::VarError>,
) -> Result<ModelProfile, ModelConfigurationError> {
    profile(environment, None)
}

/// Returns the profile of an OpenAI-compatible model the server reports
/// `running` for.
///
/// A window the server enforces caps a larger declared one, so requests
/// never exceed what the server keeps. A window the models API only states
/// the model supports applies only without a declared one, up to
/// [`MAX_REPORTED_CONTEXT_WINDOW_TOKENS`]. Without a declared reservation, a
/// quarter of the window, at most [`DEFAULT_MAX_OUTPUT_TOKENS`] and the
/// largest response the server reports, is reserved for the response.
pub(crate) fn running_profile(
    environment: impl FnMut(&str) -> Result<String, env::VarError>,
    running: RunningModel,
) -> Result<ModelProfile, ModelConfigurationError> {
    profile(environment, Some(running))
}

/// Builds the profile from declared counts and what the server reports.
fn profile(
    mut environment: impl FnMut(&str) -> Result<String, env::VarError>,
    running: Option<RunningModel>,
) -> Result<ModelProfile, ModelConfigurationError> {
    let declared_context_window =
        token_count(&mut environment, OPENAI_COMPATIBLE_CONTEXT_WINDOW_ENV)?;
    let context_window = match (declared_context_window, running) {
        (Some(declared), Some(running)) if running.is_loaded => {
            declared.min(running.context_window)
        }
        (Some(declared), _) => declared,
        (None, Some(running)) => running
            .context_window
            .min(MAX_REPORTED_CONTEXT_WINDOW_TOKENS),
        (None, None) => DEFAULT_CONTEXT_WINDOW_TOKENS,
    };
    let reported_max_output_tokens = running
        .and_then(|running| running.max_output_tokens)
        .filter(|limit| *limit > 0)
        .unwrap_or(DEFAULT_MAX_OUTPUT_TOKENS);
    let max_output_tokens = token_count(&mut environment, OPENAI_COMPATIBLE_MAX_OUTPUT_TOKENS_ENV)?
        .unwrap_or_else(|| {
            DEFAULT_MAX_OUTPUT_TOKENS
                .min(context_window / 4)
                .min(reported_max_output_tokens)
        });
    if max_output_tokens >= context_window {
        return Err(ModelConfigurationError::OutputExceedsContextWindow {
            context_window,
            max_output_tokens,
        });
    }

    Ok(ModelProfile::new(context_window)
        .with_estimate_margin(max_output_tokens, ESTIMATE_UNDER_COUNT_PERCENT)
        .with_estimator(HeuristicContextEstimator::DEFAULT.with_output_schema_in_prompt()))
}

/// Reads a positive token count from `name`, or `None` when it is unset or
/// blank.
fn token_count(
    environment: &mut impl FnMut(&str) -> Result<String, env::VarError>,
    name: &'static str,
) -> Result<Option<u64>, ModelConfigurationError> {
    let value = match environment(name) {
        Ok(value) if value.trim().is_empty() => return Ok(None),
        Ok(value) => value,
        Err(env::VarError::NotPresent) => return Ok(None),
        Err(source) => return Err(ModelConfigurationError::Environment { name, source }),
    };

    value
        .trim()
        .parse::<u64>()
        .ok()
        .filter(|count| *count > 0)
        .map(Some)
        .ok_or(ModelConfigurationError::InvalidTokenCount { name, value })
}

/// Returns whether the cost an OpenAI-compatible endpoint reports is read,
/// from [`OPENAI_COMPATIBLE_REPORTED_COST_ENV`]: `true` when it is unset or
/// blank.
pub(crate) fn reported_cost(
    mut environment: impl FnMut(&str) -> Result<String, env::VarError>,
) -> Result<bool, ModelConfigurationError> {
    let name = OPENAI_COMPATIBLE_REPORTED_COST_ENV;
    let value = match environment(name) {
        Ok(value) => value,
        Err(env::VarError::NotPresent) => return Ok(true),
        Err(source) => return Err(ModelConfigurationError::Environment { name, source }),
    };

    match value.trim() {
        "" | "1" | "true" => Ok(true),
        "0" | "false" => Ok(false),
        _ => Err(ModelConfigurationError::InvalidSwitch { name, value }),
    }
}

/// Returns a client for the OpenAI-compatible server at
/// [`OPENAI_COMPATIBLE_BASE_URL_ENV`], defaulting to Ollama's local
/// endpoint, with the optional [`OPENAI_COMPATIBLE_API_KEY_ENV`] key.
pub(crate) fn local_server(
    mut environment: impl FnMut(&str) -> Result<String, env::VarError>,
) -> Result<LocalServer, ModelConfigurationError> {
    let base_url = match environment(OPENAI_COMPATIBLE_BASE_URL_ENV) {
        Ok(base_url) if !base_url.trim().is_empty() => base_url.trim().to_string(),
        Ok(_) | Err(env::VarError::NotPresent) => DEFAULT_BASE_URL.to_string(),
        Err(env::VarError::NotUnicode(_)) => {
            return Err(ModelConfigurationError::base_url_not_unicode(
                OPENAI_COMPATIBLE_BASE_URL_ENV,
            ));
        }
    };

    let api_key = environment(OPENAI_COMPATIBLE_API_KEY_ENV)
        .ok()
        .filter(|api_key| !api_key.trim().is_empty());
    checked_base_url(&base_url, api_key.is_some()).map_err(|reason| {
        ModelConfigurationError::InvalidBaseUrl {
            name: OPENAI_COMPATIBLE_BASE_URL_ENV,
            reason,
        }
    })?;

    LocalServer::new(base_url, api_key)
        .map_err(|error| ModelMetadataError::http_client(&error).into())
}

#[cfg(test)]
#[cfg(feature = "providers-compat")]
#[path = "openai_compatible_test.rs"]
mod tests;
