//! `ChatGPT` plan provider: model identifiers, context profiles, and sign-in
//! credential file lookup.

#[cfg(feature = "providers-openai")]
use std::env;
#[cfg(feature = "providers-openai")]
use std::path::{Path, PathBuf};

#[cfg(feature = "providers-openai")]
use ag_router::chatgpt::ChatGptCredentials;
use thiserror::Error;

use crate::model::{HeuristicContextEstimator, ModelProfile};

pub(crate) const DEFAULT_BASE_URL: &str = "https://api.openai.com/v1";
/// Environment variable naming the `ChatGPT` credential file when the host
/// does not pass one.
pub const CHATGPT_AUTH_FILE_ENV: &str = "CHATGPT_AUTH_FILE";
pub(crate) const CHATGPT_BASE_URL_ENV: &str = "CHATGPT_BASE_URL";
/// Environment variable naming the data directory Agentty and `ag-harness`
/// share, `~/.agentty` by default.
#[cfg(feature = "providers-openai")]
const AGENTTY_ROOT_ENV: &str = "AGENTTY_ROOT";

/// GPT-6.2 Sol on a `ChatGPT` plan.
pub const CHATGPT_GPT_6_2_SOL: &str = "gpt-6.2-sol";
/// GPT-6.2 Astra on a `ChatGPT` plan.
pub const CHATGPT_GPT_6_2_ASTRA: &str = "gpt-6.2-astra";
/// GPT-6.1 Sol on a `ChatGPT` plan.
pub const CHATGPT_GPT_6_1_SOL: &str = "gpt-6.1-sol";
/// GPT-6.1 Terra on a `ChatGPT` plan.
pub const CHATGPT_GPT_6_1_TERRA: &str = "gpt-6.1-terra";
/// GPT-6 Astra on a `ChatGPT` plan.
pub const CHATGPT_GPT_6_ASTRA: &str = "gpt-6-astra";
/// GPT-6 Sol on a `ChatGPT` plan.
pub const CHATGPT_GPT_6_SOL: &str = "gpt-6-sol";
/// GPT-6 Luna on a `ChatGPT` plan, the fastest model for small tasks.
pub const CHATGPT_GPT_6_LUNA: &str = "gpt-6-luna";
/// GPT-5.6 Sol on a `ChatGPT` plan.
pub const CHATGPT_GPT_5_6_SOL: &str = "gpt-5.6-sol";
/// GPT-5.6 Terra on a `ChatGPT` plan.
pub const CHATGPT_GPT_5_6_TERRA: &str = "gpt-5.6-terra";
/// GPT-5.6 Luna on a `ChatGPT` plan.
pub const CHATGPT_GPT_5_6_LUNA: &str = "gpt-5.6-luna";

/// Percent by which the default estimator may under-count `OpenAI` tokens.
const ESTIMATE_UNDER_COUNT_PERCENT: u64 = 50;
/// Output limit of every cataloged model.
const MAX_OUTPUT_TOKENS: u64 = 128_000;
/// The Responses API renders the `json_schema` text format into the prompt.
const ESTIMATOR: HeuristicContextEstimator =
    HeuristicContextEstimator::DEFAULT.with_output_schema_in_prompt();
/// GPT-6.2 Sol and GPT-6.1 models: 500,000-token window, as the plan's
/// model list reports.
const GPT_6_1_PROFILE: ModelProfile = ModelProfile::new(500_000)
    .with_estimate_margin(MAX_OUTPUT_TOKENS, ESTIMATE_UNDER_COUNT_PERCENT)
    .with_estimator(ESTIMATOR);
/// Other plan models: 272,000-token window, as the plan's model list reports.
const PLAN_PROFILE: ModelProfile = ModelProfile::new(272_000)
    .with_estimate_margin(MAX_OUTPUT_TOKENS, ESTIMATE_UNDER_COUNT_PERCENT)
    .with_estimator(ESTIMATOR);

/// Configuration for an `OpenAI` model billed to a `ChatGPT` plan.
#[cfg(feature = "providers-openai")]
pub struct ChatGptConfig {
    /// Credential file of the sign-in, such as the one
    /// [`super::ChatGptSignIn`] writes.
    pub auth_file: PathBuf,
    /// API base URL ending in the version path, such as
    /// `https://api.openai.com/v1`.
    pub base_url: String,
    /// Model identifier sent with each request.
    pub model: String,
}

/// Credential file location could not be determined.
#[derive(Debug, Error)]
#[error("set CHATGPT_AUTH_FILE or pass the ChatGPT credential file to locate the sign-in")]
pub struct AuthFileUnavailable;

/// `ChatGPT` credential file relative to a host's data directory.
pub const CHATGPT_CREDENTIAL_FILE: &str = "auth/chatgpt.json";

/// Returns the `ChatGPT` credential file `CHATGPT_AUTH_FILE` names, the
/// fallback when the host passes no file.
///
/// # Errors
///
/// Returns [`AuthFileUnavailable`] when the variable is unset, blank, or
/// not valid Unicode.
#[cfg(feature = "providers-openai")]
pub(crate) fn auth_file(
    mut environment: impl FnMut(&str) -> Result<String, env::VarError>,
) -> Result<PathBuf, AuthFileUnavailable> {
    environment(CHATGPT_AUTH_FILE_ENV)
        .ok()
        .filter(|path| !path.trim().is_empty())
        .map(PathBuf::from)
        .ok_or(AuthFileUnavailable)
}

/// Returns the `ChatGPT` credential file of a host whose data directory is
/// `data_dir`: the file `CHATGPT_AUTH_FILE` names when it is set and not
/// blank, else [`CHATGPT_CREDENTIAL_FILE`] under `data_dir`, or `None` when
/// neither is available.
///
/// Apart from the data directory [`agentty_data_dir`] resolves for hosts that
/// share Agentty's, the harness keeps no default data directory; a host with
/// its own resolves it and passes the result to
/// [`super::ModelConfiguration::auth_file`] and
/// [`super::ChatGptSignIn::new`].
#[cfg(feature = "providers-openai")]
pub fn auth_file_in(
    mut environment: impl FnMut(&str) -> Result<String, env::VarError>,
    data_dir: Option<&Path>,
) -> Option<PathBuf> {
    auth_file(&mut environment)
        .ok()
        .or_else(|| data_dir.map(|data_dir| data_dir.join(CHATGPT_CREDENTIAL_FILE)))
}

/// Returns the data directory Agentty and `ag-harness` share: the
/// `AGENTTY_ROOT` directory, else `.agentty` under `HOME`, or `None` when
/// neither variable is set. Like `agentty`, a variable is used as given
/// unless it is empty.
#[cfg(feature = "providers-openai")]
pub fn agentty_data_dir(
    mut environment: impl FnMut(&str) -> Result<String, env::VarError>,
) -> Option<PathBuf> {
    let mut set = |name: &str| {
        environment(name)
            .ok()
            .filter(|value| !value.is_empty())
            .map(PathBuf::from)
    };

    set(AGENTTY_ROOT_ENV).or_else(|| set("HOME").map(|home| home.join(".agentty")))
}

/// Returns the `ChatGPT` credential file Agentty and `ag-harness login
/// chatgpt` share, so a sign-in made by one serves the other: the file
/// `CHATGPT_AUTH_FILE` names, else [`CHATGPT_CREDENTIAL_FILE`] under
/// [`agentty_data_dir`], or `None` when none of those variables is set.
#[cfg(feature = "providers-openai")]
pub fn shared_auth_file(
    mut environment: impl FnMut(&str) -> Result<String, env::VarError>,
) -> Option<PathBuf> {
    let data_dir = agentty_data_dir(&mut environment);

    auth_file_in(environment, data_dir.as_deref())
}

/// Returns whether `auth_file` holds a sign-in that can still serve
/// requests: it exists, is readable, and `OpenAI` has not rejected it.
#[cfg(feature = "providers-openai")]
pub fn is_signed_in(auth_file: &Path) -> bool {
    ChatGptCredentials::load(auth_file).is_ok_and(|credentials| credentials.is_signed_in())
}

/// Returns the context profile of a cataloged plan model, or `None` for a
/// model this catalog does not list.
pub(crate) fn profile(model: &str) -> Option<ModelProfile> {
    match model {
        CHATGPT_GPT_6_2_SOL | CHATGPT_GPT_6_1_SOL | CHATGPT_GPT_6_1_TERRA => Some(GPT_6_1_PROFILE),
        CHATGPT_GPT_6_2_ASTRA
        | CHATGPT_GPT_6_ASTRA
        | CHATGPT_GPT_6_SOL
        | CHATGPT_GPT_6_LUNA
        | CHATGPT_GPT_5_6_SOL
        | CHATGPT_GPT_5_6_TERRA
        | CHATGPT_GPT_5_6_LUNA => Some(PLAN_PROFILE),
        _ => None,
    }
}

/// Returns the output limit of a cataloged plan model, or `None` for a
/// model this catalog does not list.
pub(crate) fn max_output_tokens(model: &str) -> Option<u64> {
    profile(model).map(|_| MAX_OUTPUT_TOKENS)
}

#[cfg(test)]
#[cfg(feature = "providers-openai")]
#[path = "chatgpt_test.rs"]
mod tests;
