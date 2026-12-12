//! The structured answer of a delegated child: a summary with the
//! worktree lines that support it, each checked against its file before the
//! delegating model sees the answer.

use std::fmt::Write as _;
use std::num::{NonZeroU64, NonZeroUsize};

use serde::Deserialize;
use serde_json::{Value, json};

use crate::read::{ReadError, ReadTool};
use crate::template_text::without_final_newline;
use crate::tool::ReadArguments;

/// First line of the feedback that asks a child to answer again after its
/// answer failed verification.
const CORRECTION_HEADING: &str =
    without_final_newline(include_str!("template/delegate_correction_heading.txt"));

/// Last line of the feedback that asks a child to answer again after its
/// answer failed verification.
const CORRECTION_CLOSING: &str =
    without_final_newline(include_str!("template/delegate_correction_closing.txt"));

/// Non-whitespace bytes a quote must have to verify, so that a brace, a
/// keyword, or a few common characters, which stand on many lines, prove
/// nothing.
const MIN_QUOTE_BYTES: usize = 8;

/// Lines on either side of a cited line that are searched for its quote, so
/// a line number miscounted by a few still verifies.
const NEARBY_LINES: u64 = 5;

/// Ends a summary cut to fit the answer-size cap.
const CUT_MARK: &str = "…";

/// Hint of an unverified answer.
const UNVERIFIED_HINT: &str = "The harness could not confirm this answer against the worktree. A \
                               location with `\"verified\": false` does not match its file, and \
                               an answer without locations cites nothing. Check the cited places \
                               yourself before relying on them.";

/// Hint of an answer that found nothing.
const NOT_FOUND_HINT: &str = "The helper reports that it found nothing, and nothing in the \
                              worktree was confirmed. Treat any claim in the summary as unchecked.";

/// Mismatch of an answer that says it found something and cites nothing.
const UNCITED: &str = "The answer has `found` set to true and cites no location.";

/// Why a location with too short a quote does not verify.
const QUOTE_TOO_SHORT: &str = "the quote is too short; quote at least 8 non-whitespace characters";

/// Why a location whose quote is on none of the lines read does not verify.
const TEXT_NOT_FOUND: &str = "the quoted text is not at or near that line";

/// Why a location with a path the `read` tool rejects does not verify.
const INVALID_PATH: &str = "the path is not a file path inside the repository";

/// The answer of a delegated child, as its output schema
/// ([`crate::schema_contract::delegate_answer_schema`]) shapes it.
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

    /// Returns whether a corrected answer verified as `corrected` only
    /// withdraws this one: this answer cites locations, and the corrected
    /// one says it found nothing. A child asked to support what it cited
    /// may not drop it instead, so this answer then stands, unverified.
    pub(crate) fn withdrawn_by(&self, corrected: &Verification) -> bool {
        self.cites() && corrected.status == AnswerStatus::NotFound
    }

    /// Returns whether the answer cites any location.
    fn cites(&self) -> bool {
        !self.locations.is_empty()
    }

    /// Checks every location against the worktree `reader` reads. Each
    /// check takes at most two reads under the `read` tool's path rules and
    /// bounds, of the cited line and of the few lines around it, and the
    /// answer's schema bounds how many locations there are. No failure to
    /// read is an error: the location then does not match.
    pub(crate) async fn verify(&self, reader: &ReadTool) -> Verification {
        let mut checks = Vec::with_capacity(self.locations.len());
        for location in &self.locations {
            checks.push(location.check(reader).await);
        }
        let status = if !checks.is_empty() && checks.iter().all(Result::is_ok) {
            AnswerStatus::Verified
        } else if checks.is_empty() && !self.found {
            AnswerStatus::NotFound
        } else {
            AnswerStatus::Unverified
        };

        Verification { checks, status }
    }

    /// Returns the request-only feedback that asks the child to answer
    /// again after `verification` failed: each location that did not match
    /// with why, and never with what its file holds, so the feedback gives
    /// the child no text to cite in place of what it claimed.
    pub(crate) fn correction(&self, verification: &Verification) -> String {
        let mut feedback = CORRECTION_HEADING.to_string();
        for (location, check) in self.locations.iter().zip(&verification.checks) {
            if let Err(reason) = check {
                let (path, line) = (&location.path, location.line);
                let _ = write!(feedback, "\n- `{path}` line {line}: {reason}");
            }
        }
        if self.found && !self.cites() {
            feedback.push_str("\n- ");
            feedback.push_str(UNCITED);
        }
        feedback.push('\n');
        feedback.push_str(CORRECTION_CLOSING);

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
            .zip(&verification.checks)
            .take(kept)
            .map(|(location, check)| location.to_value(check.ok()))
            .collect::<Vec<_>>();
        let mut result = json!({
            "locations": locations,
            "status": verification.status.as_str(),
            "summary": summary,
        });
        if let Some(hint) = verification.status.hint() {
            result["hint"] = hint.into();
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
    /// Returns the line that holds the quote (see [`line_holds`]): the
    /// cited one, or else the nearest of the [`NEARBY_LINES`] lines on
    /// either side of it. The lines are read as the `read` tool reads them:
    /// from a repository-relative path, or an absolute one inside the
    /// repository, opened beneath the root without following symbolic
    /// links, and decoded as UTF-8 without their line endings.
    ///
    /// # Errors
    /// Returns why the location does not verify, in words that hold nothing
    /// of the file: a quote too short, a path the tool rejects or that
    /// leaves the repository, a missing file, a directory, lines past the
    /// end or that are no text, or a quote on none of the lines read.
    async fn check(&self, reader: &ReadTool) -> Result<NonZeroU64, &'static str> {
        if !is_citable(&self.quote) {
            return Err(QUOTE_TOO_SHORT);
        }
        let path = if self.path.starts_with('/') {
            reader
                .repository_relative_path(&self.path)
                .await
                .map_err(|error| unreadable(&error))?
                .unwrap_or_default()
        } else {
            self.path.clone()
        };
        let cited = ReadArguments::for_lines(path.clone(), self.line, NonZeroU64::MIN);
        if cited.validation_error().is_some() {
            return Err(INVALID_PATH);
        }
        if let Ok(output) = reader.execute(&cited).await
            && line_holds(output.content(), &self.quote)
        {
            return Ok(self.line);
        }
        let first = NonZeroU64::new(self.line.get().saturating_sub(NEARBY_LINES))
            .unwrap_or(NonZeroU64::MIN);
        let last = self.line.get().saturating_add(NEARBY_LINES);
        let lines = NonZeroU64::MIN.saturating_add(last - first.get());
        let nearby = reader
            .execute(&ReadArguments::for_lines(path, first, lines))
            .await
            .map_err(|error| unreadable(&error))?;

        nearest_line(
            nearby.content(),
            nearby.start_line(),
            self.line.get(),
            &self.quote,
        )
        .ok_or(TEXT_NOT_FOUND)
    }

    /// Returns the location as the call's result lists it: with the line
    /// `found` to hold the quote in place of the cited one, or marked as
    /// not verified when none was found.
    fn to_value(&self, found: Option<NonZeroU64>) -> Value {
        let mut location = json!({
            "line": found.unwrap_or(self.line),
            "path": self.path,
            "quote": self.quote,
        });
        if found.is_none() {
            location["verified"] = false.into();
        }

        location
    }
}

/// What the harness makes of one [`DelegateAnswer`], as the `status` of the
/// call's result states it.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum AnswerStatus {
    /// The answer cites at least one location, and every location matched.
    Verified,
    /// The answer says it found nothing and cites nothing.
    NotFound,
    /// Any other answer: a location did not match, or the answer claims a
    /// finding and cites nothing.
    Unverified,
}

impl AnswerStatus {
    /// Returns the `status` of the call's result.
    fn as_str(self) -> &'static str {
        match self {
            Self::Verified => "verified",
            Self::NotFound => "not_found",
            Self::Unverified => "unverified",
        }
    }

    /// Returns the hint of the call's result, if the status has one.
    fn hint(self) -> Option<&'static str> {
        match self {
            Self::Verified => None,
            Self::NotFound => Some(NOT_FOUND_HINT),
            Self::Unverified => Some(UNVERIFIED_HINT),
        }
    }
}

/// How the locations of one [`DelegateAnswer`] compare with the worktree.
#[derive(Debug)]
pub(crate) struct Verification {
    /// The line found to hold each location's quote, in the answer's
    /// order, or why the location does not verify.
    checks: Vec<Result<NonZeroU64, &'static str>>,
    status: AnswerStatus,
}

impl Verification {
    /// Returns what the harness makes of the answer.
    pub(crate) fn status(&self) -> AnswerStatus {
        self.status
    }
}

/// Returns whether `quote` is long enough to verify: at least
/// [`MIN_QUOTE_BYTES`] bytes that are not whitespace.
fn is_citable(quote: &str) -> bool {
    quote
        .chars()
        .filter(|character| !character.is_whitespace())
        .map(char::len_utf8)
        .sum::<usize>()
        >= MIN_QUOTE_BYTES
}

/// Returns whether `line`, one line of a file without its line ending,
/// holds `quote`. Both are compared after trimming surrounding whitespace,
/// a stray carriage return included, and otherwise byte for byte: tabs,
/// inner spaces, and letter case must match. The quote verifies when it is
/// citable (see [`is_citable`]) and is the whole trimmed line or a
/// contiguous part of it; one that spans lines never does.
fn line_holds(line: &str, quote: &str) -> bool {
    is_citable(quote) && line.trim().contains(quote.trim())
}

/// Returns the number of the line of `content` nearest to the line `cited`
/// that holds `quote`, the earlier one of two equally near, where `content`
/// is consecutive lines of a file from the line `start_line` on.
fn nearest_line(content: &str, start_line: u64, cited: u64, quote: &str) -> Option<NonZeroU64> {
    content
        .split('\n')
        .zip(start_line..)
        .filter(|(line, _)| line_holds(line, quote))
        .map(|(_, number)| number)
        .min_by_key(|number| number.abs_diff(cited))
        .and_then(NonZeroU64::new)
}

/// Returns why a location whose lines the `read` tool refused with `error`
/// does not verify.
fn unreadable(error: &ReadError) -> &'static str {
    match error {
        ReadError::OutsideRepository { .. } => "the path is outside the repository",
        ReadError::ResolvePath { .. } => "no such file",
        ReadError::OffsetBeyondEnd { .. } => "the line is past the end of the file",
        ReadError::InvalidUtf8 { .. } | ReadError::LineTooLong { .. } => {
            "the line and those around it are not readable text"
        }
        _ => "the path is a directory or cannot be read",
    }
}

#[cfg(test)]
#[path = "delegate_answer_test.rs"]
mod tests;
