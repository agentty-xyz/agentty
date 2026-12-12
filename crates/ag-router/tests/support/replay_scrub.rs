//! Turns a raw exchange recording, a run directory that
//! `AG_HARNESS_EXCHANGE_DIR` or `Router::with_exchange_recording` wrote,
//! into a replay fixture that is safe to commit.
//!
//! Of each request only its route and the SHA-256 of its body are kept. Of
//! each response head only the status and content type are kept. Response
//! bodies keep every byte except these JSON string values, the same value
//! the same placeholder across the whole recording:
//!
//! - identifiers, under `id` or a key ending in `_id`, become their prefix,
//!   such as `resp_`, `msg_`, `rs_`, `chatcmpl-`, or `toolu_`, and a number;
//! - encrypted reasoning and thinking or thought signatures become a marker
//!   such as `<opaque 412 bytes>`, still a JSON string.

use std::collections::{BTreeMap, HashMap};
use std::error::Error;
use std::fmt::Write as _;
use std::fs;
use std::path::Path;

use serde_json::{Value, json};
use sha2::{Digest as _, Sha256};

/// Keys whose string value is opaque provider data replayed verbatim.
const OPAQUE_KEYS: [&str; 4] = [
    "encrypted_content",
    "signature",
    "thoughtSignature",
    "thought_signature",
];

/// `type` values of objects whose `data` is opaque provider data.
const OPAQUE_DATA_TYPES: [&str; 2] = ["reasoning.encrypted", "redacted_thinking"];

/// Markers of a credential, matched in any case.
const CREDENTIAL_MARKERS: [&str; 6] = [
    "-----begin",
    "api-key",
    "api_key",
    "authorization",
    "bearer ",
    "x-api-key",
];

/// Prefixes of a provider key or token, matched exactly.
const KEY_PREFIXES: [&str; 6] = ["AIza", "ghp_", "github_pat_", "sk-", "sk_", "xoxb-"];

/// Scrubs the recording in `capture` into the fixture directory `fixture`,
/// creating it, and returns how many exchanges it wrote.
///
/// # Errors
///
/// Fails when `capture` holds no exchange, a file cannot be read or
/// written, or a scrubbed file still holds a key-shaped string; nothing is
/// written then.
pub(crate) fn scrub_capture(capture: &Path, fixture: &Path) -> Result<usize, Box<dyn Error>> {
    let mut files = BTreeMap::new();
    let mut bodies = Vec::new();
    let mut exchanges = 0;
    for number in 1.. {
        let prefix = format!("{number:04}");
        let request_head = capture.join(format!("{prefix}-request-head.json"));
        if !request_head.exists() {
            break;
        }
        let request: Value = serde_json::from_str(&fs::read_to_string(request_head)?)?;
        let request_body = fs::read(capture.join(format!("{prefix}-request.json")))
            .map(|body| {
                Sha256::digest(body)
                    .iter()
                    .fold(String::new(), |mut hex, byte| {
                        let _ = write!(hex, "{byte:02x}");
                        hex
                    })
            })
            .ok();
        files.insert(
            format!("{prefix}-request-head.json"),
            pretty(&json!({"route": request["route"], "body_sha256": request_body}))?,
        );
        let response: Value = serde_json::from_str(&fs::read_to_string(
            capture.join(format!("{prefix}-response-head.json")),
        )?)?;
        let head = if response.get("error").is_some() {
            json!({"error": "unanswered"})
        } else {
            json!({
                "status": response["status"],
                "headers": {"content-type": response["headers"]["content-type"]},
            })
        };
        files.insert(format!("{prefix}-response-head.json"), pretty(&head)?);
        exchanges += 1;
        for extension in ["sse", "json", "txt"] {
            let name = format!("{prefix}-response.{extension}");
            if let Ok(body) = fs::read_to_string(capture.join(&name)) {
                bodies.push((name, body));
            }
        }
    }
    if exchanges == 0 {
        return Err(format!("{} holds no exchange", capture.display()).into());
    }

    let mut placeholders = Placeholders::default();
    for (_, body) in &bodies {
        for line in body.lines() {
            let json = line.strip_prefix("data:").unwrap_or(line).trim();
            if let Ok(value) = serde_json::from_str::<Value>(json) {
                placeholders.collect(&value);
            }
        }
    }
    for (name, body) in bodies {
        files.insert(name, placeholders.apply(&body));
    }
    for (name, text) in &files {
        if let Some(marker) = key_shaped(text) {
            return Err(format!("scrubbed `{name}` still holds `{marker}`").into());
        }
    }

    fs::create_dir_all(fixture)?;
    for (name, text) in &files {
        fs::write(fixture.join(name), text)?;
    }

    Ok(exchanges)
}

/// Returns the first credential marker or key prefix `text` holds, if any.
/// A key prefix counts only where a word starts and something follows it.
pub(crate) fn key_shaped(text: &str) -> Option<&'static str> {
    let lowercase = text.to_lowercase();
    if let Some(marker) = CREDENTIAL_MARKERS
        .into_iter()
        .find(|marker| lowercase.contains(marker))
    {
        return Some(marker);
    }

    KEY_PREFIXES.into_iter().find(|prefix| {
        text.match_indices(prefix).any(|(at, _)| {
            let starts_word = text[..at]
                .chars()
                .next_back()
                .is_none_or(|before| !before.is_alphanumeric());
            let continues = text[at + prefix.len()..]
                .chars()
                .next()
                .is_some_and(|after| after.is_alphanumeric() || after == '-');

            starts_word && continues
        })
    })
}

/// Returns `value` as pretty JSON ending in a newline.
fn pretty(value: &Value) -> Result<String, serde_json::Error> {
    Ok(format!("{}\n", serde_json::to_string_pretty(value)?))
}

/// The placeholder of each scrubbed string value of one recording.
#[derive(Default)]
struct Placeholders {
    /// How many identifiers of each prefix were seen.
    counts: HashMap<String, usize>,
    replacements: HashMap<String, String>,
}

impl Placeholders {
    /// Assigns a placeholder to every identifier and opaque value in
    /// `value` that has none yet.
    fn collect(&mut self, value: &Value) {
        match value {
            Value::Object(object) => {
                let opaque_data = object
                    .get("type")
                    .and_then(Value::as_str)
                    .is_some_and(|kind| OPAQUE_DATA_TYPES.contains(&kind));
                for (key, field) in object {
                    match field.as_str() {
                        Some("") => {}
                        Some(text)
                            if OPAQUE_KEYS.contains(&key.as_str())
                                || (opaque_data && key == "data") =>
                        {
                            self.replacements
                                .entry(text.to_string())
                                .or_insert_with(|| format!("<opaque {} bytes>", text.len()));
                        }
                        Some(text) if key == "id" || key.ends_with("_id") => {
                            self.identifier(text);
                        }
                        _ => self.collect(field),
                    }
                }
            }
            Value::Array(items) => items.iter().for_each(|item| self.collect(item)),
            _ => {}
        }
    }

    /// Assigns `identifier` its prefix, up to the first `_` or `-`, and
    /// the next number of that prefix.
    fn identifier(&mut self, identifier: &str) {
        if self.replacements.contains_key(identifier) {
            return;
        }
        let prefix = identifier
            .find(['_', '-'])
            .map_or("id-", |at| &identifier[..=at])
            .to_string();
        let count = self.counts.entry(prefix.clone()).or_default();
        *count += 1;
        self.replacements
            .insert(identifier.to_string(), format!("{prefix}{count}"));
    }

    /// Returns `body` with every JSON string literal that holds a scrubbed
    /// value replaced by its placeholder, and every other byte kept.
    fn apply(&self, body: &str) -> String {
        let mut scrubbed = String::with_capacity(body.len());
        let mut rest = body;
        while let Some(open) = rest.find('"') {
            scrubbed.push_str(&rest[..=open]);
            rest = &rest[open + 1..];
            let mut close = None;
            let mut escaped = false;
            for (at, character) in rest.char_indices() {
                match character {
                    _ if escaped => escaped = false,
                    '\\' => escaped = true,
                    '"' => {
                        close = Some(at);
                        break;
                    }
                    '\n' => break,
                    _ => {}
                }
            }
            let Some(close) = close else {
                continue;
            };
            let literal = &rest[..close];
            scrubbed.push_str(
                self.replacements
                    .get(literal)
                    .map_or(literal, String::as_str),
            );
            scrubbed.push('"');
            rest = &rest[close + 1..];
        }
        scrubbed.push_str(rest);

        scrubbed
    }
}
