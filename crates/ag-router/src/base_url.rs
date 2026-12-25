//! The one check of a model API's base URL, which every request goes through
//! and a host applies to its settings.

use std::net::IpAddr;

use reqwest::ClientBuilder;
use thiserror::Error;
use url::Url;

/// What a base URL must be, as an error says it without quoting the URL.
pub(crate) const BASE_URL_REQUIREMENT: &str =
    "base URL must be an absolute http(s) URL without credentials, query, or fragment";
/// What a base URL must be when a key goes with it, as an error says it.
pub(crate) const KEYED_BASE_URL_REQUIREMENT: &str =
    "base URL must use https or a loopback address when a key goes with it";

/// Why a base URL is refused. Neither reason quotes the URL, which may hold
/// credentials.
#[derive(Clone, Copy, Debug, Eq, Error, PartialEq)]
pub enum InvalidBaseUrl {
    /// It is not an `http` or `https` URL with a host and without
    /// credentials, query, or fragment.
    #[error(
        "not an http or https URL such as https://api.example.com/v1, without credentials, query, \
         or fragment"
    )]
    Malformed,
    /// It would send a key over plain `http` to an address that is not
    /// loopback.
    #[error(
        "a key is sent over plain http only to this machine: use an https URL, a loopback address \
         such as the local end of an SSH tunnel, or no key"
    )]
    CleartextKey,
}

impl InvalidBaseUrl {
    /// Returns what the refused base URL must be, for an error about a
    /// provider's configuration.
    pub(crate) const fn requirement(self) -> &'static str {
        match self {
            Self::Malformed => BASE_URL_REQUIREMENT,
            Self::CleartextKey => KEYED_BASE_URL_REQUIREMENT,
        }
    }
}

/// Returns `text` without a trailing slash when it is a base URL: an `http`
/// or `https` URL written as `<scheme>://<host>`, with no whitespace, control
/// character, or backslash the parser would rewrite, without credentials,
/// query, or fragment, and, when a key goes with it, not plain `http` beyond
/// loopback. An empty `text` is malformed; a host that treats an empty
/// setting as unset filters it first.
///
/// # Errors
///
/// Returns [`InvalidBaseUrl`] for a URL that is refused.
pub fn checked_base_url(text: &str, has_key: bool) -> Result<&str, InvalidBaseUrl> {
    parsed_base_url(text, has_key)?;

    Ok(text.trim_end_matches('/'))
}

/// Returns `text` parsed when [`checked_base_url`] accepts it.
///
/// # Errors
///
/// Returns [`InvalidBaseUrl`] for a URL that is refused.
pub(crate) fn parsed_base_url(text: &str, has_key: bool) -> Result<Url, InvalidBaseUrl> {
    let url = Url::parse(text)
        .ok()
        .filter(|url| {
            matches!(url.scheme(), "http" | "https")
                && url.username().is_empty()
                && url.password().is_none()
                && url.query().is_none()
                && url.fragment().is_none()
        })
        .ok_or(InvalidBaseUrl::Malformed)?;
    let host = url.host_str().ok_or(InvalidBaseUrl::Malformed)?;
    let written_as_parsed = !text
        .chars()
        .any(|character| character.is_whitespace() || character.is_control() || character == '\\')
        && text
            .split_once("://")
            .is_some_and(|(scheme, _)| scheme.eq_ignore_ascii_case(url.scheme()));
    if !written_as_parsed {
        return Err(InvalidBaseUrl::Malformed);
    }
    if url.scheme() == "http" && has_key && !is_loopback_host(host) {
        return Err(InvalidBaseUrl::CleartextKey);
    }

    Ok(url)
}

/// Returns whether a request to `url` goes straight to its address when a
/// proxy is configured: over plain `http` to a loopback host, as
/// [`is_loopback_host`] decides, which only this machine reaches. A client
/// that sends to such a URL is built without a proxy.
pub fn is_direct_url(url: &str) -> bool {
    Url::parse(url)
        .is_ok_and(|url| url.scheme() == "http" && url.host_str().is_some_and(is_loopback_host))
}

/// Returns `builder` for a client that sends only to `base_url`: without a
/// proxy when [`is_direct_url`] holds, otherwise unchanged.
pub(crate) fn client_builder_for(base_url: &str, builder: ClientBuilder) -> ClientBuilder {
    if is_direct_url(base_url) {
        builder.no_proxy()
    } else {
        builder
    }
}

/// Returns whether `host` names this machine: `localhost`, with or without a
/// trailing dot, or a loopback IP address, with or without the brackets of an
/// IPv6 literal.
pub fn is_loopback_host(host: &str) -> bool {
    matches!(host, "localhost" | "localhost.")
        || host
            .trim_matches(['[', ']'])
            .parse::<IpAddr>()
            .is_ok_and(|address| address.is_loopback())
}

#[cfg(test)]
#[path = "base_url_test.rs"]
mod tests;
