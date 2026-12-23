//! Hand-written records in the shape Claude Code gives them, with made-up
//! IDs, texts, and figures.

use std::error::Error;
use std::fs;
use std::path::Path;

use serde_json::{Value, json};

/// The result of a test.
pub(crate) type TestResult<T = ()> = Result<T, Box<dyn Error>>;

/// The model of the made-up responses.
pub(crate) const MODEL: &str = "model-a";
/// The minute 0 of [`at`], in Unix epoch milliseconds.
pub(crate) const START_MS: u64 = 1_767_225_600_000;

/// Returns the time `second` seconds after 2026-01-01T00:00:00Z.
pub(crate) fn at(second: u64) -> String {
    format!("2026-01-01T00:{:02}:{:02}.000Z", second / 60, second % 60)
}

/// Returns what a response used: 10 tokens of plain input, 20 that the cache
/// took in, 70 that came from it, and `output` of output.
pub(crate) fn usage(output: u64) -> Value {
    json!({
        "cache_creation_input_tokens": 20,
        "cache_read_input_tokens": 70,
        "input_tokens": 10,
        "output_tokens": output,
        "service_tier": "standard",
    })
}

/// Returns a record of the response `id` with 5 tokens of output.
pub(crate) fn response(id: &str, second: u64, content: &Value) -> Value {
    json!({
        "message": { "content": content, "id": id, "model": MODEL, "usage": usage(5) },
        "timestamp": at(second),
        "type": "assistant",
    })
}

/// Returns a record of a text the model was given.
pub(crate) fn given(second: u64, text: &str) -> Value {
    json!({ "message": { "content": text }, "timestamp": at(second), "type": "user" })
}

/// Returns the call `id` of the tool `name`, as a part of a response.
pub(crate) fn call(id: &str, name: &str, input: &Value) -> Value {
    json!({ "id": id, "input": input, "name": name, "type": "tool_use" })
}

/// Returns a record of the answer `text` to the call `id`.
pub(crate) fn answer(id: &str, second: u64, text: &str) -> Value {
    json!({
        "message": { "content": [{
            "content": [{ "text": text, "type": "text" }],
            "tool_use_id": id,
            "type": "tool_result",
        }] },
        "timestamp": at(second),
        "type": "user",
    })
}

/// Returns `records` as the lines of a file.
pub(crate) fn lines(records: &[Value]) -> String {
    let lines: Vec<String> = records.iter().map(Value::to_string).collect();

    lines.join("\n") + "\n"
}

/// Returns the records of a run with one response, `id`, and a note on each
/// of `tasks`.
pub(crate) fn noted(id: &str, tasks: &[u64]) -> Vec<Value> {
    let calls: Vec<Value> = tasks
        .iter()
        .map(|task| {
            call(
                &format!("call-{id}-{task}"),
                "mcp__sync__add_note",
                &json!({ "claim_id": "secret-claim", "note": "secret note", "number": task }),
            )
        })
        .collect();

    vec![given(0, "secret prompt"), response(id, 30, &json!(calls))]
}

/// Writes `records` to the file `name` under `folder`.
pub(crate) fn write(folder: &Path, name: &str, records: &[Value]) -> TestResult {
    let file = folder.join(name);
    fs::create_dir_all(file.parent().ok_or("no folder")?)?;
    fs::write(file, lines(records))?;

    Ok(())
}
