//! Texts a session's answer must contain, kept out of the Rust sources and
//! the README so that the scratch clone a session searches never holds them.

use std::collections::BTreeMap;
use std::fs;
use std::path::Path;

/// Repository path of the file holding every case's expected answer texts,
/// which the scratch clone leaves out.
pub(crate) const ANSWERS_PATH: &str = "crates/agentty/tests/live_benchmark/answers.json";

/// Reads the expected answer texts of every case that scores an answer, by
/// case name, from this checkout.
pub(crate) fn load() -> Result<BTreeMap<String, Vec<String>>, String> {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .join(ANSWERS_PATH);
    let contents = fs::read_to_string(&path)
        .map_err(|error| format!("cannot read {ANSWERS_PATH}: {error}"))?;
    let answers = serde_json::from_str::<BTreeMap<String, Vec<String>>>(&contents)
        .map_err(|error| format!("cannot parse {ANSWERS_PATH}: {error}"))?;
    let incomplete = answers
        .iter()
        .any(|(_, texts)| texts.is_empty() || texts.iter().any(String::is_empty));
    if answers.is_empty() || incomplete {
        return Err(format!("{ANSWERS_PATH} holds a case without answer texts"));
    }

    Ok(answers)
}
