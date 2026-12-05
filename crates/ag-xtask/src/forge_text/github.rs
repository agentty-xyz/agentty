//! GitHub calls through the `gh` command, retried the ways the forge needs:
//! a pull request that is still being computed, and a rate limit.

use serde_json::{Value, json};

use crate::forge_text::host::Host;
use crate::validation::error_text;

/// Attempts of one REST call.
const API_ATTEMPTS: u64 = 10;

/// Attempts of one GraphQL call.
const GRAPHQL_ATTEMPTS: u64 = 6;

/// Items GitHub returns in one page.
const PAGE_SIZE: usize = 100;

/// How a failed REST call of either forge is handled.
#[derive(Debug, PartialEq)]
pub(super) enum Failure {
    /// The pull or merge request is not ready to merge yet, or changed
    /// meanwhile.
    Conflict,
    /// The forge refused for a moment.
    Throttled,
    /// The call will not succeed by being repeated.
    Fatal,
}

impl Failure {
    /// Reads a failed call's output.
    pub(super) fn of(message: &str) -> Self {
        let message = message.to_lowercase();
        let throttled = ["rate limit", "abuse", "secondary", "502", "503", "timeout"];
        if message.contains("modified") || message.contains("not mergeable") {
            Self::Conflict
        } else if throttled.iter().any(|word| message.contains(word)) {
            Self::Throttled
        } else {
            Self::Fatal
        }
    }
}

/// The GitHub API behind the host's `gh`.
pub(super) struct Github<'host> {
    host: &'host dyn Host,
}

impl<'host> Github<'host> {
    pub(super) fn new(host: &'host dyn Host) -> Self {
        Self { host }
    }

    /// Calls a REST endpoint and returns its JSON body, or `null` for none.
    ///
    /// # Errors
    /// Returns an error when `gh` cannot run, the call keeps failing, or it
    /// fails in a way a repeat cannot fix.
    pub(super) fn api(
        &self,
        method: &str,
        path: &str,
        payload: Option<&Value>,
    ) -> Result<Value, String> {
        let mut arguments = ["api", "-X", method, path].map(String::from).to_vec();
        if payload.is_some() {
            arguments.extend(["--input", "-"].map(String::from));
        }
        let input = payload.map_or_else(String::new, Value::to_string);

        retried(
            self.host,
            "gh",
            &arguments,
            &input,
            (method, path),
            Failure::of,
        )
    }

    /// Runs a GraphQL query and returns its `data`.
    ///
    /// # Errors
    /// Returns an error when `gh` cannot run or the query keeps failing.
    pub(super) fn graphql(&self, query: &str, variables: &Value) -> Result<Value, String> {
        let arguments = ["api", "graphql", "--input", "-"].map(String::from);
        let input = json!({ "query": query, "variables": variables }).to_string();
        let mut stderr = String::new();
        for attempt in 0..GRAPHQL_ATTEMPTS {
            let output = self.host.run("gh", &arguments, &input)?;
            if output.success {
                let body = parse_body(&output.stdout)?;

                return Ok(body.get("data").cloned().unwrap_or_default());
            }
            stderr = output.stderr;
            self.host.sleep(10 * (attempt + 1));
        }

        Err(format!("graphql kept failing: {}", excerpt(&stderr, 300)))
    }

    /// Reads every page of a list endpoint; `key` names the array inside an
    /// object that wraps the items.
    ///
    /// # Errors
    /// Returns an error when a page cannot be read or is not a list.
    pub(super) fn paginated(
        &self,
        repository: &str,
        tail: &str,
        key: Option<&str>,
    ) -> Result<Vec<Value>, String> {
        let separator = if tail.contains('?') { '&' } else { '?' };
        let mut items = Vec::new();
        for page in 1.. {
            let path =
                format!("repos/{repository}/{tail}{separator}per_page={PAGE_SIZE}&page={page}");
            let body = self.api("GET", &path, None)?;
            let chunk = match key {
                Some(key) => body.get(key).cloned().unwrap_or_default(),
                None => body,
            };
            let Value::Array(chunk) = chunk else {
                return Err(format!("{path} did not return a list"));
            };
            let last = chunk.len() < PAGE_SIZE;
            items.extend(chunk);
            if last {
                break;
            }
        }

        Ok(items)
    }
}

/// Runs a REST call of `program` for `(method, path)`, repeating it as
/// `failure` reads each failed answer.
///
/// # Errors
/// Returns an error when the program cannot run, the call keeps failing, or it
/// fails in a way a repeat cannot fix.
pub(super) fn retried(
    host: &dyn Host,
    program: &str,
    arguments: &[String],
    input: &str,
    (method, path): (&str, &str),
    failure: fn(&str) -> Failure,
) -> Result<Value, String> {
    for attempt in 0..API_ATTEMPTS {
        let output = host.run(program, arguments, input)?;
        if output.success {
            return parse_body(&output.stdout);
        }
        let message = format!("{}{}", output.stderr, output.stdout);
        match failure(&message) {
            Failure::Conflict => host.sleep(4 + attempt * 2),
            Failure::Throttled => host.sleep(30 * (attempt + 1)),
            Failure::Fatal => {
                let last = path.rsplit('/').next().unwrap_or(path);

                return Err(format!(
                    "{method} {last} failed: {}",
                    excerpt(&message, 600)
                ));
            }
        }
    }

    Err(format!("{method} {path} kept failing"))
}

/// Parses a response body; an empty one is `null`.
pub(super) fn parse_body(body: &str) -> Result<Value, String> {
    if body.trim().is_empty() {
        return Ok(Value::Null);
    }

    serde_json::from_str(body).map_err(error_text)
}

/// The first `limit` characters of `text`, trimmed.
pub(super) fn excerpt(text: &str, limit: usize) -> String {
    text.trim().chars().take(limit).collect()
}

#[cfg(test)]
#[path = "github_test.rs"]
mod tests;
