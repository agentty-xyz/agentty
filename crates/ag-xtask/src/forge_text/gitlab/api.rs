//! GitLab calls through the `glab` command, retried the ways the forge needs:
//! a merge request that is still being checked, and a rate limit.

use serde_json::{Value, json};

use crate::forge_text::confine::Repository;
use crate::forge_text::github::excerpt;
use crate::forge_text::host::Host;
use crate::validation::error_text;

/// Attempts of one REST call.
const API_ATTEMPTS: u64 = 10;

/// Attempts of one GraphQL call.
const GRAPHQL_ATTEMPTS: u64 = 6;

/// Items GitLab returns in one page.
const PAGE_SIZE: usize = 100;

/// How a failed call is handled.
#[derive(Debug, PartialEq)]
pub(super) enum Failure {
    /// The merge request is not ready to merge yet, or changed meanwhile.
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
        let status = |code: &str| message.contains(&format!("http {code}"));
        let throttled = ["429", "500", "502", "503", "504"]
            .iter()
            .any(|code| status(code));
        if ["405", "406", "409", "422"].iter().any(|code| status(code)) {
            Self::Conflict
        } else if throttled || message.contains("rate limit") || message.contains("timeout") {
            Self::Throttled
        } else {
            Self::Fatal
        }
    }
}

/// The GitLab API of one project behind the host's `glab`.
pub(super) struct Gitlab<'host> {
    host: &'host dyn Host,
    project: String,
    slug: String,
}

impl<'host> Gitlab<'host> {
    pub(super) fn new(host: &'host dyn Host, repository: &Repository) -> Self {
        let slug = repository.slug();

        Self {
            host,
            project: slug.replace('/', "%2F"),
            slug,
        }
    }

    /// `owner/name`, as the project's full path.
    pub(super) fn slug(&self) -> &str {
        &self.slug
    }

    /// Calls a REST endpoint of the project and returns its JSON body, or
    /// `null` for none.
    ///
    /// # Errors
    /// Returns an error when `glab` cannot run, the call keeps failing, or it
    /// fails in a way a repeat cannot fix.
    pub(super) fn rest(
        &self,
        method: &str,
        tail: &str,
        payload: Option<&Value>,
    ) -> Result<Value, String> {
        self.global(
            method,
            &format!("projects/{}/{tail}", self.project),
            payload,
        )
    }

    /// Calls a REST endpoint outside the project, such as `version`.
    ///
    /// # Errors
    /// Returns an error when `glab` cannot run or the call keeps failing.
    pub(super) fn global(
        &self,
        method: &str,
        path: &str,
        payload: Option<&Value>,
    ) -> Result<Value, String> {
        let mut arguments = ["api", "-X", method, path].map(String::from).to_vec();
        if payload.is_some() {
            arguments
                .extend(["--input", "-", "-H", "Content-Type: application/json"].map(String::from));
        }
        let input = payload.map_or_else(String::new, Value::to_string);
        for attempt in 0..API_ATTEMPTS {
            let output = self.host.run("glab", &arguments, &input)?;
            if output.success {
                return parse_body(&output.stdout);
            }
            let message = format!("{}{}", output.stderr, output.stdout);
            match Failure::of(&message) {
                Failure::Conflict => self.host.sleep(4 + attempt * 2),
                Failure::Throttled => self.host.sleep(30 * (attempt + 1)),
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

    /// Runs a GraphQL query and returns its `data`.
    ///
    /// # Errors
    /// Returns an error when `glab` cannot run or the query keeps failing.
    pub(super) fn graphql(&self, query: &str) -> Result<Value, String> {
        let arguments = [
            "api",
            "graphql",
            "--input",
            "-",
            "-H",
            "Content-Type: application/json",
        ]
        .map(String::from);
        let input = json!({ "query": query }).to_string();
        let mut stderr = String::new();
        for attempt in 0..GRAPHQL_ATTEMPTS {
            let output = self.host.run("glab", &arguments, &input)?;
            if output.success {
                let body = parse_body(&output.stdout)?;
                if body.get("errors").is_none() {
                    return Ok(body.get("data").cloned().unwrap_or_default());
                }
                stderr = body["errors"].to_string();
            } else {
                stderr = output.stderr;
            }
            self.host.sleep(10 * (attempt + 1));
        }

        Err(format!("graphql kept failing: {}", excerpt(&stderr, 300)))
    }

    /// Reads every page of a list endpoint of the project.
    ///
    /// # Errors
    /// Returns an error when a page cannot be read or is not a list.
    pub(super) fn paginated(&self, tail: &str) -> Result<Vec<Value>, String> {
        let separator = if tail.contains('?') { '&' } else { '?' };
        let mut items = Vec::new();
        for page in 1.. {
            let path = format!("{tail}{separator}per_page={PAGE_SIZE}&page={page}");
            let Value::Array(chunk) = self.rest("GET", &path, None)? else {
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

    /// Renders `text` as GitLab Flavored Markdown in the project.
    ///
    /// # Errors
    /// Returns an error when the call fails or answers no HTML.
    pub(super) fn markdown(&self, text: &str) -> Result<String, String> {
        let payload = json!({ "text": text, "gfm": true, "project": self.slug });
        let answer = self.global("POST", "markdown", Some(&payload))?;

        answer
            .get("html")
            .and_then(Value::as_str)
            .map(str::to_string)
            .ok_or_else(|| "The markdown answer has no html".to_string())
    }
}

/// Parses a response body; an empty one is `null`.
fn parse_body(body: &str) -> Result<Value, String> {
    if body.trim().is_empty() {
        return Ok(Value::Null);
    }

    serde_json::from_str(body).map_err(error_text)
}

#[cfg(test)]
#[path = "api_test.rs"]
mod tests;
