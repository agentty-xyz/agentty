//! Web page and platform address validation tests.

use super::{is_direct_url, parse_page_url, parse_platform_url};

#[test]
fn page_url_needs_a_web_scheme_and_keeps_its_trailing_slash() {
    // Arrange
    let accepted = [
        (
            "https://platform.example/pages/",
            "https://platform.example/pages/",
        ),
        (" http://127.0.0.1:9/ ", "http://127.0.0.1:9/"),
        ("https://platform.example", "https://platform.example"),
        (
            "https://platform.example/device?user_code=BCDF-GHJK",
            "https://platform.example/device?user_code=BCDF-GHJK",
        ),
    ];
    let rejected = [
        "wss://platform.example/",
        "file:///etc/passwd",
        "javascript:alert(1)",
        "https://",
        "https:///path",
        "https://platform example",
        "https://platform.example/#fragment",
        "https://platform.example/?code=1#fragment",
        "https://platform.example/?code=1 2",
        "https://user@platform.example/",
        "https://platform.example/\u{1b}[2J",
        "https://platform.example/?code=\u{1b}",
    ];

    // Act
    let parsed: Vec<_> = accepted
        .iter()
        .map(|(value, _)| parse_page_url(value))
        .collect();
    let refused = rejected.iter().all(|value| parse_page_url(value).is_err());

    // Assert
    for ((_, expected), parsed) in accepted.iter().zip(parsed) {
        assert_eq!(parsed.as_deref(), Ok(*expected));
    }
    assert!(refused);
}

#[test]
fn platform_url_needs_https_except_on_this_computer() {
    // Arrange
    let accepted = [
        (
            "https://platform.agentty.xyz/",
            "https://platform.agentty.xyz",
        ),
        ("http://127.0.0.1:8080", "http://127.0.0.1:8080"),
        ("http://localhost/", "http://localhost"),
        ("http://[::1]:8080/base", "http://[::1]:8080/base"),
    ];
    let rejected = [
        "http://platform.example",
        "http://127.0.0.1.example",
        "http://http://localhost",
        "wss://platform.example",
        "https://user:secret@platform.example",
        "https://platform.example/?x=1",
        "platform.example",
    ];

    // Act
    let parsed: Vec<_> = accepted
        .iter()
        .map(|(value, _)| parse_platform_url(value))
        .collect();
    let refused: Vec<_> = rejected
        .iter()
        .map(|value| parse_platform_url(value))
        .collect();

    // Assert
    for ((_, expected), parsed) in accepted.iter().zip(parsed) {
        assert_eq!(parsed.as_deref(), Ok(*expected));
    }
    for refused in refused {
        assert_eq!(
            refused,
            Err(
                "expected a platform URL such as https://platform.agentty.xyz; plain http:// is \
                 accepted only for localhost"
                    .to_string()
            )
        );
    }
}

#[test]
fn only_a_platform_over_plain_http_on_this_machine_is_direct() {
    for (url, direct) in [
        ("http://127.0.0.1:4100/mcp/agentty", true),
        ("http://localhost:8080", true),
        ("http://[::1]:8080", true),
        ("https://127.0.0.1:8080", false),
        ("https://platform.example", false),
        ("http://platform.example", false),
        ("http://localhost.example", false),
    ] {
        // Act
        let answer = is_direct_url(url);

        // Assert
        assert_eq!(answer, direct, "{url}");
    }
}
