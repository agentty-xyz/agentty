//! Provider catalog unit tests for builds that omit a client family.

#[cfg(feature = "providers-openai")]
use std::path::PathBuf;

use super::{Credential, ModelConfiguration, ModelConfigurationError, ModelProvider};

/// Returns the providers whose client family this build omits.
fn disabled_providers() -> Vec<ModelProvider> {
    ModelProvider::all()
        .iter()
        .copied()
        .filter(|provider| !provider.is_enabled())
        .collect()
}

#[test]
fn only_the_compiled_family_is_enabled() {
    // Arrange
    let has_anthropic = cfg!(feature = "providers-anthropic");
    let has_compat = cfg!(feature = "providers-compat");
    let has_openai = cfg!(feature = "providers-openai");
    let expected = [
        (ModelProvider::Muse, has_compat),
        (ModelProvider::Kimi, has_compat),
        (ModelProvider::Qwen, has_compat),
        (ModelProvider::DeepSeek, has_compat),
        (ModelProvider::Zai, has_compat),
        (ModelProvider::MiniMax, has_anthropic),
        (ModelProvider::Tencent, has_compat),
        (ModelProvider::Gemini, has_compat),
        (ModelProvider::OpenAi, has_openai),
        (ModelProvider::ChatGpt, has_openai),
        (ModelProvider::Anthropic, has_anthropic),
        (ModelProvider::OpenAiCompatible, has_compat),
    ]
    .into_iter()
    .filter_map(|(provider, enabled)| (!enabled).then_some(provider))
    .collect::<Vec<_>>();

    // Act
    let disabled = disabled_providers();

    // Assert
    assert_eq!(disabled, expected);
}

#[test]
fn stored_names_of_disabled_providers_are_not_recognized() {
    // Arrange
    let written = [
        ("meta", ModelProvider::Muse),
        ("moonshot_ai", ModelProvider::Kimi),
        ("alibaba_cloud", ModelProvider::Qwen),
        ("deepseek", ModelProvider::DeepSeek),
        ("zai", ModelProvider::Zai),
        ("minimax", ModelProvider::MiniMax),
        ("tencent", ModelProvider::Tencent),
        ("gcp.gemini", ModelProvider::Gemini),
        ("openai", ModelProvider::OpenAi),
        ("openai_chatgpt", ModelProvider::ChatGpt),
        ("anthropic", ModelProvider::Anthropic),
        ("openai_compatible", ModelProvider::OpenAiCompatible),
    ];

    // Act
    let restored = written.map(|(name, _)| ModelProvider::from_stored_name(name));

    // Assert
    assert_eq!(
        restored,
        written.map(|(_, provider)| provider.is_enabled().then_some(provider))
    );
}

#[test]
fn disabled_provider_fails_before_reading_the_environment() {
    for provider in disabled_providers() {
        // Arrange
        let model = provider
            .known_models()
            .first()
            .copied()
            .unwrap_or("served-model");
        let mut lookups = Vec::new();

        // Act
        let result = ModelConfiguration::new(provider, model).client_from_environment(|name| {
            lookups.push(name.to_string());

            Ok("configured".to_string())
        });

        // Assert
        let error = result.err().expect("the provider should be disabled");
        assert!(
            matches!(error, ModelConfigurationError::ProviderDisabled { provider: disabled } if disabled == provider),
            "{error:?}"
        );
        assert_eq!(
            error.to_string(),
            format!("{provider} support is not compiled in; enable its `providers-*` feature")
        );
        assert!(lookups.is_empty(), "{provider} read {lookups:?}");
    }
}

#[test]
fn disabled_provider_builds_no_client_from_any_credential() {
    for provider in disabled_providers() {
        let credentials = vec![
            Credential::ApiKey(Some("provider-key".to_string())),
            #[cfg(feature = "providers-openai")]
            Credential::SignIn(PathBuf::from("chatgpt.json")),
        ];
        for credential in credentials {
            // Arrange
            let base_url = "https://provider.example/v1".to_string();

            // Act
            let result = provider.client(credential, base_url, "served-model".to_string(), true);

            // Assert
            assert!(
                matches!(result, Err(ModelConfigurationError::ProviderDisabled { provider: disabled }) if disabled == provider),
                "{provider} should be disabled"
            );
        }
    }
}
