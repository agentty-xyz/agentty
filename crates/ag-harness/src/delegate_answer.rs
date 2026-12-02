//! The structured answer of a delegated child: a summary with the
//! worktree lines that support it, each checked against its file before the
//! delegating model sees the answer.

use std::fmt::Write as _;
use std::num::{NonZeroU64, NonZeroUsize};

use serde::Deserialize;
use serde_json::{Value, json};

use crate::read::ReadTool;
use crate::schema_contract::{self, DELEGATE_ANSWER_MAX_QUOTE_CHARS};
use crate::tool::ReadArguments;

/// Bytes a quote must have to verify as a part of its line; a shorter
/// quote verifies only as the whole line, so a few common characters do
/// not pass on almost any line.
const MIN_PARTIAL_QUOTE_BYTES: usize = 8;

/// Ends a summary cut to fit the answer-size cap.
const CUT_MARK: &str = "…";

/// Hint of an unverified answer.
const UNVERIFIED_HINT: &str = "The harness could not confirm this answer against the worktree. A \
                               location with `\"verified\": false` does not match its file, and \
                               an answer without locations cites nothing. Check the cited places \
                               yourself before relying on them.";

/// Mismatch of an answer that says it found something and cites nothing.
const UNCITED: &str = "The answer has `found` set to true and cites no location.";

/// The answer of a delegated child, as its output schema
/// ([`schema_contract::delegate_answer_schema`]) shapes it.
#[derive(Debug, Deserialize)]
pub(crate) struct DelegateAnswer {
    found: bool,
    locations: Vec<Location>,
    summary: String,
}

impl DelegateAnswer {
    /// Reads the answer from a child's final `output`, or returns `None`
    /// for output that is no answer, as an answer cut short at the output
    /// limit is.
    pub(crate) fn parse(output: Value) -> Option<Self> {
        serde_json::from_value(output).ok()
    }

    /// Checks every location against the worktree `reader` reads. Each
    /// check is one `read` of one line, under that tool's path rules and
    /// bounds, so it scans at most what one `read` call may; the answer's
    /// schema bounds how many there are. No failure to read is an error:
    /// the location then does not match.
    pub(crate) async fn verify(&self, reader: &ReadTool) -> Verification {
        let mut mismatches = Vec::with_capacity(self.locations.len());
        for location in &self.locations {
            mismatches.push(location.mismatch(reader).await);
        }

        Verification {
            mismatches,
            uncited: self.found && self.locations.is_empty(),
        }
    }

    /// Returns the request-only feedback that asks the child to answer
    /// again after `verification` failed: each location that did not match
    /// with what the harness found there.
    pub(crate) fn correction(&self, verification: &Verification) -> String {
        let mut feedback = "[harness] Your answer does not match the worktree:".to_string();
        for (location, mismatch) in self.locations.iter().zip(&verification.mismatches) {
            if let Some(mismatch) = mismatch {
                let (path, line) = (&location.path, location.line);
                let _ = write!(feedback, "\n- `{path}` line {line}: {mismatch}");
            }
        }
        if verification.uncited {
            feedback.push_str("\n- ");
            feedback.push_str(UNCITED);
        }
        feedback.push_str(
            "\nAnswer again in the same format. Copy each quote exactly from its line, reading \
             the file again if you are unsure. Drop a location you cannot support, and set \
             `found` to false if nothing supports the answer.",
        );

        feedback
    }

    /// Renders the result of the `delegate` call this answer and its
    /// `verification` give the delegating model, as JSON of at most
    /// `max_bytes`: locations are dropped from the end and counted in
    /// `omitted_locations` until it fits, and then the summary is cut at a
    /// character boundary. The fixed fields are never dropped, so a cap
    /// smaller than they are is exceeded by them.
    pub(crate) fn to_result(&self, verification: &Verification, max_bytes: NonZeroUsize) -> String {
        let max_bytes = max_bytes.get();
        let mut kept = self.locations.len();
        let mut result = self.render(verification, &self.summary, kept);
        while result.len() > max_bytes && kept > 0 {
            kept -= 1;
            result = self.render(verification, &self.summary, kept);
        }
        if result.len() > max_bytes {
            // Every character takes at least its own bytes in JSON, so
            // cutting this many bytes shortens the result by as many.
            let excess = result.len() - max_bytes + CUT_MARK.len();
            let end = self
                .summary
                .floor_char_boundary(self.summary.len().saturating_sub(excess));
            let summary = format!("{}{CUT_MARK}", &self.summary[..end]);
            result = self.render(verification, &summary, kept);
        }

        result
    }

    /// Renders the result with `summary` and the first `kept` locations.
    fn render(&self, verification: &Verification, summary: &str, kept: usize) -> String {
        let locations = self
            .locations
            .iter()
            .zip(&verification.mismatches)
            .take(kept)
            .map(|(location, mismatch)| location.to_value(mismatch.is_none()))
            .collect::<Vec<_>>();
        let verified = verification.verified();
        let mut result = json!({
            "locations": locations,
            "status": if verified { "verified" } else { "unverified" },
            "summary": summary,
        });
        if !verified {
            result["hint"] = UNVERIFIED_HINT.into();
        }
        if kept < self.locations.len() {
            result["omitted_locations"] = (self.locations.len() - kept).into();
        }

        result.to_string()
    }
}

/// One line of a worktree file an answer cites.
#[derive(Debug, Deserialize)]
struct Location {
    line: NonZeroU64,
    path: String,
    quote: String,
}

impl Location {
    /// Returns what the harness found instead of the quote, or `None` when
    /// the cited line holds it (see [`quote_matches`]).
    async fn mismatch(&self, reader: &ReadTool) -> Option<String> {
        let line = match self.cited_line(reader).await {
            Ok(line) => line,
            Err(reason) => {
                return Some(format!(
                    "the line cannot be read: {}",
                    schema_contract::bounded_diagnostic(reason)
                ));
            }
        };
        if quote_matches(&line, &self.quote) {
            return None;
        }
        let found = line
            .trim()
            .chars()
            .take(DELEGATE_ANSWER_MAX_QUOTE_CHARS)
            .collect::<String>();

        Some(format!("the line reads `{found}`"))
    }

    /// Reads the cited line as the `read` tool would: a
    /// repository-relative path, or an absolute one inside the repository,
    /// opened beneath the root without following symbolic links, and the
    /// line decoded as UTF-8 without its line ending.
    ///
    /// # Errors
    /// Returns why the tool reads no such line: a path it rejects or that
    /// leaves the repository, a missing file, a directory, a line past the
    /// end, longer than a read returns, or not UTF-8.
    async fn cited_line(&self, reader: &ReadTool) -> Result<String, String> {
        let path = if self.path.starts_with('/') {
            reader
                .repository_relative_path(&self.path)
                .await
                .map_err(|error| error.to_string())?
                .unwrap_or_default()
        } else {
            self.path.clone()
        };
        let arguments = ReadArguments::for_line(path, self.line);
        if let Some(reason) = arguments.validation_error() {
            return Err(reason.to_string());
        }
        let output = reader
            .execute(&arguments)
            .await
            .map_err(|error| error.to_string())?;

        Ok(output.content().to_string())
    }

    /// Returns the location as the call's result lists it, marked when it
    /// is not `verified`.
    fn to_value(&self, verified: bool) -> Value {
        let mut location = json!({
            "line": self.line,
            "path": self.path,
            "quote": self.quote,
        });
        if !verified {
            location["verified"] = false.into();
        }

        location
    }
}

/// How the locations of one [`DelegateAnswer`] compare with the worktree.
#[derive(Debug)]
pub(crate) struct Verification {
    /// What the harness found at each location, in the answer's order;
    /// `None` for a location whose quote its line holds.
    mismatches: Vec<Option<String>>,
    /// Whether the answer says it found something and cites nothing.
    uncited: bool,
}

impl Verification {
    /// Returns whether the answer is verified: every location matches, and
    /// an answer without locations says that it found nothing.
    pub(crate) fn verified(&self) -> bool {
        !self.uncited && self.mismatches.iter().all(Option::is_none)
    }
}

/// Returns whether `line`, one line of a file without its line ending,
/// holds `quote`. Both are compared after trimming surrounding whitespace,
/// a stray carriage return included, and otherwise byte for byte: tabs,
/// inner spaces, and letter case must match. The quote verifies when it
/// equals the whole trimmed line, or when it is a contiguous part of it of
/// at least [`MIN_PARTIAL_QUOTE_BYTES`] bytes. A blank quote never
/// verifies, and neither does one that spans lines.
fn quote_matches(line: &str, quote: &str) -> bool {
    let (line, quote) = (line.trim(), quote.trim());
    if quote.is_empty() {
        return false;
    }

    line == quote || (quote.len() >= MIN_PARTIAL_QUOTE_BYTES && line.contains(quote))
}

#[cfg(test)]
#[path = "delegate_answer_test.rs"]
mod tests;
