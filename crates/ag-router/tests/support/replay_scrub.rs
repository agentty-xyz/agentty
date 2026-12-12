//! Turns a raw exchange recording, a run directory that
//! `AG_HARNESS_EXCHANGE_DIR` or `Router::with_exchange_recording` wrote,
//! into a replay fixture that is safe to commit.
//!
//! Of each request only its route is kept, and of each response head only
//! the status and content type. Response bodies keep every byte except:
//!
//! - the request a Responses API `response` object echoes: its instructions,
//!   tools, metadata, user, prompt cache key, and safety identifier are
//!   dropped, and an event that held them is written again as one compact
//!   `data:` line; a cut-off event or body that names one cannot be parsed to
//!   drop it, so it stops the scrub;
//! - identifiers, under `id` or a key ending in `_id`, which become their
//!   prefix, such as `resp_`, `msg_`, `rs_`, `chatcmpl-`, or `toolu_`, and a
//!   number;
//! - encrypted reasoning and thinking or thought signatures, which become a
//!   marker such as `<opaque 412 bytes>`, still a JSON string.
//!
//! Identifiers and opaque values are replaced wherever the same JSON string
//! appears in the recording, so only values of at least
//! [`MIN_SCRUBBED_LENGTH`] characters are replaced: a short one could
//! equal unrelated text and is no secret.

use std::collections::{BTreeMap, HashMap};
use std::error::Error;
use std::fmt::Write as _;
use std::fs;
use std::io::ErrorKind;
use std::path::Path;

use serde_json::{Map, Value, json};

/// Shortest identifier or opaque value replaced.
const MIN_SCRUBBED_LENGTH: usize = 8;

/// Request fields a Responses API `response` object echoes.
const ECHOED_FIELDS: [&str; 6] = [
    "instructions",
    "metadata",
    "prompt_cache_key",
    "safety_identifier",
    "tools",
    "user",
];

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
/// which must be missing or empty, and returns how many exchanges it wrote.
///
/// # Errors
///
/// Fails when `fixture` holds a file, `capture` holds no exchange, a file
/// cannot be read or is not UTF-8, a file cannot be written, or a scrubbed
/// file still holds a key-shaped string; nothing is written then.
pub(crate) fn scrub_capture(capture: &Path, fixture: &Path) -> Result<usize, Box<dyn Error>> {
    if fixture.exists() && fs::read_dir(fixture)?.next().is_some() {
        return Err(format!("{} is not empty", fixture.display()).into());
    }
    let mut files = BTreeMap::new();
    let mut bodies = Vec::new();
    let mut exchanges = 0;
    for number in 1.. {
        let prefix = format!("{number:04}");
        let Some(request) = read_text(&capture.join(format!("{prefix}-request-head.json")))? else {
            break;
        };
        let request: Value = serde_json::from_str(&request)?;
        files.insert(
            format!("{prefix}-request-head.json"),
            pretty(&json!({"route": request["route"]}))?,
        );
        let response = read_text(&capture.join(format!("{prefix}-response-head.json")))?
            .ok_or(format!("{prefix}: the response head is missing"))?;
        let response: Value = serde_json::from_str(&response)?;
        let head = if response.get("error").is_some() {
            json!({"error": "unanswered"})
        } else {
            json!({
                "status": response["status"],
                "headers": {"content-type": response["headers"]["content-type"]},
            })
        };
        files.insert(format!("{prefix}-response-head.json"), pretty(&head)?);
        for extension in ["sse", "json", "txt"] {
            let name = format!("{prefix}-response.{extension}");
            if let Some(body) = read_text(&capture.join(&name))? {
                bodies.push((name, extension, without_echo(extension, &body)?));
            }
        }
        exchanges += 1;
    }
    if exchanges == 0 {
        return Err(format!("{} holds no exchange", capture.display()).into());
    }

    let mut placeholders = Placeholders::default();
    for (_, extension, body) in &bodies {
        for value in json_values(extension, body) {
            placeholders.collect(&value);
        }
    }
    for (name, extension, body) in bodies {
        let scrubbed = placeholders.apply(&body);
        if let Some((line, field)) = unparsed_echo(extension, &scrubbed) {
            return Err(format!(
                "scrubbed `{name}` line {line} still echoes `{field}` in data that does not \
                 parse, such as an event the capture cut off"
            )
            .into());
        }
        files.insert(name, scrubbed);
    }
    for (name, text) in &files {
        if let Some((line, marker)) = key_shaped(text) {
            return Err(format!("scrubbed `{name}` line {line} still holds `{marker}`").into());
        }
    }

    fs::create_dir_all(fixture)?;
    for (name, text) in &files {
        fs::write(fixture.join(name), text)?;
    }

    Ok(exchanges)
}

/// Returns the first line of `text`, counted from 1, that holds a
/// credential marker or key prefix, with the marker. A key prefix counts
/// only where a word starts and something follows it.
pub(crate) fn key_shaped(text: &str) -> Option<(usize, &'static str)> {
    text.lines().enumerate().find_map(|(index, line)| {
        let lowercase = line.to_lowercase();
        let credential = CREDENTIAL_MARKERS
            .into_iter()
            .find(|marker| lowercase.contains(marker));
        let key = || {
            KEY_PREFIXES.into_iter().find(|prefix| {
                line.match_indices(prefix).any(|(at, _)| {
                    let starts_word = line[..at]
                        .chars()
                        .next_back()
                        .is_none_or(|before| !before.is_alphanumeric());
                    let continues = line[at + prefix.len()..]
                        .chars()
                        .next()
                        .is_some_and(|after| after.is_alphanumeric() || after == '-');

                    starts_word && continues
                })
            })
        };

        credential.or_else(key).map(|marker| (index + 1, marker))
    })
}

/// Returns the text of the file at `path`, or `None` when there is none.
fn read_text(path: &Path) -> Result<Option<String>, Box<dyn Error>> {
    match fs::read(path) {
        Ok(bytes) => Ok(Some(
            String::from_utf8(bytes).map_err(|_| format!("{} is not UTF-8", path.display()))?,
        )),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(None),
        Err(error) => Err(format!("{}: {error}", path.display()).into()),
    }
}

/// Returns `value` as pretty JSON ending in a newline.
fn pretty(value: &Value) -> Result<String, serde_json::Error> {
    Ok(format!("{}\n", serde_json::to_string_pretty(value)?))
}

/// Returns a response body of `extension` without the request fields its
/// `response` objects echo; a body or event that echoes none is kept
/// byte for byte.
fn without_echo(extension: &str, body: &str) -> Result<String, serde_json::Error> {
    if extension != "sse" {
        let Ok(mut value) = serde_json::from_str::<Value>(body) else {
            return Ok(body.to_string());
        };
        if !drop_echo(&mut value, true) {
            return Ok(body.to_string());
        }
        let text = if body.trim_end().contains('\n') {
            serde_json::to_string_pretty(&value)?
        } else {
            serde_json::to_string(&value)?
        };
        let ending = if body.ends_with('\n') { "\n" } else { "" };

        return Ok(format!("{text}{ending}"));
    }

    let mut scrubbed = String::with_capacity(body.len());
    let mut event: Vec<&str> = Vec::new();
    for line in body.split_inclusive('\n') {
        event.push(line);
        if line.trim_end_matches(['\n', '\r']).is_empty() {
            scrubbed.push_str(&event_without_echo(&event)?);
            event.clear();
        }
    }
    scrubbed.push_str(&event_without_echo(&event)?);

    Ok(scrubbed)
}

/// Returns the lines of one event, with its `data:` lines replaced by one
/// compact line when its data echoes request fields.
fn event_without_echo(lines: &[&str]) -> Result<String, serde_json::Error> {
    let data = event_data(lines.iter().copied());
    let echoed = serde_json::from_str::<Value>(&data)
        .ok()
        .and_then(|mut value| drop_echo(&mut value, false).then_some(value));
    let Some(value) = echoed else {
        return Ok(lines.concat());
    };
    let mut rewritten = String::new();
    let mut is_written = false;
    for line in lines {
        if !line.starts_with("data:") {
            rewritten.push_str(line);
        } else if !is_written {
            let _ = writeln!(rewritten, "data: {}", serde_json::to_string(&value)?);
            is_written = true;
        }
    }

    Ok(rewritten)
}

/// Returns the first line, counted from 1, of a response body of
/// `extension` that names an echoed request field as a JSON key inside
/// data that does not parse, which [`without_echo`] cannot drop, with the
/// field.
fn unparsed_echo(extension: &str, body: &str) -> Option<(usize, &'static str)> {
    if extension != "sse" {
        if serde_json::from_str::<Value>(body).is_ok() {
            return None;
        }

        return body
            .lines()
            .enumerate()
            .find_map(|(index, line)| echoed_key(line).map(|field| (index + 1, field)));
    }

    let mut event: Vec<(usize, &str)> = Vec::new();
    let mut lines = body
        .lines()
        .enumerate()
        .map(|(index, line)| (index + 1, line));
    loop {
        let next = lines.next();
        match next {
            Some(entry @ (_, line)) if !line.is_empty() => event.push(entry),
            _ => {
                let data = event_data(event.iter().map(|(_, line)| *line));
                if !data.is_empty() && serde_json::from_str::<Value>(&data).is_err() {
                    let found = event
                        .iter()
                        .find_map(|(number, line)| echoed_key(line).map(|field| (*number, field)));
                    if found.is_some() {
                        return found;
                    }
                }
                event.clear();
                next?;
            }
        }
    }
}

/// Returns the echoed request field `line` names as a JSON key, if any.
fn echoed_key(line: &str) -> Option<&'static str> {
    ECHOED_FIELDS.into_iter().find(|field| {
        line.match_indices(&format!("\"{field}\""))
            .any(|(at, quoted)| line[at + quoted.len()..].trim_start().starts_with(':'))
    })
}

/// Returns the data of one event's `lines`, joined as a client joins them.
fn event_data<'a>(lines: impl Iterator<Item = &'a str>) -> String {
    lines
        .filter_map(|line| {
            let data = line.trim_end_matches(['\n', '\r']).strip_prefix("data:")?;

            Some(data.strip_prefix(' ').unwrap_or(data))
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// Drops the echoed request fields of every `response` object in `value`,
/// and of `value` itself when `is_body` and it is a response, and returns
/// whether any was dropped.
fn drop_echo(value: &mut Value, is_body: bool) -> bool {
    let mut dropped = false;
    if let Value::Object(object) = value {
        if is_body && object.get("object").and_then(Value::as_str) == Some("response") {
            dropped |= drop_fields(object);
        }
        if let Some(Value::Object(response)) = object.get_mut("response") {
            dropped |= drop_fields(response);
        }
    }
    match value {
        Value::Object(object) => {
            for field in object.values_mut() {
                dropped |= drop_echo(field, false);
            }
        }
        Value::Array(items) => {
            for item in items {
                dropped |= drop_echo(item, false);
            }
        }
        _ => {}
    }

    dropped
}

/// Drops the [`ECHOED_FIELDS`] of `response` and returns whether it held
/// any.
fn drop_fields(response: &mut Map<String, Value>) -> bool {
    let dropped = ECHOED_FIELDS
        .iter()
        .filter(|field| response.shift_remove(**field).is_some())
        .count();

    dropped > 0
}

/// Returns the JSON values in a response body of `extension`: a `json` or
/// `txt` body read whole, or the data of each event of an `sse` body.
fn json_values(extension: &str, body: &str) -> Vec<Value> {
    if extension != "sse" {
        return serde_json::from_str(body).into_iter().collect();
    }
    let mut values = Vec::new();
    let mut event = Vec::new();
    for line in body.lines() {
        if line.is_empty() {
            values.extend(serde_json::from_str(&event_data(event.drain(..))).ok());
        } else {
            event.push(line);
        }
    }
    values.extend(serde_json::from_str(&event_data(event.into_iter())).ok());

    values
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
                        Some(text) if text.chars().count() < MIN_SCRUBBED_LENGTH => {}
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
    /// value replaced by its placeholder, and every other byte kept. JSON
    /// strings never span lines, so a quote left open ends at its line.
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
