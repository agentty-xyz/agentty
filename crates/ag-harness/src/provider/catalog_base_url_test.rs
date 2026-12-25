//! The base-URL rule of every built-in provider: a key goes to an `https`
//! URL or to this machine, and a refusal names the variable to change.

use std::env;

use super::{ModelConfiguration, ModelConfigurationError, ModelProvider};
use crate::chatgpt_sign_in_fixture::save_chatgpt_sign_in;
use crate::provider::InvalidBaseUrl;

/// Key no error may repeat.
const API_KEY: &str = "made-up-value";
const REMOTE: &str = "http://models.example/v1";

/// Returns the refusal of a client of `provider` with a key or a sign-in,
/// and `base_url` read from its variable or passed by the host, or `None`
/// when the client builds.
fn refusal(
    provider: ModelProvider,
    base_url: &str,
    is_explicit: bool,
) -> Option<ModelConfigurationError> {
    let directory = tempfile::tempdir().expect("temporary directory");
    let auth_file = directory.path().join("chatgpt.json");
    save_chatgpt_sign_in(&auth_file);
    let mut configuration = ModelConfiguration::new(provider, "model").auth_file(auth_file);
    if is_explicit {
        configuration = configuration.base_url(base_url);
    }

    configuration
        .client_from_environment(|name| {
            if name == provider.base_url_environment() && !is_explicit {
                Ok(base_url.to_string())
            } else if name == provider.api_key_environment() && !provider.requires_sign_in() {
                Ok(API_KEY.to_string())
            } else {
                Err(env::VarError::NotPresent)
            }
        })
        .err()
}

#[test]
fn every_provider_refuses_plain_http_to_another_machine() {
    for provider in ModelProvider::all() {
        for is_explicit in [false, true] {
            // Act
            let error = refusal(*provider, REMOTE, is_explicit).expect("a keyed client is refused");

            // Assert
            assert!(
                matches!(
                    error,
                    ModelConfigurationError::InvalidBaseUrl {
                        name,
                        reason: InvalidBaseUrl::CleartextKey,
                    } if name == provider.base_url_environment()
                ),
                "{provider}: {error:?}"
            );
            let message = error.to_string();
            assert!(
                message.contains(provider.base_url_environment()),
                "{message}"
            );
            assert!(message.contains("SSH tunnel"), "{message}");
            assert!(!message.contains("models.example"), "{message}");
            assert!(!format!("{error:?}{message}").contains(API_KEY));
        }
    }
}

#[test]
fn every_provider_accepts_https_and_loopback_with_a_key() {
    for provider in ModelProvider::all() {
        for base_url in [
            "https://models.example/v1",
            " https://models.example/v1/ ",
            "http://127.0.0.1:8080/v1",
            "http://localhost:8080/v1",
            "http://[::1]:8080/v1",
        ] {
            for is_explicit in [false, true] {
                // Act
                let error = refusal(*provider, base_url, is_explicit);

                // Assert
                assert!(error.is_none(), "{provider} {base_url}: {error:?}");
            }
        }
    }
}

#[test]
fn a_server_without_a_key_is_reached_over_plain_http() {
    for api_key in [None, Some(" ")] {
        let environment = |name: &str| match name {
            "OPENAI_COMPATIBLE_API_KEY" => {
                api_key.map(str::to_string).ok_or(env::VarError::NotPresent)
            }
            "OPENAI_COMPATIBLE_BASE_URL" => Ok(REMOTE.to_string()),
            _ => Err(env::VarError::NotPresent),
        };

        // Act
        let client = ModelConfiguration::new(ModelProvider::OpenAiCompatible, "model")
            .client_from_environment(environment);
        let server = ModelProvider::OpenAiCompatible.local_server(environment);

        // Assert
        assert!(client.is_ok(), "{:?}", client.err());
        assert!(matches!(server, Ok(Some(_))), "{:?}", server.err());
    }
}

#[test]
fn a_local_server_with_a_key_follows_the_same_rule() {
    // Arrange
    let server = |base_url: &str| {
        ModelProvider::OpenAiCompatible.local_server(|name| match name {
            "OPENAI_COMPATIBLE_API_KEY" => Ok(API_KEY.to_string()),
            "OPENAI_COMPATIBLE_BASE_URL" => Ok(base_url.to_string()),
            _ => Err(env::VarError::NotPresent),
        })
    };

    // Act
    let https = server("https://models.example/v1");
    let loopback = server("http://127.0.0.1:8080/v1");
    let error = server(REMOTE).err().expect("a keyed server is refused");

    // Assert
    assert!(matches!(https, Ok(Some(_))));
    assert!(matches!(loopback, Ok(Some(_))));
    assert!(matches!(
        error,
        ModelConfigurationError::InvalidBaseUrl {
            name: "OPENAI_COMPATIBLE_BASE_URL",
            reason: InvalidBaseUrl::CleartextKey,
        }
    ));
}

#[test]
fn a_base_url_that_is_none_is_refused_by_the_name_of_its_variable() {
    // Act
    let error = refusal(ModelProvider::Kimi, "models.example/v1", false)
        .expect("a URL without a scheme is refused");

    // Assert
    assert!(matches!(
        error,
        ModelConfigurationError::InvalidBaseUrl {
            name: "KIMI_BASE_URL",
            reason: InvalidBaseUrl::Malformed,
        }
    ));
}
