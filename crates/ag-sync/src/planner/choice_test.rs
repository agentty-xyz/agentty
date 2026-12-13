//! The planner's model choice: how `provider/model` parses, which catalog
//! entry and provider preset it selects, and what it refuses.

use std::str::FromStr;

use ag_harness::provider::{ModelProvider, ProviderSpec};

use super::{InvalidModelChoice, ModelChoice};

fn choice(text: &str) -> ModelChoice {
    ModelChoice::from_str(text).expect("a valid choice")
}

#[test]
fn a_provider_and_a_model_parse_and_display_as_they_were_given() {
    for text in [
        "anthropic/claude-sonnet-5-5",
        "deepseek/deepseek-flash",
        "gemini/gemini-4-neon",
        "kimi/kimi-k3",
        "minimax/MiniMax-M3.1-Flash",
        "muse/muse-spark-1.3",
        "openai/gpt-6",
        "openai-compatible/library/llama:8b",
        "qwen/qwen-plus",
        "tencent/hy4-flash",
        "zai/glm-5.3",
    ] {
        // Act
        let parsed = ModelChoice::from_str(text);

        // Assert
        assert_eq!(parsed.map(|choice| choice.to_string()), Ok(text.to_owned()));
    }
}

#[test]
fn a_value_that_is_not_a_provider_and_a_model_is_refused() {
    for text in ["", "muse", "muse/", "muse/muse spark", "muse/muse\tspark"] {
        // Act
        let parsed = ModelChoice::from_str(text);

        // Assert
        assert_eq!(parsed, Err(InvalidModelChoice::Malformed), "{text:?}");
    }
}

#[test]
fn a_provider_that_signs_in_or_is_unknown_is_refused() {
    for text in [
        "chatgpt/gpt-6",
        "nobody/model",
        "Muse/muse-spark-1.3",
        "/muse-spark-1.3",
    ] {
        // Act
        let parsed = ModelChoice::from_str(text);

        // Assert
        assert_eq!(parsed, Err(InvalidModelChoice::UnknownProvider), "{text}");
    }
}

#[test]
fn a_refusal_names_what_to_write() {
    // Act
    let malformed = InvalidModelChoice::Malformed.to_string();
    let unknown = InvalidModelChoice::UnknownProvider.to_string();

    // Assert
    assert!(malformed.contains("provider/model"));
    for provider in ModelProvider::all()
        .iter()
        .filter(|provider| !provider.requires_sign_in())
    {
        assert!(unknown.contains(provider.as_str()), "{provider}");
    }
    assert!(!unknown.contains("chatgpt"));
}

#[test]
fn every_provider_with_an_api_key_parses_and_builds_a_preset() {
    for provider in ModelProvider::all()
        .iter()
        .filter(|provider| !provider.requires_sign_in())
    {
        // Arrange
        let text = format!("{provider}/some-model");

        // Act
        let parsed = ModelChoice::from_str(&text);
        let spec = choice(&text).provider_spec(Some("https://models.example/v1"), "key".to_owned());

        // Assert
        assert_eq!(parsed.map(|choice| choice.provider), Ok(*provider));
        assert!(spec.is_ok(), "{provider}");
    }
}

#[test]
fn a_cataloged_model_keeps_its_list_prices() {
    // Act
    let spec = choice("muse/muse-spark-1.3-contributor").catalog_spec();

    // Assert
    assert_eq!(spec.id().as_str(), "muse/muse-spark-1.3-contributor");
    assert!(spec.pricing().is_some());
    assert_eq!(spec.provider(), Some(ModelProvider::Muse));
}

#[test]
fn a_model_the_catalog_does_not_list_has_no_price() {
    for text in ["muse/muse-next", "openai-compatible/llama3"] {
        // Act
        let spec = choice(text).catalog_spec();

        // Assert
        assert_eq!(spec.id().as_str(), text);
        assert!(spec.pricing().is_none(), "{text}");
        assert!(spec.capabilities().tool_calls(), "{text}");
    }
}

#[test]
fn every_provider_builds_its_preset_for_the_model_and_the_given_endpoint() {
    for (text, name) in [
        ("anthropic/claude-sonnet-5-5", "anthropic"),
        ("deepseek/deepseek-flash", "deepseek"),
        ("gemini/gemini-4-neon", "gcp.gemini"),
        ("kimi/kimi-k3", "moonshot_ai"),
        ("minimax/MiniMax-M3.1-Flash", "minimax"),
        ("muse/muse-spark-1.3", "meta"),
        ("openai/gpt-6", "openai"),
        ("openai-compatible/llama3", "openai_compatible"),
        ("qwen/qwen-plus", "alibaba_cloud"),
        ("tencent/hy4-flash", "tencent"),
        ("zai/glm-5.3", "zai"),
    ] {
        // Act
        let spec = choice(text).provider_spec(Some("https://models.example/v1"), "key".to_owned());

        // Assert
        let spec = spec.map_err(|error| error.to_string());
        assert_eq!(spec.as_ref().map(ProviderSpec::name), Ok(name), "{text}");
        assert_eq!(
            spec.as_ref().map(|spec| spec.model().map(str::to_owned)),
            Ok(text.split_once('/').map(|(_, model)| model.to_owned())),
            "{text}"
        );
    }
}

#[test]
fn a_provider_with_an_endpoint_of_its_own_needs_no_base_url() {
    // Act
    let spec = choice("muse/muse-spark-1.3").provider_spec(None, "key".to_owned());

    // Assert
    assert!(spec.is_ok());
}

#[test]
fn a_provider_with_no_endpoint_of_its_own_needs_a_base_url_and_never_names_the_key() {
    // Act
    let refused = choice("qwen/qwen-plus").provider_spec(None, "sk-narwhal".to_owned());

    // Assert
    let message = refused.err().map(|error| error.to_string());
    assert_eq!(
        message.as_deref(),
        Some("qwen has no endpoint of its own: give the planner a base URL")
    );
}

#[test]
fn a_provider_that_signs_in_has_no_preset() {
    // Arrange
    let chatgpt = ModelChoice {
        model: "gpt-6".to_owned(),
        provider: ModelProvider::ChatGpt,
    };

    // Act
    let refused = chatgpt.provider_spec(None, "key".to_owned());

    // Assert
    let message = refused.err().map(|error| error.to_string());
    assert_eq!(message.as_deref(), Some("chatgpt has no preset"));
}

#[test]
fn only_an_openai_compatible_model_goes_without_an_api_key() {
    for (text, requires) in [
        ("openai-compatible/qwen3:latest", false),
        ("openai/gpt-6", true),
        ("anthropic/claude-opus-5-5", true),
        ("muse/muse-spark-1.3", true),
    ] {
        // Act
        let required = choice(text).requires_api_key();

        // Assert
        assert_eq!(required, requires, "{text}");
    }
}

#[test]
fn a_cataloged_model_is_told_from_one_the_catalog_does_not_list() {
    // Act
    let listed = choice("anthropic/claude-opus-5-5").is_cataloged();
    let unlisted = choice("anthropic/claude-unlisted").is_cataloged();
    let local = choice("openai-compatible/qwen3:latest").is_cataloged();

    // Assert
    assert_eq!((listed, unlisted, local), (true, false, false));
}

#[test]
fn an_empty_key_of_an_openai_compatible_model_sends_no_authorization() {
    // Arrange
    let model = choice("openai-compatible/llama3");

    // Act
    let keyless = model.provider_spec(None, String::new());
    let keyed = model.provider_spec(None, "key".to_owned());

    // Assert
    let auth = |spec: Result<ProviderSpec, crate::BoxError>| {
        let text = format!("{:?}", spec.expect("a preset"));

        (text.contains("Bearer"), text.contains("auth: None"))
    };
    assert_eq!(auth(keyless), (false, true));
    assert_eq!(auth(keyed), (true, false));
}
