//! The effects found for each case, variant, and channel, and the
//! `observed/github.json` document they are written as.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write;

use serde_json::{Map, Value, json};

use crate::forge_text::corpus::{Cleaned, Corpus};
use crate::forge_text::state::{Record, Variant};
use crate::validation::error_text;

/// Where a text was sent, in the order the document lists them.
const CHANNELS: [&str; 5] = [
    "pr_title",
    "pr_body",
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
        self.found
            .entry((record.id.clone(), record.variant.clone(), channel))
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

/// Renders the observations as the document the fixture test reads: pretty
/// JSON, ASCII only, ending in a newline.
///
/// # Errors
/// Returns an error when a case has no cleaned text in `standin`.
pub(super) fn render(
    corpus: &Corpus,
    standin: &Cleaned,
    date: &str,
    effects: &Effects,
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
                channels(effects, &case.id, variant),
            );
        }
        cases.insert(case.id.clone(), Value::Object(entry));
    }
    let document = json!({ "forge": "github", "checked": date, "cases": cases });
    let text = serde_json::to_string_pretty(&document).map_err(error_text)?;

    Ok(format!("{}\n", escape_non_ascii(&text)))
}

fn channels(effects: &Effects, id: &str, variant: Variant) -> Value {
    let by_channel: Map<String, Value> = CHANNELS
        .iter()
        .map(|channel| (channel.to_string(), json!(effects.of(id, variant, channel))))
        .collect();

    Value::Object(by_channel)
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
