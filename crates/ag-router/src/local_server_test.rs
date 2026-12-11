//! Local server client construction tests.

use super::LocalServer;

#[test]
fn a_client_that_cannot_be_built_is_an_error_instead_of_a_panic() {
    // Arrange
    let builder = reqwest::Client::builder().use_preconfigured_tls(());

    // Act
    let error = LocalServer::with_builder("http://127.0.0.1:11434/v1", None, builder)
        .err()
        .expect("a client without usable TLS cannot be built");

    // Assert
    assert!(
        error
            .to_string()
            .starts_with("cannot build the HTTP client for model requests: "),
        "{error}"
    );
}
