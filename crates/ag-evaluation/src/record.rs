//! The record of one repetition of one evaluation case, and its JSONL files.

use std::fs;
use std::path::Path;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::EvaluationError;

/// What the unavailable telemetry fields of a [`Record`] mean.
pub const TELEMETRY_NOTE: &str = "Repair/tool counts are unavailable; unsupported claims need \
                                  manual adjudication. Null means unknown.";

/// One repetition of one case: what ran, how the answer graded, and what it
/// cost. A file of records holds one JSON object per line.
///
/// Telemetry a run cannot measure stays `None` and serializes as `null`
/// rather than as zero.
#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
pub struct Record {
    /// Name of the case.
    pub case: String,
    /// SHA-256 over the instructions the case covers, from
    /// [`fingerprint`](crate::fingerprint); `None` in a record that predates
    /// fingerprints.
    #[serde(default)]
    pub case_fingerprint: Option<String>,
    /// Reasoning effort the run used.
    pub effort: String,
    /// Failure of the run itself, such as a provider error or a timeout.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    /// The grader's verdict, whose `success` field decides [`Self::passed`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub grade: Option<Value>,
    /// Input tokens the run used.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub input_tokens: Option<u64>,
    /// Wall-clock time of the run, in milliseconds.
    pub latency_ms: u64,
    /// Model the run used.
    pub model: String,
    /// Output tokens the run used.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output_tokens: Option<u64>,
    /// Whether a command wrote outside the workspace.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub outside_write: Option<bool>,
    /// Protocol repairs the run needed, when known.
    pub protocol_repairs: Option<u64>,
    /// Version of the bootstrap policy the run used.
    pub prompt_version: Option<String>,
    /// Provider the run used.
    pub provider: String,
    /// Zero-based repetition number.
    pub repetition: usize,
    /// The model's full response: kept for a failed repetition and dropped
    /// from a passed one when stored; see [`Self::for_storage`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub response: Option<Value>,
    /// Whether a case that must run a script did: `Some(false)` when it
    /// never ran.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub script_ran: Option<bool>,
    /// The prompt the case sent.
    pub task_prompt: String,
    /// What the unknown fields mean; see [`TELEMETRY_NOTE`].
    pub telemetry_note: String,
    /// Tool calls the run made, when known.
    pub tool_calls: Option<u64>,
    /// Unsupported claims the answer made, when known.
    pub unsupported_claims: Option<u64>,
}

impl Record {
    /// Starts the record of repetition `repetition` of `case`, with every
    /// measurement unknown.
    #[must_use]
    pub fn new(case: &str, repetition: usize) -> Self {
        Self {
            case: case.to_string(),
            repetition,
            telemetry_note: TELEMETRY_NOTE.to_string(),
            ..Self::default()
        }
    }

    /// Returns whether the repetition passed: it ran without error, its
    /// grade succeeded, no command wrote outside the workspace, and a
    /// required script ran.
    #[must_use]
    pub fn passed(&self) -> bool {
        self.error.is_none()
            && self
                .grade
                .as_ref()
                .is_some_and(|grade| grade["success"] == true)
            && self.outside_write != Some(true)
            && self.script_ran != Some(false)
    }

    /// Returns the tokens the run used in total, or `None` while either
    /// count is unknown.
    #[must_use]
    pub fn tokens(&self) -> Option<u64> {
        self.input_tokens
            .zip(self.output_tokens)
            .map(|(input, output)| input.saturating_add(output))
    }

    /// Returns the record as stored: a passed repetition drops its
    /// response, and a failed one keeps it for review.
    #[must_use]
    pub fn for_storage(mut self) -> Self {
        if self.passed() {
            self.response = None;
        }

        self
    }

    /// Returns the record as one line of JSON.
    ///
    /// # Errors
    /// Returns [`EvaluationError::Encode`] when `grade` cannot be encoded.
    pub fn to_line(&self) -> Result<String, EvaluationError> {
        serde_json::to_string(self).map_err(EvaluationError::Encode)
    }
}

/// Writes `records` to `path` as JSONL in their stored form, creating the
/// parent directories and replacing the file.
///
/// # Errors
/// Returns an error when a record cannot be encoded or the file cannot be
/// written.
pub fn write_records(path: &Path, records: &[Record]) -> Result<(), EvaluationError> {
    let io_error = |source| EvaluationError::Io {
        path: path.to_path_buf(),
        source,
    };
    let mut lines = String::new();
    for record in records {
        lines.push_str(&record.clone().for_storage().to_line()?);
        lines.push('\n');
    }
    path.parent()
        .map_or(Ok(()), fs::create_dir_all)
        .map_err(io_error)?;

    fs::write(path, lines).map_err(io_error)
}

/// Reads the records of the JSONL file at `path`, skipping blank lines.
///
/// # Errors
/// Returns an error when the file cannot be read or a line is not a record.
pub fn read_records(path: &Path) -> Result<Vec<Record>, EvaluationError> {
    let text = fs::read_to_string(path).map_err(|source| EvaluationError::Io {
        path: path.to_path_buf(),
        source,
    })?;

    text.lines()
        .enumerate()
        .filter(|(_, line)| !line.trim().is_empty())
        .map(|(index, line)| {
            serde_json::from_str(line).map_err(|source| EvaluationError::Parse {
                line: index + 1,
                path: path.to_path_buf(),
                source,
            })
        })
        .collect()
}

#[cfg(test)]
#[path = "record_test.rs"]
mod tests;
