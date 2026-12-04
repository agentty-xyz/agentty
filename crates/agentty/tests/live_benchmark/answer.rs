//! Texts a session's answer must contain, kept out of the Rust sources and
//! the README so that the scratch clone a session searches never holds them.

use std::collections::BTreeMap;
use std::fs;
use std::io::ErrorKind;
use std::path::Path;

use serde::Deserialize;

/// Repository path of the file holding every case's expected answer texts,
/// which the scratch clone leaves out.
pub(crate) const ANSWERS_PATH: &str = "crates/agentty/tests/live_benchmark/answers.json";

/// Texts the answer of one case must contain.
#[derive(Deserialize)]
pub(crate) struct Answer {
    /// Texts that also occur elsewhere in the repository, such as an
    /// ordinary word, so finding one gives nothing away.
    #[serde(default)]
    pub(crate) common: Vec<String>,
    /// Texts that occur nowhere else in the repository's files, so one of
    /// them in a file a session can read gives the answer away.
    pub(crate) distinctive: Vec<String>,
}

/// Reads the expected answer of every case that scores one, by case name,
/// from this checkout; `None` in a checkout without them, such as a scratch
/// clone.
pub(crate) fn load() -> Result<Option<BTreeMap<String, Answer>>, String> {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .join(ANSWERS_PATH);
    match fs::read_to_string(&path) {
        Ok(contents) => parse(&contents).map(Some),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(None),
        Err(error) => Err(format!("cannot read the expected answers: {error}")),
    }
}

/// Reads the expected answer of every case that scores one, by case name,
/// from `contents` of an answers file.
pub(crate) fn parse(contents: &str) -> Result<BTreeMap<String, Answer>, String> {
    let answers = serde_json::from_str::<BTreeMap<String, Answer>>(contents)
        .map_err(|error| format!("cannot parse the expected answers: {error}"))?;
    let incomplete = answers.values().any(|answer| {
        answer.distinctive.is_empty()
            || answer
                .distinctive
                .iter()
                .chain(&answer.common)
                .any(String::is_empty)
    });
    if answers.is_empty() || incomplete {
        return Err("a case has no distinctive expected answer text, or an empty one".to_string());
    }

    Ok(answers)
}
