//! The base-URL check: what it accepts, what it refuses, and when a key may
//! go over plain `http`.

use super::{InvalidBaseUrl, checked_base_url, is_direct_url, is_loopback_host};

#[test]
fn an_https_url_is_accepted_without_its_trailing_slash() {
    for (text, expected) in [
        ("https://api.example.com/v1", "https://api.example.com/v1"),
        ("https://api.example.com/v1/", "https://api.example.com/v1"),
        ("https://api.example.com", "https://api.example.com"),
    ] {
        // Act
        let checked = checked_base_url(text, true);

        // Assert
        assert_eq!(checked, Ok(expected), "{text}");
    }
}

#[test]
fn plain_http_is_accepted_at_a_loopback_address_with_a_key() {
    for text in [
        "http://localhost:8080/v1",
        "http://127.0.0.1:8080",
        "http://[::1]:8080/v1",
    ] {
        // Act
        let checked = checked_base_url(text, true);

        // Assert
        assert_eq!(checked, Ok(text), "{text}");
    }
}

#[test]
fn plain_http_beyond_loopback_is_accepted_only_without_a_key() {
    // Act
    let keyed = checked_base_url("http://models.internal:8080/v1", true);
    let keyless = checked_base_url("http://models.internal:8080/v1", false);

    // Assert
    assert_eq!(keyed, Err(InvalidBaseUrl::CleartextKey));
    assert_eq!(keyless, Ok("http://models.internal:8080/v1"));
}

#[test]
fn text_that_is_not_a_base_url_is_refused() {
    for text in [
        "",
        "api.example.com/v1",
        "/v1",
        "ftp://api.example.com",
        "file:///etc/passwd",
        "mailto:someone@example.com",
        "https://user@api.example.com/v1",
        "https://user:secret@api.example.com/v1",
        "https://:secret@api.example.com/v1",
        "https://api.example.com/v1?key=1",
        "https://api.example.com/v1?",
        "https://api.example.com/v1#section",
        "https://api.example.com/v1#",
        "https://",
        " https://api.example.com/v1",
        "https://api.example.com/v1 ",
        "https://api.example.com/v1\n",
        "https://api.exa\tmple.com/v1",
        "https:api.example.com/v1",
        "https:/api.example.com/v1",
        "https:\\\\api.example.com/v1",
    ] {
        // Act
        let checked = checked_base_url(text, false);

        // Assert
        assert_eq!(checked, Err(InvalidBaseUrl::Malformed), "{text:?}");
    }
}

#[test]
fn a_refusal_says_what_to_fix() {
    // Act
    let malformed = InvalidBaseUrl::Malformed.to_string();
    let cleartext = InvalidBaseUrl::CleartextKey.to_string();

    // Assert
    assert!(malformed.contains("http or https URL"));
    assert!(cleartext.contains("plain http"));
}

#[test]
fn only_this_machine_is_loopback() {
    for (host, loopback) in [
        ("localhost", true),
        ("localhost.", true),
        ("127.0.0.1", true),
        ("127.1.2.3", true),
        ("::1", true),
        ("[::1]", true),
        ("0.0.0.0", false),
        ("192.168.1.10", false),
        ("localhost.example.com", false),
        ("localhost..", false),
        ("example.com", false),
        ("", false),
        // An IPv4-mapped address is refused; the plain IPv4 form is the one
        // to write.
        ("[::ffff:127.0.0.1]", false),
    ] {
        // Act
        let answer = is_loopback_host(host);

        // Assert
        assert_eq!(answer, loopback, "{host:?}");
    }
}

#[test]
fn only_plain_http_to_loopback_is_direct() {
    for (url, direct) in [
        ("http://127.0.0.1:8000/v1", true),
        ("http://LOCALHOST:11434/v1/chat/completions?key=value", true),
        ("http://[::1]:8000/v1", true),
        ("https://127.0.0.1:8000/v1", false),
        ("http://192.168.1.10:8000/v1", false),
        ("http://localhost.example.com/v1", false),
        ("https://api.example.com/v1", false),
        ("not a URL", false),
    ] {
        // Act
        let answer = is_direct_url(url);

        // Assert
        assert_eq!(answer, direct, "{url:?}");
    }
}
