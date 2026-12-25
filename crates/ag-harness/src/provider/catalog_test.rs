//! Provider catalog unit tests for known models, capabilities, prices,
//! profiles, cost tiers, and environment-based configuration.

use std::env;

use ag_router::chatgpt::ChatGptAuthError;
use serde_json::json;
use wiremock::matchers::method;
use wiremock::{Mock, MockServer, ResponseTemplate};

use super::{
    CostTier, EXCHANGE_DIRECTORY_ENV, ModelConfiguration, ModelConfigurationError, ModelProvider,
    ModelProviderParseError, anthropic, chatgpt, deepseek, gemini, kimi, minimax, muse, openai,
    openai_compatible, qwen, tencent, zai,
};
use crate::catalog::{Capabilities, ModelId, Pricing, PricingSource};
use crate::chatgpt_sign_in_fixture::save_chatgpt_sign_in;
use crate::input::TurnInput;
use crate::model::{
    HeuristicContextEstimator, Model, ModelClient, ModelMetadataError, ModelProfile, ModelRequest,
};
#[cfg(all(
    feature = "providers-anthropic",
    feature = "providers-compat",
    feature = "providers-openai"
))]
use crate::provider::{
    AnthropicConfig, ChatGptConfig, DeepSeekConfig, GeminiConfig, KimiConfig, MiniMaxConfig,
    MuseConfig, OpenAiCompatibleConfig, OpenAiConfig, ProviderSpec, QwenConfig, TencentConfig,
    ZaiConfig,
};
use crate::request_option::StructuredOutputMode;
use crate::schema_contract::OutputSchema;

/// Returns every cataloged provider and model pair.
fn cataloged_models() -> Vec<(ModelProvider, &'static str)> {
    ModelProvider::all()
        .iter()
        .flat_map(|provider| {
            provider
                .known_models()
                .iter()
                .map(move |model| (*provider, *model))
        })
        .collect()
}

/// Providers whose prices tests check on their own: Claude models carry
/// separate cache prices, and `DeepSeek`, Z.ai, `MiniMax`, Tencent, and
/// Gemini have their own tests.
const SEPARATELY_PRICED: [ModelProvider; 6] = [
    ModelProvider::Anthropic,
    ModelProvider::DeepSeek,
    ModelProvider::Zai,
    ModelProvider::MiniMax,
    ModelProvider::Tencent,
    ModelProvider::Gemini,
];

fn missing_environment(_: &str) -> Result<String, env::VarError> {
    Err(env::VarError::NotPresent)
}

#[test]
fn catalog_exposes_every_provider_and_known_model() {
    // Arrange and Act
    let providers = ModelProvider::all();

    // Assert
    assert_eq!(
        providers,
        &[
            ModelProvider::Muse,
            ModelProvider::Kimi,
            ModelProvider::Qwen,
            ModelProvider::DeepSeek,
            ModelProvider::Zai,
            ModelProvider::MiniMax,
            ModelProvider::Tencent,
            ModelProvider::Gemini,
            ModelProvider::OpenAi,
            ModelProvider::ChatGpt,
            ModelProvider::Anthropic,
            ModelProvider::OpenAiCompatible
        ]
    );
    assert_eq!(
        ModelProvider::ChatGpt.known_models(),
        &[
            "gpt-6.2-sol",
            "gpt-6.2-astra",
            "gpt-6.1-sol",
            "gpt-6.1-terra",
            "gpt-6-astra",
            "gpt-6-sol",
            "gpt-6-luna"
        ]
    );
    assert_eq!(
        ModelProvider::ChatGpt.api_key_environment(),
        "CHATGPT_AUTH_FILE"
    );
    assert_eq!(
        ModelProvider::ChatGpt.base_url_environment(),
        "CHATGPT_BASE_URL"
    );
    assert_eq!(
        ModelProvider::ChatGpt.default_base_url(),
        Some("https://api.openai.com/v1")
    );
    assert!(!ModelProvider::ChatGpt.requires_api_key());
    assert!(ModelProvider::ChatGpt.requires_sign_in());
    assert!(!ModelProvider::OpenAi.requires_sign_in());
    assert_eq!(
        ModelProvider::Muse.known_models(),
        &["muse-spark-1.3", "muse-spark-1.3-contributor"]
    );
    assert_eq!(
        ModelProvider::OpenAi.known_models(),
        &[
            "gpt-6.2-sol",
            "gpt-6.2-astra",
            "gpt-6.1-sol",
            "gpt-6-astra",
            "gpt-6-luna",
            "gpt-5.3-codex"
        ]
    );
    assert_eq!(
        ModelProvider::OpenAi.api_key_environment(),
        "OPENAI_API_KEY"
    );
    assert_eq!(
        ModelProvider::OpenAi.base_url_environment(),
        "OPENAI_BASE_URL"
    );
    assert_eq!(
        ModelProvider::OpenAi.default_base_url(),
        Some("https://api.openai.com/v1")
    );
    assert!(ModelProvider::OpenAi.requires_api_key());
    assert_eq!(
        ModelProvider::Kimi.known_models(),
        &["kimi-k3.1-pro", "kimi-k3"]
    );
    assert_eq!(
        ModelProvider::Qwen.known_models(),
        &["qwen3.8-max", "qwen-plus", "qwen3.8-flash", "qwen3.7-flash"]
    );
    assert_eq!(
        ModelProvider::Muse.default_base_url(),
        Some("https://api.meta.ai/v1")
    );
    assert_eq!(
        ModelProvider::Kimi.default_base_url(),
        Some("https://api.moonshot.ai/v1")
    );
    assert_eq!(ModelProvider::Qwen.default_base_url(), None);
}

#[test]
fn provider_identifiers_round_trip_and_display() {
    // Arrange and Act
    let parsed = ModelProvider::all()
        .iter()
        .map(|provider| provider.as_str().parse())
        .collect::<Result<Vec<ModelProvider>, _>>()
        .expect("catalog provider identifiers should parse");
    let displayed = ModelProvider::all()
        .iter()
        .map(ToString::to_string)
        .collect::<Vec<_>>();

    // Assert
    assert_eq!(parsed, ModelProvider::all());
    assert_eq!(
        displayed,
        [
            "muse",
            "kimi",
            "qwen",
            "deepseek",
            "zai",
            "minimax",
            "tencent",
            "gemini",
            "openai",
            "chatgpt",
            "anthropic",
            "openai-compatible"
        ]
    );
    assert_eq!(
        "unknown".parse::<ModelProvider>(),
        Err(ModelProviderParseError {
            value: "unknown".to_string()
        })
    );
}

#[test]
fn configuration_uses_provider_environment() {
    // Arrange and Act
    for provider in ModelProvider::all()
        .iter()
        .filter(|provider| !provider.requires_sign_in())
    {
        let model = provider.known_models().first().unwrap_or(&"served-model");
        // Only the OpenAI-compatible provider reads whether to take the
        // cost its endpoint reports.
        let reported_cost = (*provider == ModelProvider::OpenAiCompatible)
            .then_some(openai_compatible::OPENAI_COMPATIBLE_REPORTED_COST_ENV);
        let mut requested_environment = Vec::new();
        let client = ModelConfiguration::new(*provider, *model)
            .client_from_environment(|name| {
                requested_environment.push(name.to_string());
                if name == provider.api_key_environment() {
                    Ok("provider-key".to_string())
                } else if Some(name) == reported_cost {
                    Ok("0".to_string())
                } else if name == EXCHANGE_DIRECTORY_ENV {
                    Err(env::VarError::NotPresent)
                } else {
                    assert_eq!(name, provider.base_url_environment());

                    Ok("https://provider.example/v1".to_string())
                }
            })
            .expect("provider environment should produce a valid client");

        // Assert
        let expected = [Some(provider.api_key_environment()), reported_cost]
            .into_iter()
            .flatten()
            .chain([provider.base_url_environment(), EXCHANGE_DIRECTORY_ENV])
            .collect::<Vec<_>>();
        assert_eq!(requested_environment, expected);
        assert_eq!(client.metadata().model(), *model);
    }
}

#[test]
fn openai_compatible_defaults_to_unauthenticated_ollama() {
    // Arrange
    let blank_key = |name: &str| {
        if name == openai_compatible::OPENAI_COMPATIBLE_API_KEY_ENV {
            Ok(" ".to_string())
        } else {
            Err(env::VarError::NotPresent)
        }
    };

    // Act
    let unset = ModelConfiguration::new(ModelProvider::OpenAiCompatible, "qwen3:latest")
        .client_from_environment(missing_environment)
        .expect("a missing optional key should configure a client");
    let blank = ModelConfiguration::new(ModelProvider::OpenAiCompatible, "qwen3:latest")
        .client_from_environment(blank_key)
        .expect("a blank optional key should configure a client");
    let invalid = ModelConfiguration::new(ModelProvider::OpenAiCompatible, "qwen3:latest")
        .client_from_environment(|_| Err(env::VarError::NotUnicode("invalid".into())))
        .err()
        .expect("a non-Unicode optional key should be rejected");

    // Assert
    assert_eq!(
        ModelProvider::OpenAiCompatible.known_models(),
        &[] as &[&str]
    );
    assert!(!ModelProvider::OpenAiCompatible.requires_api_key());
    assert!(ModelProvider::Muse.requires_api_key());
    assert_eq!(
        ModelProvider::OpenAiCompatible.default_base_url(),
        Some("http://127.0.0.1:11434/v1")
    );
    assert_eq!(unset.metadata().provider(), "openai_compatible");
    assert_eq!(blank.metadata().model(), "qwen3:latest");
    assert!(matches!(
        invalid,
        ModelConfigurationError::ApiKey {
            name: openai_compatible::OPENAI_COMPATIBLE_API_KEY_ENV
        }
    ));
}

#[test]
fn declares_profiles_for_openai_models_and_from_the_compatible_environment() {
    // Arrange and Act
    let declared = ModelProvider::OpenAiCompatible
        .declared_profile("qwen3:latest", |name| {
            if name == openai_compatible::OPENAI_COMPATIBLE_CONTEXT_WINDOW_ENV {
                Ok("40960".to_string())
            } else {
                Err(env::VarError::NotPresent)
            }
        })
        .expect("declared window should be valid");
    let openai = ModelProvider::OpenAi
        .known_models()
        .iter()
        .map(|model| {
            ModelProvider::OpenAi
                .declared_profile(model, missing_environment)
                .expect("cataloged models read no environment")
        })
        .collect::<Vec<_>>();
    let unlisted = ModelProvider::OpenAi
        .declared_profile("gpt-unlisted", missing_environment)
        .expect("unlisted models read no environment");
    let qwen_flash = [qwen::QWEN3_8_FLASH, qwen::QWEN3_7_FLASH]
        .iter()
        .map(|model| {
            ModelProvider::Qwen
                .declared_profile(model, missing_environment)
                .expect("cataloged models read no environment")
        })
        .collect::<Vec<_>>();
    let fitted = [
        (ModelProvider::Muse, muse::MUSE_SPARK_1_3, 1_048_576),
        (
            ModelProvider::Muse,
            muse::MUSE_SPARK_1_3_CONTRIBUTOR,
            1_048_576,
        ),
        (ModelProvider::Kimi, kimi::KIMI_K3_1_PRO, 1_048_576),
        (ModelProvider::Kimi, kimi::KIMI_K3, 1_048_576),
    ]
    .map(|(provider, model, window)| {
        let profile = provider
            .declared_profile(model, missing_environment)
            .expect("cataloged models read no environment")
            .expect("Kimi and Muse declare a profile");

        (profile, window)
    });
    let host_profiled = ModelProvider::Qwen
        .declared_profile(qwen::QWEN3_8_MAX, missing_environment)
        .expect("host-profiled models read no environment");

    // Assert
    assert_eq!(
        declared.map(ModelProfile::context_window_tokens),
        Some(40_960)
    );
    assert!(openai.iter().all(Option::is_some));
    assert_eq!(unlisted, None);
    assert_eq!(host_profiled, None);
    for (profile, window) in fitted {
        assert_eq!(profile.context_window_tokens(), window);
        // Fitted estimators replace the default one.
        assert_ne!(profile.estimator(), HeuristicContextEstimator::DEFAULT);
    }
    for profile in qwen_flash {
        let profile = profile.expect("Qwen flash models declare a profile");
        assert_eq!(profile.context_window_tokens(), 1_000_000);
        assert_eq!(profile.input_token_budget(), 609_774);
        assert!(profile.input_token_budget() < 991_808);
    }
}

#[test]
fn declares_deepseek_limits_and_capabilities() {
    // Arrange
    let provider = ModelProvider::DeepSeek;

    // Act
    let pro = provider
        .model_spec(deepseek::DEEPSEEK_V4_PRO)
        .expect("DeepSeek V4 Pro is cataloged");
    let flash = provider
        .model_spec(deepseek::DEEPSEEK_FLASH)
        .expect("DeepSeek Flash is cataloged");
    let declared = provider
        .declared_profile(deepseek::DEEPSEEK_FLASH, missing_environment)
        .expect("cataloged models read no environment")
        .expect("DeepSeek declares a profile");

    // Assert
    for spec in [&pro, &flash] {
        let profile = spec.profile().expect("DeepSeek models declare a profile");
        assert_eq!(profile.context_window_tokens(), 1_048_576);
        assert_eq!(profile.input_token_budget(), 459_901);
        // No estimator is fitted to DeepSeek yet.
        assert_eq!(
            profile.estimator(),
            HeuristicContextEstimator::DEFAULT.with_output_schema_in_prompt()
        );
        assert_eq!(spec.max_output(), Some(393_216));
        assert!(spec.capabilities().tool_calls() && spec.capabilities().reasoning());
        assert!(!spec.capabilities().structured_output());
    }
    assert_eq!(Some(declared), flash.profile());
    assert!(flash.capabilities().image_input());
    assert!(!pro.capabilities().image_input());
    assert_eq!(
        provider.cost_tier(deepseek::DEEPSEEK_V4_PRO),
        Some(CostTier::Standard)
    );
    assert_eq!(
        provider.cost_tier_at(deepseek::DEEPSEEK_FLASH, "https://api.deepseek.com"),
        Some(CostTier::Cheap)
    );
    assert_eq!(provider.model_spec("deepseek-chat"), None);
    assert!(matches!(
        provider.local_server(missing_environment),
        Ok(None)
    ));
    assert!(matches!(
        provider.running_profile(missing_environment, 1_048_576),
        Ok(None)
    ));
}

#[test]
fn declares_deepseek_models_environment_and_peak_prices() {
    // Arrange
    let provider = ModelProvider::DeepSeek;
    // Input, output, cache-read, and cache-write prices; DeepSeek charges no
    // separate cache write, so writes bill at the input price.
    let prices = |model: &str| {
        let pricing = provider
            .pricing(model)
            .expect("DeepSeek models bill per token");
        [
            pricing.input_per_mtok_micro_usd(),
            pricing.output_per_mtok_micro_usd(),
            pricing.cache_read_per_mtok_micro_usd(),
            pricing.cache_write_per_mtok_micro_usd(),
        ]
    };

    // Act / Assert
    assert_eq!(
        provider.known_models(),
        &["deepseek-v4-pro", "deepseek-flash"]
    );
    assert_eq!(provider.api_key_environment(), "DEEPSEEK_API_KEY");
    assert_eq!(provider.base_url_environment(), "DEEPSEEK_BASE_URL");
    assert_eq!(
        provider.default_base_url(),
        Some("https://api.deepseek.com")
    );
    assert!(provider.requires_api_key() && !provider.requires_sign_in());
    assert_eq!(
        prices(deepseek::DEEPSEEK_V4_PRO),
        [1_320_000, 3_960_000, 44_000, 1_320_000]
    );
    assert_eq!(
        prices(deepseek::DEEPSEEK_FLASH),
        [300_000, 1_200_000, 6_000, 300_000]
    );
}

#[test]
fn declares_zai_limits_and_capabilities() {
    // Arrange
    let provider = ModelProvider::Zai;

    // Act
    let full = provider
        .model_spec(zai::GLM_5_3)
        .expect("GLM-5.3 is cataloged");
    let flash = provider
        .model_spec(zai::GLM_5_3_FLASH)
        .expect("GLM-5.3-Flash is cataloged");
    let declared = provider
        .declared_profile(zai::GLM_5_3_FLASH, missing_environment)
        .expect("cataloged models read no environment")
        .expect("Z.ai declares a profile");

    // Assert
    for spec in [&full, &flash] {
        let profile = spec.profile().expect("GLM models declare a profile");
        assert_eq!(profile.context_window_tokens(), 1_000_000);
        // No estimator is fitted to GLM yet.
        assert_eq!(
            profile.estimator(),
            HeuristicContextEstimator::DEFAULT.with_output_schema_in_prompt()
        );
        assert_eq!(spec.max_output(), Some(131_072));
        assert!(spec.capabilities().tool_calls() && spec.capabilities().reasoning());
        assert!(!spec.capabilities().structured_output());
    }
    assert_eq!(Some(declared), flash.profile());
    assert!(flash.capabilities().image_input());
    assert!(!full.capabilities().image_input());
    assert_eq!(provider.cost_tier(zai::GLM_5_3), Some(CostTier::Standard));
    assert_eq!(
        provider.cost_tier_at(zai::GLM_5_3_FLASH, "https://api.z.ai/api/paas/v4"),
        Some(CostTier::Cheap)
    );
    assert_eq!(provider.model_spec("glm-4.5"), None);
    assert!(matches!(
        provider.local_server(missing_environment),
        Ok(None)
    ));
    assert!(matches!(
        provider.running_profile(missing_environment, 1_000_000),
        Ok(None)
    ));
}

#[test]
fn declares_zai_models_environment_and_prices() {
    // Arrange
    let provider = ModelProvider::Zai;
    // Input, output, cache-read, and cache-write prices; Z.ai charges no
    // separate cache write, so writes bill at the input price.
    let prices = |model: &str| {
        let pricing = provider.pricing(model).expect("GLM models bill per token");
        [
            pricing.input_per_mtok_micro_usd(),
            pricing.output_per_mtok_micro_usd(),
            pricing.cache_read_per_mtok_micro_usd(),
            pricing.cache_write_per_mtok_micro_usd(),
        ]
    };

    // Act / Assert
    assert_eq!(provider.known_models(), &["glm-5.3", "glm-5.3-flash"]);
    assert_eq!(provider.api_key_environment(), "ZAI_API_KEY");
    assert_eq!(provider.base_url_environment(), "ZAI_BASE_URL");
    assert_eq!(
        provider.default_base_url(),
        Some("https://api.z.ai/api/paas/v4")
    );
    assert!(provider.requires_api_key() && !provider.requires_sign_in());
    assert_eq!(
        prices(zai::GLM_5_3),
        [1_400_000, 4_400_000, 260_000, 1_400_000]
    );
    assert_eq!(
        prices(zai::GLM_5_3_FLASH),
        [150_000, 500_000, 30_000, 150_000]
    );
}

#[test]
fn declares_minimax_limits_capabilities_environment_and_prices() {
    // Arrange
    let provider = ModelProvider::MiniMax;

    // Act
    let flash = provider
        .model_spec(minimax::MINIMAX_M3_1_FLASH)
        .expect("MiniMax-M3.1-Flash is cataloged");
    let declared = provider
        .declared_profile(minimax::MINIMAX_M3_1_FLASH, missing_environment)
        .expect("cataloged models read no environment")
        .expect("MiniMax declares a profile");
    let pricing = provider
        .pricing(minimax::MINIMAX_M3_1_FLASH)
        .expect("MiniMax-M3.1-Flash bills per token");

    // Assert
    let profile = flash
        .profile()
        .expect("MiniMax-M3.1-Flash declares a profile");
    assert_eq!(profile.context_window_tokens(), 1_000_000);
    // No estimator is fitted to MiniMax yet.
    assert_eq!(
        profile.estimator(),
        HeuristicContextEstimator::DEFAULT.with_output_schema_in_prompt()
    );
    assert_eq!(Some(declared), flash.profile());
    assert_eq!(flash.max_output(), Some(524_288));
    let capabilities = flash.capabilities();
    assert!(capabilities.tool_calls() && capabilities.reasoning() && capabilities.image_input());
    // MiniMax documents no native `output_config.format`, so the schema
    // stays in the prompt and the model is no summary candidate.
    assert!(!capabilities.structured_output());
    // MiniMax charges no separate cache write, so writes bill at the input
    // price.
    assert_eq!(
        [
            pricing.input_per_mtok_micro_usd(),
            pricing.output_per_mtok_micro_usd(),
            pricing.cache_read_per_mtok_micro_usd(),
            pricing.cache_write_per_mtok_micro_usd(),
        ],
        [150_000, 600_000, 15_000, 150_000]
    );
    assert_eq!(
        provider.cost_tier_at(
            minimax::MINIMAX_M3_1_FLASH,
            "https://api.minimax.io/anthropic/v1"
        ),
        Some(CostTier::Cheap)
    );
    assert_eq!(provider.known_models(), &["MiniMax-M3.1-Flash"]);
    assert_eq!(provider.api_key_environment(), "MINIMAX_API_KEY");
    assert_eq!(provider.base_url_environment(), "MINIMAX_BASE_URL");
    assert_eq!(
        provider.default_base_url(),
        Some("https://api.minimax.io/anthropic/v1")
    );
    assert!(provider.requires_api_key() && !provider.requires_sign_in());
    assert_eq!(provider.model_spec("MiniMax-M3"), None);
    assert!(matches!(
        provider.local_server(missing_environment),
        Ok(None)
    ));
    assert!(matches!(
        provider.running_profile(missing_environment, 1_000_000),
        Ok(None)
    ));
}

#[test]
fn declares_tencent_limits_capabilities_environment_and_prices() {
    // Arrange
    let provider = ModelProvider::Tencent;

    // Act
    let flash = provider
        .model_spec(tencent::HY4_FLASH)
        .expect("Hy4 flash is cataloged");
    let declared = provider
        .declared_profile(tencent::HY4_FLASH, missing_environment)
        .expect("cataloged models read no environment")
        .expect("Tencent declares a profile");
    let pricing = provider
        .pricing(tencent::HY4_FLASH)
        .expect("Hy4 flash bills per token");

    // Assert
    let profile = flash.profile().expect("Hy4 flash declares a profile");
    assert_eq!(profile.context_window_tokens(), 1_048_576);
    // No estimator is fitted to Hy yet.
    assert_eq!(
        profile.estimator(),
        HeuristicContextEstimator::DEFAULT.with_output_schema_in_prompt()
    );
    assert_eq!(Some(declared), flash.profile());
    assert_eq!(flash.max_output(), Some(65_536));
    let capabilities = flash.capabilities();
    assert!(capabilities.tool_calls() && capabilities.reasoning());
    assert!(capabilities.image_input() && !capabilities.structured_output());
    assert_eq!(provider.known_models(), &["hy4-flash"]);
    assert_eq!(provider.model_spec("hy3"), None);
    assert_eq!(provider.api_key_environment(), "TOKENHUB_API_KEY");
    assert_eq!(provider.base_url_environment(), "TOKENHUB_BASE_URL");
    assert_eq!(
        provider.default_base_url(),
        Some("https://tokenhub-intl.tencentcloudmaas.com/v1")
    );
    assert!(provider.requires_api_key() && !provider.requires_sign_in());
    // Input, output, cache-read, and cache-write prices; TokenHub lists no
    // cache-write price, so writes bill at the input price.
    assert_eq!(
        [
            pricing.input_per_mtok_micro_usd(),
            pricing.output_per_mtok_micro_usd(),
            pricing.cache_read_per_mtok_micro_usd(),
            pricing.cache_write_per_mtok_micro_usd(),
        ],
        [70_000, 281_000, 3_000, 70_000]
    );
    assert_eq!(
        provider.cost_tier_at(
            tencent::HY4_FLASH,
            "https://tokenhub-intl.tencentcloudmaas.com/v1"
        ),
        Some(CostTier::Cheap)
    );
    assert!(matches!(
        provider.local_server(missing_environment),
        Ok(None)
    ));
    assert!(matches!(
        provider.running_profile(missing_environment, 1_048_576),
        Ok(None)
    ));
}

#[test]
fn declares_gemini_limits_capabilities_environment_and_prices() {
    // Arrange
    let provider = ModelProvider::Gemini;
    // Input, output, and cache-read prices per million tokens.
    let prices = [
        (gemini::GEMINI_4_CARBON, [4_000_000, 20_000_000, 200_000]),
        (gemini::GEMINI_4_NEON, [3_000_000, 15_000_000, 150_000]),
    ];

    for (model, [input, output, cache_read]) in prices {
        // Act
        let spec = provider.model_spec(model).expect("model is cataloged");
        let declared = provider
            .declared_profile(model, missing_environment)
            .expect("cataloged models read no environment")
            .expect("Gemini declares a profile");
        let pricing = provider.pricing(model).expect("model bills per token");

        // Assert
        let profile = spec.profile().expect("model declares a profile");
        assert_eq!(profile.context_window_tokens(), 1_048_576);
        // No estimator is fitted to Gemini yet.
        assert_eq!(
            profile.estimator(),
            HeuristicContextEstimator::DEFAULT.with_output_schema_in_prompt()
        );
        assert_eq!(Some(declared), spec.profile());
        assert_eq!(spec.max_output(), Some(65_536));
        let capabilities = spec.capabilities();
        assert!(capabilities.tool_calls() && capabilities.reasoning());
        assert!(capabilities.image_input() && !capabilities.structured_output());
        // Gemini 4 caches implicitly only, with no separate write price
        // until 2027-01-12, so writes bill at the input price.
        assert_eq!(
            [
                pricing.input_per_mtok_micro_usd(),
                pricing.output_per_mtok_micro_usd(),
                pricing.cache_read_per_mtok_micro_usd(),
                pricing.cache_write_per_mtok_micro_usd(),
            ],
            [input, output, cache_read, input]
        );
        assert_eq!(
            provider.cost_tier_at(
                model,
                "https://generativelanguage.googleapis.com/v1beta/openai"
            ),
            Some(CostTier::Premium)
        );
    }
    assert_eq!(
        provider.known_models(),
        &["gemini-4-carbon", "gemini-4-neon"]
    );
    assert_eq!(provider.model_spec("gemini-3-flash"), None);
    // A gateway such as OpenRouter names the same models with `google/`;
    // the specification keeps the configured name as its key.
    for native in provider.known_models() {
        let gateway = format!("google/{native}");
        let native_spec = provider.model_spec(native).expect("model is cataloged");
        let gateway_spec = provider.model_spec(&gateway).expect("gateway id resolves");
        assert_eq!(gateway_spec.id().as_str(), format!("gemini/{gateway}"));
        assert_eq!(gateway_spec.profile(), native_spec.profile());
        assert_eq!(gateway_spec.max_output(), native_spec.max_output());
        assert_eq!(gateway_spec.capabilities(), native_spec.capabilities());
        assert_eq!(gateway_spec.pricing(), native_spec.pricing());
        assert_eq!(
            provider
                .declared_profile(&gateway, missing_environment)
                .expect("cataloged models read no environment"),
            native_spec.profile()
        );
    }
    assert_eq!(provider.model_spec("google/gemini-3-flash"), None);
    // Only Gemini reads the gateway prefix.
    assert_eq!(
        ModelProvider::DeepSeek.model_spec("google/deepseek-flash"),
        None
    );
    assert_eq!(provider.api_key_environment(), "GEMINI_API_KEY");
    assert_eq!(provider.base_url_environment(), "GEMINI_BASE_URL");
    assert_eq!(
        provider.default_base_url(),
        Some("https://generativelanguage.googleapis.com/v1beta/openai")
    );
    assert!(provider.requires_api_key() && !provider.requires_sign_in());
    assert_eq!(
        ModelProvider::from_stored_name("gcp.gemini"),
        Some(ModelProvider::Gemini)
    );
    assert!(matches!(
        provider.local_server(missing_environment),
        Ok(None)
    ));
    assert!(matches!(
        provider.running_profile(missing_environment, 1_048_576),
        Ok(None)
    ));
}

#[test]
fn declares_a_cost_tier_for_every_cataloged_model() {
    // Arrange
    let cataloged = cataloged_models();

    // Act
    let cheap = cataloged
        .iter()
        .filter(|(provider, model)| provider.cost_tier(model) == Some(CostTier::Cheap))
        .map(|(_, model)| *model)
        .collect::<Vec<_>>();
    let premium = cataloged
        .iter()
        .filter(|(provider, model)| provider.cost_tier(model) == Some(CostTier::Premium))
        .map(|(_, model)| *model)
        .collect::<Vec<_>>();

    // Assert
    assert!(
        cataloged
            .iter()
            .all(|(provider, model)| provider.cost_tier(model).is_some())
    );
    assert_eq!(
        cheap,
        [
            "muse-spark-1.3-contributor",
            "qwen-plus",
            "qwen3.8-flash",
            "qwen3.7-flash",
            "deepseek-flash",
            "glm-5.3-flash",
            "MiniMax-M3.1-Flash",
            "hy4-flash",
            "gpt-6-luna",
            "claude-haiku-5-5"
        ]
    );
    assert_eq!(
        premium,
        [
            "kimi-k3",
            "gemini-4-carbon",
            "gemini-4-neon",
            "gpt-6.2-astra",
            "gpt-6-astra",
            "claude-fable-5-2",
            "claude-opus-5-5"
        ]
    );
    assert_eq!(
        ModelProvider::Muse.cost_tier(muse::MUSE_SPARK_1_3),
        Some(CostTier::Standard)
    );
    assert_eq!(
        ModelProvider::OpenAiCompatible.cost_tier("qwen3:latest"),
        None
    );
    assert_eq!(ModelProvider::Qwen.cost_tier("qwen-unlisted"), None);
    assert_eq!(ModelProvider::Kimi.cost_tier(muse::MUSE_SPARK_1_3), None);
}

#[test]
fn openai_compatible_servers_are_local_only_at_local_or_private_endpoints() {
    // Arrange
    let local = [
        "http://127.0.0.1:11434/v1",
        "http://LOCALHOST:8080/v1",
        "http://llm.localhost/v1",
        "http://0.0.0.0:8000/v1",
        "http://10.0.0.5/v1",
        "http://172.16.1.2/v1",
        "http://192.168.1.20:1234/v1",
        "http://169.254.1.1/v1",
        "http://[::1]:11434/v1",
        "http://[::]:8000/v1",
        "http://[fd12::1]/v1",
        "http://[fe80::1]/v1",
        "http://localhost.:11434/v1",
        "http://ollama:11434/v1",
        "http://gpu-box.local:8000/v1",
        "http://host.docker.internal:11434/v1",
        "http://100.64.0.1/v1",
        "http://100.127.255.254/v1",
        "http://[::ffff:127.0.0.1]:11434/v1",
        "http://[::ffff:192.168.1.20]/v1",
    ];
    let hosted = [
        "https://openrouter.ai/api/v1",
        "https://api.together.xyz/v1",
        "https://openrouter.ai./api/v1",
        "http://8.8.8.8/v1",
        "http://100.63.255.255/v1",
        "http://100.128.0.1/v1",
        "http://[::ffff:8.8.8.8]/v1",
        "http://[2001:db8::1]/v1",
        "not a url",
        "file:///tmp/socket",
    ];

    // Act / Assert
    for base_url in local {
        assert_eq!(
            ModelProvider::OpenAiCompatible.cost_tier_at("qwen3:latest", base_url),
            Some(CostTier::Local),
            "{base_url}"
        );
    }
    for base_url in hosted {
        assert_eq!(
            ModelProvider::OpenAiCompatible.cost_tier_at("qwen3:latest", base_url),
            None,
            "{base_url}"
        );
    }
    // Other providers bill the same at any endpoint.
    assert_eq!(
        ModelProvider::Kimi.cost_tier_at(kimi::KIMI_K3, "http://127.0.0.1/v1"),
        Some(CostTier::Premium)
    );
}

#[test]
fn cost_tiers_order_and_display_from_local_to_premium() {
    // Arrange
    let tiers = [
        CostTier::Premium,
        CostTier::Local,
        CostTier::Standard,
        CostTier::Plan,
        CostTier::Cheap,
    ];

    // Act
    let mut sorted = tiers;
    sorted.sort();
    let labels = sorted.map(|tier| tier.to_string());

    // Assert
    assert_eq!(labels, ["local", "plan", "cheap", "standard", "premium"]);
}

#[test]
fn chatgpt_models_are_plan_billed_and_profiled() {
    // Arrange
    let models = ModelProvider::ChatGpt.known_models();

    // Act
    let tiers = models
        .iter()
        .map(|model| ModelProvider::ChatGpt.cost_tier(model))
        .collect::<Vec<_>>();
    let windows = models
        .iter()
        .map(|model| {
            ModelProvider::ChatGpt
                .declared_profile(model, missing_environment)
                .expect("plan profiles read nothing")
                .map(ModelProfile::context_window_tokens)
        })
        .collect::<Vec<_>>();

    // Assert
    assert!(tiers.iter().all(|tier| *tier == Some(CostTier::Plan)));
    assert_eq!(ModelProvider::ChatGpt.cost_tier("gpt-unlisted"), None);
    assert_eq!(
        windows,
        [
            Some(500_000),
            Some(272_000),
            Some(500_000),
            Some(500_000),
            Some(272_000),
            Some(272_000),
            Some(272_000)
        ]
    );
    assert_eq!(
        ModelProvider::ChatGpt
            .declared_profile("gpt-unlisted", missing_environment)
            .expect("unlisted models read nothing"),
        None
    );
}

#[test]
fn chatgpt_configuration_requires_a_stored_sign_in() {
    // Arrange
    let directory = tempfile::tempdir().expect("temporary directory");
    let auth_file = directory.path().join("auth/chatgpt.json");
    let auth_file_value = auth_file.to_string_lossy().into_owned();
    let environment = |name: &str| match name {
        "CHATGPT_AUTH_FILE" => Ok(auth_file_value.clone()),
        _ => Err(env::VarError::NotPresent),
    };

    // Act
    let missing = ModelConfiguration::new(ModelProvider::ChatGpt, "gpt-6-luna")
        .client_from_environment(environment);
    save_chatgpt_sign_in(&auth_file);
    let client = ModelConfiguration::new(ModelProvider::ChatGpt, "gpt-6-luna")
        .client_from_environment(environment)
        .expect("a stored sign-in should configure a client");
    let unlocated = ModelConfiguration::new(ModelProvider::ChatGpt, "gpt-6-luna")
        .client_from_environment(missing_environment);
    let injected = ModelConfiguration::new(ModelProvider::ChatGpt, "gpt-6-luna")
        .auth_file(&auth_file)
        .client_from_environment(missing_environment);

    // Assert
    assert!(injected.is_ok(), "{:?}", injected.err());
    assert!(matches!(
        missing,
        Err(ModelConfigurationError::SignIn(
            ChatGptAuthError::NotSignedIn { .. }
        ))
    ));
    assert_eq!(client.metadata().provider(), "openai_chatgpt");
    assert_eq!(client.metadata().model(), "gpt-6-luna");
    assert!(matches!(
        unlocated,
        Err(ModelConfigurationError::AuthFile(_))
    ));
}

#[test]
fn only_the_muse_contributor_tier_trains_on_prompts() {
    // Arrange
    let cataloged = ModelProvider::all().iter().flat_map(|provider| {
        provider
            .known_models()
            .iter()
            .map(move |model| (*provider, *model))
    });

    // Act
    let training = cataloged
        .filter(|(provider, model)| provider.trains_on_prompts(model))
        .collect::<Vec<_>>();

    // Assert
    assert_eq!(
        training,
        [(ModelProvider::Muse, muse::MUSE_SPARK_1_3_CONTRIBUTOR)]
    );
    assert!(!ModelProvider::Kimi.trains_on_prompts(muse::MUSE_SPARK_1_3_CONTRIBUTOR));
}

#[test]
fn only_openai_compatible_has_a_running_profile_and_local_server() {
    // Arrange and Act
    let running = ModelProvider::OpenAiCompatible
        .running_profile(missing_environment, 16_384)
        .expect("a running window should be valid");
    let server = ModelProvider::OpenAiCompatible
        .local_server(missing_environment)
        .expect("the default endpoint should be valid");
    let hosted = ModelProvider::all()
        .iter()
        .filter(|provider| **provider != ModelProvider::OpenAiCompatible)
        .map(|provider| {
            Ok::<_, ModelConfigurationError>((
                provider.running_profile(missing_environment, 16_384)?,
                provider.local_server(missing_environment)?,
            ))
        })
        .collect::<Result<Vec<_>, _>>()
        .expect("hosted providers read nothing");

    // Assert
    assert_eq!(
        running.map(ModelProfile::context_window_tokens),
        Some(16_384)
    );
    assert!(server.is_some());
    assert!(
        hosted
            .iter()
            .all(|(profile, server)| profile.is_none() && server.is_none())
    );
}

#[test]
fn configuration_uses_default_and_explicit_base_urls() {
    // Arrange
    let default = ModelConfiguration::new(ModelProvider::Muse, muse::MUSE_SPARK_1_3);
    let explicit = ModelConfiguration::new(ModelProvider::Muse, muse::MUSE_SPARK_1_3)
        .base_url("https://cli.example/v1");

    // Act
    let default = default
        .client_from_environment(|name| {
            if name == muse::MODEL_API_KEY_ENV {
                Ok("test-key".to_string())
            } else {
                Err(env::VarError::NotPresent)
            }
        })
        .expect("Muse default endpoint should be valid");
    let explicit = explicit
        .client_from_environment(|_| Ok("test-key".to_string()))
        .expect("explicit endpoint should be valid");

    // Assert
    assert_eq!(default.metadata().provider(), "meta");
    assert_eq!(explicit.metadata().provider(), "meta");
}

#[test]
fn configuration_treats_a_blank_base_url_variable_as_unset() {
    // Arrange
    let blank_base_url = |name: &str| match name {
        kimi::KIMI_API_KEY_ENV | qwen::DASHSCOPE_API_KEY_ENV => Ok("test-key".to_string()),
        _ => Ok("  ".to_string()),
    };

    // Act
    let kimi = ModelConfiguration::new(ModelProvider::Kimi, kimi::KIMI_K3)
        .client_from_environment(blank_base_url);
    let qwen = ModelConfiguration::new(ModelProvider::Qwen, qwen::QWEN_PLUS)
        .client_from_environment(blank_base_url);

    // Assert
    // Kimi falls back to its default endpoint, as when the variable is
    // unset; Qwen, without a default, still asks for it.
    assert!(kimi.is_ok(), "{:?}", kimi.err());
    assert!(matches!(
        qwen.err(),
        Some(ModelConfigurationError::BaseUrl {
            name: qwen::DASHSCOPE_BASE_URL_ENV
        })
    ));
}

#[test]
fn openai_compatible_servers_declare_no_catalog_limits() {
    // Arrange / Act
    let limits = ModelProvider::OpenAiCompatible.declared_limits("qwen3:latest");

    // Assert
    assert_eq!(limits, (None, None));
}

#[test]
fn configuration_requires_non_default_base_url() {
    // Arrange
    let configuration = ModelConfiguration::new(ModelProvider::Qwen, qwen::QWEN_PLUS);

    // Act
    let error = configuration
        .client_from_environment(|name| {
            if name == qwen::DASHSCOPE_API_KEY_ENV {
                Ok("test-key".to_string())
            } else {
                Err(env::VarError::NotPresent)
            }
        })
        .err()
        .expect("Qwen without an endpoint should be rejected");

    // Assert
    assert!(matches!(
        error,
        ModelConfigurationError::BaseUrl {
            name: qwen::DASHSCOPE_BASE_URL_ENV
        }
    ));
    assert_eq!(
        error.to_string(),
        "no explicit base URL was provided and DASHSCOPE_BASE_URL is unavailable"
    );
}

#[test]
fn kimi_defaults_to_moonshot_ai_and_declares_its_profile() {
    // Arrange
    let configuration = ModelConfiguration::new(ModelProvider::Kimi, kimi::KIMI_K3);

    // Act
    let client = configuration
        .client_from_environment(|name| {
            if name == kimi::KIMI_API_KEY_ENV {
                Ok("test-key".to_string())
            } else {
                Err(env::VarError::NotPresent)
            }
        })
        .expect("Kimi defaults to Moonshot AI's endpoint");

    // Assert
    assert_eq!(client.metadata().provider(), "moonshot_ai");
    assert_eq!(
        client.profile().map(ModelProfile::context_window_tokens),
        Some(1_048_576)
    );
}

#[test]
fn configuration_redacts_api_key_lookup_failures() {
    // Arrange
    let secret = "visible-secret-material";
    let configuration = ModelConfiguration::new(ModelProvider::Muse, muse::MUSE_SPARK_1_3);

    // Act
    let error = configuration
        .client_from_environment(|_| {
            Err(env::VarError::NotUnicode(std::ffi::OsString::from(secret)))
        })
        .err()
        .expect("invalid API key environment should be rejected");
    let message = error.to_string();

    // Assert
    assert_eq!(message, "MODEL_API_KEY is unavailable");
    assert!(!message.contains(secret));
}

/// Returns a Claude client for a Messages server answering one structured
/// output, configured from an environment whose
/// [`EXCHANGE_DIRECTORY_ENV`] is `exchange_directory`.
async fn client_recording_to(
    server: &MockServer,
    exchange_directory: Result<String, env::VarError>,
) -> Result<ModelClient, ModelConfigurationError> {
    Mock::given(method("POST"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "id": "msg_1",
            "model": anthropic::CLAUDE_HAIKU_5_5,
            "content": [{"type": "text", "text": "{\"name\":\"Ada\"}"}],
            "stop_reason": "end_turn",
            "usage": {"input_tokens": 10, "output_tokens": 5}
        })))
        .mount(server)
        .await;

    ModelConfiguration::new(ModelProvider::Anthropic, anthropic::CLAUDE_HAIKU_5_5)
        .base_url(format!("{}/v1", server.uri()))
        .client_from_environment(|name| {
            if name == anthropic::ANTHROPIC_API_KEY_ENV {
                Ok("claude-secret".to_string())
            } else if name == EXCHANGE_DIRECTORY_ENV {
                exchange_directory.clone()
            } else {
                Err(env::VarError::NotPresent)
            }
        })
}

/// Waits until `done` holds, for as long as a writer thread may take.
async fn wait_until(mut done: impl FnMut() -> bool) {
    for _ in 0..1_000 {
        if done() {
            return;
        }
        tokio::time::sleep(std::time::Duration::from_millis(5)).await;
    }
}

/// Returns a request for a name as structured output.
fn name_request() -> ModelRequest {
    let schema = OutputSchema::new(json!({
        "type": "object",
        "properties": {"name": {"type": "string"}},
        "required": ["name"],
        "additionalProperties": false
    }))
    .expect("schema should be valid");

    ModelRequest::new("Name the first programmer", schema)
}

#[tokio::test]
async fn exchange_directory_records_each_provider_exchange_without_the_key() {
    // Arrange
    let server = MockServer::start().await;
    let scratch = tempfile::tempdir().expect("temporary directory");
    let directory = scratch.path().join("exchanges");
    let client = client_recording_to(&server, Ok(directory.display().to_string()))
        .await
        .expect("the environment should configure a client");

    // Act
    client
        .complete(name_request())
        .await
        .expect("first request should succeed");
    // A client rebuilt for another output mode keeps recording.
    let client = client
        .with_structured_output(StructuredOutputMode::JsonSchema)
        .expect("Claude models take native output");
    client
        .complete(name_request())
        .await
        .expect("second request should succeed");

    // Assert
    // A writer thread writes the files after each request returned, into
    // one directory of its own.
    assert!(crate::model::flush_exchange_recordings(
        std::time::Duration::from_secs(60)
    ));
    let run = std::fs::read_dir(&directory)
        .expect("recording directory should exist")
        .next()
        .expect("a run directory should be recorded")
        .expect("directory entry should read")
        .path();
    let mut names = Vec::new();
    for entry in std::fs::read_dir(&run).expect("run directory should read") {
        let entry = entry.expect("directory entry should read");
        let text = std::fs::read_to_string(entry.path()).expect("recorded file should be text");
        assert!(!text.contains("claude-secret"), "{text}");
        names.push(entry.file_name().to_string_lossy().into_owned());
    }
    names.sort();
    assert_eq!(names.len(), 8, "{names:?}");
    assert_eq!(names[1], "0001-request.json");
    assert_eq!(names[7], "0002-response.json");
    let request =
        std::fs::read_to_string(run.join("0001-request.json")).expect("request should be recorded");
    assert!(request.contains("Name the first programmer"), "{request}");
}

#[tokio::test]
async fn reported_exchange_recording_tells_the_host_why_it_ended() {
    // Arrange
    let server = MockServer::start().await;
    let scratch = tempfile::tempdir().expect("temporary directory");
    let occupied = scratch.path().join("occupied");
    std::fs::write(&occupied, "a file, not a directory").expect("file should write");
    let reports = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let reported = std::sync::Arc::clone(&reports);
    let client = client_recording_to(&server, Err(env::VarError::NotPresent))
        .await
        .expect("the environment should configure a client")
        .with_reported_exchange_recording(&occupied, move |message| {
            reported
                .lock()
                .expect("reports lock")
                .push(message.to_string());
        });

    // Act
    client
        .complete(name_request())
        .await
        .expect("request should succeed");
    wait_until(|| !reports.lock().expect("reports lock").is_empty()).await;

    // Assert
    let reports = reports.lock().expect("reports lock");
    assert_eq!(reports.len(), 1, "{reports:?}");
    assert!(reports[0].contains("stopped"), "{reports:?}");
}

#[tokio::test]
async fn exchange_directory_is_off_unless_absolute_and_rejected_when_unreadable() {
    // Arrange
    let server = MockServer::start().await;

    // Act
    let blank = client_recording_to(&server, Ok("  ".to_string())).await;
    let relative = client_recording_to(&server, Ok("relative-exchanges".to_string())).await;
    let unreadable =
        client_recording_to(&server, Err(env::VarError::NotUnicode("invalid".into()))).await;

    // Assert
    for client in [blank, relative] {
        client
            .expect("a directory that is not absolute should configure a client")
            .complete(name_request())
            .await
            .expect("request should succeed");
    }
    assert!(!std::path::Path::new("  ").exists());
    assert!(!std::path::Path::new("relative-exchanges").exists());
    assert!(matches!(
        unreadable.err(),
        Some(ModelConfigurationError::Environment {
            name: EXCHANGE_DIRECTORY_ENV,
            source: env::VarError::NotUnicode(_)
        })
    ));
}

#[test]
fn configuration_reports_optional_environment_failures() {
    // Arrange
    let configuration = ModelConfiguration::new(ModelProvider::Muse, muse::MUSE_SPARK_1_3);

    // Act
    let error = configuration
        .client_from_environment(|name| {
            if name == muse::MODEL_API_BASE_URL_ENV {
                Err(env::VarError::NotUnicode("http://unread.example/v1".into()))
            } else {
                Ok("test-key".to_string())
            }
        })
        .err()
        .expect("invalid optional environment should be rejected");

    // Assert
    assert!(matches!(
        error,
        ModelConfigurationError::Environment {
            name: muse::MODEL_API_BASE_URL_ENV,
            source: env::VarError::NotUnicode(_)
        }
    ));
    assert!(!format!("{error} {error:?}").contains("unread"), "{error}");
}

#[test]
fn configuration_reports_missing_api_key() {
    // Arrange
    let configuration = ModelConfiguration::new(ModelProvider::Muse, muse::MUSE_SPARK_1_3);

    // Act
    let error = configuration
        .client_from_environment(missing_environment)
        .err()
        .expect("missing API key should be rejected");

    // Assert
    assert!(matches!(
        error,
        ModelConfigurationError::ApiKey {
            name: muse::MODEL_API_KEY_ENV
        }
    ));
}

#[test]
fn configuration_rejects_an_empty_model() {
    // Arrange
    let configuration =
        ModelConfiguration::new(ModelProvider::Muse, "  ").base_url("https://models.example/v1");

    // Act
    let error = configuration
        .client_from_environment(|_| Ok("test-key".to_string()))
        .err()
        .expect("empty model should be rejected");

    // Assert
    assert!(matches!(
        error,
        ModelConfigurationError::Metadata(ModelMetadataError::EmptyModel)
    ));
}

#[test]
fn every_per_token_price_is_built_in() {
    // Arrange
    let cataloged = cataloged_models();

    // Act
    let priced = cataloged
        .iter()
        .filter_map(|(provider, model)| Some((*model, provider.pricing(model)?)))
        .collect::<Vec<_>>();

    // Assert
    assert_ne!(priced, []);
    for (model, pricing) in priced {
        assert_eq!(pricing.source(), PricingSource::BuiltIn, "{model}");
    }
}

/// Returns the input, output, cache-read, and cache-write prices of
/// `pricing`.
fn price_row(pricing: Pricing) -> [u64; 4] {
    [
        pricing.input_per_mtok_micro_usd(),
        pricing.output_per_mtok_micro_usd(),
        pricing.cache_read_per_mtok_micro_usd(),
        pricing.cache_write_per_mtok_micro_usd(),
    ]
}

#[test]
fn every_per_token_model_has_sane_built_in_pricing() {
    // Arrange
    let cataloged = cataloged_models();

    // Act
    let priced = cataloged
        .iter()
        // Long-context prices are checked on their own.
        .filter(|(provider, _)| !SEPARATELY_PRICED.contains(provider))
        .filter_map(|(provider, model)| Some((*provider, *model, provider.pricing(model)?)))
        .filter(|(_, _, pricing)| pricing.for_prompt(u64::MAX) == *pricing)
        .map(|(provider, model, pricing)| (provider, model, price_row(pricing)))
        .collect::<Vec<_>>();

    // Assert
    // Input, output, cache-read, and cache-write prices. Without a
    // published price, cache reads and writes bill at the input price.
    assert_eq!(
        priced,
        [
            (
                ModelProvider::Muse,
                muse::MUSE_SPARK_1_3,
                [1_250_000, 4_250_000, 150_000, 1_250_000]
            ),
            (
                ModelProvider::Muse,
                muse::MUSE_SPARK_1_3_CONTRIBUTOR,
                [100_000, 200_000, 2_000, 100_000]
            ),
            (
                ModelProvider::Kimi,
                kimi::KIMI_K3_1_PRO,
                [2_000_000, 10_000_000, 200_000, 2_000_000]
            ),
            (
                ModelProvider::Kimi,
                kimi::KIMI_K3,
                [3_000_000, 15_000_000, 300_000, 3_000_000]
            ),
            (
                ModelProvider::Qwen,
                qwen::QWEN3_8_MAX,
                [2_000_000, 6_000_000, 2_000_000, 2_000_000]
            ),
            (
                ModelProvider::Qwen,
                qwen::QWEN_PLUS,
                [400_000, 1_200_000, 80_000, 400_000]
            ),
            (
                ModelProvider::Qwen,
                qwen::QWEN3_8_FLASH,
                [150_000, 470_000, 150_000, 150_000]
            ),
            (
                ModelProvider::Qwen,
                qwen::QWEN3_7_FLASH,
                [30_000, 130_000, 6_000, 30_000]
            ),
            (
                ModelProvider::OpenAi,
                openai::GPT_6_1_SOL,
                [2_000_000, 10_000_000, 100_000, 2_500_000]
            ),
            (
                ModelProvider::OpenAi,
                openai::GPT_6_ASTRA,
                [10_000_000, 50_000_000, 1_000_000, 12_500_000]
            ),
            (
                ModelProvider::OpenAi,
                openai::GPT_6_LUNA,
                [100_000, 500_000, 10_000, 125_000]
            ),
            (
                ModelProvider::OpenAi,
                openai::GPT_5_3_CODEX,
                [1_750_000, 14_000_000, 175_000, 1_750_000]
            ),
        ]
    );
    assert_eq!(
        ModelProvider::ChatGpt.pricing(chatgpt::CHATGPT_GPT_6_LUNA),
        None
    );
    assert_eq!(
        ModelProvider::OpenAiCompatible.pricing("qwen3:latest"),
        None
    );
    assert_eq!(ModelProvider::OpenAi.pricing("gpt-unlisted"), None);
}

#[test]
fn declared_capabilities_match_each_client_wire_policy() {
    // Arrange
    let directory = tempfile::tempdir().expect("temporary directory");
    let auth_file = directory.path().join("chatgpt.json");
    save_chatgpt_sign_in(&auth_file);
    let auth_file = auth_file.to_string_lossy().into_owned();
    let image = TurnInput::image_probe();

    // Act
    let mismatched = cataloged_models()
        .into_iter()
        .filter(|(provider, model)| {
            let client = ModelConfiguration::new(*provider, *model)
                .base_url("https://models.example/v1")
                .client_from_environment(|name| {
                    Ok(if name == "CHATGPT_AUTH_FILE" {
                        auth_file.clone()
                    } else {
                        "test-key".to_string()
                    })
                })
                .expect("cataloged model should configure");
            let capabilities = provider.capabilities(model).expect("cataloged model");

            capabilities
                != Capabilities::NONE
                    .with_image_input(client.validate_input(&image).is_ok())
                    .with_reasoning(capabilities.reasoning())
                    // Native output: a schema that follows the conversation
                    // and a mode, or fallback, other than the prompt alone.
                    .with_structured_output(
                        !client.keeps_prefix_across_schemas()
                            && (client.structured_output() != Some(StructuredOutputMode::Prompt)
                                || client.structured_output_fallback().is_some()),
                    )
                    .with_tool_calls(true)
        })
        .collect::<Vec<_>>();

    // Assert
    assert_eq!(mismatched, []);
    assert_eq!(
        ModelProvider::OpenAiCompatible.capabilities("qwen3:latest"),
        Some(Capabilities::NONE.with_tool_calls(true))
    );
    assert_eq!(ModelProvider::Qwen.capabilities("qwen-unlisted"), None);
    assert!(
        !ModelProvider::Qwen
            .capabilities(qwen::QWEN3_7_FLASH)
            .expect("cataloged")
            .reasoning()
    );
}

#[test]
fn model_specs_carry_cataloged_profiles_limits_and_prices() {
    // Arrange
    let luna = (ModelProvider::OpenAi, openai::GPT_6_LUNA);
    let plan = (ModelProvider::ChatGpt, chatgpt::CHATGPT_GPT_6_1_SOL);
    let flash = (ModelProvider::Qwen, qwen::QWEN3_8_FLASH);
    let max = (ModelProvider::Qwen, qwen::QWEN3_8_MAX);
    let kimi = (ModelProvider::Kimi, kimi::KIMI_K3);
    let kimi_pro = (ModelProvider::Kimi, kimi::KIMI_K3_1_PRO);

    // Act
    let specs = [luna, plan, flash, max, kimi, kimi_pro].map(|(provider, model)| {
        provider
            .model_spec(model)
            .expect("cataloged model has a spec")
    });

    // Assert
    let [luna, plan, flash, max, kimi, kimi_pro] = specs;
    assert_eq!(kimi_pro.id(), &ModelId::new("kimi/kimi-k3.1-pro"));
    assert_eq!(kimi_pro.context_window(), Some(1_048_576));
    assert_eq!(kimi_pro.max_output(), Some(131_072));
    assert_eq!(
        kimi_pro.pricing(),
        ModelProvider::Kimi.pricing(kimi::KIMI_K3_1_PRO)
    );
    assert!(kimi_pro.capabilities().image_input());
    assert!(kimi_pro.capabilities().reasoning());
    assert!(kimi_pro.capabilities().tool_calls());
    assert!(!kimi_pro.capabilities().structured_output());
    assert_eq!(
        ModelProvider::Kimi.cost_tier(kimi::KIMI_K3_1_PRO),
        Some(CostTier::Standard)
    );
    assert_eq!(luna.id(), &ModelId::new("openai/gpt-6-luna"));
    assert_eq!(luna.provider(), Some(ModelProvider::OpenAi));
    assert_eq!(luna.context_window(), Some(1_050_000));
    assert_eq!(luna.max_output(), Some(128_000));
    assert_eq!(
        luna.pricing(),
        ModelProvider::OpenAi.pricing(openai::GPT_6_LUNA)
    );
    assert!(luna.capabilities().structured_output());
    assert!(luna.capabilities().image_input());
    assert!(luna.capabilities().tool_calls());
    assert_eq!(plan.context_window(), Some(500_000));
    assert_eq!(plan.max_output(), Some(128_000));
    assert_eq!(plan.pricing(), None);
    assert_eq!(flash.context_window(), Some(1_000_000));
    assert_eq!(flash.max_output(), Some(131_072));
    assert!(!flash.capabilities().structured_output());
    assert_eq!(max.profile(), None);
    assert_eq!(max.max_output(), None);
    assert_eq!(kimi.context_window(), Some(1_048_576));
    assert_eq!(kimi.max_output(), Some(131_072));
    assert!(kimi.pricing().is_some());
    assert_eq!(luna.max_concurrency(), None);
    assert_eq!(
        ModelProvider::OpenAiCompatible.model_spec("qwen3:latest"),
        None
    );
    assert_eq!(ModelProvider::OpenAi.model_spec("gpt-unlisted"), None);
    assert_eq!(
        ModelProvider::Muse
            .model_spec(muse::MUSE_SPARK_1_3_CONTRIBUTOR)
            .map(|spec| spec.max_output()),
        Some(Some(131_072))
    );
}

#[test]
fn claude_models_carry_built_in_prices_with_cache_rates() {
    // Arrange
    let provider = ModelProvider::Anthropic;

    // Act
    let prices = provider
        .known_models()
        .iter()
        .map(|model| {
            let pricing = provider.pricing(model).expect("Claude models are priced");

            (
                *model,
                pricing.source(),
                pricing.input_per_mtok_micro_usd(),
                pricing.output_per_mtok_micro_usd(),
                pricing.cache_read_per_mtok_micro_usd(),
                pricing.cache_write_per_mtok_micro_usd(),
            )
        })
        .collect::<Vec<_>>();
    let tiers = provider
        .known_models()
        .iter()
        .map(|model| provider.cost_tier_at(model, "http://127.0.0.1/v1"))
        .collect::<Vec<_>>();

    // Assert
    let built_in = PricingSource::BuiltIn;
    assert_eq!(
        prices,
        [
            (
                "claude-fable-5-2",
                built_in,
                8_000_000,
                40_000_000,
                200_000,
                10_000_000
            ),
            (
                "claude-opus-5-5",
                built_in,
                4_000_000,
                20_000_000,
                200_000,
                5_000_000
            ),
            (
                "claude-sonnet-5-5",
                built_in,
                2_000_000,
                10_000_000,
                100_000,
                2_500_000
            ),
            (
                "claude-haiku-5-5",
                built_in,
                100_000,
                500_000,
                10_000,
                125_000
            ),
        ]
    );
    assert_eq!(
        tiers,
        [
            Some(CostTier::Premium),
            Some(CostTier::Premium),
            Some(CostTier::Standard),
            Some(CostTier::Cheap)
        ]
    );
}

#[test]
fn anthropic_configures_claude_clients_from_an_api_key() {
    // Arrange
    let provider = ModelProvider::Anthropic;
    let api_key_only = |name: &str| {
        if name == anthropic::ANTHROPIC_API_KEY_ENV {
            Ok("claude-key".to_string())
        } else {
            Err(env::VarError::NotPresent)
        }
    };

    // Act
    let spec = provider
        .model_spec(anthropic::CLAUDE_OPUS_5_5)
        .expect("cataloged model has a spec");
    let client = ModelConfiguration::new(provider, anthropic::CLAUDE_OPUS_5_5)
        .client_from_environment(api_key_only)
        .expect("Anthropic defaults to its public endpoint");
    let missing_key = ModelConfiguration::new(provider, anthropic::CLAUDE_OPUS_5_5)
        .client_from_environment(missing_environment);
    let unlisted_profile = provider
        .declared_profile("claude-unlisted", missing_environment)
        .expect("unlisted models read no environment");

    // Assert
    assert_eq!(
        provider.known_models(),
        &[
            "claude-fable-5-2",
            "claude-opus-5-5",
            "claude-sonnet-5-5",
            "claude-haiku-5-5"
        ]
    );
    assert_eq!(provider.api_key_environment(), "ANTHROPIC_API_KEY");
    assert_eq!(provider.base_url_environment(), "ANTHROPIC_BASE_URL");
    assert_eq!(
        provider.default_base_url(),
        Some("https://api.anthropic.com/v1")
    );
    assert!(provider.requires_api_key());
    assert!(!provider.requires_sign_in());
    assert_eq!(spec.id(), &ModelId::new("anthropic/claude-opus-5-5"));
    assert_eq!(spec.context_window(), Some(1_000_000));
    assert_eq!(spec.max_output(), Some(128_000));
    assert!(spec.capabilities().structured_output());
    assert!(spec.capabilities().image_input());
    assert!(spec.capabilities().reasoning());
    assert_eq!(client.metadata().provider(), "anthropic");
    assert_eq!(
        client.profile().map(ModelProfile::context_window_tokens),
        Some(1_000_000)
    );
    assert_eq!(unlisted_profile, None);
    assert_eq!(provider.model_spec("claude-unlisted"), None);
    assert!(matches!(
        missing_key,
        Err(ModelConfigurationError::ApiKey {
            name: anthropic::ANTHROPIC_API_KEY_ENV
        })
    ));
}

#[test]
fn every_provider_is_enabled_with_every_family() {
    // Arrange and Act
    let disabled: Vec<_> = ModelProvider::all()
        .iter()
        .filter(|provider| !provider.is_enabled())
        .collect();

    // Assert
    assert!(disabled.is_empty(), "{disabled:?}");
}

#[test]
fn haiku_bills_five_times_its_prices_above_a_100k_token_prompt() {
    // Arrange
    let haiku = ModelProvider::Anthropic
        .pricing(anthropic::CLAUDE_HAIKU_5_5)
        .expect("Haiku is priced");

    // Act
    let short = haiku.for_prompt(100_000);
    let long = haiku.for_prompt(100_001);

    // Assert
    assert_eq!(haiku.source(), PricingSource::BuiltIn);
    assert_eq!(haiku.cost_tier(), CostTier::Cheap);
    assert_eq!(
        (
            short.input_per_mtok_micro_usd(),
            short.output_per_mtok_micro_usd(),
            short.cache_read_per_mtok_micro_usd(),
            short.cache_write_per_mtok_micro_usd()
        ),
        (100_000, 500_000, 10_000, 125_000)
    );
    assert_eq!(
        (
            long.input_per_mtok_micro_usd(),
            long.output_per_mtok_micro_usd(),
            long.cache_read_per_mtok_micro_usd(),
            long.cache_write_per_mtok_micro_usd(),
            long.source()
        ),
        (500_000, 2_500_000, 50_000, 625_000, PricingSource::BuiltIn)
    );
    // The other Claude models bill one price at any prompt length.
    let sonnet = ModelProvider::Anthropic
        .pricing(anthropic::CLAUDE_SONNET_5_5)
        .expect("Sonnet is priced");
    assert_eq!(sonnet.for_prompt(900_000), sonnet);
}

#[test]
fn gpt_6_2_models_bill_long_context_prices_above_a_272k_token_prompt() {
    // Arrange
    let models = [
        (
            openai::GPT_6_2_SOL,
            [2_000_000, 10_000_000, 100_000, 2_500_000],
            [4_000_000, 15_000_000, 200_000, 5_000_000],
        ),
        (
            openai::GPT_6_2_ASTRA,
            [8_000_000, 40_000_000, 400_000, 10_000_000],
            [16_000_000, 60_000_000, 800_000, 20_000_000],
        ),
    ];
    let prices = |pricing: Pricing| {
        [
            pricing.input_per_mtok_micro_usd(),
            pricing.output_per_mtok_micro_usd(),
            pricing.cache_read_per_mtok_micro_usd(),
            pricing.cache_write_per_mtok_micro_usd(),
        ]
    };

    for (model, short_prices, long_prices) in models {
        // Act
        let pricing = ModelProvider::OpenAi
            .pricing(model)
            .expect("GPT-6.2 models are priced");
        let short = pricing.for_prompt(272_000);
        let long = pricing.for_prompt(272_001);

        // Assert
        assert_eq!(pricing.source(), PricingSource::BuiltIn, "{model}");
        assert_eq!(prices(short), short_prices, "{model}");
        assert_eq!(prices(long), long_prices, "{model}");
        assert_eq!(long.source(), PricingSource::BuiltIn, "{model}");
    }
    // Earlier OpenAI models bill one price at any prompt length.
    let gpt_6_1_sol = ModelProvider::OpenAi
        .pricing(openai::GPT_6_1_SOL)
        .expect("GPT-6.1 Sol is priced");
    assert_eq!(gpt_6_1_sol.for_prompt(900_000), gpt_6_1_sol);
}

#[test]
fn anthropic_base_url_variable_takes_the_origin_or_the_versioned_url() {
    // Arrange
    let anthropic_urls = [
        ("https://proxy.example", "https://proxy.example/v1"),
        ("https://proxy.example/", "https://proxy.example/v1"),
        ("https://proxy.example/v1", "https://proxy.example/v1"),
        ("https://proxy.example/v1/", "https://proxy.example/v1/"),
    ];

    // Act
    let versioned =
        anthropic_urls.map(|(value, _)| ModelProvider::Anthropic.versioned(value.to_string()));
    let other = ModelProvider::Kimi.versioned("https://kimi.example".to_string());
    let minimax = ModelProvider::MiniMax.versioned("https://api.minimax.io/anthropic".to_string());

    // Assert
    assert_eq!(
        versioned,
        anthropic_urls.map(|(_, expected)| expected.to_string())
    );
    assert_eq!(other, "https://kimi.example");
    // MiniMax documents its Anthropic SDK root, which gains the version too.
    assert_eq!(minimax, "https://api.minimax.io/anthropic/v1");
    assert_eq!(
        ModelProvider::Anthropic.default_base_url(),
        Some(anthropic::DEFAULT_ANTHROPIC_BASE_URL)
    );
}

#[test]
fn configuration_treats_a_blank_required_key_as_missing() {
    for provider in ModelProvider::all()
        .iter()
        .filter(|provider| provider.requires_api_key())
    {
        // Arrange
        let model = provider.known_models()[0];

        // Act
        let error = ModelConfiguration::new(*provider, model)
            .base_url("https://provider.example/v1")
            .client_from_environment(|_| Ok("  ".to_string()))
            .err()
            .expect("a blank required key should be rejected");

        // Assert
        assert!(
            matches!(error, ModelConfigurationError::ApiKey { name } if name == provider.api_key_environment()),
            "{provider}: {error:?}"
        );
    }
}

/// Builds the specification of a preset whose configuration takes an API
/// key, a base URL, and a model, paired with the provider it serves.
#[cfg(all(
    feature = "providers-anthropic",
    feature = "providers-compat",
    feature = "providers-openai"
))]
macro_rules! keyed_preset {
    ($provider:expr, $preset:ident, $config:ident) => {
        (
            $provider,
            ProviderSpec::$preset($config {
                api_key: "key".to_string(),
                base_url: "http://localhost/v1".to_string(),
                model: "model".to_string(),
            }),
        )
    };
}

#[cfg(all(
    feature = "providers-anthropic",
    feature = "providers-compat",
    feature = "providers-openai"
))]
#[test]
fn stored_names_map_back_to_every_provider_the_presets_record() {
    // Arrange
    let recorded = [
        keyed_preset!(ModelProvider::Anthropic, anthropic, AnthropicConfig),
        (
            ModelProvider::ChatGpt,
            ProviderSpec::chatgpt(ChatGptConfig {
                auth_file: "auth.json".into(),
                base_url: "http://localhost/v1".to_string(),
                model: "model".to_string(),
            }),
        ),
        keyed_preset!(ModelProvider::DeepSeek, deepseek, DeepSeekConfig),
        keyed_preset!(ModelProvider::Gemini, gemini, GeminiConfig),
        keyed_preset!(ModelProvider::Kimi, kimi, KimiConfig),
        keyed_preset!(ModelProvider::MiniMax, minimax, MiniMaxConfig),
        keyed_preset!(ModelProvider::Muse, muse, MuseConfig),
        keyed_preset!(ModelProvider::OpenAi, openai, OpenAiConfig),
        (
            ModelProvider::OpenAiCompatible,
            ProviderSpec::openai_compatible(OpenAiCompatibleConfig {
                api_key: None,
                base_url: "http://localhost/v1".to_string(),
                model: "model".to_string(),
            }),
        ),
        keyed_preset!(ModelProvider::Qwen, qwen, QwenConfig),
        keyed_preset!(ModelProvider::Tencent, tencent, TencentConfig),
        keyed_preset!(ModelProvider::Zai, zai, ZaiConfig),
    ];

    // Act
    let restored = recorded
        .iter()
        .map(|(_, spec)| ModelProvider::from_stored_name(spec.name()))
        .collect::<Vec<_>>();
    let recorded_providers = recorded
        .iter()
        .map(|(provider, _)| Some(*provider))
        .collect::<Vec<_>>();

    // Assert
    assert_eq!(restored, recorded_providers);
    for provider in ModelProvider::all() {
        assert!(
            restored.contains(&Some(*provider)),
            "{provider} has no preset in this test"
        );
    }
}

#[test]
fn stored_names_reject_names_the_harness_does_not_write() {
    // Arrange
    let names = [
        "",
        "unknown",
        "kimi",
        "chatgpt",
        "OpenAI",
        "openai-compatible",
    ];

    // Act
    let restored = names.map(ModelProvider::from_stored_name);

    // Assert
    assert_eq!(restored, [None; 6]);
}
