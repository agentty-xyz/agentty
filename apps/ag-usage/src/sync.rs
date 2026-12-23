//! Sync's `report_usage` tool, called with one plain HTTP request each.

use std::net::IpAddr;
use std::time::Duration;

use ag_sync_types::usage::UsageReport;
use reqwest::Url;
use reqwest::header::ACCEPT;
use reqwest::redirect::Policy;
use serde_json::{Value, json};
use thiserror::Error;

/// The longest one call may take.
const CALL_TIMEOUT: Duration = Duration::from_secs(30);
/// The answers the transport may give; it refuses a request that does not
/// name both.
const ACCEPTED: &str = "application/json, text/event-stream";
/// The characters of a refusal that are shown.
const REFUSAL_MAX_CHARS: usize = 300;

/// Why no call can be made.
#[derive(Debug, Error)]
pub(crate) enum SetupError {
    /// The token must not go to this address. The reason does not quote it,
    /// since it may hold credentials.
    #[error(
        "the server's address must be an https URL, or an http one with a loopback host, without \
         credentials, query, or fragment"
    )]
    Address,
    /// No HTTP client can be built.
    #[error("cannot set up the HTTP client: {0}")]
    Client(#[from] reqwest::Error),
}

/// Why a call did nothing.
#[derive(Debug, Error)]
pub(crate) enum CallError {
    /// Sync answered, and refused this call.
    #[error("refused: {0}")]
    Refused(String),
    /// Sync did not answer as it should, so the next call would fail too.
    #[error("{0}")]
    Unanswered(String),
}

/// A project of a Sync server, called as one of its members.
pub(crate) struct Sync {
    client: reqwest::Client,
    project: String,
    token: String,
    url: Url,
}

impl Sync {
    /// Returns the project with the key `project` behind the MCP endpoint
    /// `url`, called with the member's `token`.
    ///
    /// # Errors
    ///
    /// Returns [`SetupError`] when the token would leave the machine in clear
    /// text, or when no HTTP client can be built.
    pub(crate) fn new(url: &str, project: String, token: String) -> Result<Self, SetupError> {
        let url = checked(url).ok_or(SetupError::Address)?;
        let _ = rustls::crypto::aws_lc_rs::default_provider().install_default();
        let is_plain = url.scheme() == "http";
        let mut builder = reqwest::Client::builder()
            .https_only(!is_plain)
            .redirect(Policy::none())
            .timeout(CALL_TIMEOUT);
        if is_plain {
            // A proxy would get the token in clear text.
            builder = builder.no_proxy();
        }
        let client = builder.build()?;

        Ok(Self {
            client,
            project,
            token,
            url,
        })
    }

    /// Reports `report` on the task `number`.
    ///
    /// # Errors
    ///
    /// Returns [`CallError`] unless Sync took the report.
    pub(crate) async fn report(&self, number: u64, report: &UsageReport) -> Result<(), CallError> {
        self.call(&json!({
            "active_seconds": report.figures.active_seconds,
            "as_of_ms": report.as_of_ms,
            "basis": report.basis,
            "cached_input_tokens": report.figures.cached_input_tokens,
            "input_tokens": report.figures.input_tokens,
            "label": report.label,
            "measured_by": report.measured_by,
            "model": report.model,
            "number": number,
            "output_tokens": report.figures.output_tokens,
            "project": self.project,
            "source": report.source,
        }))
        .await
    }

    /// Withdraws the member's report of `source` on the task `number`, if
    /// there is one.
    ///
    /// # Errors
    ///
    /// Returns [`CallError`] unless Sync took the call.
    pub(crate) async fn withdraw(&self, number: u64, source: &str) -> Result<(), CallError> {
        self.call(&json!({
            "number": number,
            "project": self.project,
            "remove": true,
            "source": source,
        }))
        .await
    }

    /// Calls `report_usage` with `arguments`. A refusal comes with the HTTP
    /// status of a success, so only the answer tells.
    async fn call(&self, arguments: &Value) -> Result<(), CallError> {
        let unanswered =
            |error: reqwest::Error| CallError::Unanswered(error.without_url().to_string());
        let answer = self
            .client
            .post(self.url.clone())
            .bearer_auth(&self.token)
            .header(ACCEPT, ACCEPTED)
            .json(&json!({
                "id": 1,
                "jsonrpc": "2.0",
                "method": "tools/call",
                "params": { "arguments": arguments, "name": "report_usage" },
            }))
            .send()
            .await
            .map_err(unanswered)?;
        let status = answer.status();
        if !status.is_success() {
            return Err(CallError::Unanswered(format!("Sync answered {status}")));
        }
        let answer: Value = answer.json().await.map_err(unanswered)?;
        if let Some(reason) = answer["error"]["message"].as_str() {
            return Err(CallError::Refused(shown(reason)));
        }
        let result = &answer["result"];
        if result["isError"] == true {
            let reason = result["content"][0]["text"].as_str().unwrap_or_default();

            return Err(CallError::Refused(shown(reason)));
        }
        if !result.is_object() {
            return Err(CallError::Unanswered(
                "Sync's answer holds no result".to_owned(),
            ));
        }

        Ok(())
    }
}

/// Returns the address `text` when a token may go there: over `https`, or over
/// `http` to this machine. It holds no credentials, query, or fragment.
fn checked(text: &str) -> Option<Url> {
    let url = Url::parse(text).ok()?;
    let is_loopback = url.host_str().is_some_and(|host| {
        host == "localhost"
            || host
                .trim_matches(['[', ']'])
                .parse::<IpAddr>()
                .is_ok_and(|address| address.is_loopback())
    });
    let is_private = url.scheme() == "https" || (url.scheme() == "http" && is_loopback);
    let is_bare = url.username().is_empty()
        && url.password().is_none()
        && url.query().is_none()
        && url.fragment().is_none();

    (is_private && is_bare).then_some(url)
}

/// Returns the start of `text`, which another program wrote, on one line and
/// without control characters.
fn shown(text: &str) -> String {
    let words: Vec<&str> = text.split_whitespace().collect();

    words
        .join(" ")
        .chars()
        .filter(|character| !character.is_control())
        .take(REFUSAL_MAX_CHARS)
        .collect()
}

#[cfg(test)]
#[path = "sync_test.rs"]
mod tests;
