//! Built-in model provider catalog: known models, capabilities, list
//! prices, cost tiers, profiles, and client configuration from the
//! environment.

use std::path::PathBuf;
use std::str::FromStr;
use std::{env, fmt};

use ag_router::chatgpt::ChatGptAuthError;
#[cfg(feature = "providers-openai")]
use ag_router::chatgpt::ChatGptCredentials;
use ag_router::{InvalidBaseUrl, LocalServer, RunningModel, checked_base_url};
use thiserror::Error;

use super::{
    anthropic, chatgpt, deepseek, gemini, kimi, minimax, muse, openai, openai_compatible, qwen,
    tencent, zai,
};
use crate::catalog::{Capabilities, CostTier, ModelId, ModelSpec, Pricing, PricingSource};
use crate::model::{ModelClient, ModelMetadataError, ModelProfile};
use crate::telemetry;

/// Environment variable naming the directory a client built by
/// [`ModelConfiguration::client_from_environment`] records its provider
/// exchanges to (see [`ModelClient::with_exchange_recording`]). It must be
/// an absolute path: unset, blank, or relative records nothing. The
/// directory holds prompts, repository content, and model output.
pub const EXCHANGE_DIRECTORY_ENV: &str = "AG_HARNESS_EXCHANGE_DIR";

/// Provider supported by the built-in model client catalog.
///
/// New providers join without a breaking release, so a `match` outside
/// this crate needs a wildcard arm.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[non_exhaustive]
pub enum ModelProvider {
    /// Anthropic's Messages API, serving Claude models billed to an API
    /// key.
    Anthropic,
    /// `OpenAI`'s Responses API billed to the user's `ChatGPT` plan through
    /// "Sign in with `ChatGPT`" instead of API credits.
    ChatGpt,
    /// `DeepSeek`'s Chat Completions API.
    DeepSeek,
    /// The Gemini API's OpenAI-compatible Chat Completions endpoint for
    /// Google Gemini models, billed to a Google AI Studio key. A model named
    /// as a gateway such as `OpenRouter` names it, `google/` before the
    /// native id, has the native id's catalog entry, limits, and reasoning.
    Gemini,
    /// Moonshot AI's Kimi API.
    Kimi,
    /// `MiniMax`'s Anthropic-compatible Messages API.
    MiniMax,
    /// Meta's Model API for Muse models.
    Muse,
    /// `OpenAI`'s Responses API, serving the GPT models Codex runs.
    OpenAi,
    /// Any server implementing the `OpenAI` Chat Completions API, such as
    /// Ollama, llama.cpp, LM Studio, or vLLM, serving a host-named model.
    OpenAiCompatible,
    /// Alibaba Cloud Model Studio's Qwen API.
    Qwen,
    /// Tencent Cloud `TokenHub`'s Chat Completions API for Tencent Hy models.
    Tencent,
    /// Z.ai's Chat Completions API for GLM models.
    Zai,
}

impl ModelProvider {
    const ALL: [Self; 12] = [
        Self::Muse,
        Self::Kimi,
        Self::Qwen,
        Self::DeepSeek,
        Self::Zai,
        Self::MiniMax,
        Self::Tencent,
        Self::Gemini,
        Self::OpenAi,
        Self::ChatGpt,
        Self::Anthropic,
        Self::OpenAiCompatible,
    ];

    /// Returns every built-in provider in display order.
    pub fn all() -> &'static [Self] {
        &Self::ALL
    }

    /// Returns the stable identifier for this provider.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Anthropic => "anthropic",
            Self::ChatGpt => "chatgpt",
            Self::DeepSeek => "deepseek",
            Self::Gemini => "gemini",
            Self::Kimi => "kimi",
            Self::MiniMax => "minimax",
            Self::Muse => "muse",
            Self::OpenAi => "openai",
            Self::OpenAiCompatible => "openai-compatible",
            Self::Qwen => "qwen",
            Self::Tencent => "tencent",
            Self::Zai => "zai",
        }
    }

    /// Returns the provider whose models the harness records under the
    /// provider name `stored_name`, such as `moonshot_ai` for [`Self::Kimi`]
    /// or `openai_chatgpt` for [`Self::ChatGpt`], or `None` for a name the
    /// harness does not write. This is how a host resumes a session from the
    /// provider name its store recorded.
    ///
    /// A provider that [`Self::is_enabled`] reports as disabled in this
    /// build is not recognized.
    pub fn from_stored_name(stored_name: &str) -> Option<Self> {
        match stored_name {
            #[cfg(feature = "providers-anthropic")]
            telemetry::PROVIDER_ANTHROPIC => Some(Self::Anthropic),
            #[cfg(feature = "providers-anthropic")]
            telemetry::PROVIDER_MINIMAX => Some(Self::MiniMax),
            #[cfg(feature = "providers-compat")]
            telemetry::PROVIDER_DEEPSEEK => Some(Self::DeepSeek),
            #[cfg(feature = "providers-compat")]
            telemetry::PROVIDER_GEMINI => Some(Self::Gemini),
            #[cfg(feature = "providers-compat")]
            telemetry::PROVIDER_MOONSHOT_AI => Some(Self::Kimi),
            #[cfg(feature = "providers-compat")]
            telemetry::PROVIDER_META => Some(Self::Muse),
            #[cfg(feature = "providers-compat")]
            telemetry::PROVIDER_ALIBABA_CLOUD => Some(Self::Qwen),
            #[cfg(feature = "providers-compat")]
            telemetry::PROVIDER_TENCENT => Some(Self::Tencent),
            #[cfg(feature = "providers-compat")]
            telemetry::PROVIDER_ZAI => Some(Self::Zai),
            #[cfg(feature = "providers-compat")]
            telemetry::PROVIDER_OPENAI_COMPATIBLE => Some(Self::OpenAiCompatible),
            #[cfg(feature = "providers-openai")]
            telemetry::PROVIDER_OPENAI => Some(Self::OpenAi),
            #[cfg(feature = "providers-openai")]
            telemetry::PROVIDER_OPENAI_CHATGPT => Some(Self::ChatGpt),
            _ => None,
        }
    }

    /// Returns representative model identifiers known to this provider, or
    /// none for [`Self::OpenAiCompatible`], whose server names its models.
    pub const fn known_models(self) -> &'static [&'static str] {
        match self {
            Self::Anthropic => &[
                anthropic::CLAUDE_FABLE_5_2,
                anthropic::CLAUDE_OPUS_5_5,
                anthropic::CLAUDE_SONNET_5_5,
                anthropic::CLAUDE_HAIKU_5_5,
            ],
            Self::ChatGpt => &[
                chatgpt::CHATGPT_GPT_6_2_SOL,
                chatgpt::CHATGPT_GPT_6_2_ASTRA,
                chatgpt::CHATGPT_GPT_6_1_SOL,
                chatgpt::CHATGPT_GPT_6_1_TERRA,
                chatgpt::CHATGPT_GPT_6_ASTRA,
                chatgpt::CHATGPT_GPT_6_SOL,
                chatgpt::CHATGPT_GPT_6_LUNA,
            ],
            Self::DeepSeek => &[deepseek::DEEPSEEK_V4_PRO, deepseek::DEEPSEEK_FLASH],
            Self::Kimi => &[kimi::KIMI_K3_1_PRO, kimi::KIMI_K3],
            Self::MiniMax => &[minimax::MINIMAX_M3_1_FLASH],
            Self::Muse => &[muse::MUSE_SPARK_1_3, muse::MUSE_SPARK_1_3_CONTRIBUTOR],
            Self::OpenAi => &[
                openai::GPT_6_2_SOL,
                openai::GPT_6_2_ASTRA,
                openai::GPT_6_1_SOL,
                openai::GPT_6_ASTRA,
                openai::GPT_6_LUNA,
                openai::GPT_5_3_CODEX,
            ],
            Self::OpenAiCompatible => &[],
            Self::Qwen => &[
                qwen::QWEN3_8_MAX,
                qwen::QWEN_PLUS,
                qwen::QWEN3_8_FLASH,
                qwen::QWEN3_7_FLASH,
            ],
            Self::Gemini => &[gemini::GEMINI_4_CARBON, gemini::GEMINI_4_NEON],
            Self::Tencent => &[tencent::HY4_FLASH],
            Self::Zai => &[zai::GLM_5_3, zai::GLM_5_3_FLASH],
        }
    }

    /// Returns the endpoint-independent price class of `model`: every
    /// cataloged [`Self::ChatGpt`] model is [`CostTier::Plan`], and other
    /// cataloged models take the class of their [`Self::pricing`] through
    /// [`Pricing::cost_tier`].
    ///
    /// `None` means either a model this catalog does not list or a
    /// [`Self::OpenAiCompatible`] model, whose price depends on where the
    /// server runs. A caller that classifies OpenAI-compatible models uses
    /// [`Self::cost_tier_at`], the only method that can; `None` here does
    /// not mean no provider serves the model.
    pub fn cost_tier(self, model: &str) -> Option<CostTier> {
        match self {
            Self::OpenAiCompatible => None,
            Self::ChatGpt => self
                .known_models()
                .contains(&model)
                .then_some(CostTier::Plan),
            Self::Anthropic
            | Self::DeepSeek
            | Self::Gemini
            | Self::Kimi
            | Self::MiniMax
            | Self::Muse
            | Self::OpenAi
            | Self::Qwen
            | Self::Tencent
            | Self::Zai => self.pricing(model).map(Pricing::cost_tier),
        }
    }

    /// Returns the price class of `model` served from `base_url`.
    ///
    /// An [`Self::OpenAiCompatible`] server is [`CostTier::Local`] only when
    /// `base_url`, the endpoint its requests use, parses as a URL whose host
    /// is one of:
    ///
    /// - `localhost` or a name under `.localhost`, `.local` (mDNS), or
    ///   `.internal` (such as `host.docker.internal`), with or without a
    ///   trailing dot, or a single-label name such as a Compose service
    ///   (`ollama`), which public DNS does not serve;
    /// - an IPv4 loopback, unspecified, RFC 1918 private, link-local, or shared
    ///   (`100.64.0.0/10`, as Tailscale uses) address;
    /// - an IPv6 loopback, unspecified, unique-local, or link-local address, or
    ///   an IPv4-mapped address (`::ffff:a.b.c.d`) of a local IPv4 one.
    ///
    /// Any other host, such as a hosted gateway, and an unparsable URL are
    /// `None`, so the host declares the price instead of the catalog calling
    /// a server free; this is a heuristic, and a host that knows better
    /// classifies the server itself. Other providers bill the same at any
    /// endpoint and return [`Self::cost_tier`].
    pub fn cost_tier_at(self, model: &str, base_url: &str) -> Option<CostTier> {
        match self {
            Self::OpenAiCompatible => is_local_endpoint(base_url).then_some(CostTier::Local),
            Self::Anthropic
            | Self::ChatGpt
            | Self::DeepSeek
            | Self::Gemini
            | Self::Kimi
            | Self::MiniMax
            | Self::Muse
            | Self::OpenAi
            | Self::Qwen
            | Self::Tencent
            | Self::Zai => self.cost_tier(model),
        }
    }

    /// Returns the built-in list prices of `model`, or `None` for a model
    /// this catalog does not list or that is not billed per token, such as
    /// a [`Self::ChatGpt`] plan model or an [`Self::OpenAiCompatible`]
    /// server's model.
    pub fn pricing(self, model: &str) -> Option<Pricing> {
        self.cataloged(model)?.pricing
    }

    /// Returns what `model` can do, or `None` for a model this catalog does
    /// not list. An [`Self::OpenAiCompatible`] server's model is assumed to
    /// make tool calls and nothing more; the host declares other
    /// capabilities itself.
    pub fn capabilities(self, model: &str) -> Option<Capabilities> {
        let tools_only = Capabilities::NONE.with_tool_calls(true);
        if self == Self::OpenAiCompatible {
            return Some(tools_only);
        }
        let cataloged = self.cataloged(model)?;

        Some(
            tools_only
                .with_image_input(cataloged.supports.image_input())
                .with_reasoning(cataloged.supports.reasoning())
                .with_structured_output(matches!(
                    self,
                    Self::Anthropic | Self::ChatGpt | Self::Muse | Self::OpenAi
                )),
        )
    }

    /// Returns the catalog specification of a known `model` under its
    /// [`ModelId::cataloged`] key, with its capabilities, prices, and the
    /// profile and output limit this catalog declares, or `None` for a
    /// model this catalog does not list.
    pub fn model_spec(self, model: &str) -> Option<ModelSpec> {
        let capabilities = self.capabilities(model)?;
        let cataloged = self.cataloged(model)?;
        let (profile, max_output) = self.declared_limits(model);
        let mut spec = ModelSpec::new(ModelId::cataloged(self, model))
            .with_provider(self)
            .with_capabilities(capabilities);
        if let Some(pricing) = cataloged.pricing {
            spec = spec.with_pricing(pricing);
        }
        if let Some(profile) = profile {
            spec = spec.with_profile(profile);
        }
        if let Some(max_output) = max_output {
            spec = spec.with_max_output(max_output);
        }

        Some(spec)
    }

    /// Returns whether the provider may use `model`'s prompts and
    /// completions to train its models, which Meta's discounted
    /// contributor tier requires.
    pub fn trains_on_prompts(self, model: &str) -> bool {
        self == Self::Muse && model == muse::MUSE_SPARK_1_3_CONTRIBUTOR
    }

    /// Returns the environment variable containing the provider API key, or
    /// for [`Self::ChatGpt`] the optional override of its credential file.
    pub const fn api_key_environment(self) -> &'static str {
        match self {
            Self::Anthropic => anthropic::ANTHROPIC_API_KEY_ENV,
            Self::ChatGpt => chatgpt::CHATGPT_AUTH_FILE_ENV,
            Self::DeepSeek => deepseek::DEEPSEEK_API_KEY_ENV,
            Self::Gemini => gemini::GEMINI_API_KEY_ENV,
            Self::Kimi => kimi::KIMI_API_KEY_ENV,
            Self::MiniMax => minimax::MINIMAX_API_KEY_ENV,
            Self::Muse => muse::MODEL_API_KEY_ENV,
            Self::OpenAi => openai::OPENAI_API_KEY_ENV,
            Self::OpenAiCompatible => openai_compatible::OPENAI_COMPATIBLE_API_KEY_ENV,
            Self::Qwen => qwen::DASHSCOPE_API_KEY_ENV,
            Self::Tencent => tencent::TOKENHUB_API_KEY_ENV,
            Self::Zai => zai::ZAI_API_KEY_ENV,
        }
    }

    /// Returns whether the provider needs an API key. A local
    /// OpenAI-compatible server usually accepts unauthenticated requests, so
    /// its key is optional, and [`Self::ChatGpt`] uses a stored sign-in.
    pub const fn requires_api_key(self) -> bool {
        !matches!(self, Self::ChatGpt | Self::OpenAiCompatible)
    }

    /// Returns whether the provider authenticates with a stored "Sign in
    /// with `ChatGPT`" sign-in instead of an API key.
    pub const fn requires_sign_in(self) -> bool {
        matches!(self, Self::ChatGpt)
    }

    /// Returns whether this build includes the provider's client family:
    /// `providers-anthropic` for the Anthropic Messages providers,
    /// [`Self::Anthropic`] and [`Self::MiniMax`], `providers-openai` for
    /// [`Self::OpenAi`] and [`Self::ChatGpt`], and `providers-compat` for
    /// the Chat Completions providers.
    pub const fn is_enabled(self) -> bool {
        match self {
            Self::Anthropic | Self::MiniMax => cfg!(feature = "providers-anthropic"),
            Self::ChatGpt | Self::OpenAi => cfg!(feature = "providers-openai"),
            Self::DeepSeek
            | Self::Gemini
            | Self::Kimi
            | Self::Muse
            | Self::OpenAiCompatible
            | Self::Qwen
            | Self::Tencent
            | Self::Zai => cfg!(feature = "providers-compat"),
        }
    }

    /// Fails with [`ModelConfigurationError::ProviderDisabled`] when this
    /// build omits the provider's client family.
    fn ensure_enabled(self) -> Result<(), ModelConfigurationError> {
        self.is_enabled()
            .then_some(())
            .ok_or(ModelConfigurationError::ProviderDisabled { provider: self })
    }

    /// Returns the environment variable containing the provider base URL.
    ///
    /// Every base URL ends in the provider's version path, such as
    /// `https://api.anthropic.com/v1`, except `DeepSeek`'s, whose API has
    /// none (`https://api.deepseek.com`). `ANTHROPIC_BASE_URL` may also name
    /// the API origin, as Anthropic's SDKs read it, such as
    /// `https://api.anthropic.com`, and `MINIMAX_BASE_URL` the
    /// Anthropic-compatible root `MiniMax` documents for those SDKs,
    /// `https://api.minimax.io/anthropic`; configuration then appends `/v1`.
    pub const fn base_url_environment(self) -> &'static str {
        match self {
            Self::Anthropic => anthropic::ANTHROPIC_BASE_URL_ENV,
            Self::ChatGpt => chatgpt::CHATGPT_BASE_URL_ENV,
            Self::DeepSeek => deepseek::DEEPSEEK_BASE_URL_ENV,
            Self::Gemini => gemini::GEMINI_BASE_URL_ENV,
            Self::Kimi => kimi::KIMI_BASE_URL_ENV,
            Self::MiniMax => minimax::MINIMAX_BASE_URL_ENV,
            Self::Muse => muse::MODEL_API_BASE_URL_ENV,
            Self::OpenAi => openai::OPENAI_BASE_URL_ENV,
            Self::OpenAiCompatible => openai_compatible::OPENAI_COMPATIBLE_BASE_URL_ENV,
            Self::Qwen => qwen::DASHSCOPE_BASE_URL_ENV,
            Self::Tencent => tencent::TOKENHUB_BASE_URL_ENV,
            Self::Zai => zai::ZAI_BASE_URL_ENV,
        }
    }

    /// Returns `base_url` read from the environment in its versioned form:
    /// an Anthropic Messages root without the `/v1` version path gains it,
    /// and every other value is kept as given.
    fn versioned(self, base_url: String) -> String {
        let trimmed = base_url.trim_end_matches('/');
        if !matches!(self, Self::Anthropic | Self::MiniMax) || trimmed.ends_with("/v1") {
            return base_url;
        }

        format!("{trimmed}/v1")
    }

    /// Returns the built-in base URL used when the environment has no
    /// override: `https://api.anthropic.com/v1` for [`Self::Anthropic`],
    /// `https://api.deepseek.com` for [`Self::DeepSeek`], the Gemini API's
    /// OpenAI-compatible
    /// `https://generativelanguage.googleapis.com/v1beta/openai` for
    /// [`Self::Gemini`], Moonshot AI's
    /// international `https://api.moonshot.ai/v1` for
    /// [`Self::Kimi`], `https://api.minimax.io/anthropic/v1` for
    /// [`Self::MiniMax`], `TokenHub`'s international
    /// `https://tokenhub-intl.tencentcloudmaas.com/v1` for
    /// [`Self::Tencent`], Z.ai's international `https://api.z.ai/api/paas/v4`
    /// for [`Self::Zai`], and Ollama's local endpoint for
    /// [`Self::OpenAiCompatible`]. [`Self::Qwen`] has none, since Model
    /// Studio serves each region from its own endpoint.
    pub const fn default_base_url(self) -> Option<&'static str> {
        match self {
            Self::Anthropic => Some(anthropic::DEFAULT_ANTHROPIC_BASE_URL),
            Self::ChatGpt => Some(chatgpt::DEFAULT_BASE_URL),
            Self::DeepSeek => Some(deepseek::DEFAULT_BASE_URL),
            Self::Gemini => Some(gemini::DEFAULT_BASE_URL),
            Self::Kimi => Some(kimi::DEFAULT_BASE_URL),
            Self::MiniMax => Some(minimax::DEFAULT_BASE_URL),
            Self::Muse => Some(muse::DEFAULT_BASE_URL),
            Self::OpenAi => Some(openai::DEFAULT_BASE_URL),
            Self::OpenAiCompatible => Some(openai_compatible::DEFAULT_BASE_URL),
            Self::Qwen => None,
            Self::Tencent => Some(tencent::DEFAULT_BASE_URL),
            Self::Zai => Some(zai::DEFAULT_BASE_URL),
        }
    }

    /// Returns the context profile this catalog declares for `model`, or
    /// `None` when the host profiles the provider's models itself.
    ///
    /// [`Self::Kimi`] and [`Self::Muse`] declare the documented window and
    /// output reservation of each cataloged model, weighed by an estimator
    /// fitted to the provider's reported input tokens under a 17% (Kimi) or
    /// 18% (Muse) margin. [`Self::Anthropic`] and [`Self::OpenAi`] declare
    /// the documented window and output limit of each cataloged model, and
    /// [`Self::Qwen`] of its flash models, weighed by the default estimator
    /// under a 50% margin, and `None` for other models. [`Self::DeepSeek`],
    /// [`Self::Gemini`], [`Self::MiniMax`], [`Self::Tencent`], and
    /// [`Self::Zai`] declare the same for each cataloged model: none has an
    /// estimator fitted to benchmark data yet.
    /// [`Self::OpenAiCompatible`] serves
    /// models the harness cannot know, so its profile comes from
    /// `OPENAI_COMPATIBLE_CONTEXT_WINDOW` (default 32,768 tokens) and
    /// `OPENAI_COMPATIBLE_MAX_OUTPUT_TOKENS` (default 8,192), weighed the
    /// same way; [`Self::reported_profile`] sizes it to what the server
    /// reports instead.
    ///
    /// # Errors
    ///
    /// Returns [`ModelConfigurationError`] for a token count that is not a
    /// positive integer, a reservation filling the whole window, or a value
    /// that is not valid Unicode.
    pub fn declared_profile(
        self,
        model: &str,
        environment: impl FnMut(&str) -> Result<String, env::VarError>,
    ) -> Result<Option<ModelProfile>, ModelConfigurationError> {
        match self {
            Self::Anthropic => Ok(anthropic::profile(model)),
            Self::ChatGpt => Ok(chatgpt::profile(model)),
            Self::DeepSeek => Ok(deepseek::profile(model)),
            Self::Gemini => Ok(gemini::profile(model)),
            Self::Kimi => Ok(kimi::profile(model)),
            Self::MiniMax => Ok(minimax::profile(model)),
            Self::Muse => Ok(muse::profile(model)),
            Self::OpenAi => Ok(openai::profile(model)),
            Self::OpenAiCompatible => {
                openai_compatible::profile_from_environment(environment).map(Some)
            }
            Self::Qwen => Ok(qwen::profile(model)),
            Self::Tencent => Ok(tencent::profile(model)),
            Self::Zai => Ok(zai::profile(model)),
        }
    }

    /// Returns the profile of a model the server runs with a
    /// `running_context_window`-token window, or `None` for providers whose
    /// catalog models the host profiles itself.
    ///
    /// For [`Self::OpenAiCompatible`], a declared
    /// `OPENAI_COMPATIBLE_CONTEXT_WINDOW` larger than the running window is
    /// capped to it, so requests never outgrow what the server keeps, and an
    /// undeclared output reservation is a quarter of the window, at most
    /// 8,192 tokens.
    ///
    /// # Errors
    ///
    /// Returns [`ModelConfigurationError`] like [`Self::declared_profile`].
    pub fn running_profile(
        self,
        environment: impl FnMut(&str) -> Result<String, env::VarError>,
        running_context_window: u64,
    ) -> Result<Option<ModelProfile>, ModelConfigurationError> {
        self.reported_profile(environment, RunningModel::loaded(running_context_window))
    }

    /// Returns the profile of a model the server reports `running` for, as
    /// [`LocalServer::running_model`] reads it, or `None` for providers
    /// whose catalog models the host profiles itself.
    ///
    /// For [`Self::OpenAiCompatible`], a window the server enforces, such as
    /// the one Ollama loaded or vLLM's `max_model_len`, caps a larger
    /// declared `OPENAI_COMPATIBLE_CONTEXT_WINDOW`, like
    /// [`Self::running_profile`]. A window the models API only states the
    /// model supports sizes the profile without a declared one, which it
    /// never lowers, and counts up to
    /// [`super::MAX_REPORTED_CONTEXT_WINDOW_TOKENS`]. An undeclared output
    /// reservation is a quarter of the window, at most 8,192 tokens and the
    /// largest response the server reports.
    ///
    /// # Errors
    ///
    /// Returns [`ModelConfigurationError`] like [`Self::declared_profile`].
    pub fn reported_profile(
        self,
        environment: impl FnMut(&str) -> Result<String, env::VarError>,
        running: RunningModel,
    ) -> Result<Option<ModelProfile>, ModelConfigurationError> {
        match self {
            Self::OpenAiCompatible => {
                openai_compatible::running_profile(environment, running).map(Some)
            }
            Self::Anthropic
            | Self::ChatGpt
            | Self::DeepSeek
            | Self::Gemini
            | Self::Kimi
            | Self::MiniMax
            | Self::Muse
            | Self::OpenAi
            | Self::Qwen
            | Self::Tencent
            | Self::Zai => Ok(None),
        }
    }

    /// Returns a client for the local server behind this provider, or `None`
    /// for hosted providers.
    ///
    /// [`Self::OpenAiCompatible`] reads `OPENAI_COMPATIBLE_BASE_URL`,
    /// defaulting to Ollama's local endpoint, and the optional
    /// `OPENAI_COMPATIBLE_API_KEY`.
    ///
    /// # Errors
    ///
    /// Returns [`ModelConfigurationError::Environment`] for a base URL that
    /// is not valid Unicode, [`ModelConfigurationError::InvalidBaseUrl`] for
    /// one that [`checked_base_url`] refuses, and
    /// [`ModelConfigurationError::Metadata`] when the HTTP client cannot be
    /// built.
    pub fn local_server(
        self,
        environment: impl FnMut(&str) -> Result<String, env::VarError>,
    ) -> Result<Option<LocalServer>, ModelConfigurationError> {
        match self {
            Self::OpenAiCompatible => openai_compatible::local_server(environment).map(Some),
            Self::Anthropic
            | Self::ChatGpt
            | Self::DeepSeek
            | Self::Gemini
            | Self::Kimi
            | Self::MiniMax
            | Self::Muse
            | Self::OpenAi
            | Self::Qwen
            | Self::Tencent
            | Self::Zai => Ok(None),
        }
    }

    /// Builds the client, or fails for a provider whose family feature is
    /// not compiled in. Only [`Self::OpenAiCompatible`] weighs
    /// `reported_cost`, whether to read the cost its endpoint reports.
    fn client(
        self,
        credential: Credential,
        base_url: String,
        model: String,
        reported_cost: bool,
    ) -> Result<ModelClient, ModelConfigurationError> {
        let (api_key, auth_file) = match credential {
            Credential::ApiKey(api_key) => (api_key, None::<PathBuf>),
            #[cfg(feature = "providers-openai")]
            Credential::SignIn(auth_file) => (None, Some(auth_file)),
        };
        let client = match self {
            #[cfg(feature = "providers-anthropic")]
            Self::Anthropic => ModelClient::anthropic(anthropic::AnthropicConfig {
                api_key: api_key.unwrap_or_default(),
                base_url,
                model,
            }),
            #[cfg(feature = "providers-openai")]
            Self::ChatGpt => ModelClient::chatgpt(chatgpt::ChatGptConfig {
                auth_file: auth_file.unwrap_or_default(),
                base_url,
                model,
            }),
            #[cfg(feature = "providers-compat")]
            Self::DeepSeek => ModelClient::deepseek(deepseek::DeepSeekConfig {
                api_key: api_key.unwrap_or_default(),
                base_url,
                model,
            }),
            #[cfg(feature = "providers-compat")]
            Self::Gemini => ModelClient::gemini(gemini::GeminiConfig {
                api_key: api_key.unwrap_or_default(),
                base_url,
                model,
            }),
            #[cfg(feature = "providers-compat")]
            Self::Kimi => ModelClient::kimi(kimi::KimiConfig {
                api_key: api_key.unwrap_or_default(),
                base_url,
                model,
            }),
            #[cfg(feature = "providers-anthropic")]
            Self::MiniMax => ModelClient::minimax(minimax::MiniMaxConfig {
                api_key: api_key.unwrap_or_default(),
                base_url,
                model,
            }),
            #[cfg(feature = "providers-compat")]
            Self::Muse => ModelClient::muse(muse::MuseConfig {
                api_key: api_key.unwrap_or_default(),
                base_url,
                model,
            }),
            #[cfg(feature = "providers-openai")]
            Self::OpenAi => ModelClient::openai(openai::OpenAiConfig {
                api_key: api_key.unwrap_or_default(),
                base_url,
                model,
            }),
            #[cfg(feature = "providers-compat")]
            Self::OpenAiCompatible => ModelClient::openai_compatible_reporting(
                openai_compatible::OpenAiCompatibleConfig {
                    api_key,
                    base_url,
                    model,
                },
                reported_cost,
            ),
            #[cfg(feature = "providers-compat")]
            Self::Qwen => ModelClient::qwen(qwen::QwenConfig {
                api_key: api_key.unwrap_or_default(),
                base_url,
                model,
            }),
            #[cfg(feature = "providers-compat")]
            Self::Tencent => ModelClient::tencent(tencent::TencentConfig {
                api_key: api_key.unwrap_or_default(),
                base_url,
                model,
            }),
            #[cfg(feature = "providers-compat")]
            Self::Zai => ModelClient::zai(zai::ZaiConfig {
                api_key: api_key.unwrap_or_default(),
                base_url,
                model,
            }),
            // `client_from_environment` rejects a disabled family first; its
            // credential, endpoint, and settings go unused here.
            #[cfg(not(all(
                feature = "providers-anthropic",
                feature = "providers-compat",
                feature = "providers-openai"
            )))]
            provider => {
                drop((api_key, auth_file, base_url, model, reported_cost));

                return Err(ModelConfigurationError::ProviderDisabled { provider });
            }
        };

        client.map_err(ModelConfigurationError::from)
    }

    /// Returns the context profile and output limit this catalog declares
    /// for `model`, independent of the environment; an OpenAI-compatible
    /// server declares neither, since its limits come from the server.
    fn declared_limits(self, model: &str) -> (Option<ModelProfile>, Option<u64>) {
        match self {
            Self::Anthropic => (
                anthropic::profile(model),
                anthropic::max_output_tokens(model),
            ),
            Self::ChatGpt => (chatgpt::profile(model), chatgpt::max_output_tokens(model)),
            Self::DeepSeek => (deepseek::profile(model), deepseek::max_output_tokens(model)),
            Self::Gemini => (gemini::profile(model), gemini::max_output_tokens(model)),
            Self::Kimi => (kimi::profile(model), kimi::max_output_tokens(model)),
            Self::MiniMax => (minimax::profile(model), minimax::max_output_tokens(model)),
            Self::Muse => (muse::profile(model), muse::max_output_tokens(model)),
            Self::OpenAi => (openai::profile(model), openai::max_output_tokens(model)),
            Self::OpenAiCompatible => (None, None),
            Self::Qwen => (qwen::profile(model), qwen::max_output_tokens(model)),
            Self::Tencent => (tencent::profile(model), tencent::max_output_tokens(model)),
            Self::Zai => (zai::profile(model), zai::max_output_tokens(model)),
        }
    }

    /// Returns the catalog record of `model`, if this provider lists it; a
    /// [`Self::Gemini`] model named by a gateway is its native id's record.
    fn cataloged(self, model: &str) -> Option<&'static CatalogedModel> {
        let model = if self == Self::Gemini {
            gemini::native_model(model)
        } else {
            model
        };

        CATALOGED_MODELS
            .iter()
            .find(|cataloged| cataloged.provider == self && cataloged.model == model)
    }
}

impl fmt::Display for ModelProvider {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.as_str())
    }
}

impl FromStr for ModelProvider {
    type Err = ModelProviderParseError;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        Self::all()
            .iter()
            .copied()
            .find(|provider| provider.as_str() == value)
            .ok_or_else(|| ModelProviderParseError {
                value: value.to_string(),
            })
    }
}

/// Unsupported built-in model provider identifier.
#[derive(Clone, Debug, Eq, Error, PartialEq)]
#[error("unsupported model provider `{value}`")]
pub struct ModelProviderParseError {
    value: String,
}

/// Provider-neutral configuration used to construct a built-in model client.
pub struct ModelConfiguration {
    #[cfg(feature = "providers-openai")]
    auth_file: Option<PathBuf>,
    base_url: Option<String>,
    model: String,
    provider: ModelProvider,
}

impl ModelConfiguration {
    /// Creates configuration for `model` served by `provider`.
    pub fn new(provider: ModelProvider, model: impl Into<String>) -> Self {
        Self {
            #[cfg(feature = "providers-openai")]
            auth_file: None,
            base_url: None,
            model: model.into(),
            provider,
        }
    }

    /// Overrides the provider base URL and its environment variable.
    #[must_use]
    pub fn base_url(mut self, base_url: impl Into<String>) -> Self {
        self.base_url = Some(base_url.into());

        self
    }

    /// Sets the credential file of a [`ModelProvider::ChatGpt`] sign-in,
    /// in place of `CHATGPT_AUTH_FILE`, so the host decides where its
    /// sign-in lives. Other providers ignore it, so a host sets it only when
    /// [`ModelProvider::requires_sign_in`] holds. Available only with the
    /// `providers-openai` feature, like the `ChatGPT` provider itself.
    #[cfg(feature = "providers-openai")]
    #[must_use]
    pub fn auth_file(mut self, auth_file: impl Into<PathBuf>) -> Self {
        self.auth_file = Some(auth_file.into());

        self
    }

    /// Constructs the configured client through an injected environment lookup.
    /// A provider whose key is optional sends no key when its variable is
    /// unset or blank; a blank required key counts as missing.
    ///
    /// # Errors
    ///
    /// Returns [`ModelConfigurationError`] when credentials, an endpoint, or
    /// the model identifier are unavailable or invalid. A base URL that
    /// [`checked_base_url`] refuses, such as plain `http` to another machine
    /// when the client sends a key or a sign-in's token, fails with
    /// [`ModelConfigurationError::InvalidBaseUrl`].
    ///
    /// [`ModelProvider::ChatGpt`] reads the credential file set by
    /// [`Self::auth_file`], else the one `CHATGPT_AUTH_FILE` names, and
    /// requires the user to have signed in.
    /// [`ModelProvider::OpenAiCompatible`] reads the cost its endpoint
    /// reports unless `OPENAI_COMPATIBLE_REPORTED_COST` is `0` or `false`.
    /// A provider this build omits fails with
    /// [`ModelConfigurationError::ProviderDisabled`] before any variable or
    /// credential file is read. An absolute directory named by
    /// [`EXCHANGE_DIRECTORY_ENV`] turns on
    /// [`ModelClient::with_exchange_recording`].
    pub fn client_from_environment(
        mut self,
        mut environment: impl FnMut(&str) -> Result<String, env::VarError>,
    ) -> Result<ModelClient, ModelConfigurationError> {
        self.provider.ensure_enabled()?;
        #[cfg(feature = "providers-openai")]
        let credential = if self.provider.requires_sign_in() {
            let auth_file = match self.auth_file.take() {
                Some(auth_file) => auth_file,
                None => chatgpt::auth_file(&mut environment)?,
            };
            ChatGptCredentials::load(&auth_file)?;
            Credential::SignIn(auth_file)
        } else {
            self.api_key_credential(&mut environment)?
        };
        // Only the disabled `ChatGPT` provider signs in.
        #[cfg(not(feature = "providers-openai"))]
        let credential = self.api_key_credential(&mut environment)?;
        let reported_cost = self.provider == ModelProvider::OpenAiCompatible
            && openai_compatible::reported_cost(&mut environment)?;
        let base_url = self.resolve_base_url(credential.sends_key(), &mut environment)?;
        let exchange_directory = Self::exchange_directory(environment)?;
        let client = self
            .provider
            .client(credential, base_url, self.model, reported_cost)?;

        Ok(match exchange_directory {
            Some(directory) => client.with_exchange_recording(directory),
            None => client,
        })
    }

    /// Returns the directory [`EXCHANGE_DIRECTORY_ENV`] names, or `None`
    /// when it is unset or not an absolute path: recording writes prompts to
    /// disk, so only an unambiguous location turns it on.
    fn exchange_directory(
        mut environment: impl FnMut(&str) -> Result<String, env::VarError>,
    ) -> Result<Option<PathBuf>, ModelConfigurationError> {
        match environment(EXCHANGE_DIRECTORY_ENV) {
            Ok(directory) => Ok(Some(PathBuf::from(directory)).filter(|path| path.is_absolute())),
            Err(env::VarError::NotPresent) => Ok(None),
            Err(source) => Err(ModelConfigurationError::Environment {
                name: EXCHANGE_DIRECTORY_ENV,
                source,
            }),
        }
    }

    /// Returns the provider's API key, or `None` when it is optional and
    /// unset or blank.
    fn api_key_credential(
        &self,
        mut environment: impl FnMut(&str) -> Result<String, env::VarError>,
    ) -> Result<Credential, ModelConfigurationError> {
        let api_key_environment = self.provider.api_key_environment();
        // A blank key counts as unset, required or not.
        match environment(api_key_environment) {
            Ok(api_key) if !api_key.trim().is_empty() => Ok(Credential::ApiKey(Some(api_key))),
            Ok(_) | Err(env::VarError::NotPresent) if !self.provider.requires_api_key() => {
                Ok(Credential::ApiKey(None))
            }
            _ => Err(ModelConfigurationError::ApiKey {
                name: api_key_environment,
            }),
        }
    }

    /// Returns the configured base URL once [`checked_base_url`] accepts it
    /// for a client that sends a key or none.
    fn resolve_base_url(
        &mut self,
        has_key: bool,
        environment: impl FnMut(&str) -> Result<String, env::VarError>,
    ) -> Result<String, ModelConfigurationError> {
        let base_url = self.configured_base_url(environment)?;
        checked_base_url(&base_url, has_key).map_err(|reason| {
            ModelConfigurationError::InvalidBaseUrl {
                name: self.provider.base_url_environment(),
                reason,
            }
        })?;

        Ok(base_url)
    }

    /// Returns the explicit base URL, else the provider's environment
    /// variable, else its default, without surrounding whitespace.
    fn configured_base_url(
        &mut self,
        mut environment: impl FnMut(&str) -> Result<String, env::VarError>,
    ) -> Result<String, ModelConfigurationError> {
        if let Some(base_url) = self.base_url.take() {
            return Ok(base_url.trim().to_string());
        }
        let base_url_environment = self.provider.base_url_environment();

        match environment(base_url_environment) {
            Ok(base_url) if !base_url.trim().is_empty() => {
                Ok(self.provider.versioned(base_url.trim().to_string()))
            }
            // A blank variable counts as unset, so it falls back to the
            // default like a missing one instead of failing validation.
            Ok(_) | Err(env::VarError::NotPresent) => {
                self.provider.default_base_url().map(str::to_string).ok_or(
                    ModelConfigurationError::BaseUrl {
                        name: base_url_environment,
                    },
                )
            }
            Err(env::VarError::NotUnicode(_)) => Err(
                ModelConfigurationError::base_url_not_unicode(base_url_environment),
            ),
        }
    }
}

/// How a configured client authenticates.
enum Credential {
    /// API key read from the provider's variable, or `None` when optional.
    ApiKey(Option<String>),
    /// Credential file of a stored "Sign in with `ChatGPT`" sign-in.
    #[cfg(feature = "providers-openai")]
    SignIn(PathBuf),
}

impl Credential {
    /// Returns whether requests carry a key or a sign-in's token.
    const fn sends_key(&self) -> bool {
        !matches!(self, Self::ApiKey(None))
    }
}

/// Failure returned while configuring a built-in model client.
#[derive(Debug, Error)]
#[non_exhaustive]
pub enum ModelConfigurationError {
    /// The `ChatGPT` credential file location is unknown.
    #[error(transparent)]
    AuthFile(#[from] chatgpt::AuthFileUnavailable),
    /// The user has not signed in with `ChatGPT`, or the stored sign-in is
    /// unreadable.
    #[error(transparent)]
    SignIn(#[from] ChatGptAuthError),
    /// The provider API key is missing or is not valid Unicode.
    #[error("{name} is unavailable")]
    ApiKey {
        /// Environment variable that could not be read.
        name: &'static str,
    },
    /// Neither a base URL override nor a provider default is available.
    #[error("no explicit base URL was provided and {name} is unavailable")]
    BaseUrl {
        /// Provider base-URL environment variable.
        name: &'static str,
    },
    /// An optional provider environment variable is not valid Unicode.
    #[error("{name} is unavailable: {source}")]
    Environment {
        /// Environment variable that could not be read.
        name: &'static str,
        /// Environment lookup failure.
        source: env::VarError,
    },
    /// The base URL, explicit or from the provider's variable, is refused.
    #[error("the base URL (explicit, or from {name}) is refused: {reason}")]
    InvalidBaseUrl {
        /// Provider base-URL environment variable.
        name: &'static str,
        /// Why [`checked_base_url`] refuses it.
        reason: InvalidBaseUrl,
    },
    /// An on/off setting is none of `1`, `true`, `0`, and `false`.
    #[error("{name} must be `1`, `true`, `0`, or `false`, not `{value}`")]
    InvalidSwitch {
        /// Environment variable holding the setting.
        name: &'static str,
        /// Rejected value.
        value: String,
    },
    /// A declared token count is not a positive integer.
    #[error("{name} must be a positive token count, not `{value}`")]
    InvalidTokenCount {
        /// Environment variable holding the count.
        name: &'static str,
        /// Rejected value.
        value: String,
    },
    /// The selected model identifier is invalid.
    #[error(transparent)]
    Metadata(#[from] ModelMetadataError),
    /// The declared response reservation leaves no room for input.
    #[error(
        "the {max_output_tokens}-token output reservation must be smaller than the \
         {context_window}-token context window"
    )]
    OutputExceedsContextWindow {
        /// Declared context window in tokens.
        context_window: u64,
        /// Declared response reservation in tokens.
        max_output_tokens: u64,
    },
    /// This build omits the provider's client; see
    /// [`ModelProvider::is_enabled`].
    #[error("{provider} support is not compiled in; enable its `providers-*` feature")]
    ProviderDisabled {
        /// Provider whose client family is disabled.
        provider: ModelProvider,
    },
}

impl ModelConfigurationError {
    /// Returns the error for a base URL variable `name` that is not valid
    /// Unicode, with a placeholder for the value: a base URL that cannot be
    /// read cannot be shortened to its origin.
    pub(super) fn base_url_not_unicode(name: &'static str) -> Self {
        Self::Environment {
            name,
            source: env::VarError::NotUnicode("<not shown>".into()),
        }
    }
}

/// Returns whether `base_url` reaches a server on this machine or a private
/// network, by the host rules [`ModelProvider::cost_tier_at`] documents. An
/// unparsable URL is not local.
fn is_local_endpoint(base_url: &str) -> bool {
    let Ok(url) = url::Url::parse(base_url) else {
        return false;
    };

    match url.host() {
        Some(url::Host::Domain(name)) => is_local_name(name),
        Some(url::Host::Ipv4(address)) => is_local_ipv4(address),
        Some(url::Host::Ipv6(address)) => match address.to_ipv4_mapped() {
            Some(mapped) => is_local_ipv4(mapped),
            None => {
                address.is_loopback()
                    || address.is_unspecified()
                    || address.is_unique_local()
                    || address.is_unicast_link_local()
            }
        },
        None => false,
    }
}

/// Returns whether host `name` resolves only on this machine or a private
/// network: `localhost`, a name under `.localhost`, `.local`, or
/// `.internal`, or a single-label name, ignoring a trailing dot.
fn is_local_name(name: &str) -> bool {
    let name = name.to_ascii_lowercase();
    let name = name.strip_suffix('.').unwrap_or(&name);

    !name.contains('.')
        || [".localhost", ".local", ".internal"]
            .iter()
            .any(|suffix| name.ends_with(suffix))
}

/// Returns whether `address` is loopback, unspecified, RFC 1918 private,
/// link-local, or in the shared `100.64.0.0/10` range.
fn is_local_ipv4(address: std::net::Ipv4Addr) -> bool {
    let [first, second, ..] = address.octets();

    address.is_loopback()
        || address.is_unspecified()
        || address.is_private()
        || address.is_link_local()
        || (first == 100 && (64..128).contains(&second))
}

/// Catalog record of one known model: its image and reasoning support, as
/// the provider's wire policy accepts them, and its list prices.
struct CatalogedModel {
    model: &'static str,
    pricing: Option<Pricing>,
    provider: ModelProvider,
    /// Image and reasoning support; [`ModelProvider::capabilities`] adds
    /// the provider-wide ones.
    supports: Capabilities,
}

/// Image input and reasoning effort, which most cataloged models support.
const MULTIMODAL_REASONING: Capabilities = Capabilities::NONE
    .with_image_input(true)
    .with_reasoning(true);

/// Every cataloged model. Hosted list prices, in micro-USD per million
/// input and output tokens at the lowest input tier, are as published on
/// 2026-11-23 by Meta's Model API pricing, Alibaba Cloud Model Studio's
/// international (Singapore) pricing and context cache billing, Moonshot
/// AI's Kimi pricing, and `OpenAI`'s API pricing, on 2026-12-05 by
/// `OpenAI`'s API pricing for the GPT-6.2 models, and on 2026-11-21 by
/// Anthropic's API pricing. `DeepSeek` prices are its peak prices as
/// published on 2026-12-05; `DeepSeek` bills half of them off-peak (outside
/// 01:00-04:00 and 06:00-10:00 UTC on weekdays), which is not modeled, so
/// recorded costs are an upper bound. Z.ai GLM prices are as published on
/// 2026-12-05, and `MiniMax`'s on 2026-12-06. Tencent Hy4 flash prices are
/// `TokenHub`'s list prices as published on 2026-12-04; a limited-time
/// `TokenHub` notice settles Hy4 inference at half of them through 2026-12-31,
/// which is not modeled, so recorded costs may be an upper bound. Gemini 4
/// prices are the Gemini API's Standard paid-tier prices as published on
/// 2026-12-12, output including thinking tokens; its Batch, Flex, and
/// Priority tiers are not modeled.
///
/// Cached input bills at each provider's published cache-hit price.
/// Claude models carry Anthropic's 5-minute cache-write price, the
/// breakpoints the Messages requests mark, and the GPT-6 family `OpenAI`
/// models their default 30-minute cache-write price; both providers report
/// the tokens they write. The other models bill cache writes at the input
/// price: Muse, `DeepSeek`, Qwen's implicit cache, Z.ai, whose
/// cache storage is free for a limited time, `MiniMax`'s automatic cache,
/// Tencent Hy4 flash, whose cache write `TokenHub` lists no price for, and,
/// until 2027-01-12, Gemini 4's implicit cache, the only one it offers,
/// charge no separate write, and the 5-minute write of Kimi K3 and Kimi
/// K3.1 Pro costs its input price. From 2027-01-12 the Gemini API bills
/// Gemini 4 cache writes at 1.25 times the input price, 3.75 USD per
/// million tokens for Gemini 4 Neon and 5.00 USD for Gemini 4 Carbon; a
/// [`Pricing`] holds one write price, so the catalog keeps today's until
/// that date and recorded costs after it understate cache writes. Qwen applies
/// its implicit cache's 20% rate to `qwen-plus` and `qwen3.7-flash`, but
/// publishes no cache-hit price for `qwen3.8-max` and `qwen3.8-flash`, whose
/// cached input therefore falls back to the input price.
///
/// Claude Haiku 5.5 also carries its prices for a prompt over 100,000
/// tokens, and the GPT-6.2 models theirs for a prompt over 272,000 tokens;
/// the other long-prompt tiers, such as the earlier `OpenAI` models' doubled
/// input and cache prices above 272,000 tokens, are not modeled. `ChatGPT` plan
/// models carry no per-token price.
const CATALOGED_MODELS: &[CatalogedModel] = &[
    CatalogedModel {
        model: muse::MUSE_SPARK_1_3,
        pricing: Some(Pricing::built_in_cached(
            1_250_000, 4_250_000, 150_000, None,
        )),
        provider: ModelProvider::Muse,
        supports: MULTIMODAL_REASONING,
    },
    // Meta trains on this tier's prompts and completions.
    CatalogedModel {
        model: muse::MUSE_SPARK_1_3_CONTRIBUTOR,
        pricing: Some(Pricing::built_in_cached(100_000, 200_000, 2_000, None)),
        provider: ModelProvider::Muse,
        supports: MULTIMODAL_REASONING,
    },
    CatalogedModel {
        model: kimi::KIMI_K3_1_PRO,
        pricing: Some(Pricing::built_in_cached(
            2_000_000, 10_000_000, 200_000, None,
        )),
        provider: ModelProvider::Kimi,
        supports: MULTIMODAL_REASONING,
    },
    CatalogedModel {
        model: kimi::KIMI_K3,
        pricing: Some(Pricing::built_in_cached(
            3_000_000, 15_000_000, 300_000, None,
        )),
        provider: ModelProvider::Kimi,
        supports: MULTIMODAL_REASONING,
    },
    CatalogedModel {
        model: qwen::QWEN3_8_MAX,
        pricing: Some(Pricing::built_in(2_000_000, 6_000_000)),
        provider: ModelProvider::Qwen,
        supports: MULTIMODAL_REASONING,
    },
    // Under 256,000 input tokens.
    CatalogedModel {
        model: qwen::QWEN_PLUS,
        pricing: Some(Pricing::built_in_cached(400_000, 1_200_000, 80_000, None)),
        provider: ModelProvider::Qwen,
        supports: MULTIMODAL_REASONING,
    },
    CatalogedModel {
        model: qwen::QWEN3_8_FLASH,
        pricing: Some(Pricing::built_in(150_000, 470_000)),
        provider: ModelProvider::Qwen,
        supports: MULTIMODAL_REASONING,
    },
    // Under 32,000 input tokens; text only, without reasoning effort.
    CatalogedModel {
        model: qwen::QWEN3_7_FLASH,
        pricing: Some(Pricing::built_in_cached(30_000, 130_000, 6_000, None)),
        provider: ModelProvider::Qwen,
        supports: Capabilities::NONE,
    },
    // A prompt over 272,000 tokens bills twice the input and cache prices
    // and one and a half times the output price.
    CatalogedModel {
        model: openai::GPT_6_2_SOL,
        pricing: Some(
            Pricing::built_in_cached(2_000_000, 10_000_000, 100_000, Some(2_500_000))
                .with_long_context(
                    272_000,
                    Pricing::built_in_cached(4_000_000, 15_000_000, 200_000, Some(5_000_000)),
                )
                .with_source(PricingSource::BuiltIn),
        ),
        provider: ModelProvider::OpenAi,
        supports: MULTIMODAL_REASONING,
    },
    CatalogedModel {
        model: openai::GPT_6_2_ASTRA,
        pricing: Some(
            Pricing::built_in_cached(8_000_000, 40_000_000, 400_000, Some(10_000_000))
                .with_long_context(
                    272_000,
                    Pricing::built_in_cached(16_000_000, 60_000_000, 800_000, Some(20_000_000)),
                )
                .with_source(PricingSource::BuiltIn),
        ),
        provider: ModelProvider::OpenAi,
        supports: MULTIMODAL_REASONING,
    },
    CatalogedModel {
        model: deepseek::DEEPSEEK_V4_PRO,
        pricing: Some(Pricing::built_in_cached(1_320_000, 3_960_000, 44_000, None)),
        provider: ModelProvider::DeepSeek,
        supports: Capabilities::NONE.with_reasoning(true),
    },
    CatalogedModel {
        model: deepseek::DEEPSEEK_FLASH,
        pricing: Some(Pricing::built_in_cached(300_000, 1_200_000, 6_000, None)),
        provider: ModelProvider::DeepSeek,
        supports: MULTIMODAL_REASONING,
    },
    CatalogedModel {
        model: zai::GLM_5_3,
        pricing: Some(Pricing::built_in_cached(
            1_400_000, 4_400_000, 260_000, None,
        )),
        provider: ModelProvider::Zai,
        supports: Capabilities::NONE.with_reasoning(true),
    },
    CatalogedModel {
        model: zai::GLM_5_3_FLASH,
        pricing: Some(Pricing::built_in_cached(150_000, 500_000, 30_000, None)),
        provider: ModelProvider::Zai,
        supports: MULTIMODAL_REASONING,
    },
    CatalogedModel {
        model: minimax::MINIMAX_M3_1_FLASH,
        pricing: Some(Pricing::built_in_cached(150_000, 600_000, 15_000, None)),
        provider: ModelProvider::MiniMax,
        supports: MULTIMODAL_REASONING,
    },
    CatalogedModel {
        model: tencent::HY4_FLASH,
        pricing: Some(Pricing::built_in_cached(70_000, 281_000, 3_000, None)),
        provider: ModelProvider::Tencent,
        supports: MULTIMODAL_REASONING,
    },
    CatalogedModel {
        model: gemini::GEMINI_4_CARBON,
        pricing: Some(Pricing::built_in_cached(
            4_000_000, 20_000_000, 200_000, None,
        )),
        provider: ModelProvider::Gemini,
        supports: MULTIMODAL_REASONING,
    },
    CatalogedModel {
        model: gemini::GEMINI_4_NEON,
        pricing: Some(Pricing::built_in_cached(
            3_000_000, 15_000_000, 150_000, None,
        )),
        provider: ModelProvider::Gemini,
        supports: MULTIMODAL_REASONING,
    },
    CatalogedModel {
        model: openai::GPT_6_1_SOL,
        pricing: Some(Pricing::built_in_cached(
            2_000_000,
            10_000_000,
            100_000,
            Some(2_500_000),
        )),
        provider: ModelProvider::OpenAi,
        supports: MULTIMODAL_REASONING,
    },
    CatalogedModel {
        model: openai::GPT_6_ASTRA,
        pricing: Some(Pricing::built_in_cached(
            10_000_000,
            50_000_000,
            1_000_000,
            Some(12_500_000),
        )),
        provider: ModelProvider::OpenAi,
        supports: MULTIMODAL_REASONING,
    },
    CatalogedModel {
        model: openai::GPT_6_LUNA,
        pricing: Some(Pricing::built_in_cached(
            100_000,
            500_000,
            10_000,
            Some(125_000),
        )),
        provider: ModelProvider::OpenAi,
        supports: MULTIMODAL_REASONING,
    },
    CatalogedModel {
        model: openai::GPT_5_3_CODEX,
        pricing: Some(Pricing::built_in_cached(
            1_750_000, 14_000_000, 175_000, None,
        )),
        provider: ModelProvider::OpenAi,
        supports: MULTIMODAL_REASONING,
    },
    CatalogedModel {
        model: chatgpt::CHATGPT_GPT_6_2_SOL,
        pricing: None,
        provider: ModelProvider::ChatGpt,
        supports: MULTIMODAL_REASONING,
    },
    CatalogedModel {
        model: chatgpt::CHATGPT_GPT_6_2_ASTRA,
        pricing: None,
        provider: ModelProvider::ChatGpt,
        supports: MULTIMODAL_REASONING,
    },
    CatalogedModel {
        model: chatgpt::CHATGPT_GPT_6_1_SOL,
        pricing: None,
        provider: ModelProvider::ChatGpt,
        supports: MULTIMODAL_REASONING,
    },
    CatalogedModel {
        model: chatgpt::CHATGPT_GPT_6_1_TERRA,
        pricing: None,
        provider: ModelProvider::ChatGpt,
        supports: MULTIMODAL_REASONING,
    },
    CatalogedModel {
        model: chatgpt::CHATGPT_GPT_6_ASTRA,
        pricing: None,
        provider: ModelProvider::ChatGpt,
        supports: MULTIMODAL_REASONING,
    },
    CatalogedModel {
        model: chatgpt::CHATGPT_GPT_6_SOL,
        pricing: None,
        provider: ModelProvider::ChatGpt,
        supports: MULTIMODAL_REASONING,
    },
    CatalogedModel {
        model: chatgpt::CHATGPT_GPT_6_LUNA,
        pricing: None,
        provider: ModelProvider::ChatGpt,
        supports: MULTIMODAL_REASONING,
    },
    CatalogedModel {
        model: anthropic::CLAUDE_FABLE_5_2,
        pricing: Some(Pricing::built_in_cached(
            8_000_000,
            40_000_000,
            200_000,
            Some(10_000_000),
        )),
        provider: ModelProvider::Anthropic,
        supports: MULTIMODAL_REASONING,
    },
    CatalogedModel {
        model: anthropic::CLAUDE_OPUS_5_5,
        pricing: Some(Pricing::built_in_cached(
            4_000_000,
            20_000_000,
            200_000,
            Some(5_000_000),
        )),
        provider: ModelProvider::Anthropic,
        supports: MULTIMODAL_REASONING,
    },
    CatalogedModel {
        model: anthropic::CLAUDE_SONNET_5_5,
        pricing: Some(Pricing::built_in_cached(
            2_000_000,
            10_000_000,
            100_000,
            Some(2_500_000),
        )),
        provider: ModelProvider::Anthropic,
        supports: MULTIMODAL_REASONING,
    },
    // A prompt over 100,000 tokens, cache reads and writes included, bills
    // five times these prices.
    CatalogedModel {
        model: anthropic::CLAUDE_HAIKU_5_5,
        pricing: Some(
            Pricing::built_in_cached(100_000, 500_000, 10_000, Some(125_000))
                .with_long_context(
                    100_000,
                    Pricing::built_in_cached(500_000, 2_500_000, 50_000, Some(625_000)),
                )
                .with_source(PricingSource::BuiltIn),
        ),
        provider: ModelProvider::Anthropic,
        supports: MULTIMODAL_REASONING,
    },
];

#[cfg(test)]
#[cfg(all(
    feature = "providers-anthropic",
    feature = "providers-compat",
    feature = "providers-openai"
))]
#[path = "catalog_test.rs"]
mod tests;

#[cfg(test)]
#[cfg(all(
    feature = "providers-anthropic",
    feature = "providers-compat",
    feature = "providers-openai"
))]
#[path = "catalog_base_url_test.rs"]
mod base_url_tests;

#[cfg(test)]
#[cfg(not(all(
    feature = "providers-anthropic",
    feature = "providers-compat",
    feature = "providers-openai"
)))]
#[path = "catalog_disabled_test.rs"]
mod disabled_tests;
