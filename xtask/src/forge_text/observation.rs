//! The effects found for each case, variant, and channel, and the
//! `observed/<forge>.json` document they are written as.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write;

use serde_json::{Map, Value, json};

use crate::forge_text::corpus::{Cleaned, Corpus};
use crate::forge_text::state::{Record, Variant};
use crate::validation::error_text;

/// Where a text was sent on GitHub, in the order the document lists them.
const CHANNELS: [&str; 5] = [
    "pr_title",
    "pr_body",
    "squash_subject",
    "squash_message",
    "commit_message",
];

/// Where a text was sent on GitLab, in the order the document lists them.
pub(super) const GITLAB_CHANNELS: [&str; 5] = [
    "mr_title",
    "mr_body",
    "squash_subject",
    "squash_message",
    "commit_message",
];

/// What the forge did, by case, variant, and channel.
#[derive(Default)]
pub(super) struct Effects {
    found: BTreeMap<(String, String, &'static str), BTreeSet<&'static str>>,
}

impl Effects {
    /// Records that the forge did `found` to the text of `record` in
    /// `channel`.
    pub(super) fn add(
        &mut self,
        record: &Record,
        channel: &'static str,
        found: impl IntoIterator<Item = &'static str>,
    ) {
        self.add_for(&record.id, &record.variant, channel, found);
    }

    /// Records that the forge did `found` to the text of case `id` in
    /// `variant` through `channel`.
    pub(super) fn add_for(
        &mut self,
        id: &str,
        variant: &str,
        channel: &'static str,
        found: impl IntoIterator<Item = &'static str>,
    ) {
        self.found
            .entry((id.to_string(), variant.to_string(), channel))
            .or_default()
            .extend(found);
    }

    /// What the forge did to the text of case `id` in `variant` through
    /// `channel`, sorted.
    pub(super) fn of(
        &self,
        id: &str,
        variant: Variant,
        channel: &'static str,
    ) -> Vec<&'static str> {
        self.found
            .get(&(id.to_string(), variant.name().to_string(), channel))
            .map_or_else(Vec::new, |found| found.iter().copied().collect())
    }
}

/// What a document says besides its cases.
pub(super) struct Extras {
    /// Yes-or-no facts and small numbers, by name.
    pub(super) facts: BTreeMap<String, Value>,
    /// The versions of the tools and of the forge, by name.
    pub(super) versions: BTreeMap<String, String>,
}

/// Renders the GitHub observations as the document the fixture test reads:
/// pretty JSON, ASCII only, ending in a newline.
///
/// # Errors
/// Returns an error when a case has no cleaned text in `standin`.
pub(super) fn render(
    corpus: &Corpus,
    standin: &Cleaned,
    date: &str,
    effects: &Effects,
) -> Result<String, String> {
    document(corpus, standin, ("github", &CHANNELS), date, effects, None)
}

/// Renders the GitLab observations, with the facts and versions that belong
/// to no case.
///
/// # Errors
/// Returns an error when a case has no cleaned text in `standin`.
pub(super) fn render_gitlab(
    corpus: &Corpus,
    standin: &Cleaned,
    date: &str,
    effects: &Effects,
    extras: &Extras,
) -> Result<String, String> {
    document(
        corpus,
        standin,
        ("gitlab", &GITLAB_CHANNELS),
        date,
        effects,
        Some(extras),
    )
}

/// An earlier document whose other cases a run that observed only some of them
/// keeps.
pub(super) struct Kept {
    /// Every case of the corpus the run belongs to, in document order.
    pub(super) ids: Vec<String>,
    /// The earlier document's text.
    pub(super) previous: String,
}

/// Puts the cases of `fresh`, the document of a run that observed only some,
/// into the earlier document in `kept`: the cases of `fresh` replace their
/// earlier observations, every other case, and the facts and versions that
/// belong to no case, stay as they were, and the date is that of the run.
///
/// # Errors
/// Returns an error when a document is not JSON, the earlier one not an object,
/// or when a case of the corpus
/// has an observation in neither document.
pub(super) fn merge(kept: &Kept, fresh: &str, date: &str) -> Result<String, String> {
    let mut document: Value = serde_json::from_str(&kept.previous).map_err(error_text)?;
    if !document.is_object() {
        return Err("The earlier document is not a JSON object".to_string());
    }
    let observed: Value = serde_json::from_str(fresh).map_err(error_text)?;
    let mut cases = Map::new();
    for id in &kept.ids {
        let entry = observed["cases"]
            .get(id)
            .or_else(|| document["cases"].get(id))
            .ok_or_else(|| format!("No observation of {id}, new or earlier"))?;
        cases.insert(id.clone(), entry.clone());
    }
    document["cases"] = Value::Object(cases);
    document["checked"] = json!(date);

    render_value(&document)
}

fn render_value(document: &Value) -> Result<String, String> {
    let text = serde_json::to_string_pretty(document).map_err(error_text)?;

    Ok(format!("{}\n", escape_non_ascii(&text)))
}

fn document(
    corpus: &Corpus,
    standin: &Cleaned,
    (forge, channels): (&str, &[&'static str]),
    date: &str,
    effects: &Effects,
    extras: Option<&Extras>,
) -> Result<String, String> {
    let mut cases = Map::new();
    for case in &corpus.cases {
        let sent = standin
            .get(&case.id)
            .ok_or_else(|| format!("No cleaned text for {}", case.id))?;
        let mut entry = Map::new();
        entry.insert("input".to_string(), json!(case.text));
        entry.insert("sent".to_string(), json!(sent));
        for variant in Variant::ALL {
            entry.insert(
                variant.name().to_string(),
                by_channel(effects, &case.id, variant, channels),
            );
        }
        cases.insert(case.id.clone(), Value::Object(entry));
    }
    let mut document = json!({ "forge": forge, "checked": date, "cases": cases });
    if let Some(extras) = extras {
        document["facts"] = json!(extras.facts);
        document["versions"] = json!(extras.versions);
    }
    render_value(&document)
}

fn by_channel(effects: &Effects, id: &str, variant: Variant, channels: &[&'static str]) -> Value {
    let found: Map<String, Value> = channels
        .iter()
        .map(|channel| (channel.to_string(), json!(effects.of(id, variant, channel))))
        .collect();

    Value::Object(found)
}

/// Writes every character outside ASCII as a `\u` escape, as a reader of the
/// document sees which invisible characters a case holds. JSON allows the
/// escape only inside strings, which is the only place such characters occur.
fn escape_non_ascii(text: &str) -> String {
    let mut escaped = String::with_capacity(text.len());
    for character in text.chars() {
        if character.is_ascii() && character != '\u{7f}' {
            escaped.push(character);
        } else {
            let mut units = [0_u16; 2];
            for unit in character.encode_utf16(&mut units) {
                let _ = write!(escaped, "\\u{unit:04x}");
            }
        }
    }

    escaped
}

#[cfg(test)]
#[path = "observation_test.rs"]
mod tests;
