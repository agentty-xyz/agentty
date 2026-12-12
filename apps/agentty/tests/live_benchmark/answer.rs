//! Texts a session's answer must contain, kept out of the Rust sources and
//! the README so that the scratch clone a session searches never holds them.

use std::collections::BTreeMap;
use std::fs;
use std::io::ErrorKind;
use std::path::Path;

use serde::Deserialize;

/// Repository path of the file holding every case's expected answer texts,
/// which the scratch clone leaves out.
pub(crate) const ANSWERS_PATH: &str = "apps/agentty/tests/live_benchmark/answers.json";

/// Texts the answer of one case must contain.
#[derive(Clone, Deserialize)]
pub(crate) struct Answer {
    /// Texts that also occur elsewhere in the repository, such as an
    /// ordinary word, so finding one gives nothing away; [`parse`] adds the
    /// name of every item of `items`.
    #[serde(default)]
    pub(crate) common: Vec<String>,
    /// Texts that occur nowhere else in the repository's files, so one of
    /// them in a file a session can read gives the answer away; [`parse`]
    /// adds the file of every item of `items`.
    #[serde(default)]
    pub(crate) distinctive: Vec<String>,
    /// Declarations the answer must name with their files, in the order the
    /// case's prompt asks for them.
    #[serde(default)]
    pub(crate) items: Vec<DeclaredItem>,
}

/// One declaration an answer must name together with the file that holds
/// it.
#[derive(Clone, Deserialize)]
pub(crate) struct DeclaredItem {
    /// Declaration of the item without its visibility, ending in its name.
    pub(crate) declaration: String,
    /// File of the cloned revision that holds the declaration, relative to
    /// the repository.
    pub(crate) file: String,
}

impl DeclaredItem {
    /// Returns the item's name, the last word of its declaration.
    pub(crate) fn name(&self) -> &str {
        self.declaration
            .rsplit(' ')
            .next()
            .unwrap_or(&self.declaration)
    }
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
/// from `contents` of an answers file. An item's file counts as a
/// distinctive text and its name as a common one.
pub(crate) fn parse(contents: &str) -> Result<BTreeMap<String, Answer>, String> {
    let mut answers = serde_json::from_str::<BTreeMap<String, Answer>>(contents)
        .map_err(|error| format!("cannot parse the expected answers: {error}"))?;
    for answer in answers.values_mut() {
        for item in &answer.items {
            answer.distinctive.push(item.file.clone());
            answer.common.push(item.name().to_string());
        }
    }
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
