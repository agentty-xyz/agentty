//! The model choice: how `provider/model` parses and displays, what it
//! refuses, and what its provider and the catalog say about it.

use std::str::FromStr;

use super::{InvalidModelChoice, ModelChoice};
use crate::provider::ModelProvider;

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
fn every_provider_with_an_api_key_parses() {
    for provider in ModelProvider::all()
        .iter()
        .filter(|provider| !provider.requires_sign_in())
    {
        // Act
        let parsed = ModelChoice::from_str(&format!("{provider}/some-model"));

        // Assert
        assert_eq!(parsed.as_ref().map(ModelChoice::provider), Ok(*provider));
        assert_eq!(parsed.as_ref().map(ModelChoice::model), Ok("some-model"));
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
fn says_what_each_provider_needs() {
    // Arrange
    let cataloged = choice("muse/muse-spark-1.3-contributor");
    let local = choice("openai-compatible/example-model");
    let regional = choice("qwen/qwen-plus");

    // Act
    let needs = [&cataloged, &local, &regional]
        .map(|choice| (choice.requires_api_key(), choice.has_default_base_url()));

    // Assert
    assert_eq!(needs, [(true, true), (false, true), (true, false)]);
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
fn a_cataloged_model_is_told_from_one_the_catalog_does_not_list() {
    // Act
    let listed = choice("anthropic/claude-opus-5-5").is_cataloged();
    let unlisted = choice("anthropic/claude-unlisted").is_cataloged();
    let local = choice("openai-compatible/qwen3:latest").is_cataloged();

    // Assert
    assert_eq!((listed, unlisted, local), (true, false, false));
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
